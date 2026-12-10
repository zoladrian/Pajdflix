package com.pajdflix.phone

import org.json.JSONObject
import java.io.File
import java.util.concurrent.TimeUnit

/** Successful source identity is independent of the downloaded payload and signed playback URL. */
class SourceHistory(private val directory: File) {
    private val file = File(directory, "source-history-v2.json").absoluteFile.normalize()

    fun order(configuration: String, candidates: List<PlaybackCandidate>, now: Long = System.currentTimeMillis()): List<PlaybackCandidate> = synchronized(lock) {
        val document = read()
        val preferred = preferred(document, configuration, candidates, now)
        if (pendingRejections.containsKey(file)) save(document)
        candidates.distinctBy { it.identity }.filterNot { rejected(document, configuration, it, now) }.sortedBy {
            when (it.identity) {
                preferred -> 0
                else -> 1 + rankingPenalty(document, configuration, it.identity, now)
            }
        }
    }

    fun preferred(configuration: String, candidates: List<PlaybackCandidate>, now: Long = System.currentTimeMillis()): String? = synchronized(lock) {
        preferred(read(), configuration, candidates, now)
    }

    private fun preferred(document: JSONObject, configuration: String, candidates: List<PlaybackCandidate>, now: Long): String? {
        val entries = document.optJSONObject("entries") ?: return null
        val entry = entries.optJSONObject(configuration) ?: return null
        if (now - entry.optLong("confirmed_at") !in 0..TimeUnit.DAYS.toMillis(14)) return null
        val identity = entry.optString("source_id")
        if (cooling(document, configuration, identity, now)) return null
        return identity.takeIf { id -> candidates.any { it.identity == id && !rejected(document, configuration, it, now) } }
    }

    fun orderForAutomaticPlayback(configuration: String, candidates: List<PlaybackCandidate>,
        episodeId: String? = null, keepQualityOrder: Boolean = false): List<PlaybackCandidate> = synchronized(lock) {
        val now = System.currentTimeMillis()
        val ordered = order(configuration, candidates, now)
        val document = read()
        val ranked = if (keepQualityOrder) ordered else {
            ordered.groupBy { rankingPenalty(document, configuration, it.identity, now) }
                .values.flatMap(SharedSourcePolicy::coldFallbacks)
        }
        val preferred = preferred(document, configuration, ranked, now)
        val saved = episodeId?.let { document.optJSONObject("season_video_probes")?.optJSONArray(it) }
        val ranks = saved?.let { array -> (0 until array.length()).associate { array.optString(it) to it } }.orEmpty()
        val firstQuality = ranked.firstOrNull()?.quality
        ranked.sortedBy {
            when {
                it.identity == preferred -> -1
                rankingPenalty(document, configuration, it.identity, now) > 0 -> Int.MAX_VALUE
                keepQualityOrder && it.quality != firstQuality -> Int.MAX_VALUE
                else -> ranks[it.seasonIdentity] ?: Int.MAX_VALUE
            }
        }
    }

    fun saveSeasonProbes(episodeId: String, candidates: List<PlaybackCandidate>) = synchronized(lock) {
        if (candidates.isEmpty()) return@synchronized
        val document = read()
        val episodes = document.optJSONObject("season_video_probes")
            ?: JSONObject().also { document.put("season_video_probes", it) }
        val existing = episodes.optJSONArray(episodeId)
        val previous = existing?.let { array -> (0 until array.length()).map { array.optString(it) } }.orEmpty()
        val ranked = (candidates.map { it.seasonIdentity } + previous).distinct().take(3)
        if (ranked != previous) {
            episodes.put(episodeId, org.json.JSONArray(ranked))
            save(document)
        }
    }

    fun success(configuration: String, candidate: PlaybackCandidate, now: Long = System.currentTimeMillis()): Boolean = synchronized(lock) {
        if (candidate.fileIndex.toIntOrNull()?.let { it >= 0 } != true) return false
        val document = read()
        if (rejected(document, configuration, candidate, now)) return false
        val entries = document.optJSONObject("entries") ?: JSONObject().also { document.put("entries", it) }
        document.optJSONObject("failures")?.remove(failureKey(configuration, candidate.identity))
        entries.put(configuration, JSONObject().put("source_id", candidate.identity).put("confirmed_at", now)
            .put("quality", candidate.quality).put("retry_after", 0))
        while (entries.length() > 500) {
            val oldest = entries.keys().asSequence().minByOrNull { entries.optJSONObject(it)?.optLong("confirmed_at") ?: 0 }
            if (oldest == null) break
            entries.remove(oldest)
        }
        return save(document)
    }

    @JvmOverloads
    fun failure(configuration: String, identity: String, reason: String, now: Long = System.currentTimeMillis(),
        observedZero: Boolean = false, usefulPayload: Boolean = false) {
        measuredFailure(configuration, identity, reason, SharedSourcePolicy.assessAttempt(reason, observedZero, usefulPayload), now)
    }

    internal fun measuredFailure(configuration: String, identity: String, reason: String,
        assessment: SharedSourcePolicy.AttemptAssessment, now: Long = System.currentTimeMillis()) {
        if (assessment.cooldownMs > 0) {
            recordFailure(configuration, identity, reason, assessment.penalty, assessment.cooldownMs, now)
        }
    }

