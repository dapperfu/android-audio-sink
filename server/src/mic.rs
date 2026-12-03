//! The phone's microphone, played into the feed of the microphone source
//! (see [`crate::sink::VirtualSource`]), so that applications on this machine
//! can record it.
//!
//! # Protocol, version 1
//!
//! The phone sends its microphone on a connection of its own to the same
//! port, separate from the one it plays on. All integers are little-endian.
//! The phone speaks first, with a hello:
//!
//! | offset | size | field                                            |
//! |--------|------|--------------------------------------------------|
//! | 0      | 4    | magic `AASM`                                     |
//! | 4      | 2    | microphone protocol version (1)                  |
//! | 6      | 1    | channels, 1 or 2                                 |
//! | 7      | 1    | number of codec IDs, N                           |
//! | 8      | 4    | sample rate in Hz                                |
//! | 12     | N    | codecs the phone can encode, with the IDs of `net.rs` |
//!
//! The server takes the first of Opus and PCM that the phone listed and
//! answers:
//!
//! | offset | size | field                                              |
//! |--------|------|----------------------------------------------------|
//! | 0      | 4    | magic `AASM`                                       |
//! | 4      | 2    | microphone protocol version (1)                    |
//! | 6      | 1    | codec ID to send in, or 255 when the server refuses |
//! | 7      | 1    | reserved, 0                                        |
//! | 8      | 4    | bitrate to encode at in bits/s, 0 for PCM          |
//! | 12     | 2    | length L of the reason                             |
//! | 14     | 2    | reserved, 0                                        |
//! | 16     | L    | with codec 255, the reason in UTF-8                |
//!
//! The phone then sends packets, each a 4-byte length and that many bytes:
//! one Opus packet, or interleaved S16LE samples for PCM. Android lets the
//! app record only while it is in the foreground, so the phone closes the
//! connection when the app leaves the screen.
//!
//! Only one phone sends at a time; the server turns away the others until it
//! stops. A server from before microphones closes the connection without
//! answering.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use libpulse_binding::def::BufferAttr;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;
use log::{info, warn};

use crate::codec::Codec;
use crate::sink::APP_NAME;

pub const MAGIC: &[u8; 4] = b"AASM";
pub const VERSION: u16 = 1;
/// The part of the hello that `net.rs` reads before it knows what kind of
/// connection it has.
pub const HELLO_START_LEN: usize = 8;
/// The sample rate after the fixed start.
const HELLO_RATE_LEN: usize = 4;
const REPLY_LEN: usize = 16;
/// Codec ID in a reply that turns the phone away.
const REFUSED: u8 = 255;

/// The source's format. The sound server converts the phone's audio to it.
pub const RATE: u32 = 48_000;
pub const CHANNELS: u8 = 1;

/// The codecs this server decodes, best first.
const DECODABLE: [Codec; 2] = [Codec::Opus, Codec::Pcm];

/// The phone sends a packet every 20 ms, so this long without one means it
/// has gone.
const READ_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PACKET: usize = 64 * 1024;
/// An Opus packet holds at most 120 ms.
const MAX_OPUS_PACKET_MS: u32 = 120;

/// The sound server's buffer for the phone: it starts playing once
/// [`PREBUF_MS`] is in it, which absorbs Wi-Fi jitter, and writes wait while
/// [`BUFFER_MS`] is. The cap keeps delay from building up there. Any surplus
/// waits in the [`Inbox`] instead, where it can be measured and skipped.
const PREBUF_MS: u32 = 40;
const BUFFER_MS: u32 = 80;
/// When more than this has arrived but not been played, skip ahead...
const MAX_BACKLOG_MS: u32 = 100;
/// ...leaving this much.
const KEPT_BACKLOG_MS: u32 = 20;

#[derive(Debug, PartialEq, Eq)]
struct Hello {
    channels: u8,
    rate: u32,
    codecs: Vec<Codec>,
}

