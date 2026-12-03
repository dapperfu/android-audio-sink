package dev.audiosink

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaFormat
import android.media.MediaRecorder
import android.os.SystemClock
import android.util.Log
import java.io.IOException
import java.net.ProtocolException
import java.nio.Buffer

private const val TAG = "AudioSink"

/**
 * The phone's microphone as 16-bit PCM, recording from construction until
 * [close]. The caller must hold the RECORD_AUDIO permission and be in the
 * foreground; in the background Android hands out silence.
 *
 * It records the voice-call source, which applies the phone's echo
 * cancellation and noise suppression. That keeps the PC's own sound, playing
 * from the phone's speaker, out of the microphone.
 */
@SuppressLint("MissingPermission") // MainActivity only starts recording once it has the permission.
class AudioInput(val rate: Int, val channels: Int) : AutoCloseable {
    private val frameBytes = 2 * channels
    private val record: AudioRecord

    init {
        val channelMask = if (channels == 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
        val minBuffer = AudioRecord.getMinBufferSize(rate, channelMask, AudioFormat.ENCODING_PCM_16BIT)
        if (minBuffer <= 0) throw IOException("the microphone can't record at $rate Hz")
        record = AudioRecord(
            MediaRecorder.AudioSource.VOICE_COMMUNICATION,
            rate,
            channelMask,
            AudioFormat.ENCODING_PCM_16BIT,
            maxOf(minBuffer * 2, bytesFor(BUFFER_MS)),
        )
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            record.release()
            throw IOException("could not open the microphone")
        }
        record.startRecording()
        if (record.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
            record.release()
            throw IOException("the microphone is in use by another app")
        }
    }

    fun bytesFor(ms: Int): Int = rate * ms / 1000 * frameBytes

    /** Waits until [buffer] is full of audio. */
    fun read(buffer: ByteArray) {
        var offset = 0
        while (offset < buffer.size) {
            val read = record.read(buffer, offset, buffer.size - offset)
            if (read <= 0) throw IOException("microphone error $read")
            offset += read
        }
    }

    override fun close() {
        runCatching { record.stop() }
        record.release()
    }

    companion object {
        const val CHANNELS = 1

        /** Rates to record at, best first: the PC's microphone input runs at 48 kHz, as does Opus. */
        private val RATES = intArrayOf(48_000, 44_100, 16_000)

        /** Audio the recorder holds while the network is slow; beyond it, the oldest is lost. */
        private const val BUFFER_MS = 100

        /** The first rate in [RATES] this phone records at. */
        fun bestRate(): Int = RATES.firstOrNull {
            AudioRecord.getMinBufferSize(it, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT) > 0
        } ?: throw IOException("the microphone can't record at a usable rate")
    }
}

/** Turns microphone audio into the packets the server asked for. */
sealed interface AudioEncoder : AutoCloseable {
    /** Shown to the user, for example "Opus 64 kbit/s". */
    val description: String

    /** Encodes [pcm], whole frames of 16-bit audio, and passes each packet finished so far to [send]. */
    fun encode(pcm: ByteArray, send: (ByteArray) -> Unit)

    companion object {
        /** Opens an encoder for [reply]'s codec, trying [encoders] in order. */
        fun open(reply: MicReply, rate: Int, channels: Int, encoders: List<String>): AudioEncoder = when (reply.codec) {
            Codec.PCM -> PcmEncoder(rate, channels)
            Codec.OPUS -> MediaCodecEncoder.open(reply.codec, rate, channels, reply.bitrate, encoders)
            Codec.MP3, Codec.FLAC -> throw ProtocolException("the server asked for the microphone in ${reply.codec.label}")
        }
    }
}

/** The named [encoders] for [codec] failed; another encoder or PCM may work. */
class EncoderFailedException(
    val codec: Codec,
    val encoders: List<String>,
    message: String,
    cause: Throwable? = null,
) : Exception("${codec.label} encoder failed: $message", cause)

private class PcmEncoder(rate: Int, channels: Int) : AudioEncoder {
    override val description = "PCM ${rate * channels * 16 / 1000} kbit/s"

    override fun encode(pcm: ByteArray, send: (ByteArray) -> Unit) = send(pcm.copyOf())

    override fun close() {}
}

