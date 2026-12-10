package com.pajdflix.phone

import org.json.JSONArray
import org.json.JSONObject

internal object SharedSourcePolicy {
    init {
        System.loadLibrary("pajdflix_source_policy")
    }

    private external fun evaluateNative(request: String): String
    private external fun fastStartDecisionNative(elapsedMs: Long, recentProgress: Boolean,
        stalledRange: Boolean, verifiedAlternative: Boolean, quality: String, firstPayloadMs: Long): Int

    private val startup by lazy {
        JSONObject(evaluateNative(JSONObject().put("operation", "startup_config").toString()))
    }
    val version get() = startup.getInt("version")
    val sourceLimitMs get() = startup.getLong("source_limit_ms")
    val earlySwitchMs get() = startup.optLong("early_switch_ms", sourceLimitMs)
    val adaptivePreviewLimit get() = startup.optInt("adaptive_preview_limit", 4)
    val confirmedHandoffEarliestMs get() = startup.optLong("confirmed_handoff_earliest_ms", earlySwitchMs)
    val confirmedHandoffRounds get() = startup.optInt("confirmed_handoff_rounds", 1)
    val stallMs get() = startup.getLong("stall_ms")
    val previewMaxAgeMs get() = startup.getLong("preview_max_age_ms")
    val handoffPreviewMaxAgeMs get() = startup.optLong("handoff_preview_max_age_ms", previewMaxAgeMs)
    val payloadProgressBytes get() = startup.getLong("progress_bytes")
    val bufferProgressMs get() = startup.getLong("progress_buffer_ms")

    data class AttemptAssessment(val category: String, val penalty: Int, val cooldownMs: Long)

    fun assessAttempt(reason: String, observedZero: Boolean, usefulPayload: Boolean): AttemptAssessment {
        val result = JSONObject(evaluateNative(JSONObject().put("operation", "assess_attempt")
            .put("reason", reason).put("observed_zero", observedZero).put("useful_payload", usefulPayload).toString()))
        return AttemptAssessment(result.getString("category"), result.getInt("penalty"), result.getLong("cooldown_ms"))
    }

    data class StartupProfile(val sourceLimitMs: Long, val earlySwitchMs: Long,
        val stallMs: Long, val progressLimitMs: Long?, val confirmAtZeroPayload: Boolean = false)

    private val qualityProfiles by lazy {
        val profiles = startup.getJSONObject("quality_profiles")
        profiles.keys().asSequence().associateWith { quality ->
            val profile = profiles.getJSONObject(quality)
            StartupProfile(profile.getLong("source_limit_ms"), profile.getLong("early_switch_ms"),
                profile.getLong("stall_ms"), profile.getLong("progress_limit_ms"),
                profile.optBoolean("confirm_at_zero_payload"))
        }
    }
    private val defaultProfile by lazy { StartupProfile(sourceLimitMs, earlySwitchMs, stallMs, null) }

    fun startupProfile(quality: String?): StartupProfile = qualityProfiles[quality] ?: defaultProfile

    fun stripSubtitlePromotions(text: String): String =
        org.json.JSONTokener(evaluateNative(JSONObject().put("operation", "strip_subtitle_promotions")
            .put("text", text).toString())).nextValue() as? String ?: text

    fun subtitleReferenceLookup(mediaId: String): String? =
        org.json.JSONTokener(evaluateNative(JSONObject().put("operation", "subtitle_reference_lookup")
            .put("media_id", mediaId).toString())).nextValue() as? String

    fun subtitleReferenceUrls(mediaId: String, body: String): List<String> {
        val result = JSONArray(evaluateNative(JSONObject().put("operation", "subtitle_reference_urls")
            .put("media_id", mediaId).put("body", body).toString()))
        return List(result.length(), result::getString)
    }

    data class SubtitleRepair(val text: String, val referenceFixes: Int, val contextFixes: Int, val remaining: Int)

    fun repairSubtitles(text: String, references: List<String>): SubtitleRepair {
        val result = JSONObject(evaluateNative(JSONObject().put("operation", "repair_subtitles")
            .put("text", text).put("references", JSONArray(references)).toString()))
        return SubtitleRepair(result.getString("text"), result.getInt("reference_fixes"),
            result.getInt("context_fixes"), result.getInt("remaining"))
    }

    data class RankedSource(val index: Int, val score: Int, val quality: String?, val reasons: List<String>, val seeders: Int?)

    fun rank(streams: List<RawStream>, children: Boolean, movie: Boolean): List<RankedSource> {
        if (streams.isEmpty()) return emptyList()
        val inputs = JSONArray()
        streams.forEachIndexed { index, stream ->
            inputs.put(JSONObject().put("id", index.toString()).put("original_index", index)
                .put("name", "").put("description", stream.text).put("addon", stream.provider)
                .put("seeders", stream.seeders).put("size_bytes", stream.sizeBytes))
        }
        val response = JSONArray(evaluateNative(JSONObject().put("operation", "rank")
            .put("inputs", inputs).put("children", children).put("movie", movie).toString()))
        return List(response.length()) { index ->
            val item = response.getJSONObject(index)
            val reasons = item.getJSONArray("reasons")
            RankedSource(item.getInt("index"), item.getInt("score"),
                item.getString("quality").takeUnless { it == "Auto" },
                List(reasons.length()) { reasons.getString(it) },
                item.optLong("seeders", -1).takeIf { it in 0..Int.MAX_VALUE.toLong() }?.toInt())
        }
    }

    fun qualityOrder(qualities: List<String?>, requested: String?): List<Int> {
        val result = JSONArray(evaluateNative(JSONObject().put("operation", "order")
            .put("qualities", JSONArray(qualities)).put("requested", requested).toString()))
        return List(result.length()) { result.getInt(it) }
    }

    val qualityLevels by lazy {
        val result = JSONArray(evaluateNative(JSONObject().put("operation", "quality_levels").toString()))
        List(result.length(), result::getString)
    }

    fun fastStartReason(elapsedMs: Long, recentProgress: Boolean,
        stalledRange: Boolean, verifiedAlternative: Boolean, quality: String, firstPayloadMs: Long? = null): String? =
        when (fastStartDecisionNative(elapsedMs, recentProgress, stalledRange, verifiedAlternative, quality, firstPayloadMs ?: -1L)) {
            1 -> "no_download_progress"
            2 -> "video_start_timeout"
            else -> null
        }

    fun coldFallbacks(candidates: List<PlaybackCandidate>): List<PlaybackCandidate> {
        if (candidates.size < 2) return candidates
        val inputs = JSONArray(candidates.map { candidate ->
            JSONObject().put("provider", candidate.provider).put("seeders", candidate.seeders)
        })
        val order = JSONArray(evaluateNative(JSONObject().put("operation", "cold_fallbacks")
            .put("candidates", inputs).toString()))
        return List(order.length()) { candidates[order.getInt(it)] }
    }
}
