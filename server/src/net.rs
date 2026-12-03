//! The TCP side: the phone says which codecs it can decode, the server picks
//! one and streams encoded packets.
//!
//! # Protocol, version 2
//!
//! All integers are little-endian. The phone speaks first, with a hello:
//!
//! | offset | size | field                                                   |
//! |--------|------|---------------------------------------------------------|
//! | 0      | 4    | magic `AASK`                                            |
//! | 4      | 2    | protocol version (2)                                    |
//! | 6      | 1    | number of codec entries, N                              |
//! | 7      | 1    | reserved, 0                                             |
//! | 8      | 2×N  | per codec: codec ID, flags (bit 0: hardware decoder)    |
//!
//! The server takes the first codec in its own order (`--codec`) that the
//! phone listed and answers with a header:
//!
//! | offset | size | field                                                   |
//! |--------|------|---------------------------------------------------------|
//! | 0      | 4    | magic `AASK`                                            |
//! | 4      | 2    | protocol version (2)                                    |
//! | 6      | 2    | channels                                                |
//! | 8      | 4    | sample rate in Hz                                       |
//! | 12     | 2    | bits per sample of the captured audio (16)              |
//! | 14     | 1    | codec ID, or 255 when no codec suits the phone          |
//! | 15     | 1    | reserved, 0                                             |
//! | 16     | 4    | samples per channel in each packet                      |
//! | 20     | 4    | nominal bitrate in bits/s, 0 when it follows the audio  |
//! | 24     | 2    | length L of the decoder setup data                      |
//! | 26     | 2    | reserved, 0                                             |
//! | 28     | L    | decoder setup data; with codec 255, the reason in UTF-8 |
//!
//! Packets follow, each a 4-byte length and then that many bytes. Every
//! packet decodes on its own, so a phone can join mid-stream and the server
//! can drop packets for a phone that falls behind.
//!
//! | codec ID | codec | packet                      | setup data                      |
//! |----------|-------|-----------------------------|---------------------------------|
//! | 0        | PCM   | interleaved S16LE samples   | none                            |
//! | 1        | Opus  | one 20 ms Opus packet       | `OpusHead` (RFC 7845 §5.1)      |
//! | 2        | MP3   | one Layer III frame         | none                            |
//! | 3        | FLAC  | one 20 ms frame             | `fLaC` and the STREAMINFO block |
//!
//! # Microphone
//!
//! A phone that sends its microphone opens a second connection whose hello
//! starts with `AASM` instead of `AASK`; see [`crate::mic`].
//!
//! # Version 1
//!
//! Earlier versions of the app send no hello. A connection that stays silent
//! for [`HELLO_TIMEOUT`] gets the first 16 bytes of the header with version 1
//! and bytes 14–15 zero, then unframed PCM.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use log::{error, info, warn};
use socket2::SockRef;

use crate::codec::{self, Codec, Encoder, Settings, StreamInfo};
use crate::mic::{self, Microphone};

pub const MAGIC: &[u8; 4] = b"AASK";
const LEGACY_VERSION: u16 = 1;
pub const PROTOCOL_VERSION: u16 = 2;
pub const BITS_PER_SAMPLE: u16 = 16;
const HELLO_LEN: usize = mic::HELLO_START_LEN;
/// Codec ID in a header that turns the phone away.
const REFUSED: u8 = 255;
/// Packets carry a 4-byte length; version 1 clients get them without it.
const LENGTH_PREFIX: usize = 4;

/// How long a new connection may stay silent before it's taken to be an
/// app that predates codecs. That app waits 5 s for the header.
const HELLO_TIMEOUT: Duration = Duration::from_secs(1);
/// A client whose socket stays unwritable this long is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Linux won't go much below this anyway.
const MIN_SEND_BUFFER: usize = 4096;

#[derive(Clone, Copy, Debug)]
pub struct StreamFormat {
    pub rate: u32,
    pub channels: u8,
}

impl StreamFormat {
    /// Bits per second of the captured, uncompressed audio.
    pub fn pcm_bitrate(&self) -> u32 {
        self.rate * u32::from(self.channels) * u32::from(BITS_PER_SAMPLE)
    }

