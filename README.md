# Android Audio Sink

Use an Android phone as the speaker for a Linux PC over Wi-Fi.

The project has two parts:

- **Linux server** (`server/`, Rust). Runs in a terminal and adds an output
  device called **Android Audio Sink** to the PC, making it the default
  output. Everything played into it is compressed and streamed to
  connected phones: Opus at 128 kbit/s instead of 1.5 Mbit/s of raw PCM,
  falling back to MP3, FLAC or PCM for a phone that can't decode it.
  It also adds an input called **Android Microphone**, which carries the
  phone's microphone while the app is open on the phone's screen.
  Ctrl+C removes both devices and switches back to the previous output.
- **Android app** (`android/`, Kotlin). One screen: an IP address field, a
  port field, a Connect button and a Retry section. Playback runs in a
  foreground service, so it continues with the screen off. After you tap
  Connect, the app keeps looking for the server until you tap Disconnect, so
  it can wait for a laptop that isn't home yet. A Microphone switch sends
  the phone's microphone to the PC while the app is on screen.

`make` builds both.

---

## Use cases

### What it's for

| Use case | How it works |
|---|---|
| **Broken laptop speakers** | The reason this project exists. Run the server and the phone becomes the laptop's speaker. All system sound, browser, video and music go to it. |
| **Wireless headphones for a PC without Bluetooth** | Plug wired headphones into the phone, or pair Bluetooth headphones with the phone. The PC's audio follows the phone. |
| **Listening from across the room** | Keep the phone next to you on the couch or bed while the PC plays video or music on the desk. It works anywhere the Wi-Fi reaches. |
| **A phone wired to the house speakers** | Leave a spare phone plugged into the house speakers and a charger, and tap Connect once. While the laptop is away, the app waits and tries again at most every 30 s (adjustable). When you come home and start the server, the speakers start playing within that time, or immediately if you tap **Retry now**. See [Waiting for the PC](#waiting-for-the-pc-retry). |
| **More than one room** | Several phones or tablets can connect to the same server at once, and each plays the same audio. |
| **A microphone for a PC without one** | Turn on **Send the microphone to the PC** and choose *Android Microphone* as the input in the call or recording app. The phone's echo cancellation keeps the PC's sound, playing from its speaker, out of the microphone. See [Microphone](#microphone). |
| **Temporary routing** | The device exists only while the server runs. Ctrl+C restores your previous output, so you can start and stop it at any time. |

### What it's not for

- **Lip-sync-critical use** such as games, music production or video calls
  where you watch your own lips. About 120 ms of buffering and encoding is
  built in, plus the phone's own output delay, so expect sound to trail the
  picture slightly. See [Buffering and latency](#buffering-and-latency).
- **Untrusted networks.** The stream has no password and no encryption.
  Anyone on the same network who can reach the port can listen. See
  [Restricting who can listen](#restricting-who-can-listen).
- **Streaming over mobile data or the internet.** It's designed for a local
  network.
- **Perfectly synchronised multi-room audio.** Each phone buffers on its
  own, so several phones in one room may sound slightly out of step.
- **Phone → PC audio other than the microphone.** Sound the phone itself
  plays doesn't go to the PC.
- **A microphone with the phone in your pocket.** Android lets the app use
  the microphone only while it is on screen, so it stops when the screen
  turns off or you switch apps. See [Microphone](#microphone).

---

## Quick start

```bash
make                         # builds dist/android-audio-sink and dist/android-audio-sink.apk
./dist/android-audio-sink    # run on the PC; leave it running
```

The server prints the address to use:

```
Android Audio Sink is running.
  Output device: "Android Audio Sink" (now the default output)
  Audio format:  48000 Hz, 2 channel(s)
  Codecs:        Opus 128 kbit/s, MP3 192 kbit/s, FLAC (lossless), PCM 1536 kbit/s (first one the phone can decode)
  Microphone:    "Android Microphone" input, from the phone while the app is on its screen
  In the Android app, enter one of these addresses and port 4010:
      192.168.1.23     (wlp0s20f3)
Press Ctrl+C to stop.
```

When a phone connects, the server logs the codec it got, and the app shows
it in its status line, for example *Playing from 192.168.1.23:4010 (Opus
128 kbit/s, software decoder, 48000 Hz stereo)*.

1. Install `dist/android-audio-sink.apk` on the phone. Use `make install-apk`
   with USB debugging, or copy the file over and open it (allow installs from
   unknown sources when asked).
2. Open **Audio Sink**, enter the IP address and port, and tap **Connect**.
   Allow notifications when asked; the notification has a **Disconnect**
   button.
3. Play something on the PC.

The phone and PC must be on the same network. If the PC's firewall is on
(`sudo ufw status`), open the port:

```bash
sudo ufw allow 4010/tcp
```

---

## Waiting for the PC (Retry)

After you tap **Connect**, the app keeps looking for the server until you tap
**Disconnect**. This covers a server that isn't running yet, a laptop that
is away from home, and a connection that drops. Nothing needs to be done on
the phone when the PC comes back.

The **Retry** section of the app's screen shows and controls this:

- **Longest wait**: 10 seconds, 30 seconds (default), 1 minute or 5
  minutes. After a failed try the app waits 2 s, and doubles the wait after
  each further failure until it reaches this limit. A successful connection
  starts the sequence over. A new choice applies to the current wait
  straight away.
- **Countdown**: the number of failed tries in a row and the time to the
  next try. The notification shows the same countdown.
- **Retry now**: tries immediately, for example right after you start the
  server. The notification has this button too.

The app also tries immediately whenever the phone joins a network, for
example when it reconnects to home Wi-Fi.

| Longest wait | Tries per hour, at most | Longest time before the phone finds a server that just started |
|---|---|---|
| 10 seconds | about 360 | about 11 s |
| 30 seconds | about 120 | about 33 s |
| 1 minute | about 60 | about 66 s |
| 5 minutes | about 12 | about 5½ min |

Each try is one TCP connection attempt: a few small packets. If the PC is
away, those are ARP lookups that get no answer. If the PC is home but the
server isn't running, it's a SYN that gets a reset. Even at 10 seconds this
is negligible traffic on a home network. Each wait varies by ±10% so that
several phones don't all try at the same moment.

While it waits, the app holds a partial wake lock so that tries happen on
time with the screen off. Wi-Fi power saving is only blocked while audio is
playing. For long waits, keep the phone on a charger.

**Give the PC a fixed address.** The app remembers an IP address, so if the
router gives the laptop a different one when it comes home, the phone keeps
trying the old one. Reserve an address for the laptop in the router's DHCP
settings. Alternatively, enter a host name the router resolves; the app
looks it up again on every try.

---

## Microphone

The server adds an input device called **Android Microphone**. It shows up
in Sound settings and in call and recording apps next to the PC's own
microphones. While no phone is sending, it carries silence, so an app can
keep it selected.

To send the phone's microphone to it:

1. Tap **Connect** as usual.
2. Turn on **Send the microphone to the PC**. The first time, Android asks
   whether Audio Sink may record audio; choose **While using the app**.
3. On the PC, choose *Android Microphone* as the input, in Sound settings or
   in the app that records.

The status under the switch reads *Sending (Opus 64 kbit/s, 48000 Hz mono)*,
and Android shows its microphone-in-use indicator.

**Only while the app is on screen.** Android gives an app the microphone
only while it is in the foreground, so the app stops sending as soon as it
loses focus: you switch apps, go to the home screen, or the screen turns
off. It starts again when you come back. Playback isn't affected and
carries on in the background as before. For a long call, keep the app
open, the phone on a charger, and the screen timeout long.

**Echo.** The app records with Android's voice-call settings, which apply
the phone's echo cancellation and noise suppression. That keeps the PC's
sound, playing from the same phone's speaker, out of the microphone. With
headphones on the phone there is no echo to begin with.

**One phone at a time.** While one phone sends, the server turns the others
away. Their status reads *the server refused: … is already sending its
microphone*, and they keep trying until the first one stops.

**Codecs.** Phones with Android 10 or later send Opus at 64 kbit/s (set it
with `--mic-opus-bitrate`). Older phones have no Opus encoder and send PCM,
768 kbit/s for 48 kHz mono.

**Turning it off.** Start the server with `--no-mic` to leave the input out
and turn away phones that offer their microphone.

The server also adds an output called **Android Microphone feed**. That is
how the phone's audio gets into the input; don't choose it as your output.

---

## Building

| Command            | What it does |
|--------------------|--------------|
| `make`             | Builds both into `dist/` |
| `make server`      | Builds only the Linux server |
| `make android`     | Builds only the APK, installing the Android SDK first if needed |
| `make run`         | Builds and runs the server (`make run ARGS="--port 5000"`) |
| `make install-apk` | Installs the APK on a phone connected over `adb` |
| `make test`        | Runs the server and Android unit tests |
| `make deps`        | Installs the build packages with apt (uses `sudo`) |
| `make clean`       | Removes build outputs (keeps the Android SDK and Gradle cache) |

Requirements on Linux Mint 22.x / Ubuntu 24.04 (`make deps` installs all of
them except Rust):

- **Rust 1.88 or later** (`cargo`), via [rustup](https://rustup.rs).
- **`libpulse-dev`** and **`pkg-config`** for the server.
- **`cmake`** and a C compiler (`build-essential`). Cargo builds libopus and
  LAME from source into the server, so the finished binary needs neither
  library installed.
- **A full JDK 17 or 21** (`openjdk-17-jdk-headless`) for the APK. A JRE alone
  is not enough. The Makefile looks in `/usr/lib/jvm` even when the system
  default `java` is a different version, or you can pass `JAVA_HOME=...`.
- **`curl`** and **`unzip`**. On first use, `make android` downloads Google's
  Android command-line tools into `~/Android/Sdk` (override with
  `ANDROID_HOME=...`) and checks their SHA-1. It then asks you to accept the
  SDK licenses and installs platform 35 and build-tools 35.0.0. Gradle
  downloads itself through the wrapper.

## Server options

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
    --codec <CODEC>                Codecs to stream in, best first. Each phone gets the first one it can decode
                                   [default: opus,mp3,flac,pcm] [possible values: opus, mp3, flac, pcm]
    --opus-bitrate <OPUS_BITRATE>  Opus bitrate in kbit/s [default: 128]
    --mp3-bitrate <MP3_BITRATE>    MP3 bitrate in kbit/s [default: 192]
    --no-mic                       Don't add the microphone input, and turn away phones that offer their microphone
    --mic-name <MIC_NAME>          Internal name of the microphone source [default: android_microphone]
    --mic-description <MIC_DESCRIPTION>
                                   Name of the microphone shown in the sound settings [default: "Android Microphone"]
    --mic-opus-bitrate <MIC_OPUS_BITRATE>
                                   Opus bitrate the phone sends its microphone at, in kbit/s [default: 64]
```

Set `RUST_LOG=debug` for more detailed logs.

### Codecs and bandwidth

The phone tells the server which codecs it can decode, and the server uses
the first one in its `--codec` list that the phone named. With the defaults:

| Order | Codec | Bitrate | Why it's there |
|---:|---|---|---|
| 1 | **Opus** | 128 kbit/s | Open and royalty-free, the best quality per bit, low delay. Every Android device must be able to decode it ([Android CDD](https://source.android.com/docs/compatibility/cdd), section 5.1). |
| 2 | **MP3** | 192 kbit/s, constant | Patent-free since 2017, and decodable on any phone. Used if Opus fails on the phone, or if `--rate` isn't one Opus supports (it needs 8, 12, 16, 24 or 48 kHz). |
| 3 | **FLAC** | follows the audio | Open and lossless. Music takes roughly half to two thirds of PCM; silence almost nothing. |
| 4 | **PCM** | 1536 kbit/s | Uncompressed. Also what app versions from before codecs get. |

Some examples:

```bash
./dist/android-audio-sink --opus-bitrate 96         # less data; still good for music
./dist/android-audio-sink --codec flac,pcm          # lossless only
./dist/android-audio-sink --codec opus              # Opus or nothing
```

A phone that can decode none of the listed codecs is told so and keeps
retrying; its status reads *the server refused: …*.

**Hardware decoding.** For each codec, the app tries the decoders that
Android marks as hardware-accelerated first
(`MediaCodecInfo.isHardwareAccelerated`, Android 10 and later), then the
software ones, and the status line says which it got. Most phones decode
audio in software: Google's Opus, MP3 and FLAC decoders are software by
definition, and few chips list their own. Decoding Opus in software takes a
small fraction of one CPU core, so this matters little. The DSP "offload"
playback some phones offer for music players isn't used: it buffers seconds
of audio to save power, which is too much delay for PC sound.

**Fallback.** If a decoder fails, the app reconnects at once without it,
moving on to the codec's next decoder, then to the server's next codec.

### Restricting who can listen

The stream is unauthenticated. On a shared network, either listen on one
interface only:

```bash
./dist/android-audio-sink --bind 192.168.1.23
```

or allow only the phone through the firewall:

```bash
sudo ufw allow from 192.168.1.50 to any port 4010 proto tcp
```

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| App says *Playing* but there's no sound | The PC application isn't using *Android Audio Sink*. Check Sound settings, or `pavucontrol` → Playback. Apps that were pinned to a specific output keep using it until you move them. |
| *Nothing is listening on …* | The server isn't running, the port is different, or the firewall is blocking it. |
| *No answer from …* | Wrong IP address, or the phone is on a different network, for example mobile data, or a guest Wi-Fi network that isolates clients. |
| *The server stopped sending audio* | The PC went to sleep, or the Wi-Fi connection dropped. The app keeps trying; see [Waiting for the PC](#waiting-for-the-pc-retry). |
| *The PC is not on the network* | The laptop is away or asleep, or its IP address changed. The app keeps trying. If the laptop is home and the server is running, check that its address still matches the one in the app. |
| Phone didn't start playing when the PC came home | Wait for the countdown in the Retry section, or tap **Retry now**. If it still fails, the laptop probably got a new IP address; reserve one for it in the router. |
| Audio stutters | Weak Wi-Fi signal. Move closer to the router, or use the 5 GHz band. The server log shows `is not keeping up` when it drops audio for a phone. Opus (the default) needs a tenth of the bandwidth of PCM; check the status line to see which codec the phone got. |
| *The server refused: the phone can't decode any of the server's codecs* | The server's `--codec` list leaves out everything the phone can play. Add `pcm` to the list, which every phone can play. |
| An old copy of the app plays, but the server logs *for an app version without codecs* | That app predates codecs and gets 1.5 Mbit/s PCM. Install the new APK. |
| Server was killed with `kill -9` | Run it again. It removes the leftover devices, and on exit it restores the output that was the default before the crash. |
| Microphone: *the server doesn't take a microphone; update it* | The server predates microphones. Run the new server. |
| Microphone: *… is already sending its microphone* | Another phone is sending. Turn its switch off or leave its app, and this one takes over within 10 s. |
| Microphone: *the server was started with --no-mic* | Restart the server without `--no-mic`. |
| Microphone says *Sending* but the PC hears nothing | The PC app isn't recording from *Android Microphone*; check its input setting, or `pavucontrol` → Recording. While the phone is in a call, Android may silence other apps' microphones. |
| The microphone stops when the screen turns off | Android only lets the app record while it's on screen. Keep it open; see [Microphone](#microphone). |
| An output called *Android Microphone feed* appeared | It carries the phone's microphone into the input. Leave it unselected. |

---

## How it works

### Overview

```mermaid
flowchart LR
    subgraph pc["Linux PC"]
        apps["Applications<br/>browser, video, music"]
        subgraph pw["PipeWire (pipewire-pulse)"]
            sink["Android Audio Sink<br/>module-null-sink"]
            mon["android_audio_sink.monitor"]
        end
        server["android-audio-sink<br/>Rust server"]
        apps -->|"play to default output"| sink
        sink --> mon
        mon -->|"record stream<br/>48 kHz S16LE, 10 ms blocks"| server
    end
    subgraph phone["Android phone"]
        player["StreamPlayer<br/>network thread"]
        dec["MediaCodec decoder<br/>hardware first"]
        track["AudioTrack"]
        out["Speaker or headphones"]
        player --> dec --> track --> out
    end
    player -->|"hello: codecs it can decode"| server
    server -->|"TCP :4010<br/>header + Opus packets, 128 kbit/s"| player
```

1. **The device.** The server asks the sound server to load
   `module-null-sink`. This is the standard PulseAudio "virtual output"
   module, and PipeWire's `pipewire-pulse` (the default on Linux Mint 22)
   implements it too. It shows up in Sound settings like any other output,
   and the server makes it the default so applications start using it.
2. **Capture.** Every sink has a *monitor* source that carries whatever is
   played into it. The server records `android_audio_sink.monitor` with
   `libpulse-simple` as 48 kHz stereo signed 16-bit PCM. It asks the sound
   server to deliver 10 ms at a time (`fragsize`). The monitor keeps
   producing blocks during silence too, so the stream never pauses.
3. **Encoding.** Each phone says which codecs it can decode, and gets the
   first of the server's `--codec` list among them; see
   [Codecs and bandwidth](#codecs-and-bandwidth). The server runs one encoder
   per codec in use, shared by all the phones on it, and stops it when the
   last of them leaves. Opus turns the 1536 kbit/s of PCM into 128 kbit/s.
4. **Network.** The packets go to each phone over plain TCP.
5. **Playback.** The app opens a `MediaCodec` decoder for the codec, a
   hardware one if the phone has it, feeds it the packets, and writes what
   comes out into an `AudioTrack`, from a thread running at audio priority.

The microphone travels the other way, on a connection of its own; see
[Microphone path](#microphone-path).

Both ends rely on established libraries and platform APIs for the audio
work: PulseAudio's module and client libraries, libopus, LAME and flacenc on
Linux; `MediaCodec`, `AudioTrack` and `AudioRecord` on Android.

### Server lifecycle

```mermaid
sequenceDiagram
    actor U as User
    participant S as android-audio-sink
    participant P as Sound server
    U->>S: run
    S->>S: bind TCP port (fails early if busy)
    S->>P: connect control context
    S->>P: read current default output
    S->>P: list modules, unload a sink left by a crashed run
    S->>P: load module-null-sink
    S->>S: save previous default in $XDG_RUNTIME_DIR
    S->>P: set default output to android_audio_sink
    S->>P: open record stream on android_audio_sink.monitor
    S->>P: unload a microphone source and feed left by a crashed run
    S->>P: load module-null-sink (the feed) and module-remap-source (the microphone)
    loop every 10 ms
        P-->>S: audio block
        S->>S: encode it once per codec in use
        S->>S: queue finished packets for each client of that codec
    end
    U->>S: Ctrl+C (or SIGTERM)
    S->>S: close client connections
    S->>P: close record stream
    S->>P: restore previous default, if the sink is still the default
    S->>S: delete saved default file
    S->>P: unload module
    S->>P: unload the microphone source, then its feed
```

The server keeps the sink tied to its own lifetime:

- **Clean exit.** The sink is a Rust value whose `Drop` restores the
  previous default output and unloads the module. This also runs when the
  server exits with an error. A second Ctrl+C exits immediately without
  cleaning up.
- **Crash recovery.** Before switching outputs, the server writes the
  previous default's name to
  `$XDG_RUNTIME_DIR/android_audio_sink.previous-default`. After a
  `kill -9`, the sink is still loaded and still the default, so the next run:
  - recognises the leftover sink, microphone source and feed by their
    module arguments and unloads them;
  - reads the saved name;
  - restores that output when it exits.

  `$XDG_RUNTIME_DIR` is emptied at logout, as is the sound server's own
  state.
- **No surprises.** On exit, the previous default is restored only if
  *Android Audio Sink* is still the default. If you switched to headphones
  while it ran, that choice is kept.

### Inside the server

```mermaid
flowchart LR
    cap["Capture loop<br/>main thread"] -->|"10 ms block"| send{"Broadcaster::send<br/>try_send, never blocks"}
    send --> opus["Opus encoder<br/>20 ms packets"]
    send --> flac["FLAC encoder<br/>only while a phone uses it"]
    opus -->|"room in queue"| qa["Client A queue<br/>10 packets = 200 ms"]
    opus -->|"room in queue"| qb["Client B queue"]
    flac --> qc["Client C queue"]
    opus -.->|"queue full"| drop(["packet dropped for that client"])
    qa --> wa["client thread A"] --> sa["TCP socket A<br/>send buffer ~100 ms"]
    qb --> wb["client thread B"] --> sb["TCP socket B"]
    qc --> wc["client thread C"] --> sc["TCP socket C"]
    acc["accept thread"] -.->|"one thread per connection:<br/>hello, pick codec, header"| send
```

- One **capture loop** on the main thread reads a block and hands it to the
  broadcaster. The broadcaster never waits on the network, so one slow
  phone can't stall capture or the other phones.
- There is one **encoder per codec in use**. It cuts the audio into packets
  that each decode on their own, so a phone can join mid-stream and a
  dropped packet doesn't spoil the next. MP3 runs without its bit reservoir
  for this reason. When the last phone on a codec leaves, its encoder stops.
- Each phone gets a **bounded queue** of `--max-queue-ms` worth of packets
  (10 Opus packets) and its own **client thread**. If the queue is full,
  that phone loses the packet. The server logs this and does not let a
  backlog build up.
- The kernel **send buffer** is limited to ~100 ms at the codec's bitrate (at
  least 4 KiB), so stale audio doesn't pile up in the kernel during a Wi-Fi
  stall. `TCP_NODELAY` is on. A socket that stays unwritable for 5 s is
  closed.
- The **accept thread** starts a client thread for each connection. That
  thread reads the hello, picks the codec, starting its encoder if needed,
  sends the header, then writes the packets.

### Wire protocol

All integers are little-endian. The phone speaks first: a hello listing the
codecs it can decode. The server answers with a header naming the codec it
chose, then sends length-prefixed packets until the connection closes.

```
hello (phone → server)
offset  0        4        6        7        8
        +--------+--------+--------+--------+------------------------------------+
        | "AASK" | version| count N| 0      | N × (codec ID, flags)              |
        |        | = 2    |        |        | flags bit 0 = hardware decoder     |
        +--------+--------+--------+--------+------------------------------------+

header (server → phone), then packets
offset  0        4        6        8                12       14      15   16             20             24       26     28
        +--------+--------+--------+----------------+--------+-------+----+--------------+--------------+--------+------+-------------+
        | "AASK" | version| chans  | sample rate Hz | bits   | codec | 0  | samples per  | bitrate      | setup  | 0    | setup data  |
        |        | = 2    | 1 or 2 | e.g. 48000     | = 16   | ID    |    | packet       | bit/s, 0=VBR | len L  |      | (L bytes)   |
        +--------+--------+--------+----------------+--------+-------+----+--------------+--------------+--------+------+-------------+

packet:  | length (4 bytes) | packet bytes ... |
```

| Codec ID | Codec | One packet | Setup data |
|---:|---|---|---|
| 0 | PCM | One captured block of interleaved S16LE samples | none |
| 1 | Opus | One 20 ms Opus packet | `OpusHead` identification header ([RFC 7845](https://www.rfc-editor.org/rfc/rfc7845#section-5.1)) |
| 2 | MP3 | One Layer III frame (1152 samples per channel at 32 kHz and up) | none |
| 3 | FLAC | One 20 ms frame | `fLaC` and the STREAMINFO block |
| 255 | none | The server refuses the phone | the reason, in UTF-8 |

The app passes the setup data to `MediaCodec` as its codec-specific data, so
the decoder is ready before the first packet. Both ends keep the version 1
format working:

- **New server, old app.** The old app sends no hello. After 1 s of silence
  the server sends it the 16-byte version 1 header (bytes 14–15 zero) and
  raw PCM without length prefixes.
- **Old server, new app.** The old server ignores the hello and sends the
  version 1 header at once. The app sees version 1 and plays raw PCM.

The phone sends its microphone on a second connection to the same port,
whose hello starts with `AASM`:

```
microphone hello (phone → server)
offset  0        4        6        7        8                12
        +--------+--------+--------+--------+----------------+--------------------+
        | "AASM" | version| chans  | count N| sample rate Hz | N × codec ID       |
        |        | = 1    | = 1    |        | e.g. 48000     | e.g. Opus 1, PCM 0 |
        +--------+--------+--------+--------+----------------+--------------------+

reply (server → phone), then the phone sends packets
offset  0        4        6        7    8              12       14     16
        +--------+--------+--------+----+--------------+--------+------+-------------+
        | "AASM" | version| codec  | 0  | bitrate      | reason | 0    | reason      |
        |        | = 1    | or 255 |    | bit/s, 0=PCM | len L  |      | (L bytes)   |
        +--------+--------+--------+----+--------------+--------+------+-------------+

packet:  | length (4 bytes) | one Opus packet, or S16LE samples |
```

The server takes Opus if the phone offers it, otherwise PCM, and names the
bitrate to encode at. Codec 255 turns the phone away, with the reason. A
server from before microphones sees an unknown magic and hangs up; the app
then shows *the server doesn't take a microphone; update it*.

The layouts are defined in [`server/src/net.rs`](server/src/net.rs) and
[`server/src/mic.rs`](server/src/mic.rs), and parsed in
[`Protocol.kt`](android/app/src/main/java/dev/audiosink/Protocol.kt),
whose unit tests check them byte for byte.

### Connection and reconnection

```mermaid
sequenceDiagram
    participant A as Audio Sink app
    participant S as Server
    A->>S: TCP connect (5 s timeout)
    A->>S: hello: Opus (hw?), MP3, FLAC, PCM
    S->>S: first --codec entry the phone listed
    S-->>A: header: codec, packet size, setup data
    A->>A: open its decoder, hardware first
    loop while connected
        S-->>A: packets, 16 kB/s for Opus, silence included
        A->>A: if more than 200 ms of packets wait, drop to the newest 40 ms
        A->>A: decode a packet, write the audio to AudioTrack
    end
    Note over A,S: EOF, error, or 5 s without data
    A->>A: release decoder and AudioTrack, show the reason
    loop until the server answers or Disconnect
        A->>A: wait 2 s, 4 s, 8 s ... up to the limit
        Note right of A: Retry now or joining a network ends the wait early
        A-->>S: TCP connect
    end
```

The server sends data continuously, so 5 seconds of silence on the socket
means the connection is dead (PC asleep, Wi-Fi gone). That triggers a
reconnect even when TCP itself hasn't noticed.

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Connecting: tap Connect
    Connecting --> Playing: header accepted, decoder started
    Connecting --> Connecting: decoder failed, try without it
    Connecting --> Waiting: refused, unreachable, timeout, bad header
    Playing --> Waiting: connection lost
    Waiting --> Connecting: wait over, Retry now, or joined a network
    Connecting --> Idle: Disconnect
    Playing --> Idle: Disconnect
    Waiting --> Idle: Disconnect
```

**Backoff.** The wait after *n* failures in a row is
`min(2 s × 2^(n−1), limit)`, times a random factor between 0.9 and 1.1. The
count resets once a header is accepted and its decoder has started, so a
dropped connection is retried after about 2 s. The wait is a timed wait on a condition variable, so
**Retry now**, a new limit, a network change or Disconnect can wake it
early. A new limit doesn't start the wait over; it moves the time of the
next try. The schedule is unit-tested in
[`RetryDelayTest.kt`](android/app/src/test/java/dev/audiosink/RetryDelayTest.kt).

### Buffering and latency

```mermaid
flowchart LR
    a["Capture<br/>10 ms block"] --> enc["Encoder<br/>20 ms Opus packet<br/>+ 6.5 ms look-ahead"]
    enc --> b["Server queue<br/>up to 200 ms<br/>drops when full"]
    b --> c["Kernel send buffer<br/>~100 ms"]
    c --> w(("Wi-Fi"))
    w --> d["Phone socket<br/>skips ahead past 200 ms"]
    d --> dec["MediaCodec<br/>decoder"]
    dec --> e["AudioTrack<br/>~80 ms"]
    e --> f["Phone audio output"]
```

When the network is healthy, the server queue, kernel buffers and phone
socket are nearly empty. The delay is then about one 10 ms block, plus the
codec's packet and look-ahead (about 27 ms for Opus, 24 ms plus about 23 ms
of encoder delay for MP3, 20 ms for FLAC, none for PCM), plus the 80 ms
`AudioTrack` buffer and the phone's own output latency. The other buffers
only fill when something goes wrong, and each has a cap:

| Where | Normal | Cap | What happens at the cap |
|---|---|---|---|
| Server queue (per phone) | near empty | 200 ms (`--max-queue-ms`) | New packets are dropped for that phone |
| Kernel send buffer | near empty | ~100 ms | Writer thread waits; the queue above fills |
| Phone backlog | near empty | 200 ms of packets | App drops the oldest packets, keeping 40 ms |
| `AudioTrack` buffer | ~80 ms | the larger of 80 ms and 2× Android's minimum | `write` blocks until there's room |

**Clock drift.** The PC's sound card and the phone's DAC each run on their
own crystal, and their rates differ by a few tens of parts per million. At
50 ppm that's 3 ms per minute, or 180 ms per hour.

- **Phone slower than the PC:** the surplus collects in the phone's socket
  until it passes 200 ms, then the app skips ahead once.
- **Phone faster than the PC:** the `AudioTrack` occasionally runs dry,
  which causes a very short gap.

Either way, the delay can't keep growing. A Wi-Fi stall is handled the same
way: the backlog it leaves is skipped instead of played late.

### Microphone path

```mermaid
flowchart LR
    subgraph phone["Android phone, app on screen"]
        rec["AudioRecord<br/>voice-call source, 48 kHz mono"]
        enc["MediaCodec Opus encoder<br/>64 kbit/s, 20 ms packets"]
        ms["MicStreamer<br/>its own TCP connection"]
        rec --> enc --> ms
    end
    subgraph pc["Linux PC"]
        mt["Microphone thread<br/>skips a backlog over 100 ms"]
        dec["libopus decoder"]
        pb["Playback stream<br/>at most 80 ms buffered"]
        subgraph pw["PipeWire (pipewire-pulse)"]
            feed["Android Microphone feed<br/>module-null-sink"]
            src["Android Microphone<br/>module-remap-source<br/>on the feed's monitor"]
        end
        apps["Call and recording apps"]
        mt --> dec --> pb --> feed --> src --> apps
    end
    ms -->|"TCP :4010<br/>AASM hello, then Opus packets"| mt
```

- **The input.** Client applications can only play into a sink, not into
  a source. So the server loads a second null sink, the *feed*, and a
  `module-remap-source` that carries the feed's monitor unchanged. Unlike a
  monitor, which many apps hide, the remap-source is a regular input device
  on both PulseAudio and PipeWire. The feed runs on its own clock, so the
  input carries silence at the PC's rate while no phone is sending.
- **Receiving.** The phone's connection gets its own thread. It decodes
  each packet and plays it into the feed through a `libpulse-simple`
  playback stream, which the sound server converts to the input's 48 kHz
  mono if the phone recorded at another rate.
- **Buffering.** The playback stream starts once it holds 40 ms and never
  holds more than 80 ms; a write waits while it is full, so the delay can't
  build up inside the sound server. Anything that arrives faster waits in
  the thread's inbox. When more than 100 ms waits there, after a Wi-Fi stall
  or with a phone clock that runs fast, the thread drops the oldest packets
  down to 20 ms. With PipeWire 1.0, a packet reached a recording app 16 to
  20 ms after it arrived, and a 500 ms stall was skipped at once. Add the
  phone's recording buffer and one 20 ms packet for the phone's side.
- **Leaving the screen.** The app closes the connection when it loses
  focus. The server logs *stopped sending its microphone* and the input
  goes back to silence.

### Android app

```mermaid
flowchart TB
    ui["MainActivity<br/>IP and port fields, Connect button, status,<br/>Retry section with countdown"]
    svc["PlayerService<br/>foreground service, type mediaPlayback"]
    sp["StreamPlayer<br/>socket, codec choice, decoder,<br/>AudioTrack and backoff thread"]
    dec["CodecSupport + AudioDecoder<br/>MediaCodecList probe, MediaCodec"]
    notif["Notification<br/>status, countdown, Retry now, Disconnect"]
    net["ConnectivityManager<br/>default network callback"]
    locks["Partial wake lock while connected<br/>Wi-Fi locks only while playing"]
    mic["MicStreamer<br/>AudioRecord, Opus encoder,<br/>its own socket and retries"]
    ui -->|"while on screen, switch on and connected"| mic
    ui -->|"startForegroundService(host, port, limit)"| svc
    ui -->|"stopService, Retry now, new limit"| svc
    svc -->|"state updates on main thread"| ui
    svc --> sp
    svc --> notif
    svc --> locks
    notif -->|"Retry now, Disconnect"| svc
    net -->|"joined a network"| svc
    sp -->|"Connecting, Playing, Waiting"| svc
    sp --> dec
```

- **`MainActivity`** checks the IP and port and saves them, along with the
  retry limit, for next time (SharedPreferences). It starts or stops the
  service and passes on **Retry now** and limit changes. While on screen it
  shows the service's state, and redraws the countdown on each whole
  second. On Android 13+ it asks for notification permission; without it
  the notification and its buttons are hidden. It asks for the microphone
  permission when the Microphone switch is turned on, and runs a
  `MicStreamer` only between `onResume` and `onPause`.
- **`PlayerService`** is a `mediaPlayback` foreground service. Android keeps
  it running with the screen off or the app closed, and it shows an ongoing
  notification.
  - While connected it holds a partial wake lock, so tries happen on time.
  - Only while audio plays does it also hold Wi-Fi locks, so the radio
    doesn't drop into power saving and cause stutter.
  - It listens for default-network changes and turns *joined a network*
    into **Retry now**.
  - In the *Waiting* state, the notification uses Android's built-in
    countdown timer, so it doesn't need updating every second.
  - A generation counter discards late updates from a player that was
    already stopped.
- **`StreamPlayer`** does the networking, decoding, playback and backoff on
  one thread at `THREAD_PRIORITY_URGENT_AUDIO`. It reports *Connecting*,
  *Playing* (with the codec and decoder type) or *Waiting*. A *Waiting*
  report carries the reason in readable words, such as *nothing is
  listening on port 4010* or *the PC is not on the network*, plus the time
  of the next try.
- **`CodecSupport`** asks `MediaCodecList` once per Connect which Opus, MP3
  and FLAC decoders the phone has, hardware-accelerated ones first.
  **`AudioDecoder`** runs the chosen one with `MediaCodec` in synchronous
  mode and plays its output through an `AudioTrack` that follows the
  decoder's output format; Opus always decodes to 48 kHz. A decoder that
  fails is remembered until Disconnect, and the next connection leaves it
  out.
- **`MicStreamer`** sends the microphone on a thread of its own. It offers
  Opus if `CodecSupport` finds an encoder (Android 10 and later) and PCM
  always, then records with **`AudioInput`** (`AudioRecord` on the
  voice-call source) and encodes with **`AudioEncoder`**. It retries after
  2 s, 4 s, 8 s and then every 10 s, and a watchdog closes a socket whose
  writes stop moving for 5 s. An encoder that fails is left out of the next
  connection.
- The app needs no AndroidX or other libraries; it uses only the Android
  framework and the Kotlin standard library. It needs Android 8.0 or later
  (`minSdk` 26) and targets API 35.

### Build orchestration

```mermaid
flowchart TB
    all["make"] --> server["make server"]
    all --> android["make android"]
    server --> cargo["cargo build --release --locked"] --> bin["dist/android-audio-sink"]
    android --> jdk["check-java<br/>find JDK 17/21 in /usr/lib/jvm"]
    android --> sdk["android-sdk"]
    sdk --> tools["download cmdline-tools<br/>verify SHA-1"]
    sdk --> pkgs["sdkmanager: licenses,<br/>platform 35, build-tools 35.0.0"]
    android --> gradle["./gradlew assembleDebug<br/>wrapper pins Gradle 8.11.1 by SHA-256"] --> apk["dist/android-audio-sink.apk"]
```

The SDK step runs only when the SDK pieces are missing. Cargo and Gradle
handle incremental rebuilds. The APK is a debug-signed build, which installs
directly with `adb` or a file manager without setting up a release keystore.

### Source layout

```
.
├── Makefile                      builds everything
├── server/                       Linux server (Rust)
│   ├── Cargo.toml
│   └── src/
│       ├── main.rs               CLI, Ctrl+C handling, capture loop, address listing
│       ├── sink.rs               null-sink module, default output, monitor capture, microphone source, crash recovery
│       ├── net.rs                protocol, codec choice, broadcaster, per-client threads
│       ├── mic.rs                microphone protocol, Opus decoding, playback into the source
│       └── codec/
│           ├── mod.rs            codec list, encoder trait, PCM, framing
│           ├── opus.rs           Opus encoder and OpusHead
│           ├── mp3.rs            LAME encoder and frame splitting
│           └── flac.rs           FLAC encoder and STREAMINFO
└── android/                      Android app (Kotlin)
    ├── build.gradle.kts, settings.gradle.kts, gradlew
    └── app/src/
        ├── main/
        │   ├── AndroidManifest.xml
        │   ├── java/dev/audiosink/
        │   │   ├── MainActivity.kt   the IP/port screen, Microphone and Retry sections
        │   │   ├── PlayerService.kt  foreground service, notification, locks, network watch
        │   │   ├── StreamPlayer.kt   connection loop, backlog, decoder fallback, backoff
        │   │   ├── Protocol.kt       hello, header parsing, packet reading
        │   │   ├── Codec.kt          codec list, decoder and encoder probing
        │   │   ├── AudioDecoders.kt  MediaCodec decoding, AudioTrack output
        │   │   ├── MicStreamer.kt    microphone connection loop, retries, write watchdog
        │   │   └── AudioEncoders.kt  AudioRecord input, PCM and MediaCodec Opus encoding
        │   └── res/                  layout, strings, themes, icons
        └── test/java/dev/audiosink/
            ├── RetryDelayTest.kt     backoff schedule
            ├── ProtocolTest.kt       wire format, microphone included
            └── CodecTest.kt          codec IDs, decoder fallback
```

### Main dependencies

| Side | Component | Version | Role |
|---|---|---|---|
| Linux | PipeWire `pipewire-pulse` or PulseAudio | system | Sound server providing `module-null-sink` and `module-remap-source` |
| Linux | [`libpulse-binding`](https://crates.io/crates/libpulse-binding), [`libpulse-simple-binding`](https://crates.io/crates/libpulse-simple-binding) | 2.30, 2.29 | Load and unload the modules, set the default output, record the monitor, play the microphone |
| Linux | [`opus`](https://crates.io/crates/opus) (libopus, built by `opusic-sys`) | 0.4 (libopus 1.6.1) | Opus encoder, and decoder for the microphone; BSD-licensed |
| Linux | [`mp3lame-encoder`](https://crates.io/crates/mp3lame-encoder) (LAME, built by `mp3lame-sys`) | 0.3 | MP3 encoder; LGPL |
| Linux | [`flacenc`](https://crates.io/crates/flacenc) | 0.5 | FLAC encoder in pure Rust; Apache-2.0 |
| Linux | `clap`, `ctrlc`, `socket2`, `if-addrs`, `anyhow`, `env_logger` | see `Cargo.lock` | CLI, signals, socket options, address listing, errors, logging |
| Android | Android Gradle Plugin / Kotlin / Gradle | 8.7.3 / 2.0.21 / 8.11.1 | Build |
| Android | `MediaCodec`, `MediaCodecList` | framework | Opus, MP3 and FLAC decoding, hardware first |
| Android | `AudioTrack`, foreground service | framework | Playback that survives screen off |
| Android | `AudioRecord`, `MediaCodec` encoder | framework | Microphone capture, and Opus encoding on Android 10 and later |
