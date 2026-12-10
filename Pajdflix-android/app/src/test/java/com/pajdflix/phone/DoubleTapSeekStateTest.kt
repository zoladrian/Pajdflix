package com.pajdflix.phone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DoubleTapSeekStateTest {
    @Test
    fun repeatedTapsAccumulateTenSecondsAtATime() {
        val state = DoubleTapSeekState()
        assertEquals(10_000L to 10, state.seek(true, 1_000, 0, 120_000))
        assertEquals(20_000L to 20, state.seek(true, 1_200, 10_000, 120_000))
        assertEquals(30_000L to 30, state.seek(true, 1_400, 20_000, 120_000))
    }

    @Test
    fun directionOrTimeoutStartsFreshSequence() {
        val state = DoubleTapSeekState()
        state.seek(true, 1_000, 20_000, 120_000)
        assertEquals(20_000L to 10, state.seek(false, 1_100, 30_000, 120_000))
        assertEquals(30_000L to 10, state.seek(true, 2_400, 20_000, 120_000))
    }

    @Test
    fun seekingClampsToMediaBoundsAndUnknownDuration() {
        val state = DoubleTapSeekState()
        assertEquals(0L to 10, state.seek(false, 1_000, 5_000, 120_000))
        assertEquals(120_000L to 10, state.seek(true, 3_000, 115_000, 120_000))
        assertEquals(125_000L to 20, state.seek(true, 3_100, 115_000, -1))
    }

    @Test
    fun scrubKeepsFixedOriginAcrossMoves() {
        val scrub = HorizontalScrubState()
        // 0f arms the origin without shifting time.
        assertEquals(60_000L, scrub.drag(0f, 60_000, 120_000))
        // Each step accumulates fraction against the original position, not the live player time.
        assertEquals(66_600L, scrub.drag(0.1f, 60_000, 120_000))
        assertEquals(73_200L, scrub.drag(0.1f, 66_000, 120_000))
        assertEquals(73_200L, scrub.finish())
        assertNull(scrub.finish())
    }

    @Test
    fun scrubClampsToBounds() {
        val scrub = HorizontalScrubState()
        scrub.drag(0f, 60_000, 120_000)
        assertEquals(0L, scrub.drag(-2f, 60_000, 120_000))
        scrub.reset()
        scrub.drag(0f, 60_000, 120_000)
        assertEquals(120_000L, scrub.drag(2f, 60_000, 120_000))
    }

    @Test
    fun polishSeekLabelsUseCorrectInflection() {
        assertEquals("1 sekundę", formatSeekSeconds(1))
        assertEquals("2 sekundy", formatSeekSeconds(2))
        assertEquals("10 sekund", formatSeekSeconds(10))
        assertEquals("12 sekund", formatSeekSeconds(12))
        assertEquals("22 sekundy", formatSeekSeconds(22))
    }
}