    fn header_start(&self, version: u16, codec_id: u8) -> Vec<u8> {
        let mut header = Vec::with_capacity(64);
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&version.to_le_bytes());
        header.extend_from_slice(&u16::from(self.channels).to_le_bytes());
        header.extend_from_slice(&self.rate.to_le_bytes());
        header.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
        header.push(codec_id);
        header.push(0);
        header
    }

    /// The whole header for a version 1 client.
    fn legacy_header(&self) -> Vec<u8> {
        self.header_start(LEGACY_VERSION, 0)
    }

    fn header(&self, codec_id: u8, frame_samples: u32, bitrate: u32, data: &[u8]) -> Vec<u8> {
        let mut header = self.header_start(PROTOCOL_VERSION, codec_id);
        header.extend_from_slice(&frame_samples.to_le_bytes());
        header.extend_from_slice(&bitrate.to_le_bytes());
        header.extend_from_slice(&(data.len() as u16).to_le_bytes());
        header.extend_from_slice(&[0, 0]);
        header.extend_from_slice(data);
        header
    }

    fn stream_header(&self, info: &StreamInfo) -> Vec<u8> {
        self.header(
            info.codec.wire_id(),
            info.frame_samples,
            info.bitrate,
            &info.config,
        )
    }

    fn refusal_header(&self, reason: &str) -> Vec<u8> {
        self.header(REFUSED, 0, 0, reason.as_bytes())
    }
}

/// A codec the phone says it can decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Offer {
    codec: Codec,
    hardware: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Hello {
    /// An app that predates codecs: version 1, PCM only.
    Legacy,
    Codecs(Vec<Offer>),
    /// A phone that sends its microphone; [`mic`] reads the rest of its hello.
    Microphone([u8; HELLO_LEN]),
}

/// Reads the phone's hello, or notices that none is coming.
fn read_hello(stream: &mut TcpStream) -> Result<Hello> {
    stream.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let mut fixed = [0u8; HELLO_LEN];
    let first = match stream.read(&mut fixed) {
        Ok(0) => bail!("closed before saying which codecs it can decode"),
        Ok(n) => n,
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            return Ok(Hello::Legacy);
        }
        Err(e) => return Err(e).context("reading the hello"),
    };
    stream
        .read_exact(&mut fixed[first..])
        .context("reading the hello")?;
    if &fixed[0..4] == mic::MAGIC {
        return Ok(Hello::Microphone(fixed));
    }
    let count = parse_hello_start(&fixed)?;
    let mut entries = vec![0u8; count * 2];
    stream
        .read_exact(&mut entries)
        .context("reading the codec list")?;
    stream.set_read_timeout(None)?;
    Ok(Hello::Codecs(parse_offers(&entries)))
}

/// Checks the fixed part of a hello and returns the number of codec entries.
fn parse_hello_start(fixed: &[u8; HELLO_LEN]) -> Result<usize> {
    if &fixed[0..4] != MAGIC {
        bail!("not the Android Audio Sink app");
    }
    let version = u16::from_le_bytes([fixed[4], fixed[5]]);
    if version < PROTOCOL_VERSION {
        bail!("sent a hello with unknown protocol version {version}");
    }
    // Later versions are expected to keep this hello, so answer as version 2.
    Ok(usize::from(fixed[6]))
}

/// Codec entries; IDs this server doesn't know are left out.
fn parse_offers(entries: &[u8]) -> Vec<Offer> {
    let (entries, _) = entries.as_chunks::<2>();
    entries
        .iter()
        .filter_map(|&[id, flags]| {
            Some(Offer {
                codec: Codec::from_wire_id(id)?,
                hardware: flags & 1 != 0,
            })
        })
        .collect()
}

/// The codecs both sides can use, in the server's order of preference.
fn candidates(server_order: &[Codec], hello: &Hello) -> Vec<Offer> {
    let legacy = [Offer {
        codec: Codec::Pcm,
        hardware: false,
    }];
    let offers = match hello {
        Hello::Legacy => &legacy[..],
        Hello::Codecs(offers) => offers,
        Hello::Microphone(_) => &[],
    };
    server_order
        .iter()
        .filter_map(|codec| offers.iter().find(|offer| offer.codec == *codec).copied())
        .collect()
}

