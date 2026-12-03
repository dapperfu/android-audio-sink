//! The codecs audio can be streamed in, and their encoders.
//!
//! Every encoder turns the captured 16-bit PCM into packets of a fixed
//! duration that each decode on their own. That lets one encoder serve every
//! phone using its codec, lets a phone join mid-stream, and lets the network
//! side drop packets for a phone that falls behind.

mod flac;
mod mp3;
mod opus;

use std::fmt;

use anyhow::Result;
use clap::ValueEnum;

use crate::net::StreamFormat;

/// The codecs, best first: the smallest stream for the quality, then the
/// most widely decodable, then lossless, then uncompressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Codec {
    /// Opus (RFC 6716). Open and royalty-free; about a tenth of PCM's data
    Opus,
    /// MP3 (MPEG Layer III), constant bitrate; decodable everywhere
    Mp3,
    /// FLAC, lossless; roughly half of PCM's data for music, almost none for silence
    Flac,
    /// Uncompressed 16-bit PCM
    Pcm,
}

/// The default value of `--codec`.
pub const DEFAULT_ORDER: &str = "opus,mp3,flac,pcm";

impl Codec {
    /// The codec's number in the protocol (see `net.rs`).
    pub fn wire_id(self) -> u8 {
        match self {
            Self::Pcm => 0,
            Self::Opus => 1,
            Self::Mp3 => 2,
            Self::Flac => 3,
        }
    }

    pub fn from_wire_id(id: u8) -> Option<Self> {
        [Self::Pcm, Self::Opus, Self::Mp3, Self::Flac]
            .into_iter()
            .find(|codec| codec.wire_id() == id)
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Opus => "Opus",
            Self::Mp3 => "MP3",
            Self::Flac => "FLAC",
            Self::Pcm => "PCM",
        })
    }
}

/// Encoder settings from the command line.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub opus_kbps: u32,
    pub mp3_kbps: u32,
    /// Frames in each captured block, which is also the size of a PCM packet.
    pub block_frames: usize,
}

/// What a phone needs to know to decode a stream. Sent in the stream header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub codec: Codec,
    /// Samples per channel in every packet.
    pub frame_samples: u32,
    /// Nominal bitrate in bits per second, or 0 when it follows the audio.
    pub bitrate: u32,
    /// Setup data the decoder needs before the first packet; see each encoder.
    pub config: Vec<u8>,
}

impl StreamInfo {
    pub fn packet_ms(&self, format: &StreamFormat) -> f64 {
        f64::from(self.frame_samples) * 1000.0 / f64::from(format.rate)
    }

    /// For example "Opus 128 kbit/s" or "FLAC (lossless)".
    pub fn describe(&self) -> String {
        if self.bitrate == 0 {
            format!("{} (lossless)", self.codec)
        } else {
            format!("{} {} kbit/s", self.codec, self.bitrate / 1000)
        }
    }
}

pub trait Encoder: Send {
    fn info(&self) -> &StreamInfo;

    /// Encodes interleaved samples and appends every packet completed so far.
    fn encode(&mut self, samples: &[i16], packets: &mut Vec<Vec<u8>>) -> Result<()>;
}

/// Fails with the reason when `codec` can't carry `format` with `settings`.
pub fn check(codec: Codec, format: &StreamFormat, settings: &Settings) -> Result<()> {
    match codec {
        Codec::Opus => opus::check(format),
        Codec::Mp3 => mp3::check(format, settings.mp3_kbps),
        Codec::Flac | Codec::Pcm => Ok(()),
    }
}

/// Describes a codec as `--codec` would use it, for the startup banner.
pub fn describe(codec: Codec, format: &StreamFormat, settings: &Settings) -> String {
    match codec {
        Codec::Opus => format!("Opus {} kbit/s", settings.opus_kbps),
        Codec::Mp3 => format!("MP3 {} kbit/s", settings.mp3_kbps),
        Codec::Flac => "FLAC (lossless)".into(),
        Codec::Pcm => format!("PCM {} kbit/s", format.pcm_bitrate() / 1000),
    }
}