    private fun recordFailure(configuration: String, identity: String, reason: String,
        penalty: Int, cooldownMs: Long, now: Long) = synchronized(lock) {
        val document = read()
        if (reason != USER_REJECTED && recentlyRejected(document, configuration, identity, now)) return
        val failures = document.optJSONObject("failures") ?: JSONObject().also { document.put("failures", it) }
        failures.put(failureKey(configuration, identity), JSONObject().put("failed_at", now)
            .put("retry_after", now + cooldownMs).put("reason", reason).put("penalty", penalty))
        while (failures.length() > 500) {
            val oldest = failures.keys().asSequence().minByOrNull { failures.optJSONObject(it)?.optLong("failed_at") ?: 0 } ?: break
            failures.remove(oldest)
        }
        save(document)
        Unit
    }

    private fun failureKey(configuration: String, identity: String): String = java.security.MessageDigest.getInstance("SHA-256")
        .digest("$configuration\n$identity".toByteArray(Charsets.UTF_8)).joinToString("") { "%02x".format(it) }

    fun reject(configuration: String, candidate: PlaybackCandidate): Boolean = synchronized(lock) {
        val key = rejectedReleaseKey(configuration, candidate.hash) ?: return false
        val document = read()
        val rejected = document.optJSONObject("rejected_releases") ?: JSONObject().also { document.put("rejected_releases", it) }
        if (rejected.optBoolean(key) && !pendingRejections.containsKey(file)) return true
        pendingRejections.getOrPut(file) { mutableSetOf() }.add(key)
        rejected.put(key, true)
        return save(document)
    }

    internal fun releaseRejected(configuration: String, hash: String): Boolean = synchronized(lock) {
        rejectedReleaseKey(configuration, hash)?.let { read().optJSONObject("rejected_releases")?.optBoolean(it) } == true
    }

    private fun rejectedReleaseKey(configuration: String, hash: String): String? = runCatching {
        val settings = JSONObject(configuration)
        "${settings.getString("profile")}:${settings.getString("type")}:${settings.getString("video_id")}:$hash"
    }.getOrNull()

    private fun rejected(document: JSONObject, configuration: String, candidate: PlaybackCandidate, now: Long): Boolean {
        val key = rejectedReleaseKey(configuration, candidate.hash)
        return (key != null && document.optJSONObject("rejected_releases")?.optBoolean(key) == true) ||
            recentlyRejected(document, configuration, candidate.identity, now)
    }

    private fun recentlyRejected(document: JSONObject, configuration: String, identity: String, now: Long): Boolean {
        val failure = document.optJSONObject("failures")?.optJSONObject(failureKey(configuration, identity)) ?: return false
        return failure.optString("reason") == USER_REJECTED && failure.optLong("retry_after") > now
    }

    private fun cooling(document: JSONObject, configuration: String, identity: String, now: Long): Boolean {
        return rankingPenalty(document, configuration, identity, now) > 0
    }

    private fun rankingPenalty(document: JSONObject, configuration: String, identity: String, now: Long): Int {
        val entry = document.optJSONObject("entries")?.optJSONObject(configuration)
        val rememberedCooldown = entry != null && entry.optString("source_id") == identity && entry.optLong("retry_after") > now
        val failure = document.optJSONObject("failures")?.optJSONObject(failureKey(configuration, identity))
        val penalty = if (failure != null && failure.optLong("retry_after") > now) failure.optInt("penalty", 2) else 0
        return maxOf(if (rememberedCooldown) 1 else 0, penalty)
    }

    private fun read(): JSONObject {
        val document = runCatching {
            JSONObject(file.readText(Charsets.UTF_8)).also { check(it.optInt("schema_version") == 2) }
        }.getOrElse { JSONObject().put("schema_version", 2).put("entries", JSONObject()) }
        pendingRejections[file]?.let { pending ->
            val rejected = document.optJSONObject("rejected_releases") ?: JSONObject().also { document.put("rejected_releases", it) }
            pending.forEach { rejected.put(it, true) }
        }
        return document
    }

    private fun save(document: JSONObject): Boolean {
        directory.mkdirs()
        val temporary = runCatching { File.createTempFile("history-", ".tmp", directory) }.getOrNull() ?: return false
        return try {
            java.io.FileOutputStream(temporary).use { stream ->
                stream.write(document.toString().toByteArray(Charsets.UTF_8))
                stream.fd.sync()
            }
            java.nio.file.Files.move(temporary.toPath(), file.toPath(),
                java.nio.file.StandardCopyOption.ATOMIC_MOVE, java.nio.file.StandardCopyOption.REPLACE_EXISTING)
            pendingRejections.remove(file)
            true
        } catch (_: Exception) {
            false
        } finally { temporary.delete() }
    }

    companion object {
        internal const val USER_REJECTED = "user_rejected_source"
        private val lock = Any()
        private val pendingRejections = mutableMapOf<File, MutableSet<String>>()
        fun configuration(selection: PlaybackSelection): String = JSONObject()
            .put("profile", "local").put("type", selection.mediaType).put("video_id", selection.mediaId)
            .put("version", selection.version).put("quality_policy", selection.qualityPolicy)
            // The old default was already automatic, with Torrentio as its only source.
            .put("provider", if (selection.provider == Sources.AUTO_PROVIDER) "torrentio" else selection.provider)
            .put("children", selection.children).toString()
    }
}
