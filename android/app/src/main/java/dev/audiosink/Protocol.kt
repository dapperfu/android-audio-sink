package dev.audiosink

import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.net.ProtocolException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.ceil

/**
 * The wire format shared with the server; server/src/net.rs documents it in
 * full. The phone sends a hello listing the codecs it can decode, the server
 * answers with a header naming the codec it chose, then sends packets.
 *
 * A server that predates codecs ignores the hello and sends a version 1
 * header followed by raw PCM, which this app still plays.
 *
 * The microphone goes the other way, on a connection of its own: see
 * [micHello] and server/src/mic.rs.
 */
object Protocol {
    private val MAGIC = "AASK".toByteArray(Charsets.US_ASCII)
    const val VERSION = 2
    const val LEGACY_VERSION = 1
    private const val HELLO_BYTES = 8
    private const val HEADER_START_BYTES = 16
    private const val HEADER_REST_BYTES = 12
    private const val REFUSED = 255
    private const val MAX_SETUP_BYTES = 4096
    const val MAX_PACKET_BYTES = 1 shl 20

    /** Packet size used for a version 1 server's raw PCM. */
    const val LEGACY_BLOCK_MS = 10

    data class Offer(val codec: Codec, val hardware: Boolean)

    fun hello(offers: List<Offer>): ByteArray {
        val hello = ByteBuffer.allocate(HELLO_BYTES + 2 * offers.size).order(ByteOrder.LITTLE_ENDIAN)
        hello.put(MAGIC).putShort(VERSION.toShort()).put(offers.size.toByte()).put(0)
        for (offer in offers) {
            hello.put(offer.codec.wireId.toByte()).put(if (offer.hardware) 1 else 0)
        }
        return hello.array()
    }

    /** Reads the server's header; throws [ServerRefusedException] when the server turns the phone away. */
    fun readHeader(input: DataInputStream): StreamHeader {
        val start = ByteBuffer.wrap(ByteArray(HEADER_START_BYTES).also { input.readFully(it) })
            .order(ByteOrder.LITTLE_ENDIAN)
        val magic = ByteArray(MAGIC.size).also { start.get(it) }
        if (!magic.contentEquals(MAGIC)) throw ProtocolException("not an Android Audio Sink server")
        val version = start.short.toInt() and 0xFFFF
        val channels = start.short.toInt() and 0xFFFF
        val rate = start.int
        val bits = start.short.toInt() and 0xFFFF
        val codecId = start.get().toInt() and 0xFF

        if (version == LEGACY_VERSION) {
            checkFormat(rate, channels, bits)
            return StreamHeader(
                version = version,
                rate = rate,
                channels = channels,
                codec = Codec.PCM,
                frameSamples = rate * LEGACY_BLOCK_MS / 1000,
                bitrate = rate * channels * 16,
                setup = ByteArray(0),
            )
        }
        if (version != VERSION) throw ProtocolException("unsupported protocol version $version")

        val rest = ByteBuffer.wrap(ByteArray(HEADER_REST_BYTES).also { input.readFully(it) })
            .order(ByteOrder.LITTLE_ENDIAN)
        val frameSamples = rest.int
        val bitrate = rest.int
        val setupBytes = rest.short.toInt() and 0xFFFF
        if (setupBytes > MAX_SETUP_BYTES) throw ProtocolException("decoder setup of $setupBytes bytes is too large")
        val setup = ByteArray(setupBytes).also { input.readFully(it) }

        if (codecId == REFUSED) throw ServerRefusedException(String(setup, Charsets.UTF_8))
        checkFormat(rate, channels, bits)
        val codec = Codec.fromWireId(codecId)
            ?: throw ProtocolException("the server chose codec $codecId, which this app doesn't know")
        if (frameSamples !in 1..rate) throw ProtocolException("unsupported packet size of $frameSamples samples")
        return StreamHeader(version, rate, channels, codec, frameSamples, bitrate, setup)
    }

    private fun checkFormat(rate: Int, channels: Int, bits: Int) {
        if (bits != 16 || channels !in 1..2 || rate !in 8_000..192_000) {
            throw ProtocolException("unsupported audio format: $rate Hz, $channels ch, $bits bit")
        }
    }

    /** The decoder delay in an Opus identification header, in nanoseconds. Pre-skip counts 48 kHz samples. */
    fun opusPreSkipNanos(opusHead: ByteArray): Long {
        if (opusHead.size < 19 || !opusHead.copyOf(8).contentEquals("OpusHead".toByteArray(Charsets.US_ASCII))) {
            throw ProtocolException("bad Opus header")
        }
        val preSkip = (opusHead[10].toInt() and 0xFF) or ((opusHead[11].toInt() and 0xFF) shl 8)
        return preSkip * 1_000_000_000L / 48_000
    }

    private val MIC_MAGIC = "AASM".toByteArray(Charsets.US_ASCII)
    const val MIC_VERSION = 1
    private const val MIC_HELLO_BYTES = 12
    private const val MIC_REPLY_BYTES = 16