/// Checks the hello's fixed start and returns the number of codec IDs.
fn parse_hello_start(start: &[u8; HELLO_START_LEN]) -> Result<usize> {
    if &start[0..4] != MAGIC {
        bail!("not a microphone hello");
    }
    let version = u16::from_le_bytes([start[4], start[5]]);
    if version < VERSION {
        bail!("sent a microphone hello with unknown version {version}");
    }
    // Later versions are expected to keep this hello, so answer as version 1.
    Ok(usize::from(start[7]))
}

/// The whole hello, from its start and the rest after it. Codec IDs this
/// server doesn't know are left out.
fn parse_hello(start: &[u8; HELLO_START_LEN], rest: &[u8]) -> Result<Hello> {
    let channels = start[6];
    let rate = u32::from_le_bytes(rest[..HELLO_RATE_LEN].try_into()?);
    if !(1..=2).contains(&channels) || !(8_000..=192_000).contains(&rate) {
        bail!("offered an unsupported microphone format: {rate} Hz, {channels} channel(s)");
    }
    let codecs = rest[HELLO_RATE_LEN..]
        .iter()
        .filter_map(|&id| Codec::from_wire_id(id))
        .collect();
    Ok(Hello {
        channels,
        rate,
        codecs,
    })
}

fn reply(codec_id: u8, bitrate: u32, reason: &str) -> Vec<u8> {
    let mut reply = Vec::with_capacity(REPLY_LEN + reason.len());
    reply.extend_from_slice(MAGIC);
    reply.extend_from_slice(&VERSION.to_le_bytes());
    reply.push(codec_id);
    reply.push(0);
    reply.extend_from_slice(&bitrate.to_le_bytes());
    reply.extend_from_slice(&(reason.len() as u16).to_le_bytes());
    reply.extend_from_slice(&[0, 0]);
    reply.extend_from_slice(reason.as_bytes());
    reply
}

fn acceptance(codec: Codec, bitrate: u32) -> Vec<u8> {
    reply(codec.wire_id(), bitrate, "")
}

fn refusal(reason: &str) -> Vec<u8> {
    reply(REFUSED, 0, reason)
}

/// Turns the phone's packets back into S16LE audio.
enum Decoder {
    Pcm {
        frame_bytes: usize,
    },
    Opus {
        decoder: ::opus::Decoder,
        channels: usize,
        samples: Vec<i16>,
    },
}

impl Decoder {
    fn new(codec: Codec, hello: &Hello) -> Result<Self> {
        let channels = usize::from(hello.channels);
        Ok(match codec {
            Codec::Pcm => Self::Pcm {
                frame_bytes: 2 * channels,
            },
            Codec::Opus => {
                let layout = if channels == 1 {
                    ::opus::Channels::Mono
                } else {
                    ::opus::Channels::Stereo
                };
                let decoder = ::opus::Decoder::new(hello.rate, layout)
                    .with_context(|| format!("starting the Opus decoder at {} Hz", hello.rate))?;
                let max_frames = (hello.rate * MAX_OPUS_PACKET_MS / 1000) as usize;
                Self::Opus {
                    decoder,
                    channels,
                    samples: vec![0; max_frames * channels],
                }
            }
            Codec::Mp3 | Codec::Flac => bail!("{codec} is not taken from phones"),
        })
    }

    /// Samples per channel in `packet`, without decoding it.
    fn frames(&self, packet: &[u8]) -> usize {
        match self {
            Self::Pcm { frame_bytes } => packet.len() / frame_bytes,
            Self::Opus { decoder, .. } => decoder.get_nb_samples(packet).unwrap_or(0),
        }
    }

    /// Replaces the contents of `audio` with the audio in `packet`.
    fn decode(&mut self, packet: &[u8], audio: &mut Vec<u8>) -> Result<()> {
        audio.clear();
        match self {
            Self::Pcm { frame_bytes } => {
                if !packet.len().is_multiple_of(*frame_bytes) {
                    bail!("sent {} bytes of PCM, not whole frames", packet.len());
                }
                audio.extend_from_slice(packet);
            }
            Self::Opus {
                decoder,
                channels,
                samples,
            } => {
                let frames = decoder
                    .decode(packet, samples, false)
                    .context("decoding the microphone's Opus")?;
                let samples = &samples[..frames * *channels];
                audio.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
            }
        }
        Ok(())
    }
}