/** Encodes with a MediaCodec component, synchronously on the calling thread. */
private class MediaCodecEncoder(
    private val codec: Codec,
    private val mediaCodec: MediaCodec,
    private val name: String,
    private val rate: Int,
    channels: Int,
    bitrate: Int,
) : AudioEncoder {
    override val description = "${codec.label} ${bitrate / 1000} kbit/s"
    private val frameBytes = 2 * channels
    private val info = MediaCodec.BufferInfo()
    private var framesQueued = 0L

    override fun encode(pcm: ByteArray, send: (ByteArray) -> Unit) {
        val deadline = SystemClock.elapsedRealtime() + INPUT_DEADLINE_MS
        var offset = 0
        while (offset < pcm.size) {
            val index = call { mediaCodec.dequeueInputBuffer(INPUT_WAIT_US) }
            if (index < 0) {
                // Every input buffer is in use: send what's encoded to free some.
                drain(send)
                if (SystemClock.elapsedRealtime() > deadline) fail("it stopped taking input")
                continue
            }
            val buffer = call { mediaCodec.getInputBuffer(index) } ?: fail("no input buffer")
            // Called through Buffer: the ByteBuffer-returning overloads don't exist on older Android.
            (buffer as Buffer).clear()
            val length = minOf(buffer.remaining(), pcm.size - offset) / frameBytes * frameBytes
            if (length == 0) fail("its input buffers are smaller than one frame")
            buffer.put(pcm, offset, length)
            val presentationUs = framesQueued * 1_000_000L / rate
            call { mediaCodec.queueInputBuffer(index, 0, length, presentationUs, 0) }
            framesQueued += length / frameBytes
            offset += length
        }
        drain(send)
    }

    /** Sends every packet the encoder has finished, without waiting for more. */
    private fun drain(send: (ByteArray) -> Unit) {
        while (true) {
            val index = call { mediaCodec.dequeueOutputBuffer(info, 0) }
            when {
                index >= 0 -> try {
                    // The first output is the codec's setup (OpusHead), which the server doesn't need.
                    if (info.size > 0 && info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) {
                        val buffer = call { mediaCodec.getOutputBuffer(index) } ?: fail("no output buffer")
                        (buffer as Buffer).limit(info.offset + info.size).position(info.offset)
                        send(ByteArray(info.size).also { buffer.get(it) })
                    }
                } finally {
                    call { mediaCodec.releaseOutputBuffer(index, false) }
                }
                index == MediaCodec.INFO_TRY_AGAIN_LATER -> return
            }
        }
    }

    /** Runs a MediaCodec call, turning its failures into [EncoderFailedException]. */
    private inline fun <T> call(block: () -> T): T = try {
        block()
    } catch (e: IllegalStateException) {
        throw EncoderFailedException(codec, listOf(name), e.message ?: e.javaClass.simpleName, e)
    }

    private fun fail(message: String): Nothing = throw EncoderFailedException(codec, listOf(name), message)

    override fun close() {
        runCatching { mediaCodec.stop() }
        mediaCodec.release()
    }

    companion object {
        private const val INPUT_WAIT_US = 10_000L
        private const val INPUT_DEADLINE_MS = 1_000L

        fun open(codec: Codec, rate: Int, channels: Int, bitrate: Int, encoders: List<String>): AudioEncoder {
            // Only a misbehaving server picks a codec the hello didn't offer.
            if (encoders.isEmpty()) throw ProtocolException("the server asked for ${codec.label}, which this phone can't encode")
            val errors = mutableListOf<String>()
            for (name in encoders) {
                val mediaCodec = try {
                    MediaCodec.createByCodecName(name)
                } catch (e: Exception) {
                    errors += "$name: ${e.message}"
                    continue
                }
                try {
                    val format = MediaFormat.createAudioFormat(checkNotNull(codec.mime), rate, channels)
                    format.setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
                    mediaCodec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    mediaCodec.start()
                    Log.i(TAG, "Encoding the microphone as ${codec.label} ${bitrate / 1000} kbit/s with $name")
                    return MediaCodecEncoder(codec, mediaCodec, name, rate, channels, bitrate)
                } catch (e: Exception) {
                    mediaCodec.release()
                    errors += "$name: ${e.message}"
                }
            }
            throw EncoderFailedException(codec, encoders, "none would start (${errors.joinToString("; ")})")
        }
    }
}
