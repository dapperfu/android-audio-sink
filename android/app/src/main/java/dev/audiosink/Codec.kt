package dev.audiosink

import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.os.Build

/**
 * The codecs the server can stream in, with their numbers in the protocol
 * (see server/src/net.rs). PCM needs no decoder.
 */
enum class Codec(val wireId: Int, val label: String, val mime: String?) {
    OPUS(1, "Opus", "audio/opus"),
    MP3(2, "MP3", "audio/mpeg"),
    FLAC(3, "FLAC", "audio/flac"),
    PCM(0, "PCM", null),
    ;

    companion object {
        fun fromWireId(id: Int): Codec? = entries.firstOrNull { it.wireId == id }
    }
}

/** One decoder component on this phone, by its MediaCodec name. */
data class DecoderComponent(val name: String, val hardware: Boolean)

/** A codec this phone can decode, with its decoders, preferred one first. */
data class SupportedCodec(val codec: Codec, val decoders: List<DecoderComponent>) {
    /** Whether the preferred decoder runs in hardware. */
    val hardware get() = decoders.firstOrNull()?.hardware == true

    /** This codec without the [failed] decoders, or null if none is left. PCM needs none. */
    fun without(failed: Set<String>): SupportedCodec? {
        val left = decoders.filter { it.name !in failed }
        return if (codec != Codec.PCM && left.isEmpty()) null else copy(decoders = left)
    }
}

object CodecSupport {
    /**
     * The codecs this phone can decode, in [Codec] order, each with hardware
     * decoders ahead of software ones. PCM is always included.
     *
     * "Hardware" is the platform's own label ([MediaCodecInfo.isHardwareAccelerated],
     * Android 10 and later), which Google's software decoders never carry.
     */
    fun probe(): List<SupportedCodec> {
        val decoders = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            .filter { !it.isEncoder && !isAlias(it) }
        return Codec.entries.mapNotNull { codec ->
            val mime = codec.mime ?: return@mapNotNull SupportedCodec(codec, emptyList())
            val components = decoders
                .filter { info -> info.supportedTypes.any { it.equals(mime, ignoreCase = true) } }
                .map { DecoderComponent(it.name, isHardware(it)) }
                .sortedByDescending { it.hardware }
            if (components.isEmpty()) null else SupportedCodec(codec, components)
        }
    }

    /**
     * The names of this phone's encoders for [codec], hardware ones first,
     * for sending the microphone. Android has an Opus encoder from Android
     * 10. PCM needs none.
     */
    fun encoders(codec: Codec): List<String> {
        val mime = codec.mime ?: return emptyList()
        return MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            .filter { info -> info.isEncoder && !isAlias(info) && info.supportedTypes.any { it.equals(mime, ignoreCase = true) } }
            .sortedByDescending { isHardware(it) }
            .map { it.name }
    }

    private fun isHardware(info: MediaCodecInfo) =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && info.isHardwareAccelerated

    /** Old OMX names that point at the same decoder as a Codec2 one. */
    private fun isAlias(info: MediaCodecInfo) =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && info.isAlias
}