/// The first of the server's codecs that the phone offered and whose
/// decoder starts.
fn choose(hello: &Hello) -> Option<(Codec, Decoder)> {
    DECODABLE
        .iter()
        .filter(|codec| hello.codecs.contains(codec))
        .find_map(|&codec| match Decoder::new(codec, hello) {
            Ok(decoder) => Some((codec, decoder)),
            Err(e) => {
                warn!("Not taking the microphone in {codec}: {e:#}");
                None
            }
        })
}

/// What one read from the phone's connection brought.
#[derive(Debug, PartialEq, Eq)]
enum Arrival {
    Data,
    /// Nothing yet: the read timed out, or the socket is non-blocking.
    Nothing,
    /// The phone closed the connection.
    Closed,
}

/// Packets that have arrived from the phone but not been played yet.
#[derive(Default)]
struct Inbox {
    packets: VecDeque<Vec<u8>>,
    /// The part of a packet received so far.
    partial: Vec<u8>,
}

impl Inbox {
    /// Reads once from `input` and queues every packet that is now whole.
    /// Each packet is a 4-byte length and that many bytes.
    fn read_from(&mut self, input: &mut impl Read) -> Result<Arrival> {
        let mut chunk = [0u8; 16 * 1024];
        let read = loop {
            match input.read(&mut chunk) {
                Ok(0) => return Ok(Arrival::Closed),
                Ok(read) => break read,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Ok(Arrival::Nothing);
                }
                Err(e) => return Err(e).context("reading microphone audio"),
            }
        };
        self.partial.extend_from_slice(&chunk[..read]);
        let mut used = 0;
        while let Some(prefix) = self.partial.get(used..used + 4) {
            let length = u32::from_le_bytes(prefix.try_into()?) as usize;
            if !(1..=MAX_PACKET).contains(&length) {
                bail!("sent a microphone packet of {length} bytes");
            }
            let Some(packet) = self.partial.get(used + 4..used + 4 + length) else {
                break;
            };
            self.packets.push_back(packet.to_vec());
            used += 4 + length;
        }
        self.partial.drain(..used);
        Ok(Arrival::Data)
    }

    /// When more than `max` frames wait, drops the oldest packets until no
    /// more than `kept` do, always keeping the newest. Returns how many it
    /// dropped.
    fn skip_backlog(&mut self, frames: impl Fn(&[u8]) -> usize, max: usize, kept: usize) -> usize {
        let mut waiting: usize = self.packets.iter().map(|p| frames(p)).sum();
        if waiting <= max {
            return 0;
        }
        let mut dropped = 0;
        while waiting > kept && self.packets.len() > 1 {
            let oldest = self.packets.pop_front().expect("more than one packet");
            waiting -= frames(&oldest);
            dropped += 1;
        }
        dropped
    }
}

/// Reads everything that has already arrived, without waiting. True once
/// the phone has closed the connection.
fn read_arrived(stream: &mut TcpStream, inbox: &mut Inbox) -> Result<bool> {
    stream.set_nonblocking(true)?;
    let arrival = loop {
        match inbox.read_from(stream) {
            Ok(Arrival::Data) => {}
            other => break other,
        }
    };
    stream.set_nonblocking(false)?;
    Ok(arrival? == Arrival::Closed)
}

/// A playback stream into the source's feed sink.
struct Playback {
    stream: Simple,
}

