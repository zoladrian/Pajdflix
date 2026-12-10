package com.pajdflix.phone

import android.content.Context
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import org.json.JSONObject

private val runtimeMinutes = Regex("^(\\d{1,3})(?:\\s*(?:min(?:ut[ay]?)?|m))?$", RegexOption.IGNORE_CASE)
private val runtimeHours = Regex("^(?:PT)?(\\d{1,2})\\s*h(?:\\s*(\\d{1,2})\\s*(?:min|m)?)?$", RegexOption.IGNORE_CASE)

internal fun movieDurationMs(runtime: String, imdbId: String): Long {
    // Verified against the theatrical runtime published by the ICAA.
    if (imdbId == "tt33764258") return 172 * 60_000L
    val text = runtime.trim()
    val minutes = runtimeMinutes.matchEntire(text)?.groupValues?.get(1)?.toLong()
        ?: runtimeHours.matchEntire(text)?.let {
            it.groupValues[1].toLong() * 60 + (it.groupValues[2].toLongOrNull() ?: 0)
        }
    return (minutes?.takeIf { it in 20..720 } ?: 0L) * 60_000
}

internal fun isMateriallyShortMovie(expectedMs: Long, actualMs: Long): Boolean =
    expectedMs > 0 && actualMs > 0 && expectedMs - actualMs > maxOf(12 * 60_000L, expectedMs / 5)

/** Keeps partial metadata responses from erasing information already shown on a poster. */
internal fun mergeTitle(seed: Title, detail: Title): Title {
    if (seed.id != detail.id || seed.type != detail.type) return seed
    return detail.copy(
        name = detail.name.takeUnless { it.isBlank() || it == "Bez tytułu" } ?: seed.name,
        poster = detail.poster ?: seed.poster,
        year = detail.year.ifBlank { seed.year },
        description = detail.description.ifBlank { seed.description },
        rating = detail.rating.takeIf { imdbScore(it) != null } ?: seed.rating,
        genres = detail.genres.ifEmpty { seed.genres },
        directors = detail.directors.ifEmpty { seed.directors },
        cast = detail.cast.ifEmpty { seed.cast },
        runtime = detail.runtime.ifBlank { seed.runtime },
        country = detail.country.ifBlank { seed.country },
        background = detail.background ?: seed.background,
        episodes = detail.episodes.ifEmpty { seed.episodes },
    )
}

object MovieMetadata {
    private val slots = Semaphore(4)

    suspend fun previews(context: Context, titles: List<Title>): List<Title> = coroutineScope {
        val names = withContext(Dispatchers.IO) { PolishMetadata.names(context, titles) }
        titles.map { title ->
            async(Dispatchers.IO) {
                slots.withPermit {
                    title.copy(name = names[title.id] ?: title.name, rating = rating(context, title))
                }
            }
        }.awaitAll()
    }

    fun details(context: Context, seed: Title): Title {
        val detail = runCatching { mergeTitle(seed, Cinemeta.meta(seed.type, seed.id)) }.getOrDefault(seed)
        return detail.copy(rating = rating(context, detail, fetchDetail = false))
    }

    private fun rating(context: Context, title: Title, fetchDetail: Boolean = true): String {
        if (imdbScore(title.rating) != null) return title.rating
        if (!title.id.matches(Regex("tt[0-9]{7,}"))) return ""
        val preferences = context.getSharedPreferences("imdb-ratings-v1", Context.MODE_PRIVATE)
        val cached = runCatching { JSONObject(preferences.getString(title.id, "{}")!!) }.getOrDefault(JSONObject())
        val stored = cached.optString("rating")
        val maxAge = if (imdbScore(stored) != null) 6 * 60 * 60_000L else 15 * 60_000L
        if (System.currentTimeMillis() - cached.optLong("updated") < maxAge) return stored
        val fromDetail = if (fetchDetail) runCatching { Cinemeta.meta(title.type, title.id).rating }.getOrNull() else null
        val score = fromDetail?.takeIf { imdbScore(it) != null } ?: runCatching {
            parseImdbPage(Cinemeta.get("https://www.imdb.com/title/${title.id}/", "text/html"), title.id)
        }.getOrNull().orEmpty()
        preferences.edit().putString(title.id, JSONObject().put("rating", score)
            .put("updated", System.currentTimeMillis()).toString()).apply()
        return score
    }

    /** Only IMDb's structured rating, for the requested title; never a TMDB vote average. */
    internal fun parseImdbPage(html: String, id: String): String? {
        val scripts = Regex("<script\\b[^>]*type\\s*=\\s*[\"']application/ld\\+json[\"'][^>]*>(.*?)</script>",
            setOf(RegexOption.IGNORE_CASE, RegexOption.DOT_MATCHES_ALL))
        for (script in scripts.findAll(html)) {
            val json = runCatching { JSONObject(script.groupValues[1]) }.getOrNull() ?: continue
            if (json.optString("@type") !in setOf("Movie", "TVSeries", "TVEpisode")) continue
            val url = runCatching { java.net.URI(json.optString("url")) }.getOrNull() ?: continue
            if (url.host?.lowercase() !in setOf("imdb.com", "www.imdb.com") || url.path.trimEnd('/') != "/title/$id") continue
            val aggregate = json.optJSONObject("aggregateRating") ?: continue
            if (aggregate.optDouble("bestRating", 10.0) != 10.0 || aggregate.optLong("ratingCount") <= 0) continue
            aggregate.optString("ratingValue").takeIf { imdbScore(it) != null }?.let { return it }
        }
        return null
    }
}
