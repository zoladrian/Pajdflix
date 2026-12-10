package com.pajdflix.phone

import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

internal data class IntroSegment(
    val type: String,
    val startMs: Long,
    val endMs: Long,
) {
    fun contains(positionMs: Long): Boolean = positionMs >= startMs && positionMs < endMs

    fun label(): String = when (type) {
        "intro" -> "Pomiń czołówkę"
        "recap" -> "Pomiń przypomnienie"
        "credits" -> "Pomiń napisy"
        "preview" -> "Pomiń zapowiedź"
        else -> "Pomiń"
    }
}

internal object TheIntroDb {
    private const val ENDPOINT = "https://api.theintrodb.org/v4/media"

    /** `null` = sieć/API padło (warto spróbować ponownie); lista (nawet pusta) = udana odpowiedź. */
    fun fetch(
        mediaId: String,
        season: Int? = null,
        episode: Int? = null,
        durationMs: Long = 0L,
    ): List<IntroSegment>? {
        val identity = identity(mediaId, season, episode) ?: return emptyList()
        val query = buildString {
            append(identity.first).append('=').append(URLEncoder.encode(identity.second, "UTF-8"))
            identity.third?.let { (s, e) ->
                append("&season=").append(s)
                append("&episode=").append(e)
            }
            if (durationMs > 0) append("&duration_ms=").append(durationMs)
        }
        val body = get("$ENDPOINT?$query") ?: return null
        val json = runCatching { JSONObject(body) }.getOrNull() ?: return null
        val durationSecs = (durationMs / 1000.0).coerceAtLeast(0.0)
        return buildList {
            append(json, "intro", durationSecs)
            append(json, "recap", durationSecs)
            append(json, "credits", durationSecs)
            append(json, "preview", durationSecs)
        }
    }

    fun active(positionMs: Long, segments: List<IntroSegment>): IntroSegment? =
        segments.firstOrNull { it.contains(positionMs) }

    private fun MutableList<IntroSegment>.append(json: JSONObject, type: String, durationSecs: Double) {
        val array = json.optJSONArray(type) ?: return
        for (index in 0 until array.length()) {
            val item = array.optJSONObject(index) ?: continue
            val start = (item.optDouble("start_ms", Double.NaN).takeIf { !it.isNaN() } ?: 0.0)
            val end = item.optDouble("end_ms", Double.NaN).takeIf { !it.isNaN() }
                ?: (durationSecs * 1000.0)
            if (end > start) add(IntroSegment(type, start.toLong(), end.toLong()))
        }
    }

    private fun identity(
        mediaId: String,
        season: Int?,
        episode: Int?,
    ): Triple<String, String, Pair<Int, Int>?>? {
        val trimmed = mediaId.trim()
        if (trimmed.startsWith("tt")) {
            val digits = trimmed.removePrefix("tt").takeWhile(Char::isDigit)
            if (digits.length !in 7..8) return null
            val embedded = trailingSeasonEpisode(trimmed.removePrefix("tt").drop(digits.length))
            val pair = when {
                season != null && episode != null -> season to episode
                else -> embedded
            }
            return Triple("imdb_id", "tt$digits", pair)
        }
        for ((prefix, parameter) in listOf("tvdb:" to "tvdb_id", "tmdb:" to "tmdb_id")) {
            if (!trimmed.startsWith(prefix)) continue
            val rest = trimmed.removePrefix(prefix)
            val digits = rest.takeWhile(Char::isDigit)
            if (digits.isEmpty()) return null
            val embedded = trailingSeasonEpisode(rest.drop(digits.length))
            val pair = when {
                season != null && episode != null -> season to episode
                else -> embedded
            }
            return Triple(parameter, digits, pair)
        }
        return null
    }

    private fun trailingSeasonEpisode(suffix: String): Pair<Int, Int>? {
        if (suffix.isEmpty()) return null
        if (!suffix.startsWith(':')) return null
        val parts = suffix.removePrefix(":").split(':')
        if (parts.size != 2) return null
        val season = parts[0].toIntOrNull() ?: return null
        val episode = parts[1].toIntOrNull() ?: return null
        return season to episode
    }

    private fun get(address: String): String? {
        val connection = URL(address).openConnection() as HttpURLConnection
        connection.connectTimeout = 10_000
        connection.readTimeout = 20_000
        connection.setRequestProperty("Accept", "application/json")
        connection.setRequestProperty("User-Agent", "Pajdflix TheIntroDB Client")
        return try {
            if (connection.responseCode !in 200..299) null
            else connection.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
        } catch (_: Exception) {
            null
        } finally {
            connection.disconnect()
        }
    }
}