impl Playback {
    fn open(sink: &str, hello: &Hello, peer: SocketAddr) -> Result<Self> {
        let spec = Spec {
            format: Format::S16le,
            rate: hello.rate,
            channels: hello.channels,
        };
        if !spec.is_valid() {
            bail!(
                "the sound server can't play {} Hz, {} channel(s)",
                hello.rate,
                hello.channels
            );
        }
        let bytes = |ms: u32| {
            (u64::from(hello.rate) * u64::from(ms) / 1000) as u32 * spec.frame_size() as u32
        };
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: bytes(BUFFER_MS),
            prebuf: bytes(PREBUF_MS),
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        let stream = Simple::new(
            None,
            APP_NAME,
            Direction::Playback,
            Some(sink),
            &format!("Microphone of {}", peer.ip()),
            &spec,
            None,
            Some(&attr),
        )
        .map_err(|e| anyhow!("could not play into the microphone source: {e}"))?;
        Ok(Self { stream })
    }

    /// Waits while the sound server's buffer is full.
    fn write(&self, audio: &[u8]) -> Result<()> {
        self.stream
            .write(audio)
            .map_err(|e| anyhow!("playing into the microphone source: {e}"))
    }
}

/// The phone whose microphone is playing.
struct Sender {
    peer: SocketAddr,
    /// A second handle on its connection, to end it when the server stops.
    connection: Option<TcpStream>,
}

/// Takes one phone's microphone at a time and plays it into the source.
pub struct Microphone {
    feed_sink: String,
    opus_kbps: u32,
    sender: Mutex<Option<Sender>>,
}

/// Frees the microphone for the next phone when dropped.
struct Claim<'a> {
    microphone: &'a Microphone,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        *self.microphone.sender.lock().unwrap() = None;
    }
}

impl Microphone {
    /// Plays phones into `feed_sink`, asking for Opus at `opus_kbps`.
    pub fn new(feed_sink: String, opus_kbps: u32) -> Self {
        Self {
            feed_sink,
            opus_kbps,
            sender: Mutex::default(),
        }
    }

    /// Ends the connection of the phone that is sending, if any.
    pub fn disconnect(&self) {
        if let Some(sender) = &*self.sender.lock().unwrap()
            && let Some(connection) = &sender.connection
        {
            let _ = connection.shutdown(Shutdown::Both);
        }
    }

    /// Makes `peer` the phone that sends, or returns the one already sending.
    fn claim(&self, peer: SocketAddr, connection: &TcpStream) -> Result<Claim<'_>, SocketAddr> {
        let mut sender = self.sender.lock().unwrap();
        if let Some(current) = &*sender {
            return Err(current.peer);
        }
        *sender = Some(Sender {
            peer,
            connection: connection.try_clone().ok(),
        });
        Ok(Claim { microphone: self })
    }

    fn receive(&self, stream: &mut TcpStream, peer: SocketAddr, hello: &Hello) -> Result<()> {
        let Some((codec, mut decoder)) = choose(hello) else {
            return refuse(
                stream,
                peer,
                "the phone can send its microphone in neither Opus nor PCM",
            );
        };
        let _claim = match self.claim(peer, stream) {
            Ok(claim) => claim,
            Err(current) => {
                let reason = format!("{} is already sending its microphone", current.ip());
                return refuse(stream, peer, &reason);
            }
        };
        let playback = match Playback::open(&self.feed_sink, hello, peer) {
            Ok(playback) => playback,
            Err(e) => return refuse(stream, peer, &format!("{e:#}")),
        };

        let (bitrate, described) = match codec {
            Codec::Opus => (
                self.opus_kbps * 1000,
                format!("Opus {} kbit/s", self.opus_kbps),
            ),
            _ => (0, codec.to_string()),
        };
        stream
            .write_all(&acceptance(codec, bitrate))
            .context("answering the microphone hello")?;
        let layout = if hello.channels == 1 {
            "mono"
        } else {
            "stereo"
        };
        info!(
            "{peer} is sending its microphone: {described}, {} Hz {layout}",
            hello.rate
        );

        stream.set_read_timeout(Some(READ_TIMEOUT))?;
        let frames = |ms: u32| (u64::from(hello.rate) * u64::from(ms) / 1000) as usize;
        let mut inbox = Inbox::default();
        let mut closed = false;
        let mut audio = Vec::new();
        let mut skips = 0u64;
        loop {
            while inbox.packets.is_empty() {
                if closed {
                    info!("{peer} stopped sending its microphone");
                    return Ok(());
                }
                match inbox.read_from(stream)? {
                    Arrival::Data => {}
                    Arrival::Nothing => {
                        bail!("no microphone audio for {} s", READ_TIMEOUT.as_secs())
                    }
                    Arrival::Closed => closed = true,
                }
            }
            if !closed {
                closed = read_arrived(stream, &mut inbox)?;
            }

            // Audio piles up after a Wi-Fi stall, and slowly when the phone's
            // clock runs ahead of this machine's. Every packet decodes on its
            // own, so drop the oldest rather than let the microphone lag.
            let dropped = inbox.skip_backlog(
                |packet| decoder.frames(packet),
                frames(MAX_BACKLOG_MS),
                frames(KEPT_BACKLOG_MS),
            );
            if dropped > 0 {
                skips += 1;
                if skips.is_power_of_two() {
                    warn!(
                        "{peer}'s microphone fell behind; skipped {dropped} packet(s) \
                         ({skips} time(s) so far)"
                    );
                }
            }

            let packet = inbox.packets.pop_front().expect("waited for a packet");
            decoder.decode(&packet, &mut audio)?;
            playback.write(&audio)?;
        }
    }
}

