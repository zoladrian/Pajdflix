package com.pajdflix.phone

/** Counts preparation time only while the playback window is active and the user wants playback. */
class StartupWatchdog {
    var totalMs = 0L
        private set
    var attemptMs = 0L
        private set
    var polishWaitMs = 0L
        private set
    var polishWaitExpired = false
        private set
    private var previousTick: Long? = null
    private val byteSamples = ArrayDeque<Pair<Long, Long>>()
    private var lastBufferProgressMs: Long? = null
    private var previousBufferMs = 0L
    internal var firstPayloadMs: Long? = null
        private set
    private var quality = ""
    internal val profile get() = SharedSourcePolicy.startupProfile(quality)

    @JvmOverloads
    fun nextAttempt(quality: String = "") {
        this.quality = quality
        attemptMs = 0
        polishWaitMs = 0
        polishWaitExpired = false
        byteSamples.clear()
        lastBufferProgressMs = null
        previousBufferMs = 0
        firstPayloadMs = null
    }

    @JvmOverloads
    fun tick(now: Long, active: Boolean, videoReady: Boolean, watchable: Boolean,
        receivedBytes: Long? = null, bufferedMs: Long = 0, rangeFlags: Int = 0, verifiedAlternative: Boolean = false,
        polishReady: Boolean = false): String? {
        val elapsed = previousTick?.let { (now - it).coerceIn(0, 2_000) } ?: 0
        previousTick = now
        if (!active || watchable) return null
        if (videoReady) {
            if (polishReady || polishWaitExpired) return null
            polishWaitMs += elapsed
            if (polishWaitMs < POLISH_PATH_LIMIT_MS) return null
            polishWaitExpired = true
            return "polish_path_timeout"
        }
        totalMs += elapsed
        attemptMs += elapsed
        val stallMs = profile.stallMs
        if (receivedBytes != null) {
            if (firstPayloadMs == null && receivedBytes >= SharedSourcePolicy.payloadProgressBytes) {
                firstPayloadMs = attemptMs
            }
            if (byteSamples.lastOrNull()?.second?.let { receivedBytes < it } == true) byteSamples.clear()
            while (byteSamples.firstOrNull()?.first?.let { attemptMs - it >= stallMs } == true) {
                byteSamples.removeFirst()
            }
            byteSamples.addLast(attemptMs to receivedBytes)
        }
        val recentBytes = byteSamples.firstOrNull()?.let { (time, baseline) ->
            receivedBytes != null && attemptMs - time < stallMs &&
                receivedBytes - baseline >= SharedSourcePolicy.payloadProgressBytes
        } == true
        if (bufferedMs >= previousBufferMs + SharedSourcePolicy.bufferProgressMs) lastBufferProgressMs = attemptMs
        previousBufferMs = bufferedMs
        // Bit 4 is set only by engines that qualify range progress by volume.
        val recentProgress = rangeFlags and 4 != 0 || recentBytes ||
            lastBufferProgressMs?.let { attemptMs - it < stallMs } == true
        val stalled = rangeFlags and 2 != 0 && bufferedMs < 2_000
        return SharedSourcePolicy.fastStartReason(attemptMs, recentProgress, stalled, verifiedAlternative, quality, firstPayloadMs)
    }

    companion object {
        internal fun stalledRangeAllowsHandoff(rangeFlags: Int, bufferedMs: Long): Boolean =
            rangeFlags and 2 != 0 && bufferedMs == 0L

        // Keep first frame running; finish Napisy/Lektor polish in the background.
        const val POLISH_PATH_LIMIT_MS = 3_000L
    }
}
