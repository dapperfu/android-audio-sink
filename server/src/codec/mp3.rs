//! MP3 (MPEG-1/2 Layer III) through LAME, which `mp3lame-sys` builds from
//! source. The MP3 patents have expired and LAME is LGPL.
//!
//! Constant bitrate with the bit reservoir turned off, so that each frame
//! holds all of its own audio data: a phone can start at any frame, and a
//! dropped frame doesn't spoil the next one. Each packet is one frame
//! (1152 samples per channel at 32 kHz and up, 576 below). MP3 frames carry
//! their own headers, so there is no decoder setup data.

use std::num::NonZeroU32;

use anyhow::{Context, Result, anyhow, bail};
use mp3lame_encoder::{
    Builder, Encoder as Lame, InterleavedPcm, Mode, MonoPcm, Quality, VbrMode, ffi,
    max_required_buffer_size,
};

use super::{Codec, Encoder, StreamInfo};
use crate::net::StreamFormat;

const MPEG1_RATES: [u32; 3] = [44_100, 48_000, 32_000];
const MPEG2_RATES: [u32; 3] = [22_050, 24_000, 16_000];
const MPEG25_RATES: [u32; 3] = [11_025, 12_000, 8_000];
/// Layer III bitrates in kbit/s by the header's bitrate index (0 is "free").
const MPEG1_KBPS: [u32; 15] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const MPEG2_KBPS: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

fn is_mpeg1(rate: u32) -> bool {
    MPEG1_RATES.contains(&rate)
}

pub fn check(format: &StreamFormat, kbps: u32) -> Result<()> {
    let allowed = if is_mpeg1(format.rate) {
        &MPEG1_KBPS[1..]
    } else if MPEG2_RATES.contains(&format.rate) || MPEG25_RATES.contains(&format.rate) {
        &MPEG2_KBPS[1..]
    } else {
        bail!(
            "MP3 needs 8, 11.025, 12, 16, 22.05, 24, 32, 44.1 or 48 kHz audio, not {} Hz",
            format.rate
        );
    };
    if !allowed.contains(&kbps) {
        let list: Vec<_> = allowed.iter().map(u32::to_string).collect();
        bail!(
            "MP3 at {} Hz takes one of these bitrates in kbit/s: {}; not {kbps}",
            format.rate,
            list.join(", ")
        );
    }
    Ok(())
}

pub struct Mp3Encoder {
    lame: Lame,
    channels: u8,
    /// LAME output not yet cut into frames.
    pending: Vec<u8>,
    info: StreamInfo,
}

impl Mp3Encoder {
    pub fn new(format: &StreamFormat, kbps: u32) -> Result<Self> {
        check(format, kbps)?;
        let mut builder = Builder::new().ok_or_else(|| anyhow!("allocating the LAME encoder"))?;
        builder.set_num_channels(format.channels)?;
        builder.set_sample_rate(format.rate)?;
        // Keep LAME from resampling, which it may do at low bitrates.
        builder.set_output_sample_rate(NonZeroU32::new(format.rate))?;
        builder.set_mode(if format.channels == 1 {
            Mode::Mono
        } else {
            Mode::JointStereo
        })?;
        builder.set_quality(Quality::NearBest)?;
        builder.set_vbr_mode(VbrMode::Off)?;
        // A file header frame, which a stream has no use for.
        builder.set_to_write_vbr_tag(false)?;
        // SAFETY: the pointer is the builder's own, live LAME handle; these
        // setters only store a value in it.
        let status = unsafe {
            let lame = builder.as_ptr();
            ffi::lame_set_brate(lame, kbps as i32) | ffi::lame_set_disable_reservoir(lame, 1)
        };
        if status != 0 {
            bail!("LAME refused {kbps} kbit/s without a bit reservoir");
        }
        let lame = builder.build().context("starting the LAME encoder")?;

        Ok(Self {
            lame,
            channels: format.channels,
            pending: Vec::new(),
            info: StreamInfo {
                codec: Codec::Mp3,
                frame_samples: if is_mpeg1(format.rate) { 1152 } else { 576 },
                bitrate: kbps * 1000,
                config: Vec::new(),
            },
        })
    }

    /// Moves every complete frame in `pending` into `packets`.
    fn take_frames(&mut self, packets: &mut Vec<Vec<u8>>) {
        let mut pos = 0;
        while let Some(header) = self.pending.get(pos..pos + 4) {
            match frame_len(header) {
                Some(len) if pos + len <= self.pending.len() => {
                    packets.push(self.pending[pos..pos + len].to_vec());
                    pos += len;
                }
                Some(_) => break,
                // LAME writes nothing but frames; resynchronise if that changes.
                None => {
                    log::debug!("Skipping a byte of LAME output that isn't a frame header");
                    pos += 1;
                }
            }
        }
        self.pending.drain(..pos);
    }
}