    /** Offers the microphone at [rate] Hz with [channels], in any of [codecs], the phone's preference first. */
    fun micHello(rate: Int, channels: Int, codecs: List<Codec>): ByteArray {
        val hello = ByteBuffer.allocate(MIC_HELLO_BYTES + codecs.size).order(ByteOrder.LITTLE_ENDIAN)
        hello.put(MIC_MAGIC).putShort(MIC_VERSION.toShort()).put(channels.toByte()).put(codecs.size.toByte())
        hello.putInt(rate)
        for (codec in codecs) hello.put(codec.wireId.toByte())
        return hello.array()
    }

    /**
     * Reads the server's answer to [micHello]. Throws [ServerRefusedException]
     * when the server turns the microphone away, and [MicUnsupportedException]
     * when it closes the connection without answering, as servers from before
     * microphones do.
     */
    fun readMicReply(input: DataInputStream): MicReply {
        val bytes = ByteArray(MIC_REPLY_BYTES)
        try {
            input.readFully(bytes)
        } catch (_: EOFException) {
            throw MicUnsupportedException()
        }
        val reply = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        val magic = ByteArray(MIC_MAGIC.size).also { reply.get(it) }
        if (!magic.contentEquals(MIC_MAGIC)) throw ProtocolException("not an Android Audio Sink server")
        val version = reply.short.toInt() and 0xFFFF
        if (version != MIC_VERSION) throw ProtocolException("unsupported microphone protocol version $version")
        val codecId = reply.get().toInt() and 0xFF
        reply.get()
        val bitrate = reply.int
        val reasonBytes = reply.short.toInt() and 0xFFFF
        if (reasonBytes > MAX_SETUP_BYTES) throw ProtocolException("a reason of $reasonBytes bytes is too long")
        val reason = String(ByteArray(reasonBytes).also { input.readFully(it) }, Charsets.UTF_8)

        if (codecId == REFUSED) throw ServerRefusedException(reason)
        val codec = Codec.fromWireId(codecId)
            ?: throw ProtocolException("the server asked for codec $codecId, which this app doesn't know")
        return MicReply(codec, bitrate)
    }

    /** A packet as it goes on the wire: its 4-byte little-endian length, then the bytes. */
    fun frame(packet: ByteArray): ByteArray =
        ByteBuffer.allocate(Int.SIZE_BYTES + packet.size).order(ByteOrder.LITTLE_ENDIAN)
            .putInt(packet.size).put(packet).array()
}

/** How the server wants the microphone: in [codec], encoded at [bitrate] bits/s (0 for PCM). */
class MicReply(val codec: Codec, val bitrate: Int)

/** The server closed the microphone connection without answering, as servers from before microphones do. */
class MicUnsupportedException : IOException("the server doesn't take a microphone; update it")

/** The server answered but won't stream to this phone, for [message]. */
class ServerRefusedException(reason: String) : IOException(reason)

class StreamHeader(
    val version: Int,
    val rate: Int,
    val channels: Int,
    val codec: Codec,
    /** Samples per channel in each packet. */
    val frameSamples: Int,
    /** Nominal bits per second, or 0 when it follows the audio. */
    val bitrate: Int,
    /** Data the decoder needs before the first packet. */
    val setup: ByteArray,
) {
    val packetDurationUs: Long get() = frameSamples * 1_000_000L / rate

    /** The number of packets that hold at least [ms] of audio; at least 1. */
    fun packetsFor(ms: Int): Int = maxOf(1, ceil(ms * rate / (1000.0 * frameSamples)).toInt())

    /** For example "Opus 128 kbit/s" or "FLAC lossless". */
    fun describe(): String =
        if (bitrate == 0) "${codec.label} lossless" else "${codec.label} ${bitrate / 1000} kbit/s"
}

/** Reads the packets that follow the header. */
sealed class PacketReader(protected val input: DataInputStream) {
    /** Waits for the next packet. */
    abstract fun read(): ByteArray

    /** The next packet if it has started to arrive, or null without waiting. */
    abstract fun readIfArrived(): ByteArray?

    /** Version 2: each packet is a 4-byte little-endian length and the bytes. */
    class Framed(input: DataInputStream) : PacketReader(input) {
        override fun read(): ByteArray {
            val length = Integer.reverseBytes(input.readInt())
            if (length !in 1..Protocol.MAX_PACKET_BYTES) throw ProtocolException("bad packet length $length")
            return ByteArray(length).also { input.readFully(it) }
        }

        override fun readIfArrived(): ByteArray? = if (input.available() >= Int.SIZE_BYTES) read() else null
    }

    /** Version 1: raw PCM, cut into blocks of [blockBytes]. */
    class RawPcm(input: DataInputStream, private val blockBytes: Int) : PacketReader(input) {
        override fun read(): ByteArray = ByteArray(blockBytes).also { input.readFully(it) }

        override fun readIfArrived(): ByteArray? = if (input.available() >= blockBytes) read() else null
    }

    companion object {
        fun forStream(input: DataInputStream, header: StreamHeader): PacketReader =
            if (header.version == Protocol.LEGACY_VERSION) {
                RawPcm(input, header.frameSamples * header.channels * 2)
            } else {
                Framed(input)
            }
    }
}
