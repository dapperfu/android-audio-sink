package dev.audiosink

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.SystemClock
import android.util.Log
import java.io.IOException
import java.net.ProtocolException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.ByteOrder

private const val TAG = "AudioSink"

/** Decoded audio as the AudioTrack needs to know it. */
data class PcmFormat(val rate: Int, val channels: Int, val encoding: Int = AudioFormat.ENCODING_PCM_16BIT) {
    private val frameBytes = channels * if (encoding == AudioFormat.ENCODING_PCM_FLOAT) 4 else 2

    fun bytesFor(ms: Int): Int = (rate.toLong() * ms / 1000).toInt() * frameBytes

    companion object {
        fun of(format: MediaFormat) = PcmFormat(
            rate = format.getInteger(MediaFormat.KEY_SAMPLE_RATE),
            channels = format.getInteger(MediaFormat.KEY_CHANNEL_COUNT),
            encoding = if (format.containsKey(MediaFormat.KEY_PCM_ENCODING)) {
                format.getInteger(MediaFormat.KEY_PCM_ENCODING)
            } else {
                AudioFormat.ENCODING_PCM_16BIT
            },
        )
    }
}

/** Plays decoded audio, reopening the AudioTrack whenever its format changes. */
class AudioOutput : AutoCloseable {
    private var track: AudioTrack? = null
    private var format: PcmFormat? = null

    /** Writes all of [data], waiting while the track's buffer is full. */
    fun write(data: ByteBuffer, format: PcmFormat) {
        val track = trackFor(format)
        while (data.hasRemaining()) {
            val written = track.write(data, data.remaining(), AudioTrack.WRITE_BLOCKING)
            if (written < 0) throw IOException("audio output error $written")
            if (written == 0) break
        }
    }

    private fun trackFor(format: PcmFormat): AudioTrack {
        track?.let { if (format == this.format) return it }
        close()
        val channelMask = when (format.channels) {
            1 -> AudioFormat.CHANNEL_OUT_MONO
            2 -> AudioFormat.CHANNEL_OUT_STEREO
            else -> throw IOException("cannot play ${format.channels}-channel audio")
        }
        val minBuffer = AudioTrack.getMinBufferSize(format.rate, channelMask, format.encoding)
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
                    .setEncoding(format.encoding)
                    .setSampleRate(format.rate)
                    .setChannelMask(channelMask)
                    .build(),
            )
            .setBufferSizeInBytes(maxOf(minBuffer * 2, format.bytesFor(TRACK_BUFFER_MS)))
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()
        track.play()
        this.track = track
        this.format = format
        return track
    }

    override fun close() {
        track?.let { track ->
            runCatching { track.pause() }
            runCatching { track.flush() }
            track.release()
        }
        track = null
        format = null
    }

    private companion object {
        /** Size of the AudioTrack buffer, which absorbs network jitter. */
        const val TRACK_BUFFER_MS = 80
    }
}

/** Turns packets of one stream into sound. */
sealed interface AudioDecoder : AutoCloseable {
    /** Shown to the user, for example "hardware decoder". */
    val description: String?

    fun decode(packet: ByteArray, output: AudioOutput)

    companion object {
        /** Opens a decoder for [header]'s codec, trying [support]'s decoders in order. */
        fun open(header: StreamHeader, support: SupportedCodec?): AudioDecoder =
            if (header.codec == Codec.PCM) {
                PcmPassthrough(PcmFormat(header.rate, header.channels))
            } else {
                MediaCodecDecoder.open(header, support?.decoders.orEmpty())
            }
    }
}

/** The named [decoders] for [codec] failed; another decoder or codec may work. */
class DecoderFailedException(
    val codec: Codec,
    val decoders: List<String>,
    message: String,
    cause: Throwable? = null,
) : Exception("${codec.label} decoder failed: $message", cause)

private class PcmPassthrough(private val format: PcmFormat) : AudioDecoder {
    override val description: String? = null

    override fun decode(packet: ByteArray, output: AudioOutput) = output.write(ByteBuffer.wrap(packet), format)

    override fun close() {}
}

