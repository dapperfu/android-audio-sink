//! Exposes a virtual audio output on this machine and streams whatever is
//! played into it to the Android Audio Sink app over TCP.
//!
//! Runs in the foreground; Ctrl+C removes the sink and restores the previous
//! default output.

mod net;
mod sink;

use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use clap::Parser;
use log::{error, info};

use crate::net::{Broadcaster, StreamFormat};
use crate::sink::{Capture, VirtualSink};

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

    let broadcaster = Broadcaster::new(format, (args.max_queue_ms / args.block_ms) as usize);
    broadcaster.accept_on(listener)?;

    print_banner(&args, &sink);

    // The monitor delivers audio continuously, silence included, so this
    // loop wakes every block and notices Ctrl+C promptly.
    let mut block = vec![0u8; capture.block_bytes()];
    while running.load(Ordering::SeqCst) {
        capture.read(&mut block)?;
        broadcaster.send(&block);
    }

    // Close client connections, then the capture stream, then remove the sink.
    drop(broadcaster);
    drop(capture);
    drop(sink);
    Ok(())
}

fn print_banner(args: &Args, sink: &VirtualSink) {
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
        "  Audio format:  {} Hz, {} channel(s), 16-bit PCM",
        args.rate, args.channels
    );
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