struct Client {
    peer: SocketAddr,
    queue: SyncSender<Arc<[u8]>>,
    dropped_packets: u64,
}

/// One codec's encoder and the clients receiving its packets.
struct EncodedStream {
    encoder: Box<dyn Encoder>,
    /// Packets a client may have waiting before newer ones are dropped.
    queue_packets: usize,
    clients: Vec<Client>,
}

struct Shared {
    format: StreamFormat,
    codecs: Vec<Codec>,
    settings: Settings,
    max_queue_ms: u32,
    streams: Mutex<Vec<EncodedStream>>,
    /// None with `--no-mic`.
    microphone: Option<Microphone>,
}

/// A client's place in a stream.
struct Subscription {
    info: StreamInfo,
    hardware: bool,
    packets: Receiver<Arc<[u8]>>,
}

impl Shared {
    /// Subscribes a client to the best codec both sides can use, starting
    /// that codec's encoder if no one is using it yet.
    fn subscribe(&self, peer: SocketAddr, hello: &Hello) -> Option<Subscription> {
        let mut streams = self.streams.lock().unwrap();
        for offer in candidates(&self.codecs, hello) {
            let existing = streams
                .iter()
                .position(|s| s.encoder.info().codec == offer.codec);
            let index = match existing {
                Some(index) => index,
                None => match codec::new_encoder(offer.codec, &self.format, &self.settings) {
                    Ok(encoder) => {
                        let packet_ms = encoder.info().packet_ms(&self.format);
                        streams.push(EncodedStream {
                            queue_packets: (f64::from(self.max_queue_ms) / packet_ms).ceil()
                                as usize,
                            encoder,
                            clients: Vec::new(),
                        });
                        streams.len() - 1
                    }
                    Err(e) => {
                        warn!("Could not start the {} encoder: {e:#}", offer.codec);
                        continue;
                    }
                },
            };
            let stream = &mut streams[index];
            let (queue, packets) = sync_channel(stream.queue_packets.max(1));
            stream.clients.push(Client {
                peer,
                queue,
                dropped_packets: 0,
            });
            return Some(Subscription {
                info: stream.encoder.info().clone(),
                hardware: offer.hardware,
                packets,
            });
        }
        None
    }
}

/// Encodes captured audio once per codec in use and fans the packets out to
/// every client of that codec. Also takes the microphone of a phone that
/// sends it.
///
/// Each client has its own writer thread fed through a bounded queue. A
/// client that cannot keep up loses packets instead of building up latency
/// or stalling the other clients.
pub struct Broadcaster {
    shared: Arc<Shared>,
}

impl Broadcaster {
    /// `codecs` must already be checked against `format` and `settings`.
    /// Phones that offer their microphone are turned away without a
    /// `microphone`.
    pub fn new(
        format: StreamFormat,
        codecs: Vec<Codec>,
        settings: Settings,
        max_queue_ms: u32,
        microphone: Option<Microphone>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                format,
                codecs,
                settings,
                max_queue_ms,
                streams: Mutex::default(),
                microphone,
            }),
        }
    }

    /// Accepts clients on a background thread for the life of the process.
    pub fn accept_on(&self, listener: TcpListener) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        thread::Builder::new()
            .name("accept".into())
            .spawn(move || {
                for connection in listener.incoming() {
                    let stream = match connection {
                        Ok(stream) => stream,
                        Err(e) => {
                            warn!("Accepting a connection failed: {e}");
                            thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    };
                    let shared = Arc::clone(&shared);
                    let spawned = thread::Builder::new()
                        .name("client".into())
                        .spawn(move || serve(&shared, stream));
                    if let Err(e) = spawned {
                        warn!("Dropped a new connection: starting its thread failed: {e}");
                    }
                }
            })
            .context("starting the accept thread")?;
        Ok(())
    }

    /// Encodes one captured block of S16LE audio and queues the packets for
    /// every client. Never blocks on the network.
    pub fn send(&self, block: &[u8]) {
        let mut streams = self.shared.streams.lock().unwrap();
        if streams.is_empty() {
            return;
        }
        let (pairs, _) = block.as_chunks::<2>();
        let samples: Vec<i16> = pairs.iter().map(|&b| i16::from_le_bytes(b)).collect();
        let mut packets = Vec::new();
        streams.retain_mut(|stream| {
            packets.clear();
            if let Err(e) = stream.encoder.encode(&samples, &mut packets) {
                error!(
                    "The {} encoder failed, disconnecting its {} client(s): {e:#}",
                    stream.encoder.info().codec,
                    stream.clients.len()
                );
                return false;
            }
            for packet in &packets {
                let framed = frame(packet);
                stream.clients.retain_mut(|client| client.offer(&framed));
            }
            // Stop encoding once the last client has gone.
            !stream.clients.is_empty()
        });
    }
}

