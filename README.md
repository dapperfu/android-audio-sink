# Android Audio Sink

Use an Android phone as the speaker for a Linux PC over Wi-Fi.

The project has two parts:

- **Linux server** (`server/`, Rust). Runs in a terminal and adds an output
  device called **Android Audio Sink** to the PC, making it the default
  output. Everything played into it is streamed to connected phones.
  Ctrl+C removes the device and switches back to the previous output.
- **Android app** (`android/`, Kotlin). One screen: an IP address field, a
  port field, a Connect button and a Retry section. Playback runs in a
  foreground service, so it continues with the screen off. After you tap
  Connect, the app keeps looking for the server until you tap Disconnect, so
  it can wait for a laptop that isn't home yet.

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
| **Temporary routing** | The device exists only while the server runs. Ctrl+C restores your previous output, so you can start and stop it at any time. |

### What it's not for

- **Lip-sync-critical use** such as games, music production or video calls
  where you watch your own lips. About 100 ms of buffering is built in, plus
  the phone's own output delay, so expect sound to trail the picture
  slightly.
- **Untrusted networks.** The stream has no password and no encryption.
  Anyone on the same network who can reach the port can listen. See
  [Restricting who can listen](#restricting-who-can-listen).
- **Streaming over mobile data or the internet.** It's designed for a local
  network.
- **Perfectly synchronised multi-room audio.** Each phone buffers on its
  own, so several phones in one room may sound slightly out of step.
- **Phone → PC audio or microphones.** Audio goes one way only, PC to phone.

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
  Audio format:  48000 Hz, 2 channel(s), 16-bit PCM
  In the Android app, enter one of these addresses and port 4010:
      192.168.1.23     (wlp0s20f3)
Press Ctrl+C to stop.
```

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

- **Rust** (`cargo`), via [rustup](https://rustup.rs) or apt.
- **`libpulse-dev`** and **`pkg-config`** for the server.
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
```

Set `RUST_LOG=debug` for more detailed logs.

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
| Audio stutters | Weak Wi-Fi signal. Move closer to the router, or use the 5 GHz band. The server log shows `is not keeping up` when it drops audio for a phone. |
| Server was killed with `kill -9` | Run it again. It removes the leftover device, and on exit it restores the output that was the default before the crash. |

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
        track["AudioTrack"]
        out["Speaker or headphones"]
        player --> track --> out
    end
    server -->|"TCP :4010<br/>16-byte header + raw PCM"| player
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
3. **Network.** Each captured block goes to every connected phone over
   plain TCP. That is 192 kB/s (≈1.5 Mbit/s) per phone, small enough that
   compression isn't worth the extra parts.
4. **Playback.** The app reads the header, creates an `AudioTrack` with the
   format it describes, and writes 10 ms blocks into it from a thread
   running at audio priority.

Both ends use the sound APIs their platform already provides, with no
custom audio code: PulseAudio's module and client libraries on Linux, and
`AudioTrack` on Android.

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
    loop every 10 ms
        P-->>S: audio block
        S->>S: queue the block for each client
    end
    U->>S: Ctrl+C (or SIGTERM)
    S->>S: close client connections
    S->>P: close record stream
    S->>P: restore previous default, if the sink is still the default
    S->>S: delete saved default file
    S->>P: unload module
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
  - recognises the leftover sink by its module arguments and unloads it;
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
    send -->|"room in queue"| qa["Client A queue<br/>20 blocks = 200 ms"]
    send -->|"room in queue"| qb["Client B queue"]
    send -.->|"queue full"| drop(["block dropped for that client"])
    qa --> wa["writer thread A"] --> sa["TCP socket A<br/>send buffer ~100 ms"]
    qb --> wb["writer thread B"] --> sb["TCP socket B"]
    acc["accept thread"] -.->|"send header, add client"| send
```

- One **capture loop** on the main thread reads a block and hands it to the
  broadcaster. The broadcaster never waits on the network, so one slow
  phone can't stall capture or the other phones.
- Each phone gets a **bounded queue** (`--max-queue-ms` ÷ `--block-ms` =
  20 blocks) and its own **writer thread**. If the queue is full, that phone
  loses the block. The server logs this and does not let a backlog build up.
- The kernel **send buffer** is limited to ~100 ms of audio, so stale audio
  doesn't pile up in the kernel during a Wi-Fi stall. `TCP_NODELAY` is on.
  A socket that stays unwritable for 5 s is closed.
- A separate **accept thread** sends each new phone the header and adds it
  to the broadcast list.

### Wire protocol

All integers are little-endian. After the header the stream is raw
interleaved PCM until the connection closes.

```
offset  0        4        6        8                12       14       16
        +--------+--------+--------+----------------+--------+--------+---------------------
        | "AASK" | version| chans  | sample rate Hz | bits   | 0      | PCM frames ...
        |        | = 1    | 1 or 2 | e.g. 48000     | = 16   | reserved
        +--------+--------+--------+----------------+--------+--------+---------------------

stereo PCM:  | L int16 | R int16 | L int16 | R int16 | ...   (4 bytes per frame)
```

| Offset | Size | Field |
|---:|---:|---|
| 0 | 4 | Magic `AASK` |
| 4 | 2 | Protocol version, `1` |
| 6 | 2 | Channels, `1` or `2` |
| 8 | 4 | Sample rate in Hz |
| 12 | 2 | Bits per sample, `16` (signed) |
| 14 | 2 | Reserved, `0` |

The header lets the app check that it reached the right kind of server and
set up the `AudioTrack` to match. It also leaves room to change the format
later without breaking older apps. The layout is defined in
[`server/src/net.rs`](server/src/net.rs) and parsed in
[`StreamPlayer.kt`](android/app/src/main/java/dev/audiosink/StreamPlayer.kt).

### Connection and reconnection

```mermaid
sequenceDiagram
    participant A as Audio Sink app
    participant S as Server
    A->>S: TCP connect (5 s timeout)
    S-->>A: 16-byte header
    A->>A: check magic, version, format
    A->>A: create AudioTrack and start it
    loop while connected
        S-->>A: PCM, 192 kB/s, silence included
        A->>A: if more than 200 ms waits in the socket, skip to 40 ms
        A->>A: write a 10 ms block to AudioTrack
    end
    Note over A,S: EOF, error, or 5 s without data
    A->>A: release AudioTrack, show the reason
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
    Connecting --> Playing: header accepted
    Connecting --> Waiting: refused, unreachable, timeout, bad header
    Playing --> Waiting: connection lost
    Waiting --> Connecting: wait over, Retry now, or joined a network
    Connecting --> Idle: Disconnect
    Playing --> Idle: Disconnect
    Waiting --> Idle: Disconnect
```

**Backoff.** The wait after *n* failures in a row is
`min(2 s × 2^(n−1), limit)`, times a random factor between 0.9 and 1.1. The
count resets when a header is accepted, so a dropped connection is retried
after about 2 s. The wait is a timed wait on a condition variable, so
**Retry now**, a new limit, a network change or Disconnect can wake it
early. A new limit doesn't start the wait over; it moves the time of the
next try. The schedule is unit-tested in
[`RetryDelayTest.kt`](android/app/src/test/java/dev/audiosink/RetryDelayTest.kt).

### Buffering and latency

```mermaid
flowchart LR
    a["Capture<br/>10 ms block"] --> b["Server queue<br/>up to 200 ms<br/>drops when full"]
    b --> c["Kernel send buffer<br/>~100 ms"]
    c --> w(("Wi-Fi"))
    w --> d["Phone socket<br/>skips ahead past 200 ms"]
    d --> e["AudioTrack<br/>~80 ms"]
    e --> f["Phone audio output"]
```

When the network is healthy, the server queue, kernel buffers and phone
socket are nearly empty. The delay is then about one 10 ms block plus the
80 ms `AudioTrack` buffer plus the phone's own output latency. The other
buffers only fill when something goes wrong, and each has a cap:

| Where | Normal | Cap | What happens at the cap |
|---|---|---|---|
| Server queue (per phone) | near empty | 200 ms (`--max-queue-ms`) | New blocks are dropped for that phone |
| Kernel send buffer | near empty | ~100 ms | Writer thread waits; the queue above fills |
| Phone socket backlog | near empty | 200 ms | App skips ahead, keeping 40 ms |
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

### Android app

```mermaid
flowchart TB
    ui["MainActivity<br/>IP and port fields, Connect button, status,<br/>Retry section with countdown"]
    svc["PlayerService<br/>foreground service, type mediaPlayback"]
    sp["StreamPlayer<br/>socket, AudioTrack and backoff thread"]
    notif["Notification<br/>status, countdown, Retry now, Disconnect"]
    net["ConnectivityManager<br/>default network callback"]
    locks["Partial wake lock while connected<br/>Wi-Fi locks only while playing"]
    ui -->|"startForegroundService(host, port, limit)"| svc
    ui -->|"stopService, Retry now, new limit"| svc
    svc -->|"state updates on main thread"| ui
    svc --> sp
    svc --> notif
    svc --> locks
    notif -->|"Retry now, Disconnect"| svc
    net -->|"joined a network"| svc
    sp -->|"Connecting, Playing, Waiting"| svc
```

- **`MainActivity`** checks the IP and port and saves them, along with the
  retry limit, for next time (SharedPreferences). It starts or stops the
  service and passes on **Retry now** and limit changes. While on screen it
  shows the service's state, and redraws the countdown on each whole
  second. On Android 13+ it asks for notification permission; without it
  the notification and its buttons are hidden.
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
- **`StreamPlayer`** does the networking, playback and backoff on one thread
  at `THREAD_PRIORITY_URGENT_AUDIO`. It reports *Connecting*, *Playing* or
  *Waiting*. A *Waiting* report carries the reason in readable words, such
  as *nothing is listening on port 4010* or *the PC is not on the network*,
  plus the time of the next try.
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
│       ├── sink.rs               null-sink module, default output, monitor capture, crash recovery
│       └── net.rs                wire header, broadcaster, per-client writer threads
└── android/                      Android app (Kotlin)
    ├── build.gradle.kts, settings.gradle.kts, gradlew
    └── app/src/
        ├── main/
        │   ├── AndroidManifest.xml
        │   ├── java/dev/audiosink/
        │   │   ├── MainActivity.kt   the IP/port screen and Retry section
        │   │   ├── PlayerService.kt  foreground service, notification, locks, network watch
        │   │   └── StreamPlayer.kt   socket, header parsing, AudioTrack playback, backoff
        │   └── res/                  layout, strings, themes, icons
        └── test/java/dev/audiosink/
            └── RetryDelayTest.kt     backoff schedule
```

### Main dependencies

| Side | Component | Version | Role |
|---|---|---|---|
| Linux | PipeWire `pipewire-pulse` or PulseAudio | system | Sound server providing `module-null-sink` |
| Linux | [`libpulse-binding`](https://crates.io/crates/libpulse-binding), [`libpulse-simple-binding`](https://crates.io/crates/libpulse-simple-binding) | 2.30, 2.29 | Load and unload the module, set the default output, record the monitor |
| Linux | `clap`, `ctrlc`, `socket2`, `if-addrs`, `anyhow`, `env_logger` | see `Cargo.lock` | CLI, signals, socket options, address listing, errors, logging |
| Android | Android Gradle Plugin / Kotlin / Gradle | 8.7.3 / 2.0.21 / 8.11.1 | Build |
| Android | `AudioTrack`, foreground service | framework | Playback that survives screen off |
