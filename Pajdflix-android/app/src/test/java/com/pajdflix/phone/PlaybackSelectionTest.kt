package com.pajdflix.phone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PlaybackSelectionTest {
    @Test
    fun rejectsGrosslyShorterMovieAndAcceptsNormalRuntimeVariation() {
        val expected = movieDurationMs("2h 52m", "tt0000000")
        assertEquals(172 * 60_000L, expected)
        assertEquals(expected, movieDurationMs("", "tt33764258"))
        assertEquals(expected, movieDurationMs("90 min", "tt33764258"))
        assertEquals(expected, movieDurationMs("172 min", "tt0000000"))
        assertTrue(isMateriallyShortMovie(expected, 90 * 60_000L))
        assertFalse(isMateriallyShortMovie(expected, 165 * 60_000L))
        assertFalse(isMateriallyShortMovie(expected, -1))
        assertFalse(isMateriallyShortMovie(0, 90 * 60_000L))
    }

    @Test
    fun onlyAnExplicitSeriesEpisodeIsVerified() {
        fun episode(id: String, type: String) = PlaybackSelection(id, type, null, false).episodeId

        assertEquals("tt14688458:2:4", episode("tt14688458:2:4", "series"))
        assertEquals("tt14688458:0:1", episode("tt14688458:0:1", "series"))
        assertNull(episode("tt14688458", "series"))
        assertNull(episode("tt14688458:2", "series"))
        assertNull(episode("tt14688458:2:4", "movie"))
    }
}
