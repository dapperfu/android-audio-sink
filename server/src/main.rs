//! Exposes a virtual audio output on this machine and streams whatever is
//! played into it to the Android Audio Sink app over TCP. Also exposes a
//! virtual microphone that carries the phone's microphone while the app is
//! open on its screen.
//!
//! Runs in the foreground; Ctrl+C removes both devices and restores the
//! previous default output.

mod codec;
mod mic;
mod net;
mod sink;

use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use clap::Parser;
use log::{error, info, warn};

use crate::codec::{Codec, Settings};
use crate::mic::Microphone;
use crate::net::{Broadcaster, StreamFormat};
use crate::sink::{Capture, VirtualSink, VirtualSource};

#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// TCP port the Android app connects to
    #[arg(short, long, default_value_t = 4010)]
    port: u16,

    /// Address to listen on
    #[arg(long, default_value = "0.0.0.0")]
    bind: IpAddr,

    /// Internal name of the sink
    #[arg(long, default_value = "android_audio_sink")]
    sink_name: String,

    /// Name of the sink shown in the sound settings
    #[arg(long, default_value = "Android Audio Sink")]
    description: String,

    /// Sample rate in Hz
    #[arg(long, default_value_t = 48_000,
          value_parser = clap::value_parser!(u32).range(8_000..=192_000))]
    rate: u32,

    /// Number of channels
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=2))]
    channels: u8,

    /// Audio captured per network write, in milliseconds
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(5..=100))]
    block_ms: u32,

    /// How far a slow client may fall behind before audio is dropped for it, in milliseconds
    #[arg(long, default_value_t = 200,
          value_parser = clap::value_parser!(u32).range(20..=5_000))]
    max_queue_ms: u32,

    /// Leave the current default output alone instead of switching to the new sink
    #[arg(long)]
    no_default: bool,

    /// Codecs to stream in, best first. Each phone gets the first one it can decode
    #[arg(long, value_delimiter = ',', default_value = codec::DEFAULT_ORDER)]
    codec: Vec<Codec>,

    /// Opus bitrate in kbit/s
    #[arg(long, default_value_t = 128, value_parser = clap::value_parser!(u32).range(16..=510))]
    opus_bitrate: u32,

    /// MP3 bitrate in kbit/s; at 32 kHz and up one of 32, 40, 48, 56, 64, 80, 96, 112, 128, 160,
    /// 192, 224, 256 or 320
    #[arg(long, default_value_t = 192)]
    mp3_bitrate: u32,

    /// Don't add the microphone input, and turn away phones that offer their microphone
    #[arg(long)]
    no_mic: bool,

    /// Internal name of the microphone source
    #[arg(long, default_value = "android_microphone")]
    mic_name: String,

    /// Name of the microphone shown in the sound settings
    #[arg(long, default_value = "Android Microphone")]
    mic_description: String,

    /// Opus bitrate the phone sends its microphone at, in kbit/s
    #[arg(long, default_value_t = 64, value_parser = clap::value_parser!(u32).range(6..=510))]
    mic_opus_bitrate: u32,
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_target(false)
        .init();
    if let Err(e) = run(Args::parse()) {
        error!("{e:#}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<()> {
    let running = Arc::new(AtomicBool::new(true));
    {
        let running = Arc::clone(&running);
        ctrlc::set_handler(move || {
            if running.swap(false, Ordering::SeqCst) {
                info!("Stopping (press Ctrl+C again to force)");
            } else {
                std::process::exit(130);
            }
        })
        .context("installing the Ctrl+C handler")?;
    }

    // Bind first so a busy port fails before the audio setup is touched.
    let address = SocketAddr::new(args.bind, args.port);
    let listener = TcpListener::bind(address).with_context(|| format!("listening on {address}"))?;

    let format = StreamFormat {
        rate: args.rate,
        channels: args.channels,
    };
    let sink = VirtualSink::create(
        &args.sink_name,
        &args.description,
        format.rate,
        format.channels,
        !args.no_default,
    )?;
    let capture = Capture::open(
        &sink.monitor_source(),
        format.rate,
        format.channels,
        args.block_ms,
    )?;

    let settings = Settings {
        opus_kbps: args.opus_bitrate,
        mp3_kbps: args.mp3_bitrate,
        block_frames: capture.block_bytes() / (2 * usize::from(format.channels)),
    };
    let codecs = usable_codecs(&args.codec, &format, &settings)?;

    // The microphone is extra: without it, the phone still plays.
    let source = if args.no_mic {
        None
    } else {
        VirtualSource::create(
            &args.mic_name,
            &args.mic_description,
            mic::RATE,
            mic::CHANNELS,
        )
        .inspect_err(|e| warn!("Continuing without the microphone input: {e:#}"))
        .ok()
    };
    let microphone = source
        .as_ref()
        .map(|source| Microphone::new(source.feed_sink(), args.mic_opus_bitrate));

    let broadcaster = Broadcaster::new(
        format,
        codecs.clone(),
        settings,
        args.max_queue_ms,
        microphone,
    );
    broadcaster.accept_on(listener)?;

    print_banner(&args, &sink, source.is_some(), &codecs, &settings);

    // The monitor delivers audio continuously, silence included, so this
    // loop wakes every block and notices Ctrl+C promptly.
    let mut block = vec![0u8; capture.block_bytes()];
    while running.load(Ordering::SeqCst) {
        capture.read(&mut block)?;
        broadcaster.send(&block);
    }

    // Close client connections, then the capture stream, then remove the devices.
    drop(broadcaster);
    drop(capture);
    drop(sink);
    drop(source);
    Ok(())
}

/// The `--codec` list without repeats and without codecs that can't carry
/// this format, which are reported.
fn usable_codecs(
    wanted: &[Codec],
    format: &StreamFormat,
    settings: &Settings,
) -> Result<Vec<Codec>> {
    let mut usable = Vec::new();
    for &codec in wanted {
        if usable.contains(&codec) {
            continue;
        }
        match codec::check(codec, format, settings) {
            Ok(()) => usable.push(codec),
            Err(e) => warn!("Not offering {codec}: {e:#}"),
        }
    }
    if usable.is_empty() {
        bail!("none of the codecs in --codec can carry this audio format");
    }
    Ok(usable)
}

fn print_banner(
    args: &Args,
    sink: &VirtualSink,
    microphone: bool,
    codecs: &[Codec],
    settings: &Settings,
) {
    let format = StreamFormat {
        rate: args.rate,
        channels: args.channels,
    };
    let codecs: Vec<_> = codecs
        .iter()
        .map(|&c| codec::describe(c, &format, settings))
        .collect();
    println!();
    println!("Android Audio Sink is running.");
    println!(
        "  Output device: \"{}\"{}",
        args.description,
        if sink.is_default() {
            " (now the default output)"
        } else {
            " (choose it in Sound settings)"
        }
    );
    println!(
        "  Audio format:  {} Hz, {} channel(s)",
        args.rate, args.channels
    );
    println!(
        "  Codecs:        {} (first one the phone can decode)",
        codecs.join(", ")
    );
    if microphone {
        println!(
            "  Microphone:    \"{}\" input, from the phone while the app is on its screen",
            args.mic_description
        );
    } else {
        println!("  Microphone:    off");
    }
    println!(
        "  In the Android app, enter one of these addresses and port {}:",
        args.port
    );
    for (ip, interface) in lan_addresses(args.bind) {
        println!("      {ip:<16} ({interface})");
    }
    println!("Press Ctrl+C to stop.");
    println!();
}

/// Addresses a phone on the local network could reach this server at.
fn lan_addresses(bind: IpAddr) -> Vec<(IpAddr, String)> {
    if !bind.is_unspecified() {
        return vec![(bind, "listen address".into())];
    }
    let mut addresses: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.ip().is_ipv4() && !i.is_loopback() && !i.is_link_local())
        .filter(|i| !is_virtual_bridge(&i.name))
        .map(|i| (i.ip(), i.name))
        .collect();
    addresses.sort();
    if addresses.is_empty() {
        addresses.push((bind, "no network interface found".into()));
    }
    addresses
}

/// Container and VM bridges that a phone cannot reach.
fn is_virtual_bridge(interface: &str) -> bool {
    const PREFIXES: [&str; 8] = [
        "docker", "br-", "veth", "virbr", "lxcbr", "lxdbr", "podman", "cni",
    ];
    PREFIXES.iter().any(|prefix| interface.starts_with(prefix))
}
