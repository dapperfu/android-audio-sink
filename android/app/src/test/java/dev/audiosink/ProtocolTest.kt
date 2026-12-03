package dev.audiosink

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.DataInputStream
import java.net.ProtocolException
import java.nio.ByteBuffer
import java.nio.ByteOrder

class ProtocolTest {
    private fun stream(vararg parts: ByteArray) =
        DataInputStream(ByteArrayInputStream(parts.fold(ByteArray(0)) { all, part -> all + part }))

    /** A header as server/src/net.rs writes it. */
    private fun header(version: Int, codecId: Int, frameSamples: Int = 0, bitrate: Int = 0, setup: ByteArray = ByteArray(0)): ByteArray {
        val size = if (version == 1) 16 else 28 + setup.size
        val header = ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN)
        header.put("AASK".toByteArray()).putShort(version.toShort()).putShort(2).putInt(48_000).putShort(16)
        header.put(if (version == 1) 0 else codecId.toByte()).put(0)
        if (version != 1) {
            header.putInt(frameSamples).putInt(bitrate).putShort(setup.size.toShort()).putShort(0).put(setup)
        }
        return header.array()
    }

    private fun opusHead(preSkip: Int) = ByteBuffer.allocate(19).order(ByteOrder.LITTLE_ENDIAN)
        .put("OpusHead".toByteArray()).put(1).put(2).putShort(preSkip.toShort()).putInt(48_000).putShort(0).put(0)
        .array()

    @Test
    fun helloListsCodecsWithHardwareFlags() {
        val hello = Protocol.hello(listOf(Protocol.Offer(Codec.OPUS, true), Protocol.Offer(Codec.PCM, false)))
        val expected = "AASK".toByteArray() + byteArrayOf(2, 0, 2, 0, 1, 1, 0, 0)
        assertArrayEquals(expected, hello)
    }

    @Test
    fun readsAnOpusHeader() {
        val head = opusHead(312)
        val parsed = Protocol.readHeader(stream(header(2, 1, 960, 128_000, head)))
        assertEquals(Codec.OPUS, parsed.codec)
        assertEquals(48_000, parsed.rate)
        assertEquals(2, parsed.channels)
        assertEquals(960, parsed.frameSamples)
        assertEquals(20_000L, parsed.packetDurationUs)
        assertArrayEquals(head, parsed.setup)
        assertEquals("Opus 128 kbit/s", parsed.describe())
    }

    @Test
    fun aVersionOneServerSendsRawPcm() {
        val input = stream(header(1, 0), ByteArray(1920 * 2))
        val parsed = Protocol.readHeader(input)
        assertEquals(Codec.PCM, parsed.codec)
        assertEquals(480, parsed.frameSamples)
        val reader = PacketReader.forStream(input, parsed)
        assertEquals(1920, reader.read().size)
        assertEquals(1920, reader.readIfArrived()?.size)
        assertNull(reader.readIfArrived())
    }

    @Test
    fun refusalCarriesTheServersReason() {
        val error = assertThrows(ServerRefusedException::class.java) {
            Protocol.readHeader(stream(header(2, 255, setup = "no codec".toByteArray())))
        }
        assertEquals("no codec", error.message)
    }

    @Test
    fun rejectsOtherServersAndUnknownCodecs() {
        assertThrows(ProtocolException::class.java) {
            Protocol.readHeader(stream("HTTP/1.1 400 Bad".toByteArray()))
        }
        assertThrows(ProtocolException::class.java) {
            Protocol.readHeader(stream(header(2, 9, 960, 0)))
        }
    }

    @Test
    fun framedPacketsAreLengthPrefixed() {
        val input = stream(byteArrayOf(3, 0, 0, 0, 7, 8, 9), byteArrayOf(1, 0, 0, 0, 5), byteArrayOf(0, 0))
        val reader = PacketReader.Framed(input)
        assertArrayEquals(byteArrayOf(7, 8, 9), reader.read())
        assertArrayEquals(byteArrayOf(5), reader.readIfArrived())
        // Two bytes are not yet a length.
        assertNull(reader.readIfArrived())
    }

    @Test
    fun rejectsAnAbsurdPacketLength() {
        val reader = PacketReader.Framed(stream(byteArrayOf(0, 0, 0, 0x7F)))
        assertThrows(ProtocolException::class.java) { reader.read() }
    }

    @Test
    fun opusPreSkipBecomesNanoseconds() {
        assertEquals(6_500_000L, Protocol.opusPreSkipNanos(opusHead(312)))
    }

    /** A microphone reply as server/src/mic.rs writes it. */
    private fun micReply(codecId: Int, bitrate: Int, reason: String = ""): ByteArray {
        val reasonBytes = reason.toByteArray()
        return ByteBuffer.allocate(16 + reasonBytes.size).order(ByteOrder.LITTLE_ENDIAN)
            .put("AASM".toByteArray()).putShort(1).put(codecId.toByte()).put(0)
            .putInt(bitrate).putShort(reasonBytes.size.toShort()).putShort(0).put(reasonBytes)
            .array()
    }

    @Test
    fun micHelloGivesTheFormatAndCodecs() {
        val hello = Protocol.micHello(48_000, 1, listOf(Codec.OPUS, Codec.PCM))
        val expected = "AASM".toByteArray() + byteArrayOf(1, 0, 1, 2, 0x80.toByte(), 0xBB.toByte(), 0, 0, 1, 0)
        assertArrayEquals(expected, hello)
    }

    @Test
    fun readsAMicReply() {
        val reply = Protocol.readMicReply(stream(micReply(1, 64_000)))
        assertEquals(Codec.OPUS, reply.codec)
        assertEquals(64_000, reply.bitrate)
    }

    @Test
    fun micRefusalCarriesTheServersReason() {
        val error = assertThrows(ServerRefusedException::class.java) {
            Protocol.readMicReply(stream(micReply(255, 0, "busy")))
        }
        assertEquals("busy", error.message)
    }

    @Test
    fun anOldServerHangsUpOnTheMicrophone() {
        assertThrows(MicUnsupportedException::class.java) { Protocol.readMicReply(stream()) }
        assertThrows(ProtocolException::class.java) {
            Protocol.readMicReply(stream(header(2, 1, 960, 128_000, opusHead(312))))
        }
    }

    @Test
    fun micPacketsAreLengthPrefixed() {
        assertArrayEquals(byteArrayOf(3, 0, 0, 0, 7, 8, 9), Protocol.frame(byteArrayOf(7, 8, 9)))
    }

    @Test
    fun backlogLimitsAreCountedInPackets() {
        val opus = Protocol.readHeader(stream(header(2, 1, 960, 128_000, opusHead(312))))
        assertEquals(10, opus.packetsFor(200))
        assertEquals(2, opus.packetsFor(40))
        val mp3 = Protocol.readHeader(stream(header(2, 2, 1152, 192_000)))
        assertEquals(9, mp3.packetsFor(200))
        assertEquals(1, mp3.packetsFor(1))
    }
}
