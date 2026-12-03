package dev.audiosink

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CodecTest {
    private val opus = SupportedCodec(
        Codec.OPUS,
        listOf(DecoderComponent("c2.vendor.opus.decoder", true), DecoderComponent("c2.android.opus.decoder", false)),
    )

    @Test
    fun wireIdsMatchTheServer() {
        assertEquals(listOf(1, 2, 3, 0), Codec.entries.map { it.wireId })
        Codec.entries.forEach { assertEquals(it, Codec.fromWireId(it.wireId)) }
        assertNull(Codec.fromWireId(255))
    }

    @Test
    fun aFailedHardwareDecoderFallsBackToSoftware() {
        assertTrue(opus.hardware)
        val left = opus.without(setOf("c2.vendor.opus.decoder"))!!
        assertEquals(listOf("c2.android.opus.decoder"), left.decoders.map { it.name })
        assertFalse(left.hardware)
    }

    @Test
    fun aCodecWithNoDecoderLeftIsDropped() {
        assertNull(opus.without(setOf("c2.vendor.opus.decoder", "c2.android.opus.decoder")))
    }

    @Test
    fun pcmNeedsNoDecoder() {
        assertEquals(Codec.PCM, SupportedCodec(Codec.PCM, emptyList()).without(setOf("anything"))?.codec)
    }
}