pub fn new_encoder(
    codec: Codec,
    format: &StreamFormat,
    settings: &Settings,
) -> Result<Box<dyn Encoder>> {
    Ok(match codec {
        Codec::Opus => Box::new(opus::OpusEncoder::new(format, settings.opus_kbps)?),
        Codec::Mp3 => Box::new(mp3::Mp3Encoder::new(format, settings.mp3_kbps)?),
        Codec::Flac => Box::new(flac::FlacEncoder::new(format)?),
        Codec::Pcm => Box::new(PcmEncoder::new(format, settings.block_frames)),
    })
}

/// Sends the captured blocks as they are.
struct PcmEncoder {
    info: StreamInfo,
}

impl PcmEncoder {
    fn new(format: &StreamFormat, block_frames: usize) -> Self {
        Self {
            info: StreamInfo {
                codec: Codec::Pcm,
                frame_samples: block_frames as u32,
                bitrate: format.pcm_bitrate(),
                config: Vec::new(),
            },
        }
    }
}

impl Encoder for PcmEncoder {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn encode(&mut self, samples: &[i16], packets: &mut Vec<Vec<u8>>) -> Result<()> {
        packets.push(samples.iter().flat_map(|s| s.to_le_bytes()).collect());
        Ok(())
    }
}

/// Cuts the captured audio into the fixed-size frames a codec works on.
struct Framer {
    /// Interleaved samples per frame.
    frame_len: usize,
    pending: Vec<i16>,
}

impl Framer {
    fn new(frame_samples: u32, channels: u8) -> Self {
        let frame_len = frame_samples as usize * usize::from(channels);
        Self {
            frame_len,
            pending: Vec::with_capacity(frame_len * 2),
        }
    }

    /// Calls `encode` for every whole frame now available.
    fn push(
        &mut self,
        samples: &[i16],
        mut encode: impl FnMut(&[i16]) -> Result<()>,
    ) -> Result<()> {
        self.pending.extend_from_slice(samples);
        let whole = self.pending.len() / self.frame_len * self.frame_len;
        for frame in self.pending[..whole].chunks_exact(self.frame_len) {
            encode(frame)?;
        }
        self.pending.drain(..whole);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: StreamFormat = StreamFormat {
        rate: 48_000,
        channels: 2,
    };

    #[test]
    fn wire_ids_round_trip() {
        for codec in [Codec::Opus, Codec::Mp3, Codec::Flac, Codec::Pcm] {
            assert_eq!(Codec::from_wire_id(codec.wire_id()), Some(codec));
        }
        assert_eq!(Codec::from_wire_id(200), None);
    }

    #[test]
    fn framer_keeps_the_remainder_for_the_next_push() {
        let mut framer = Framer::new(3, 2);
        let mut frames = Vec::new();
        let mut collect = |frame: &[i16]| {
            frames.push(frame.to_vec());
            Ok(())
        };
        framer.push(&[1, 2, 3, 4], &mut collect).unwrap();
        framer
            .push(&[5, 6, 7, 8, 9, 10, 11, 12, 13, 14], &mut collect)
            .unwrap();
        assert_eq!(
            frames,
            vec![vec![1, 2, 3, 4, 5, 6], vec![7, 8, 9, 10, 11, 12]]
        );
        assert_eq!(framer.pending, vec![13, 14]);
    }

    #[test]
    fn pcm_packets_are_the_blocks_in_little_endian() {
        let mut encoder = new_encoder(
            Codec::Pcm,
            &FORMAT,
            &Settings {
                opus_kbps: 128,
                mp3_kbps: 192,
                block_frames: 1,
            },
        )
        .unwrap();
        let mut packets = Vec::new();
        encoder.encode(&[1, -2], &mut packets).unwrap();
        assert_eq!(packets, vec![vec![1, 0, 0xFE, 0xFF]]);
        assert_eq!(encoder.info().bitrate, 1_536_000);
        assert_eq!(encoder.info().describe(), "PCM 1536 kbit/s");
    }
}
