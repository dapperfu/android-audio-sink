package dev.audiosink

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Process
import android.os.SystemClock
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.NoRouteToHostException
import java.net.ProtocolException
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.nio.ByteBuffer
import java.nio.ByteOrder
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
 * Wire format (see server/src/net.rs): a 16-byte little-endian header
 * ("AASK", version, channels, sample rate, bits per sample, reserved),
 * then raw interleaved signed 16-bit PCM.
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

        data class Playing(val rate: Int, val channels: Int) : State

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
            val input = DataInputStream(BufferedInputStream(s.getInputStream(), SOCKET_BUFFER_BYTES))
            val format = readHeader(input)
            failures = 0
            report(State.Playing(format.rate, format.channels))
            play(input, format)
        }
    }

    private class StreamFormat(val rate: Int, val channels: Int) {
        val frameBytes = channels * 2

        fun bytesFor(ms: Int): Int = (rate.toLong() * ms / 1000).toInt() * frameBytes
    }

    private fun readHeader(input: DataInputStream): StreamFormat {
        val bytes = ByteArray(HEADER_BYTES)
        input.readFully(bytes)
        val header = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        val magic = ByteArray(MAGIC.size).also { header.get(it) }
        if (!magic.contentEquals(MAGIC)) throw ProtocolException("not an Android Audio Sink server")
        val version = header.short.toInt() and 0xFFFF
        val channels = header.short.toInt() and 0xFFFF
        val rate = header.int
        val bits = header.short.toInt() and 0xFFFF
        if (version != PROTOCOL_VERSION) throw ProtocolException("unsupported protocol version $version")
        if (bits != 16 || channels !in 1..2 || rate !in 8_000..192_000) {
            throw ProtocolException("unsupported audio format: $rate Hz, $channels ch, $bits bit")
        }
        return StreamFormat(rate, channels)
    }

    private fun play(input: DataInputStream, format: StreamFormat) {
        val channelMask = if (format.channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val minBuffer = AudioTrack.getMinBufferSize(format.rate, channelMask, AudioFormat.ENCODING_PCM_16BIT)
        if (minBuffer <= 0) throw IOException("this phone cannot play ${format.rate} Hz audio")

        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build(),
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(format.rate)
                    .setChannelMask(channelMask)
                    .build(),
            )
            .setBufferSizeInBytes(maxOf(minBuffer * 2, format.bytesFor(TRACK_BUFFER_MS)))
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()

        val block = ByteArray(format.bytesFor(BLOCK_MS))
        val maxBacklog = format.bytesFor(MAX_BACKLOG_MS)
        val keptBacklog = format.bytesFor(KEPT_BACKLOG_MS)
        try {
            track.play()
            while (!stopped) {
                // Audio piles up in the socket after a Wi-Fi stall, and slowly
                // when the phone's clock runs behind the PC's. Skip ahead so
                // playback stays close to real time.
                val backlog = input.available()
                if (backlog > maxBacklog) {
                    skipFully(input, (backlog - keptBacklog) / format.frameBytes * format.frameBytes)
                }
                input.readFully(block)
                var offset = 0
                while (offset < block.size) {
                    val written = track.write(block, offset, block.size - offset)
                    if (written < 0) throw IOException("audio output error $written")
                    offset += written
                }
            }
        } finally {
            runCatching { track.pause() }
            runCatching { track.flush() }
            track.release()
        }
    }

    private fun skipFully(input: DataInputStream, count: Int) {
        var remaining = count.toLong()
        while (remaining > 0) {
            val skipped = input.skip(remaining)
            if (skipped > 0) {
                remaining -= skipped
            } else {
                if (input.read() < 0) throw EOFException()
                remaining--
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

        private val MAGIC = "AASK".toByteArray(Charsets.US_ASCII)
        private const val PROTOCOL_VERSION = 1
        private const val HEADER_BYTES = 16

        private const val CONNECT_TIMEOUT_MS = 5_000
        private const val READ_TIMEOUT_MS = 5_000
        private const val SOCKET_BUFFER_BYTES = 64 * 1024

        /** Audio handed to the AudioTrack per write. */
        private const val BLOCK_MS = 10

        /** Size of the AudioTrack buffer, which absorbs network jitter. */
        private const val TRACK_BUFFER_MS = 80

        /** When more than this is waiting in the socket, skip ahead... */
        private const val MAX_BACKLOG_MS = 200

        /** ...leaving this much. */
        private const val KEPT_BACKLOG_MS = 40
    }
}
