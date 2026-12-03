//! The TCP side. Each client receives a 16-byte header describing the audio
//! format, then raw interleaved signed 16-bit little-endian PCM.
//!
//! Header layout (all integers little-endian):
//!
//! | offset | size | field                       |
//! |--------|------|-----------------------------|
//! | 0      | 4    | magic `AASK`                |
//! | 4      | 2    | protocol version (1)        |
//! | 6      | 2    | channels                    |
//! | 8      | 4    | sample rate in Hz           |
//! | 12     | 2    | bits per sample (16)        |
//! | 14     | 2    | reserved, 0                 |

use std::io::Write;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use log::{info, warn};
use socket2::SockRef;

pub const MAGIC: &[u8; 4] = b"AASK";
pub const PROTOCOL_VERSION: u16 = 1;
pub const BITS_PER_SAMPLE: u16 = 16;
pub const HEADER_LEN: usize = 16;

/// A client whose socket stays unwritable this long is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug)]
pub struct StreamFormat {
    pub rate: u32,
    pub channels: u8,
}

impl StreamFormat {
    pub fn bytes_per_second(&self) -> usize {
        self.rate as usize * self.channels as usize * usize::from(BITS_PER_SAMPLE / 8)
    }

    pub fn header(&self) -> [u8; HEADER_LEN] {
        let mut header = [0u8; HEADER_LEN];
        header[0..4].copy_from_slice(MAGIC);
        header[4..6].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        header[6..8].copy_from_slice(&u16::from(self.channels).to_le_bytes());
        header[8..12].copy_from_slice(&self.rate.to_le_bytes());
        header[12..14].copy_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
        header
    }
}

struct Client {
    peer: SocketAddr,
    queue: SyncSender<Arc<[u8]>>,
    dropped_blocks: u64,
}

/// Fans captured audio out to every connected client.
///
/// Each client has its own writer thread fed through a bounded queue. A
/// client that cannot keep up loses blocks instead of building up latency or
/// stalling the other clients.
pub struct Broadcaster {
    format: StreamFormat,
    queue_blocks: usize,
    clients: Arc<Mutex<Vec<Client>>>,
}

impl Broadcaster {
    pub fn new(format: StreamFormat, queue_blocks: usize) -> Self {
        Self {
            format,
            queue_blocks: queue_blocks.max(1),
            clients: Arc::default(),
        }
    }

    /// Accepts clients on a background thread for the life of the process.
    pub fn accept_on(&self, listener: TcpListener) -> Result<()> {
        let clients = Arc::clone(&self.clients);
        let format = self.format;
        let queue_blocks = self.queue_blocks;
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
                    match start_client(stream, format, queue_blocks) {
                        Ok(client) => {
                            info!("{} connected", client.peer);
                            clients.lock().unwrap().push(client);
                        }
                        Err(e) => warn!("Dropped a new connection: {e:#}"),
                    }
                }
            })
            .context("starting the accept thread")?;
        Ok(())
    }

    /// Queues one block for every client. Never blocks on the network.
    pub fn send(&self, block: &[u8]) {
        let mut clients = self.clients.lock().unwrap();
        if clients.is_empty() {
            return;
        }
        let block: Arc<[u8]> = Arc::from(block);
        clients.retain_mut(|client| match client.queue.try_send(Arc::clone(&block)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                client.dropped_blocks += 1;
                if client.dropped_blocks.is_power_of_two() {
                    warn!(
                        "{} is not keeping up; {} audio blocks dropped so far",
                        client.peer, client.dropped_blocks
                    );
                }
                true
            }
            // The writer thread has already logged why it stopped.
            Err(TrySendError::Disconnected(_)) => false,
        });
    }
}

fn start_client(
    mut stream: TcpStream,
    format: StreamFormat,
    queue_blocks: usize,
) -> Result<Client> {
    let peer = stream.peer_addr().context("reading the peer address")?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    // A small kernel send buffer keeps stale audio from piling up in the
    // kernel when the network stalls; the bounded queue drops it instead.
    SockRef::from(&stream).set_send_buffer_size(format.bytes_per_second() / 10)?;
    stream
        .write_all(&format.header())
        .context("sending the stream header")?;

    let (queue, blocks) = sync_channel::<Arc<[u8]>>(queue_blocks);
    thread::Builder::new()
        .name(format!("client {peer}"))
        .spawn(move || {
            for block in blocks {
                if let Err(e) = stream.write_all(&block) {
                    info!("{peer} disconnected ({e})");
                    break;
                }
            }
            let _ = stream.shutdown(Shutdown::Both);
        })
        .context("starting a client thread")?;

    Ok(Client {
        peer,
        queue,
        dropped_blocks: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_layout() {
        let header = StreamFormat {
            rate: 48_000,
            channels: 2,
        }
        .header();
        assert_eq!(&header[0..4], b"AASK");
        assert_eq!(u16::from_le_bytes([header[4], header[5]]), 1);
        assert_eq!(u16::from_le_bytes([header[6], header[7]]), 2);
        assert_eq!(
            u32::from_le_bytes(header[8..12].try_into().unwrap()),
            48_000
        );
        assert_eq!(u16::from_le_bytes([header[12], header[13]]), 16);
        assert_eq!(&header[14..16], &[0, 0]);
    }

    #[test]
    fn data_rate() {
        assert_eq!(
            StreamFormat {
                rate: 48_000,
                channels: 2
            }
            .bytes_per_second(),
            192_000
        );
    }
}