impl Drop for Broadcaster {
    /// Closes every client connection: their writer threads end once their
    /// queues are gone, and the microphone's once its socket is shut.
    fn drop(&mut self) {
        self.shared.streams.lock().unwrap().clear();
        if let Some(microphone) = &self.shared.microphone {
            microphone.disconnect();
        }
    }
}

impl Client {
    /// Queues a packet; false once the client has gone.
    fn offer(&mut self, packet: &Arc<[u8]>) -> bool {
        match self.queue.try_send(Arc::clone(packet)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.dropped_packets += 1;
                if self.dropped_packets.is_power_of_two() {
                    warn!(
                        "{} is not keeping up; {} audio packets dropped so far",
                        self.peer, self.dropped_packets
                    );
                }
                true
            }
            // The writer thread has already logged why it stopped.
            Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

fn frame(packet: &[u8]) -> Arc<[u8]> {
    let mut framed = Vec::with_capacity(LENGTH_PREFIX + packet.len());
    framed.extend_from_slice(&(packet.len() as u32).to_le_bytes());
    framed.extend_from_slice(packet);
    framed.into()
}

/// Runs one client connection from the hello to the disconnect.
fn serve(shared: &Shared, mut stream: TcpStream) {
    let peer = match stream.peer_addr() {
        Ok(peer) => peer,
        Err(e) => {
            warn!("Dropped a new connection: {e}");
            return;
        }
    };
    if let Err(e) = stream_to(shared, &mut stream, peer) {
        info!("{peer} disconnected ({e:#})");
    }
    let _ = stream.shutdown(Shutdown::Both);
}

fn stream_to(shared: &Shared, stream: &mut TcpStream, peer: SocketAddr) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let hello = read_hello(stream)?;
    if let Hello::Microphone(start) = &hello {
        return mic::serve(shared.microphone.as_ref(), stream, peer, start);
    }
    let legacy = hello == Hello::Legacy;
    let format = shared.format;

    let Some(subscription) = shared.subscribe(peer, &hello) else {
        let reason = if legacy {
            "this app version only plays PCM, which the server's --codec leaves out; \
             update the app"
                .to_owned()
        } else {
            let names: Vec<_> = shared.codecs.iter().map(Codec::to_string).collect();
            format!(
                "the phone can't decode any of the server's codecs ({})",
                names.join(", ")
            )
        };
        warn!("Turned {peer} away: {reason}");
        if !legacy {
            stream.write_all(&format.refusal_header(&reason))?;
        }
        return Ok(());
    };

    let info = &subscription.info;
    if legacy {
        info!("{peer} connected: PCM, for an app version without codecs");
    } else if info.codec == Codec::Pcm {
        info!("{peer} connected: {}", info.describe());
    } else {
        let decoder = if subscription.hardware {
            "hardware"
        } else {
            "software"
        };
        info!(
            "{peer} connected: {}, {decoder} decoder on the phone",
            info.describe()
        );
    }

    // A small kernel send buffer keeps stale audio from piling up in the
    // kernel when the network stalls; the bounded queue drops it instead.
    let bitrate = if info.bitrate == 0 {
        format.pcm_bitrate()
    } else {
        info.bitrate
    };
    SockRef::from(&*stream)
        .set_send_buffer_size((bitrate as usize / 8 / 10).max(MIN_SEND_BUFFER))?;

    let header = if legacy {
        format.legacy_header()
    } else {
        format.stream_header(info)
    };
    stream
        .write_all(&header)
        .context("sending the stream header")?;
    let skip = if legacy { LENGTH_PREFIX } else { 0 };
    for packet in subscription.packets {
        stream.write_all(&packet[skip..])?;
    }
    info!("{peer} disconnected (server stopping or encoder failed)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: StreamFormat = StreamFormat {
        rate: 48_000,
        channels: 2,
    };
    const LEGACY_HEADER_LEN: usize = 16;

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn legacy_header_layout() {
        let header = FORMAT.legacy_header();
        assert_eq!(header.len(), LEGACY_HEADER_LEN);
        assert_eq!(&header[0..4], b"AASK");
        assert_eq!(u16_at(&header, 4), 1);
        assert_eq!(u16_at(&header, 6), 2);
        assert_eq!(u32_at(&header, 8), 48_000);
        assert_eq!(u16_at(&header, 12), 16);
        assert_eq!(&header[14..16], &[0, 0]);
    }

    #[test]
    fn stream_header_layout() {
        let header = FORMAT.stream_header(&StreamInfo {
            codec: Codec::Opus,
            frame_samples: 960,
            bitrate: 128_000,
            config: b"OpusHead".to_vec(),
        });
        assert_eq!(header.len(), 28 + 8);
        assert_eq!(&header[0..4], b"AASK");
        assert_eq!(u16_at(&header, 4), 2);
        assert_eq!(u16_at(&header, 6), 2);
        assert_eq!(u32_at(&header, 8), 48_000);
        assert_eq!(u16_at(&header, 12), 16);
        assert_eq!(header[14], 1);
        assert_eq!(header[15], 0);
        assert_eq!(u32_at(&header, 16), 960);
        assert_eq!(u32_at(&header, 20), 128_000);
        assert_eq!(u16_at(&header, 24), 8);
        assert_eq!(u16_at(&header, 26), 0);
        assert_eq!(&header[28..], b"OpusHead");
    }

    #[test]
    fn refusal_carries_the_reason() {
        let header = FORMAT.refusal_header("no codec");
        assert_eq!(header[14], REFUSED);
        assert_eq!(u16_at(&header, 24), 8);
        assert_eq!(&header[28..], b"no codec");
    }

    #[test]
    fn hello_is_checked_and_unknown_codecs_ignored() {
        assert_eq!(parse_hello_start(b"AASK\x02\x00\x03\x00").unwrap(), 3);
        assert!(parse_hello_start(b"AASK\x03\x00\x01\x00").is_ok());
        assert!(parse_hello_start(b"AASK\x01\x00\x01\x00").is_err());
        assert!(parse_hello_start(b"HTTP/1.1").is_err());

        let offers = parse_offers(&[1, 1, 9, 0, 0, 0, 3, 0]);
        assert_eq!(
            offers,
            vec![
                Offer {
                    codec: Codec::Opus,
                    hardware: true
                },
                Offer {
                    codec: Codec::Pcm,
                    hardware: false
                },
                Offer {
                    codec: Codec::Flac,
                    hardware: false
                },
            ]
        );
    }

    #[test]
    fn server_order_decides_among_what_the_phone_offers() {
        let order = [Codec::Opus, Codec::Mp3, Codec::Flac, Codec::Pcm];
        let offer = |codec| Offer {
            codec,
            hardware: false,
        };
        let hello = Hello::Codecs(vec![
            offer(Codec::Pcm),
            offer(Codec::Flac),
            offer(Codec::Opus),
        ]);
        let picked: Vec<_> = candidates(&order, &hello).iter().map(|o| o.codec).collect();
        assert_eq!(picked, vec![Codec::Opus, Codec::Flac, Codec::Pcm]);

        let picked: Vec<_> = candidates(&order, &Hello::Legacy)
            .iter()
            .map(|o| o.codec)
            .collect();
        assert_eq!(picked, vec![Codec::Pcm]);
        assert!(candidates(&[Codec::Opus], &Hello::Legacy).is_empty());
    }

    #[test]
    fn packets_are_length_prefixed() {
        assert_eq!(&*frame(&[7, 8, 9]), &[3, 0, 0, 0, 7, 8, 9]);
    }
}