/// Runs a microphone connection. `start` is the start of the hello, which
/// `net.rs` has already read.
pub fn serve(
    microphone: Option<&Microphone>,
    stream: &mut TcpStream,
    peer: SocketAddr,
    start: &[u8; HELLO_START_LEN],
) -> Result<()> {
    let count = parse_hello_start(start)?;
    let mut rest = vec![0u8; HELLO_RATE_LEN + count];
    stream
        .read_exact(&mut rest)
        .context("reading the microphone hello")?;
    let hello = parse_hello(start, &rest)?;
    match microphone {
        Some(microphone) => microphone.receive(stream, peer, &hello),
        None => refuse(stream, peer, "the server was started with --no-mic"),
    }
}

fn refuse(stream: &mut TcpStream, peer: SocketAddr, reason: &str) -> Result<()> {
    warn!("Turned away {peer}'s microphone: {reason}");
    stream
        .write_all(&refusal(reason))
        .context("sending the refusal")
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn hello(rate: u32, codecs: &[Codec]) -> Hello {
        Hello {
            channels: 1,
            rate,
            codecs: codecs.to_vec(),
        }
    }

    #[test]
    fn hello_is_checked_and_unknown_codecs_ignored() {
        let start = *b"AASM\x01\x00\x01\x03";
        assert_eq!(parse_hello_start(&start).unwrap(), 3);
        let rest = [0x80, 0xBB, 0, 0, 1, 9, 0];
        assert_eq!(
            parse_hello(&start, &rest).unwrap(),
            hello(48_000, &[Codec::Opus, Codec::Pcm])
        );

        assert!(parse_hello_start(b"AASM\x00\x00\x01\x00").is_err());
        assert!(parse_hello_start(b"AASM\x02\x00\x01\x00").is_ok());
        assert!(parse_hello_start(b"AASK\x02\x00\x01\x00").is_err());
        assert!(parse_hello(b"AASM\x01\x00\x03\x00", &[0x80, 0xBB, 0, 0]).is_err());
        assert!(parse_hello(b"AASM\x01\x00\x01\x00", &[0x10, 0, 0, 0]).is_err());
    }

    #[test]
    fn reply_layout() {
        let accepted = acceptance(Codec::Opus, 64_000);
        assert_eq!(accepted.len(), REPLY_LEN);
        assert_eq!(&accepted[0..4], b"AASM");
        assert_eq!(&accepted[4..6], &[1, 0]);
        assert_eq!(accepted[6], 1);
        assert_eq!(accepted[7], 0);
        assert_eq!(&accepted[8..12], &64_000u32.to_le_bytes());
        assert_eq!(&accepted[12..16], &[0, 0, 0, 0]);

        let refused = refusal("busy");
        assert_eq!(refused[6], REFUSED);
        assert_eq!(&refused[12..14], &[4, 0]);
        assert_eq!(&refused[16..], b"busy");
    }

    #[test]
    fn opus_is_preferred_where_it_can_run() {
        let pick = |hello: &Hello| choose(hello).map(|(codec, _)| codec);
        assert_eq!(
            pick(&hello(48_000, &[Codec::Pcm, Codec::Opus])),
            Some(Codec::Opus)
        );
        assert_eq!(pick(&hello(16_000, &[Codec::Opus])), Some(Codec::Opus));
        // Opus has no 44.1 kHz mode.
        assert_eq!(
            pick(&hello(44_100, &[Codec::Opus, Codec::Pcm])),
            Some(Codec::Pcm)
        );
        assert_eq!(pick(&hello(48_000, &[Codec::Mp3])), None);
    }

    #[test]
    fn opus_packets_decode_to_pcm() {
        let mut encoder =
            ::opus::Encoder::new(48_000, ::opus::Channels::Mono, ::opus::Application::Voip)
                .unwrap();
        let tone: Vec<i16> = (0..960).map(|i| ((i % 48) * 500) as i16).collect();
        let packet = encoder.encode_vec(&tone, 1500).unwrap();

        let (_, mut decoder) = choose(&hello(48_000, &[Codec::Opus])).unwrap();
        let mut audio = Vec::new();
        decoder.decode(&packet, &mut audio).unwrap();
        assert_eq!(audio.len(), 960 * 2);
    }

    #[test]
    fn pcm_must_be_whole_frames() {
        let mut decoder = Decoder::new(
            Codec::Pcm,
            &Hello {
                channels: 2,
                ..hello(48_000, &[])
            },
        )
        .unwrap();
        let mut audio = Vec::new();
        decoder.decode(&[1, 2, 3, 4], &mut audio).unwrap();
        assert_eq!(audio, vec![1, 2, 3, 4]);
        assert!(decoder.decode(&[1, 2], &mut audio).is_err());
    }

    /// Hands out one chunk per read, then reports the end of the stream.
    struct Chunks(VecDeque<Vec<u8>>);

    impl Read for Chunks {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(chunk) = self.0.pop_front() else {
                return Ok(0);
            };
            buf[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    #[test]
    fn packets_are_reassembled_across_reads() {
        let mut input = Chunks(VecDeque::from([
            vec![3, 0, 0, 0, 7],
            vec![8, 9, 2, 0, 0, 0, 1, 2, 1],
        ]));
        let mut inbox = Inbox::default();
        assert_eq!(inbox.read_from(&mut input).unwrap(), Arrival::Data);
        assert!(inbox.packets.is_empty());
        assert_eq!(inbox.read_from(&mut input).unwrap(), Arrival::Data);
        assert_eq!(inbox.packets, VecDeque::from([vec![7, 8, 9], vec![1, 2]]));
        assert_eq!(inbox.partial, vec![1]);
        assert_eq!(inbox.read_from(&mut input).unwrap(), Arrival::Closed);

        let mut input = Chunks(VecDeque::from([vec![0, 0, 0, 1]]));
        assert!(Inbox::default().read_from(&mut input).is_err());
    }

    #[test]
    fn a_backlog_is_skipped_down_to_the_newest_audio() {
        let mut inbox = Inbox::default();
        inbox.packets.extend((1..=6).map(|n| vec![n; 4]));
        let frames = |packet: &[u8]| packet.len() * 240;

        assert_eq!(inbox.skip_backlog(frames, 6_000, 960), 0);
        assert_eq!(inbox.packets.len(), 6);

        assert_eq!(inbox.skip_backlog(frames, 4_800, 960), 5);
        assert_eq!(inbox.packets, VecDeque::from([vec![6; 4]]));
        assert_eq!(inbox.skip_backlog(frames, 0, 0), 0);
    }
}
