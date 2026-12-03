package dev.audiosink

import android.os.Process
import android.os.SystemClock
import android.util.Log
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.NoRouteToHostException
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import kotlin.random.Random

/**
 * Connects to the Linux server and plays its stream on a background thread
 * until [stop] is called.
 *
 * While the server can't be reached (not running yet, or the PC is away from
 * home) it keeps trying for as long as it runs. The wait doubles after each
 * failed try (2 s, 4 s, 8 s, …) up to a limit, so waiting for hours costs one
 * connection attempt per limit and doesn't flood the network.
 *
 * On each connection it tells the server which codecs this phone can decode
 * (see [Protocol]) and the server picks the best of them: Opus, then MP3,
 * FLAC and PCM. If a decoder fails, the player reconnects at once without
 * it, trying the codec's next decoder (hardware ones come first) and, once
 * none is left, leaving the codec out so the server falls back to its next.
 */
class StreamPlayer(
    private val host: String,
    private val port: Int,
    initialMaxRetryDelayMs: Long,
    private val onState: (State) -> Unit,
) {
    sealed interface State {
        /** Try number [attempt], counting from the last successful connection. */
        data class Connecting(val attempt: Int) : State

        /** [codec] describes the stream for the user, for example "Opus 128 kbit/s, hardware decoder". */
        data class Playing(val rate: Int, val channels: Int, val codec: String) : State

        /**
         * [failures] tries in a row have failed, the last because of [reason].
         * The next starts at [retryAt], in [SystemClock.elapsedRealtime] time.
         */
        data class Waiting(val reason: String, val failures: Int, val retryAt: Long) : State
    }

    @Volatile private var stopped = false
    @Volatile private var socket: Socket? = null
    private val thread = Thread(::run, "StreamPlayer")

    /** Failed tries since the last successful connection. Player thread only. */
    private var failures = 0

    /** The codecs this phone can decode, looked up on the first connection. Player thread only. */
    private val supported by lazy { CodecSupport.probe() }

    /**
     * Decoders that failed, by name. Later connections skip them, and leave a
     * codec out of the hello once none of its decoders is left. Player thread only.
     */
    private val failedDecoders = mutableSetOf<String>()

    // Guards the two fields below; signalled to cut a wait short.
    private val lock = ReentrantLock()
    private val wake = lock.newCondition()
    private var retryRequested = false
    private var maxRetryDelayMs = initialMaxRetryDelayMs

    fun start() = thread.start()

    /** Returns immediately; the thread closes the socket and audio track itself. */
    fun stop() {
        stopped = true
        lock.withLock { wake.signalAll() }
        try {
            socket?.close()
        } catch (_: IOException) {
        }
    }

    /** Ends the current wait and tries right away. */
    fun retryNow() = lock.withLock {
        retryRequested = true
        wake.signalAll()
    }

    /** Sets the longest wait between tries. The current wait is shortened to match. */
    fun setMaxRetryDelay(ms: Long) = lock.withLock {
        maxRetryDelayMs = ms
        wake.signalAll()
    }

    private fun report(state: State) {
        if (!stopped) onState(state)
    }

    private fun run() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        while (!stopped) {
            report(State.Connecting(failures + 1))
            val reason = try {
                playOneConnection()
                continue // Only returns once stopped.
            } catch (e: DecoderFailedException) {
                Log.w(TAG, "${e.message}; reconnecting without ${e.decoders}", e)
                // Reconnect at once with the next decoder or codec. Each
                // decoder can fail only once, so this ends.
                if (failedDecoders.addAll(e.decoders)) continue
                e.message.orEmpty()
            } catch (e: Exception) {
                describe(e)
            }
            if (stopped) break
            failures++
            waitBeforeRetry(reason)
        }
    }

    private fun waitBeforeRetry(reason: String) {
        val waitStarted = SystemClock.elapsedRealtime()
        // A little jitter so several phones don't retry in lockstep.
        val jitter = Random.nextDouble(0.9, 1.1)
        lock.withLock {
            var reportedRetryAt = -1L
            while (!stopped && !retryRequested) {
                val retryAt = waitStarted + (retryDelayMs(failures, maxRetryDelayMs) * jitter).toLong()
                if (retryAt != reportedRetryAt) {
                    report(State.Waiting(reason, failures, retryAt))
                    reportedRetryAt = retryAt
                }
                val remaining = retryAt - SystemClock.elapsedRealtime()
                if (remaining <= 0) break
                wake.await(remaining, TimeUnit.MILLISECONDS)
            }
            retryRequested = false
        }
    }

    private fun describe(e: Exception): String = when (e) {
        is ConnectException ->
            if (e.message.orEmpty().contains("refused", ignoreCase = true)) {
                "nothing is listening on port $port; is the server running?"
            } else {
                "unreachable"
            }
        is NoRouteToHostException -> "the PC is not on the network"
        is SocketTimeoutException -> if (socket?.isConnected == true) "the server stopped sending audio" else "no answer"
        is UnknownHostException -> "unknown host name"
        is EOFException -> "the server closed the connection"
        is ServerRefusedException -> "the server refused: ${e.message}"
        else -> e.message ?: e.javaClass.simpleName
    }

    private fun playOneConnection() {
        Socket().use { s ->
            socket = s
            if (stopped) return
            s.receiveBufferSize = SOCKET_BUFFER_BYTES
            s.tcpNoDelay = true
            s.connect(InetSocketAddress(host, port), CONNECT_TIMEOUT_MS)
            // The server sends audio continuously, silence included, so a
            // quiet socket means the connection is gone.
            s.soTimeout = READ_TIMEOUT_MS
            val usable = supported.mapNotNull { it.without(failedDecoders) }
            s.getOutputStream().write(Protocol.hello(usable.map { Protocol.Offer(it.codec, it.hardware) }))
            val input = DataInputStream(BufferedInputStream(s.getInputStream(), SOCKET_BUFFER_BYTES))
            val header = Protocol.readHeader(input)
            AudioDecoder.open(header, usable.firstOrNull { it.codec == header.codec }).use { decoder ->
                failures = 0
                val codec = listOfNotNull(header.describe(), decoder.description).joinToString(", ")
                report(State.Playing(header.rate, header.channels, codec))
                play(PacketReader.forStream(input, header), header, decoder)
            }
        }
    }

    private fun play(packets: PacketReader, header: StreamHeader, decoder: AudioDecoder) {
        val maxBacklog = header.packetsFor(MAX_BACKLOG_MS)
        val keptBacklog = header.packetsFor(KEPT_BACKLOG_MS)
        val pending = ArrayDeque<ByteArray>()
        AudioOutput().use { output ->
            while (!stopped) {
                if (pending.isEmpty()) pending.addLast(packets.read())
                // Audio piles up after a Wi-Fi stall, and slowly when the
                // phone's clock runs behind the PC's. Every packet decodes on
                // its own, so drop the oldest to stay close to real time.
                while (true) pending.addLast(packets.readIfArrived() ?: break)
                if (pending.size > maxBacklog) {
                    repeat(pending.size - keptBacklog) { pending.removeFirst() }
                }
                decoder.decode(pending.removeFirst(), output)
            }
        }
    }

    companion object {
        /** Choices for the longest wait between tries, and the default. */
        val MAX_RETRY_DELAY_CHOICES_MS = longArrayOf(10_000, 30_000, 60_000, 300_000)
        const val DEFAULT_MAX_RETRY_DELAY_MS = 30_000L

        private const val FIRST_RETRY_DELAY_MS = 2_000L

        /** Wait after [failures] failed tries in a row: 2 s, 4 s, 8 s, … capped at [maxMs]. */
        internal fun retryDelayMs(failures: Int, maxMs: Long): Long {
            val doublings = (failures - 1).coerceIn(0, 20)
            return minOf(FIRST_RETRY_DELAY_MS shl doublings, maxMs)
        }

        private const val TAG = "AudioSink"

        private const val CONNECT_TIMEOUT_MS = 5_000
        private const val READ_TIMEOUT_MS = 5_000
        private const val SOCKET_BUFFER_BYTES = 64 * 1024

        /** When more than this is waiting to be played, skip ahead... */
        private const val MAX_BACKLOG_MS = 200

        /** ...leaving this much. */
        private const val KEPT_BACKLOG_MS = 40
    }
}
