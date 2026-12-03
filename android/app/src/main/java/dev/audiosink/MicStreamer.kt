package dev.audiosink

import android.os.Process
import android.os.SystemClock
import android.util.Log
import java.io.DataInputStream
import java.io.OutputStream
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.NoRouteToHostException
import java.net.Socket
import java.net.SocketException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.util.Timer
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.timerTask
import kotlin.concurrent.withLock

/**
 * Sends this phone's microphone to the server on a connection of its own,
 * until [stop] is called. The server plays it into an input on the PC,
 * "Android Microphone", which applications there can record.
 *
 * Android lets an app record only while it is in the foreground, so
 * [MainActivity] runs this only while its screen has focus, and stops it as
 * soon as the screen loses focus.
 *
 * The server says which codec it wants: Opus, which Android can encode from
 * Android 10, or PCM. If the Opus encoder fails, the streamer reconnects at
 * once without it. While the server can't be reached it keeps trying, after
 * 2 s, 4 s, 8 s and then every 10 s.
 */
class MicStreamer(
    val host: String,
    val port: Int,
    private val onState: (State) -> Unit,
) {
    sealed interface State {
        data object Connecting : State

        /** [codec] describes the stream, for example "Opus 64 kbit/s". */
        data class Sending(val rate: Int, val codec: String) : State

        data class Waiting(val reason: String) : State
    }

    @Volatile private var stopped = false
    @Volatile private var socket: Socket? = null
    private val thread = Thread(::run, "MicStreamer")

    /** When the write in progress started, in [SystemClock.elapsedRealtime] time, or 0. */
    @Volatile private var writeStartedAt = 0L
    /** Set when [watchdog] closed the socket because a write stopped moving. */
    @Volatile private var writeStalled = false
    private val watchdog = Timer("MicWatchdog", true)

    // Signalled to cut a wait short when stopping.
    private val lock = ReentrantLock()
    private val wake = lock.newCondition()

    /** Failed tries since the last successful connection. Streamer thread only. */
    private var failures = 0

    /** Encoders that failed, by name. Streamer thread only. */
    private val failedEncoders = mutableSetOf<String>()

    /** This phone's Opus encoders, looked up on the first connection. Streamer thread only. */
    private val opusEncoders by lazy { CodecSupport.encoders(Codec.OPUS) }

    fun start() {
        thread.start()
        watchdog.schedule(timerTask { checkWrite() }, WATCHDOG_PERIOD_MS, WATCHDOG_PERIOD_MS)
    }

    /** Returns immediately; the thread closes the socket and the microphone itself. */
    fun stop() {
        stopped = true
        watchdog.cancel()
        lock.withLock { wake.signalAll() }
        closeSocket()
    }

    private fun closeSocket() {
        try {
            socket?.close()
        } catch (_: Exception) {
        }
    }

    private fun report(state: State) {
        if (!stopped) onState(state)
    }

    private fun run() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        while (!stopped) {
            report(State.Connecting)
            val reason = try {
                sendOneConnection()
                continue // Only returns once stopped.
            } catch (e: EncoderFailedException) {
                Log.w(TAG, "${e.message}; reconnecting without ${e.encoders}", e)
                // Each encoder can fail only once, so this ends.
                if (failedEncoders.addAll(e.encoders)) continue
                e.message.orEmpty()
            } catch (e: Exception) {
                if (!stopped) Log.i(TAG, "Microphone connection ended", e)
                describe(e)
            }
            if (stopped) break
            failures++
            report(State.Waiting(reason))
            val retryAt = SystemClock.elapsedRealtime() + StreamPlayer.retryDelayMs(failures, MAX_RETRY_DELAY_MS)
            lock.withLock {
                while (!stopped) {
                    val remaining = retryAt - SystemClock.elapsedRealtime()
                    if (remaining <= 0) break
                    wake.await(remaining, TimeUnit.MILLISECONDS)
                }
            }
        }
    }

    private fun sendOneConnection() {
        val rate = AudioInput.bestRate()
        val channels = AudioInput.CHANNELS
        val encoders = opusEncoders.filter { it !in failedEncoders }
        val codecs = buildList {
            if (encoders.isNotEmpty() && rate in OPUS_RATES) add(Codec.OPUS)
            add(Codec.PCM)
        }
        writeStalled = false
        Socket().use { s ->
            socket = s
            if (stopped) return
            s.tcpNoDelay = true
            // A small buffer keeps stale audio from piling up while Wi-Fi stalls.
            s.sendBufferSize = SEND_BUFFER_BYTES
            s.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
            s.soTimeout = READ_TIMEOUT_MS
            val output = s.getOutputStream()
            output.write(Protocol.micHello(rate, channels, codecs))
            val reply = Protocol.readMicReply(DataInputStream(s.getInputStream()))
            AudioEncoder.open(reply, rate, channels, encoders).use { encoder ->
                AudioInput(rate, channels).use { input ->
                    failures = 0
                    report(State.Sending(rate, encoder.description))
                    val block = ByteArray(input.bytesFor(BLOCK_MS))
                    while (!stopped) {
                        input.read(block)
                        encoder.encode(block) { packet -> write(output, Protocol.frame(packet)) }
                    }
                }
            }
        }
    }

    /**
     * Writes to the socket. A write that can't move, for example because the
     * PC went to sleep, would wait for minutes, so [watchdog] closes the
     * socket after [WRITE_TIMEOUT_MS].
     */
    private fun write(output: OutputStream, bytes: ByteArray) {
        writeStartedAt = SystemClock.elapsedRealtime()
        try {
            output.write(bytes)
        } finally {
            writeStartedAt = 0
        }
    }

    private fun checkWrite() {
        val started = writeStartedAt
        if (started != 0L && SystemClock.elapsedRealtime() - started > WRITE_TIMEOUT_MS) {
            writeStalled = true
            closeSocket()
        }
    }

    private fun describe(e: Exception): String = when {
        writeStalled -> "the server stopped taking audio"
        e is ConnectException ->
            if (e.message.orEmpty().contains("refused", ignoreCase = true)) {
                "nothing is listening on port $port"
            } else {
                "unreachable"
            }
        e is NoRouteToHostException -> "the PC is not on the network"
        e is SocketTimeoutException -> "no answer"
        e is UnknownHostException -> "unknown host name"
        e is ServerRefusedException -> "the server refused: ${e.message}"
        e is MicUnsupportedException -> e.message.orEmpty()
        e is SocketException -> "the connection to the server was lost"
        e is SecurityException -> "no permission to use the microphone"
        else -> e.message ?: e.javaClass.simpleName
    }

    private companion object {
        const val TAG = "AudioSink"

        /** Rates Opus encodes at. At any other, the phone sends PCM. */
        val OPUS_RATES = setOf(8_000, 12_000, 16_000, 24_000, 48_000)

        /** Audio read from the microphone at a time; also one PCM packet. */
        const val BLOCK_MS = 20

        const val MAX_RETRY_DELAY_MS = 10_000L
        const val CONNECT_TIMEOUT_MS = 5_000
        const val READ_TIMEOUT_MS = 5_000
        const val WRITE_TIMEOUT_MS = 5_000L
        const val WATCHDOG_PERIOD_MS = 1_000L
        const val SEND_BUFFER_BYTES = 16 * 1024
    }
}
