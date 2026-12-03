//! FLAC through `flacenc`, a pure-Rust encoder.
//!
//! Lossless, so its bitrate follows the audio: silence costs almost nothing
//! and music typically takes half to two thirds of PCM. Packets are frames of
//! a fixed 20 ms. The decoder setup data is the "fLaC" stream marker followed
//! by the STREAMINFO metadata block, which is what Android's FLAC decoder
//! takes as its setup buffer.

use anyhow::{Result, anyhow};
use flacenc::bitsink::MemSink;
use flacenc::component::{BitRepr, StreamInfo as FlacStreamInfo};
use flacenc::config;
use flacenc::constant::{MAX_BLOCK_SIZE, MIN_BLOCK_SIZE};
use flacenc::error::{Verified, Verify};
use flacenc::source::{Fill, FrameBuf};

use super::{Codec, Encoder, Framer, StreamInfo};
use crate::net::StreamFormat;

const FRAME_MS: u32 = 20;
const BITS_PER_SAMPLE: usize = 16;
/// Frame numbers in a fixed-block-size stream are 31 bits.
const FRAME_NUMBERS: usize = 1 << 31;

pub struct FlacEncoder {
    config: Verified<config::Encoder>,
    stream_info: FlacStreamInfo,
    framer: Framer,
    framebuf: FrameBuf,
    frame_number: usize,
    samples: Vec<i32>,
    info: StreamInfo,
}

impl FlacEncoder {
    pub fn new(format: &StreamFormat) -> Result<Self> {
        let block_size =
            (format.rate * FRAME_MS / 1000).clamp(MIN_BLOCK_SIZE as u32, MAX_BLOCK_SIZE as u32);
        let channels = usize::from(format.channels);

        let mut config = config::Encoder::default();
        config.block_size = block_size as usize;
        config.multithread = false;
        let config = config
            .into_verified()
            .map_err(|(_, e)| anyhow!("FLAC encoder settings: {e}"))?;

        let mut stream_info = FlacStreamInfo::new(format.rate as usize, channels, BITS_PER_SAMPLE)
            .map_err(|e| anyhow!("FLAC stream settings: {e}"))?;
        stream_info
            .set_block_sizes(block_size as usize, block_size as usize)
            .and_then(|()| stream_info.set_frame_sizes(0, 0))
            .map_err(|e| anyhow!("FLAC stream settings: {e}"))?;

        let framebuf = FrameBuf::with_size(channels, block_size as usize)
            .map_err(|e| anyhow!("FLAC frame buffer: {e}"))?;

        Ok(Self {
            config,
            framer: Framer::new(block_size, format.channels),
            framebuf,
            frame_number: 0,
            samples: Vec::new(),
            info: StreamInfo {
                codec: Codec::Flac,
                frame_samples: block_size,
                bitrate: 0,
                config: decoder_setup(&stream_info)?,
            },
            stream_info,
        })
    }
}

impl Encoder for FlacEncoder {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn encode(&mut self, samples: &[i16], packets: &mut Vec<Vec<u8>>) -> Result<()> {
        let Self {
            config,
            stream_info,
            framer,
            framebuf,
            frame_number,
            samples: wide,
            ..
        } = self;
        framer.push(samples, |frame| {
            wide.clear();
            wide.extend(frame.iter().map(|&s| i32::from(s)));
            framebuf
                .fill_interleaved(wide)
                .map_err(|e| anyhow!("filling a FLAC frame: {e}"))?;
            let encoded =
                flacenc::encode_fixed_size_frame(config, framebuf, *frame_number, stream_info)
                    .map_err(|e| anyhow!("encoding FLAC: {e}"))?;
            *frame_number = (*frame_number + 1) % FRAME_NUMBERS;
            packets.push(to_bytes(&encoded)?);
            Ok(())
        })
    }
}

/// "fLaC" followed by STREAMINFO as the last metadata block.
fn decoder_setup(stream_info: &FlacStreamInfo) -> Result<Vec<u8>> {
    let body = to_bytes(stream_info)?;
    let mut setup = Vec::with_capacity(8 + body.len());
    setup.extend_from_slice(b"fLaC");
    setup.push(0x80); // last-metadata-block flag, block type 0 (STREAMINFO)
    setup.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    setup.extend_from_slice(&body);
    Ok(setup)
}

/// The bitstream of a frame or metadata block; both end on a byte boundary.
fn to_bytes(component: &impl BitRepr) -> Result<Vec<u8>> {
    let mut sink = MemSink::<u8>::with_capacity(component.count_bits());
    component
        .write(&mut sink)
        .map_err(|e| anyhow!("writing FLAC: {e:?}"))?;
    Ok(sink.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: StreamFormat = StreamFormat {
        rate: 48_000,
        channels: 2,
    };

    #[test]
    fn setup_is_the_stream_marker_and_streaminfo() {
        let encoder = FlacEncoder::new(&FORMAT).unwrap();
        let setup = &encoder.info().config;
        assert_eq!(setup.len(), 4 + 4 + 34);
        assert_eq!(&setup[..8], b"fLaC\x80\x00\x00\x22");
        // Minimum and maximum block size are both 960.
        assert_eq!(&setup[8..12], &[0x03, 0xC0, 0x03, 0xC0]);
        // Sample rate (20 bits), channels - 1 (3 bits), bits per sample - 1 (5 bits).
        let rate = u32::from_be_bytes(setup[18..22].try_into().unwrap()) >> 12;
        assert_eq!(rate, 48_000);
        assert_eq!((setup[20] >> 1) & 0b111, 1);
        assert_eq!(((setup[20] & 1) << 4) | (setup[21] >> 4), 15);
        assert_eq!(encoder.info().describe(), "FLAC (lossless)");
    }

    #[test]
    fn frames_are_20_ms_and_smaller_than_pcm() {
        let mut encoder = FlacEncoder::new(&FORMAT).unwrap();
        assert_eq!(encoder.info().frame_samples, 960);

        let input: Vec<i16> = (0..48_000)
            .flat_map(|n| {
                let s = ((n as f64 * 440.0 / 48_000.0) * std::f64::consts::TAU).sin();
                [(s * 8_000.0) as i16, (s * 4_000.0) as i16]
            })
            .collect();
        let mut packets = Vec::new();
        for block in input.chunks(480 * 2) {
            encoder.encode(block, &mut packets).unwrap();
        }
        assert_eq!(packets.len(), 50);
        for (number, packet) in packets.iter().enumerate() {
            // Frame sync code, fixed-block-size stream.
            assert_eq!(&packet[..2], &[0xFF, 0xF8]);
            // The frame number is the first coded number after 4 header bytes.
            assert_eq!(usize::from(packet[4]), number);
            assert!(packet.len() < 960 * 4);
        }
    }
}
