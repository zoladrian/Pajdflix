package com.pajdflix.phone

import android.content.Context
import org.json.JSONObject
import java.io.File

internal data class RecentPlayback(val type: String, val videoId: String, val name: String?, val watchedAt: Long) {
    val titleId: String get() = videoId.substringBefore(':')
    val key: String get() = "$type:$titleId"
    val episodeLabel: String?
        get() = videoId.split(':').takeIf { it.size == 3 }?.let { "S${it[1]}E${it[2]}" }
}

internal object RecentPlaybackHistory {
    private const val PREFS = "recent-playback-v1"
    private const val LIMIT = 12
    private val videoId = Regex("""tt[0-9]{7,}(:[0-9]+:[1-9][0-9]*)?""")
    private val lock = Any()

    fun record(context: Context, selection: PlaybackSelection, displayName: String) {
        val entry = entry(selection.mediaType, selection.mediaId, System.currentTimeMillis()) ?: return
        val title = (entry.episodeLabel?.let { displayName.removeSuffix(" · $it") } ?: displayName)
            .trim().takeIf { it.isNotEmpty() }
        synchronized(lock) {
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            val previous = prefs.getString(entry.key, null)?.let(::decode)
            val editor = prefs.edit().putString(entry.key, encode(entry.copy(name = title ?: previous?.name)))
            stored(context).filter { it.key != entry.key }.drop(LIMIT - 1).forEach { editor.remove(it.key) }
            editor.apply()
        }
    }

    // Older builds saved a position without a timestamp. Recover the order from playback samples when available.
    fun recent(context: Context): List<RecentPlayback> {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (!prefs.getBoolean("imported", false)) {
            val known = legacy(context)
            synchronized(lock) {
                if (!prefs.getBoolean("imported", false)) {
                    val editor = prefs.edit()
                    val saved = stored(context).associateBy { it.key }
                    val combined = (saved.values + known.filter { it.key !in saved }).sortedWith(order).take(LIMIT)
                    val keep = combined.map { it.key }.toSet()
                    saved.keys.filterNot { it in keep }.forEach { editor.remove(it) }
                    combined.filterNot { it.key in saved }.forEach { editor.putString(it.key, encode(it)) }
                    editor.putBoolean("imported", true).apply()
                }
            }
        }
        return stored(context)
    }

    private val order = compareByDescending<RecentPlayback> { it.watchedAt }.thenBy { it.key }

    private fun stored(context: Context): List<RecentPlayback> =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).all.values
            .mapNotNull { (it as? String)?.let(::decode) }.sortedWith(order)

    private fun legacy(context: Context): List<RecentPlayback> {
        val known = mutableMapOf<String, RecentPlayback>()
        val directory = File(context.filesDir, "playback-logs")
        for (file in listOf("playback.2.jsonl", "playback.1.jsonl", "playback.jsonl")) {
            runCatching {
                val trace = File(directory, file)
                if (trace.length() !in 1L..(6L * 1024 * 1024)) return@runCatching
                trace.useLines { lines ->
                    for (line in lines) {
                        if (!line.contains("startup_sample")) continue
                        val watched = fromSample(line) ?: continue
                        if (watched.watchedAt > (known[watched.key]?.watchedAt ?: 0L)) known[watched.key] = watched
                    }
                }
            }
        }
        val progress = context.getSharedPreferences(PlaybackProgress.PREFERENCES, Context.MODE_PRIVATE)
        val lastEpisodes = context.getSharedPreferences("pajdflix", Context.MODE_PRIVATE)
        for ((key, value) in progress.all) {
            if ((value as? Long ?: 0L) <= 0L) continue
            val watched = entry(key.substringBefore(':'), key.substringAfter(':'), 0L) ?: continue
            val previous = known[watched.key]
            if (previous == null || (previous.watchedAt == 0L &&
                lastEpisodes.getString("episode:${watched.titleId}", null) == watched.videoId)) {
                known[watched.key] = watched
            }
        }
        return known.values.sortedWith(order).take(LIMIT)
    }

    internal fun fromSample(line: String): RecentPlayback? = runCatching {
        val sample = JSONObject(line)
        if (sample.optString("event") != "startup_sample" || !sample.optBoolean("is_playing") ||
            sample.optLong("position_ms") <= 0 || sample.optLong("utc_ms") <= 0) return null
        val media = JSONObject(sample.getString("configuration_key"))
        entry(media.optString("type"), media.optString("video_id"), sample.optLong("utc_ms"))
    }.getOrNull()

    private fun encode(entry: RecentPlayback): String = JSONObject()
        .put("type", entry.type).put("video", entry.videoId).put("name", entry.name)
        .put("watched_at", entry.watchedAt).toString()

    private fun decode(raw: String): RecentPlayback? = runCatching {
        val json = JSONObject(raw)
        entry(json.optString("type"), json.optString("video"), json.optLong("watched_at"))
            ?.copy(name = json.optString("name").takeUnless { it.isBlank() || it == "null" })
    }.getOrNull()

    private fun entry(type: String, video: String, time: Long): RecentPlayback? {
        if ((type != "movie" && type != "series") || !videoId.matches(video) ||
            (type == "series") != video.contains(':')) return null
        return RecentPlayback(type, video, null, time)
    }
}
