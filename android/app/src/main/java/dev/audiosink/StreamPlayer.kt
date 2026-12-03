package dev.audiosink

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Process
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.ProtocolException
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Connects to the Linux server and plays its stream on a background thread
 * until [stop] is called, reconnecting whenever the connection drops.
 *
 * Wire format (see server/src/net.rs): a 16-byte little-endian header
 * ("AASK", version, channels, sample rate, bits per sample, reserved),
 * then raw interleaved signed 16-bit PCM.
 */
class StreamPlayer(
    private val host: String,
    private val port: Int,
    private val onStatus: (String) -> Unit,
) {
    @Volatile private var stopped = false
    @Volatile private var socket: Socket? = null
    private val thread = Thread(::run, "StreamPlayer")

    fun start() = thread.start()

    /** Returns immediately; the thread closes the socket and audio track itself. */
    fun stop() {
        stopped = true
        thread.interrupt()
        try {
            socket?.close()
        } catch (_: IOException) {
        }
    }

    private fun report(status: String) {
        if (!stopped) onStatus(status)
    }

    private fun run() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        report("Connecting to $host:$port…")
        while (!stopped) {
            try {
                playOneConnection()
            } catch (e: Exception) {
                report("Not connected: ${describe(e)}. Retrying…")
            }
            try {
                Thread.sleep(RETRY_DELAY_MS)
            } catch (_: InterruptedException) {
                return
            }
        }
    }

    private fun describe(e: Exception): String = when (e) {
        is ConnectException -> "nothing is listening on $host:$port; is the server running?"
        is SocketTimeoutException -> if (socket?.isConnected == true) "the server stopped sending audio" else "no answer from $host"
        is UnknownHostException -> "unknown host $host"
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
            val layout = if (format.channels == 1) "mono" else "stereo"
            report("Playing from $host:$port (${format.rate} Hz $layout)")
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

    private companion object {
        val MAGIC = "AASK".toByteArray(Charsets.US_ASCII)
        const val PROTOCOL_VERSION = 1
        const val HEADER_BYTES = 16

        const val CONNECT_TIMEOUT_MS = 5_000
        const val READ_TIMEOUT_MS = 5_000
        const val RETRY_DELAY_MS = 2_000L
        const val SOCKET_BUFFER_BYTES = 64 * 1024

        /** Audio handed to the AudioTrack per write. */
        const val BLOCK_MS = 10

        /** Size of the AudioTrack buffer, which absorbs network jitter. */
        const val TRACK_BUFFER_MS = 80

        /** When more than this is waiting in the socket, skip ahead... */
        const val MAX_BACKLOG_MS = 200

        /** ...leaving this much. */
        const val KEPT_BACKLOG_MS = 40
    }
}
