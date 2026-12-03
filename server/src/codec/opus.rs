//! Opus (RFC 6716) through libopus, which `opusic-sys` builds from source.
//!
//! Every Android device must be able to decode Opus (Android CDD 5.1), so
//! it is the first choice. Packets are 20 ms, Opus's usual frame for music.
//! The decoder setup data is the identification header of RFC 7845
//! section 5.1 ("OpusHead"), which Android's decoder takes as its first
//! setup buffer.

use ::opus::{Application, Bitrate, Channels};
use anyhow::{Context, Result, bail};

use super::{Codec, Encoder, Framer, StreamInfo};
use crate::net::StreamFormat;

const FRAME_MS: u32 = 20;
const RATES: [u32; 5] = [8_000, 12_000, 16_000, 24_000, 48_000];
/// The pre-skip in the header counts samples at this rate, whatever the input rate.
const HEADER_RATE: u32 = 48_000;
/// libopus never produces a packet longer than 1275 bytes per frame.
const MAX_PACKET: usize = 1_500;

pub fn check(format: &StreamFormat) -> Result<()> {
    if !RATES.contains(&format.rate) {
        bail!(
            "Opus needs 8, 12, 16, 24 or 48 kHz audio, not {} Hz",
            format.rate
        );
    }
    Ok(())
}

pub struct OpusEncoder {
    encoder: ::opus::Encoder,
    framer: Framer,
    info: StreamInfo,
    packet: [u8; MAX_PACKET],
}

impl OpusEncoder {
    pub fn new(format: &StreamFormat, kbps: u32) -> Result<Self> {
        check(format)?;
        let channels = if format.channels == 1 {
            Channels::Mono
        } else {
            Channels::Stereo
        };
        let mut encoder = ::opus::Encoder::new(format.rate, channels, Application::Audio)
            .context("starting the Opus encoder")?;
        encoder
            .set_bitrate(Bitrate::Bits((kbps * 1000) as i32))
            .context("setting the Opus bitrate")?;
        let lookahead = encoder
            .get_lookahead()
            .context("reading the Opus encoder delay")?;
        let pre_skip = lookahead as u32 * (HEADER_RATE / format.rate);

        let frame_samples = format.rate * FRAME_MS / 1000;
        Ok(Self {
            encoder,
            framer: Framer::new(frame_samples, format.channels),
            info: StreamInfo {
                codec: Codec::Opus,
                frame_samples,
                bitrate: kbps * 1000,
                config: opus_head(format.channels, format.rate, pre_skip as u16),
            },
            packet: [0; MAX_PACKET],
        })
    }
}

impl Encoder for OpusEncoder {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn encode(&mut self, samples: &[i16], packets: &mut Vec<Vec<u8>>) -> Result<()> {
        let Self {
            encoder,
            framer,
            packet,
            ..
        } = self;
        framer.push(samples, |frame| {
            let len = encoder.encode(frame, packet).context("encoding Opus")?;
            packets.push(packet[..len].to_vec());
            Ok(())
        })
    }
}

/// The RFC 7845 identification header for a mono or stereo stream.
fn opus_head(channels: u8, input_rate: u32, pre_skip: u16) -> Vec<u8> {
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1); // version
    head.push(channels);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&input_rate.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family 0: mono or stereo, no table
    head
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    const FORMAT: StreamFormat = StreamFormat {
        rate: 48_000,
        channels: 2,
    };

    /// `seconds` of a 1 kHz tone at half scale in both channels.
    fn tone(seconds: f64) -> Vec<i16> {
        let frames = (f64::from(FORMAT.rate) * seconds) as usize;
        (0..frames)
            .flat_map(|n| {
                let s = (TAU * 1000.0 * n as f64 / f64::from(FORMAT.rate)).sin();
                let s = (s * 16_384.0) as i16;
                [s, s]
            })
            .collect()
    }

    fn rms(samples: &[i16]) -> f64 {
        let sum: f64 = samples.iter().map(|&s| f64::from(s).powi(2)).sum();
        (sum / samples.len() as f64).sqrt()
    }

    #[test]
    fn header_follows_rfc_7845() {
        let head = opus_head(2, 48_000, 312);
        assert_eq!(head.len(), 19);
        assert_eq!(&head[..8], b"OpusHead");
        assert_eq!(head[8], 1);
        assert_eq!(head[9], 2);
        assert_eq!(u16::from_le_bytes([head[10], head[11]]), 312);
        assert_eq!(u32::from_le_bytes(head[12..16].try_into().unwrap()), 48_000);
        assert_eq!(&head[16..], &[0, 0, 0]);
    }

    #[test]
    fn rejects_rates_opus_cannot_take() {
        assert!(
            check(&StreamFormat {
                rate: 44_100,
                channels: 2
            })
            .is_err()
        );
        assert!(check(&FORMAT).is_ok());
    }

    #[test]
    fn packets_decode_back_to_the_tone() {
        let mut encoder = OpusEncoder::new(&FORMAT, 128).unwrap();
        assert_eq!(encoder.info().frame_samples, 960);
        assert_eq!(encoder.info().describe(), "Opus 128 kbit/s");

        // Feed it in 10 ms capture blocks, as the server does.
        let input = tone(1.0);
        let mut packets = Vec::new();
        for block in input.chunks(480 * 2) {
            encoder.encode(block, &mut packets).unwrap();
        }
        assert_eq!(packets.len(), 50);
        let bytes: usize = packets.iter().map(Vec::len).sum();
        assert!(bytes < 20_000, "{bytes} bytes for 1 s at 128 kbit/s");

        let mut decoder = ::opus::Decoder::new(48_000, Channels::Stereo).unwrap();
        let mut decoded = Vec::new();
        for packet in &packets {
            let mut out = [0i16; 960 * 2];
            let samples = decoder.decode(packet, &mut out, false).unwrap();
            assert_eq!(samples, 960);
            decoded.extend_from_slice(&out);
        }
        // Skip the start, where the encoder delay and warm-up are.
        let level = rms(&decoded[9_600..]) / rms(&input[9_600..]);
        assert!(
            (0.9..1.1).contains(&level),
            "decoded level is {level:.2}× the input"
        );
    }
}
