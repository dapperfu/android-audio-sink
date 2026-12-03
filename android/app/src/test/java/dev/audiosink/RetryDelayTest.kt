package dev.audiosink

import dev.audiosink.StreamPlayer.Companion.retryDelayMs
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class RetryDelayTest {
    @Test
    fun doublesFromTwoSecondsUpToTheDefaultLimit() {
        val delays = (1..7).map { retryDelayMs(it, StreamPlayer.DEFAULT_MAX_RETRY_DELAY_MS) }
        assertEquals(listOf(2_000L, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000), delays)
    }

    @Test
    fun longestLimitIsReachedAfterNineFailures() {
        val delays = (1..10).map { retryDelayMs(it, 300_000) / 1000 }
        assertEquals(listOf(2L, 4, 8, 16, 32, 64, 128, 256, 300, 300), delays)
    }

    @Test
    fun hoursOfFailuresStayAtTheLimit() {
        assertEquals(300_000L, retryDelayMs(Int.MAX_VALUE, 300_000))
    }

    @Test
    fun everyChoiceIsAtLeastTheFirstDelay() {
        assertTrue(StreamPlayer.MAX_RETRY_DELAY_CHOICES_MS.all { it >= retryDelayMs(1, Long.MAX_VALUE) })
        assertTrue(StreamPlayer.DEFAULT_MAX_RETRY_DELAY_MS in StreamPlayer.MAX_RETRY_DELAY_CHOICES_MS)
    }
}
