# Android Audio Sink

Use an Android phone as the speaker for a Linux machine over Wi-Fi.

- **`server/`**: a Rust program that runs in the foreground on Linux. It adds an
  output device called **Android Audio Sink**, makes it the default output, and
  streams everything played into it over TCP. Ctrl+C removes the device and
  switches back to the previous output.
- **`android/`**: an Android app with one screen: an IP address field, a port
  field and a Connect button. Once connected, it plays the stream from a
  foreground service, so playback continues with the screen off. It reconnects
  on its own if the connection drops.

```
apps ──▶ "Android Audio Sink" ──▶ .monitor ──▶ android-audio-sink ──TCP──▶ phone app ──▶ AudioTrack
         (module-null-sink)                    (Rust, libpulse)    :4010
```

## How it works

The sink is a standard PulseAudio `module-null-sink`. Linux Mint 22.x uses
PipeWire, whose `pipewire-pulse` server provides the same module, so the server
works on both PipeWire and PulseAudio. The server records the sink's monitor
source as 48 kHz stereo 16-bit PCM in 10 ms blocks and sends it to every
connected phone. Each phone gets a 16-byte header first (see
[`server/src/net.rs`](server/src/net.rs)). Uncompressed audio uses about
1.5 Mbit/s, which is negligible on a home network.

Delay is kept bounded. Roughly 100 ms of buffering is planned (10 ms blocks
plus an 80 ms phone buffer), on top of the phone's own output latency:

- The server drops audio for a phone that falls more than 200 ms behind,
  instead of letting a delay build up.
- The app skips ahead when more than 200 ms is waiting in the socket. This
  happens after Wi-Fi stalls, or slowly when the phone's clock runs a little
  slower than the PC's.
- The app holds Wi-Fi and wake locks while connected, so the radio doesn't
  doze and cause stutter.

## Build

Everything is built with `make`:

| Command            | What it does                                                         |
|--------------------|----------------------------------------------------------------------|
| `make`             | Builds both; outputs `dist/android-audio-sink` and `dist/android-audio-sink.apk` |
| `make server`      | Builds only the Linux server                                         |
| `make android`     | Builds only the APK, installing the Android SDK first if needed     |
| `make run`         | Builds and runs the server (`make run ARGS="--port 5000"`)          |
| `make install-apk` | Installs the APK on a phone connected with USB debugging (`adb`)    |
| `make test`        | Runs the server's unit tests                                         |
| `make deps`        | Installs the build packages with apt (uses `sudo`)                  |
| `make clean`       | Removes build outputs                                                |

Requirements on Linux Mint 22.x / Ubuntu 24.04:

- Rust (`cargo`), via [rustup](https://rustup.rs) or apt
- `libpulse-dev` and `pkg-config` for the server
- A **full JDK 17 or 21** for the APK (`openjdk-17-jdk-headless`). A JRE alone
  is not enough. The Makefile finds it under `/usr/lib/jvm` even if the system
  default `java` is a different version, or you can pass `JAVA_HOME=...`.
- `curl` and `unzip`. On first use, `make android` downloads Google's Android
  command-line tools into `~/Android/Sdk` (override with `ANDROID_HOME=...`),
  asks you to accept the SDK licenses, and installs platform 35 and build-tools
  35.0.0. Gradle downloads itself through the wrapper.

`make deps` installs everything except Rust.

## Use

1. On the Linux machine, run the server:

   ```bash
   ./dist/android-audio-sink
   ```

   It prints the addresses to use, for example:

   ```
   Android Audio Sink is running.
     Output device: "Android Audio Sink" (now the default output)
     Audio format:  48000 Hz, 2 channel(s), 16-bit PCM
     In the Android app, enter one of these addresses and port 4010:
         192.168.1.23     (wlp0s20f3)
   Press Ctrl+C to stop.
   ```

2. Install `dist/android-audio-sink.apk` on the phone. Use `make install-apk`,
   or copy the file over and open it (allow installs from unknown sources when
   asked).
3. Open **Audio Sink**, enter the IP address and port, and tap **Connect**.
   Allow notifications when asked; the notification has a **Disconnect**
   button.
4. Play something on the Linux machine.

The phone and PC must be on the same network. If the firewall is on
(`sudo ufw status`), open the port with:

```bash
sudo ufw allow 4010/tcp
```

Several phones can connect at once; each gets the same audio.

### Server options

```
-p, --port <PORT>                  TCP port the Android app connects to [default: 4010]
    --bind <BIND>                  Address to listen on [default: 0.0.0.0]
    --sink-name <SINK_NAME>        Internal name of the sink [default: android_audio_sink]
    --description <DESCRIPTION>    Name of the sink shown in the sound settings [default: "Android Audio Sink"]
    --rate <RATE>                  Sample rate in Hz [default: 48000]
    --channels <CHANNELS>          Number of channels [default: 2]
    --block-ms <BLOCK_MS>          Audio captured per network write, in milliseconds [default: 10]
    --max-queue-ms <MAX_QUEUE_MS>  How far a slow client may fall behind before audio is dropped for it [default: 200]
    --no-default                   Leave the current default output alone instead of switching to the new sink
```

Set `RUST_LOG=debug` for more detailed logs.

## Troubleshooting

- **No sound, but the app says "Playing":** check that the application on the
  PC is using *Android Audio Sink* (Sound settings, or `pavucontrol` →
  Playback). Apps that were pinned to a specific output keep using it until you
  move them.
- **"Nothing is listening on …":** the server isn't running, the port is
  different, or a firewall is blocking it.
- **"No answer from …":** wrong IP address, or the phone is on a different
  network (for example, mobile data, or a guest Wi-Fi network that isolates
  clients).
- **The server was killed with `kill -9`:** run it again. It removes the
  leftover device, and on exit it restores the output that was the default
  before the crash.