impl Encoder for Mp3Encoder {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn encode(&mut self, samples: &[i16], packets: &mut Vec<Vec<u8>>) -> Result<()> {
        let frames = samples.len() / usize::from(self.channels);
        self.pending.reserve(max_required_buffer_size(frames));
        if self.channels == 1 {
            self.lame.encode_to_vec(MonoPcm(samples), &mut self.pending)
        } else {
            self.lame
                .encode_to_vec(InterleavedPcm(samples), &mut self.pending)
        }
        .context("encoding MP3")?;
        self.take_frames(packets);
        Ok(())
    }
}

/// The length of the Layer III frame whose 4-byte header starts `bytes`, or
/// `None` when they don't start with a Layer III frame header.
fn frame_len(bytes: &[u8]) -> Option<usize> {
    let &[sync, b1, b2, _, ..] = bytes else {
        return None;
    };
    // 11 sync bits, then version (3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5) and layer (1 = III).
    let version = (b1 >> 3) & 0b11;
    if sync != 0xFF || b1 & 0xE0 != 0xE0 || version == 1 || (b1 >> 1) & 0b11 != 1 {
        return None;
    }
    let bitrate_index = usize::from(b2 >> 4);
    let rate_index = usize::from((b2 >> 2) & 0b11);
    if bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let padding = u32::from((b2 >> 1) & 1);
    let (kbps, rate, bytes_per_kbit) = match version {
        3 => (MPEG1_KBPS[bitrate_index], MPEG1_RATES[rate_index], 144_000),
        2 => (MPEG2_KBPS[bitrate_index], MPEG2_RATES[rate_index], 72_000),
        _ => (MPEG2_KBPS[bitrate_index], MPEG25_RATES[rate_index], 72_000),
    };
    Some((bytes_per_kbit * kbps / rate + padding) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: StreamFormat = StreamFormat {
        rate: 48_000,
        channels: 2,
    };

    #[test]
    fn frame_lengths_follow_the_header() {
        // MPEG-1 Layer III, 192 kbit/s, 48 kHz.
        assert_eq!(frame_len(&[0xFF, 0xFB, 0xB4, 0x00]), Some(576));
        // 44.1 kHz, without and with the padding byte.
        assert_eq!(frame_len(&[0xFF, 0xFB, 0xB0, 0x00]), Some(626));
        assert_eq!(frame_len(&[0xFF, 0xFB, 0xB2, 0x00]), Some(627));
        // MPEG-2 Layer III, 64 kbit/s, 24 kHz.
        assert_eq!(frame_len(&[0xFF, 0xF3, 0x84, 0x00]), Some(192));
        // Not a header, Layer II, or a bad bitrate.
        assert_eq!(frame_len(b"ID3\x04"), None);
        assert_eq!(frame_len(&[0xFF, 0xFD, 0xB4, 0x00]), None);
        assert_eq!(frame_len(&[0xFF, 0xFB, 0xF4, 0x00]), None);
    }

    #[test]
    fn checks_rate_and_bitrate() {
        assert!(check(&FORMAT, 192).is_ok());
        assert!(check(&FORMAT, 144).is_err());
        assert!(
            check(
                &StreamFormat {
                    rate: 24_000,
                    channels: 2
                },
                144
            )
            .is_ok()
        );
        assert!(
            check(
                &StreamFormat {
                    rate: 24_000,
                    channels: 2
                },
                192
            )
            .is_err()
        );
        assert!(
            check(
                &StreamFormat {
                    rate: 96_000,
                    channels: 2
                },
                192
            )
            .is_err()
        );
    }

    #[test]
    fn packets_are_whole_constant_bitrate_frames() {
        let mut encoder = Mp3Encoder::new(&FORMAT, 192).unwrap();
        assert_eq!(encoder.info().frame_samples, 1152);

        // One second of a 440 Hz tone in 10 ms capture blocks.
        let input: Vec<i16> = (0..48_000)
            .flat_map(|n| {
                let s = ((n as f64 * 440.0 / 48_000.0) * std::f64::consts::TAU).sin();
                [(s * 8_000.0) as i16; 2]
            })
            .collect();
        let mut packets = Vec::new();
        for block in input.chunks(480 * 2) {
            encoder.encode(block, &mut packets).unwrap();
        }
        // 41.7 frames of audio, less the encoder's delay.
        assert!(
            (38..=42).contains(&packets.len()),
            "{} frames",
            packets.len()
        );
        for packet in &packets {
            assert_eq!(packet.len(), 576);
            assert_eq!(frame_len(packet), Some(576));
        }
        assert!(encoder.pending.len() < 576);
    }
}