/** Decodes with a MediaCodec component, synchronously on the calling thread. */
private class MediaCodecDecoder(
    private val codec: Codec,
    private val mediaCodec: MediaCodec,
    component: DecoderComponent,
    private val packetDurationUs: Long,
) : AudioDecoder {
    override val description = if (component.hardware) "hardware decoder" else "software decoder"
    private val name = component.name

    private val info = MediaCodec.BufferInfo()
    private var outputFormat: PcmFormat? = null
    private var presentationUs = 0L

    override fun decode(packet: ByteArray, output: AudioOutput) {
        queue(packet, output)
        drain(output, FIRST_OUTPUT_WAIT_US)
    }

    private fun queue(packet: ByteArray, output: AudioOutput) {
        val deadline = SystemClock.elapsedRealtime() + INPUT_DEADLINE_MS
        while (true) {
            val index = call { mediaCodec.dequeueInputBuffer(INPUT_WAIT_US) }
            if (index >= 0) {
                val buffer = call { mediaCodec.getInputBuffer(index) } ?: fail("no input buffer")
                if (packet.size > buffer.capacity()) fail("a ${packet.size}-byte packet doesn't fit its input buffer")
                // Called through Buffer: the ByteBuffer-returning overloads of
                // clear(), limit() and position() don't exist on older Android.
                (buffer as Buffer).clear()
                buffer.put(packet)
                call { mediaCodec.queueInputBuffer(index, 0, packet.size, presentationUs, 0) }
                presentationUs += packetDurationUs
                return
            }
            // Every input buffer is in use: play what's decoded to free some.
            drain(output, 0)
            if (SystemClock.elapsedRealtime() > deadline) fail("it stopped taking input")
        }
    }

    /** Plays every decoded buffer, waiting up to [firstWaitUs] for the first. */
    private fun drain(output: AudioOutput, firstWaitUs: Long) {
        var waitUs = firstWaitUs
        while (true) {
            val index = call { mediaCodec.dequeueOutputBuffer(info, waitUs) }
            waitUs = 0
            when {
                index >= 0 -> try {
                    if (info.size > 0) {
                        val buffer = call { mediaCodec.getOutputBuffer(index) } ?: fail("no output buffer")
                        (buffer as Buffer).limit(info.offset + info.size).position(info.offset)
                        val format = outputFormat ?: PcmFormat.of(call { mediaCodec.outputFormat }).also { outputFormat = it }
                        output.write(buffer, format)
                    }
                } finally {
                    call { mediaCodec.releaseOutputBuffer(index, false) }
                }
                index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> outputFormat = PcmFormat.of(call { mediaCodec.outputFormat })
                index == MediaCodec.INFO_TRY_AGAIN_LATER -> return
            }
        }
    }

    /** Runs a MediaCodec call, turning its failures into [DecoderFailedException]. */
    private inline fun <T> call(block: () -> T): T = try {
        block()
    } catch (e: IllegalStateException) {
        throw DecoderFailedException(codec, listOf(name), e.message ?: e.javaClass.simpleName, e)
    }

    private fun fail(message: String): Nothing = throw DecoderFailedException(codec, listOf(name), message)

    override fun close() {
        runCatching { mediaCodec.stop() }
        mediaCodec.release()
    }

    companion object {
        /** How long to wait for a packet's audio before reading the next packet. */
        private const val FIRST_OUTPUT_WAIT_US = 10_000L
        private const val INPUT_WAIT_US = 10_000L
        private const val INPUT_DEADLINE_MS = 1_000L
        private const val MAX_INPUT_BYTES = 32 * 1024
        private const val OPUS_SEEK_PRE_ROLL_NS = 80_000_000L

        fun open(header: StreamHeader, decoders: List<DecoderComponent>): AudioDecoder {
            // Only a misbehaving server picks a codec the hello didn't offer.
            if (decoders.isEmpty()) throw ProtocolException("the server chose ${header.codec.label}, which this phone can't decode")
            val errors = mutableListOf<String>()
            for (decoder in decoders) {
                val mediaCodec = try {
                    MediaCodec.createByCodecName(decoder.name)
                } catch (e: Exception) {
                    errors += "${decoder.name}: ${e.message}"
                    continue
                }
                try {
                    mediaCodec.configure(mediaFormat(header), null, null, 0)
                    mediaCodec.start()
                    Log.i(TAG, "Decoding ${header.describe()} with ${decoder.name} (hardware: ${decoder.hardware})")
                    return MediaCodecDecoder(header.codec, mediaCodec, decoder, header.packetDurationUs)
                } catch (e: Exception) {
                    mediaCodec.release()
                    errors += "${decoder.name}: ${e.message}"
                }
            }
            throw DecoderFailedException(header.codec, decoders.map { it.name }, "none would start (${errors.joinToString("; ")})")
        }

        private fun mediaFormat(header: StreamHeader): MediaFormat {
            val mime = checkNotNull(header.codec.mime)
            // Opus decoders always run at 48 kHz, whatever the rate of the source.
            val rate = if (header.codec == Codec.OPUS) 48_000 else header.rate
            val format = MediaFormat.createAudioFormat(mime, rate, header.channels)
            format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, MAX_INPUT_BYTES)
            when (header.codec) {
                // The identification header, then the decoder delay and seek pre-roll in nanoseconds.
                Codec.OPUS -> {
                    format.setByteBuffer("csd-0", ByteBuffer.wrap(header.setup))
                    format.setByteBuffer("csd-1", nanos(Protocol.opusPreSkipNanos(header.setup)))
                    format.setByteBuffer("csd-2", nanos(OPUS_SEEK_PRE_ROLL_NS))
                }
                // "fLaC" and the STREAMINFO block.
                Codec.FLAC -> format.setByteBuffer("csd-0", ByteBuffer.wrap(header.setup))
                Codec.MP3, Codec.PCM -> {}
            }
            return format
        }

        private fun nanos(value: Long): ByteBuffer =
            ByteBuffer.wrap(ByteBuffer.allocate(Long.SIZE_BYTES).order(ByteOrder.nativeOrder()).putLong(value).array())
    }
}
