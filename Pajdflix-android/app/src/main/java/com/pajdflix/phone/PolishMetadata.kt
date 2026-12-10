package com.pajdflix.phone

import android.content.Context
import org.json.JSONObject
import java.net.URLDecoder
import java.net.URLEncoder
import java.util.Locale

internal fun imdbScore(raw: String): String? = raw.trim().replace(',', '.').toDoubleOrNull()
    ?.takeIf { it.isFinite() && it > 0 && it <= 10 }
    ?.let { String.format(Locale.forLanguageTag("pl-PL"), "%.1f", it) }

/** Language comes from the provider, never from guessing whether text contains accents. */
data class PolishMovieText(
    val name: String?, val description: String?, val article: String?,
    val source: String = "Wikipedia",
    val originalLanguage: String? = null,
    val episodeOverviews: Map<String, String>? = null,
) {
    fun describeEpisodes(episodes: List<Episode>): List<Episode> {
        val descriptions = episodeOverviews?.takeUnless { it.isEmpty() } ?: return episodes
        return episodes.map { episode ->
            descriptions[episode.id]?.let { episode.copy(overview = it) } ?: episode
        }
    }
}

object PolishMetadata {
    private val imdbId = Regex("tt[0-9]{7,}")
    private const val ARTICLE_PREFIX = "https://pl.wikipedia.org/wiki/"
    private const val MAX_AGE_MS = 30L * 24 * 60 * 60 * 1_000
    private const val SERIES_MAX_AGE_MS = 12L * 60 * 60 * 1_000
    // LZString.compressToEncodedURIComponent({"language":"pl-PL"}); no account or API credentials.
    private const val TMDB_POLISH_CONFIG = "N4IgNghgdg5grhGBTEAuEAHMBaACgGRAF8g"

    fun cached(context: Context, id: String): PolishMovieText? =
        read(context, id.substringBefore(':'))?.first

    /** One request for a visible batch, rather than a separate query for every poster. */
    fun names(context: Context, titles: List<Title>): Map<String, String> {
        val ids = titles.map { it.id.substringBefore(':') }.filter { imdbId.matches(it) }.distinct()
        val entries = ids.associateWith { read(context, it) }
        val missing = ids.filter { id ->
            val entry = entries[id]
            entry == null || (entry.first.source != "TMDB" && System.currentTimeMillis() - entry.second > MAX_AGE_MS)
        }
        if (missing.isNotEmpty()) {
            runCatching { lookup(missing) }.getOrNull()?.forEach { (id, text) ->
                // A name refresh must preserve the already downloaded Polish description.
                val previous = read(context, id)?.first
                if (previous?.source != "TMDB") {
                    save(context, id, text.copy(
                        description = previous?.description.takeIf { previous?.article == text.article },
                        episodeOverviews = previous?.episodeOverviews,
                    ))
                }
            }
        }
        return titles.mapNotNull { title -> cached(context, title.id)?.name?.let { title.id to it } }.toMap()
    }

    fun details(context: Context, title: Title): PolishMovieText? {
        val id = title.id.substringBefore(':')
        if (!imdbId.matches(id)) return null
        val previous = read(context, id)
        val series = title.type == "series"
        if (previous != null) {
            val (text, updated) = previous
            val maxAge = if (series) SERIES_MAX_AGE_MS else MAX_AGE_MS
            val complete = if (series) text.episodeOverviews != null
                else text.source == "TMDB" && text.description != null
            if (complete && System.currentTimeMillis() - updated < maxAge) return text
        }
        // Same public, anonymous Polish metadata provider as the Windows app.
        // Never use its imdbRating: the addon silently substitutes TMDB votes when IMDb is missing.
        val localized = runCatching {
            parseTmdb(Cinemeta.get("https://tmdb.elfhosted.com/$TMDB_POLISH_CONFIG/meta/${title.type}/$id.json"), id)
        }.getOrNull()
        val overviews = localized?.episodeOverviews?.let { previous?.first?.episodeOverviews.orEmpty() + it }
            ?: previous?.first?.episodeOverviews
        if (localized?.description != null) {
            return localized.copy(episodeOverviews = overviews).also { save(context, id, it) }
        }
        if (previous?.first?.description != null) {
            return previous.first.copy(episodeOverviews = overviews).also {
                if (localized?.episodeOverviews != null) save(context, id, it)
            }
        }
        names(context, listOf(title))
        val text = (cached(context, id) ?: localized ?: return null).copy(episodeOverviews = overviews)
        if (localized?.episodeOverviews != null) save(context, id, text)
        val article = text.article ?: return text
        if (!article.startsWith(ARTICLE_PREFIX)) return text
        val page = URLDecoder.decode(article.removePrefix(ARTICLE_PREFIX), "UTF-8")
        val summary = runCatching {
            JSONObject(Cinemeta.get(
                "https://pl.wikipedia.org/api/rest_v1/page/summary/" +
                    URLEncoder.encode(page, "UTF-8").replace("+", "%20"),
            ))
        }.getOrNull() ?: return text
        // Never present a disambiguation page or an English fallback as a Polish film description.
        if (summary.optString("type") == "disambiguation" || summary.optString("lang") != "pl") return text
        val description = summary.optString("extract").trim().takeUnless { it.isBlank() || it == "null" }
            ?: return text
        return text.copy(description = description).also { save(context, id, it) }
    }

    internal fun parseTmdb(body: String, requestedId: String): PolishMovieText? {
        val meta = JSONObject(body).optJSONObject("meta") ?: return null
        val identity = meta.optString("imdb_id").takeUnless { it == "null" }.orEmpty().ifBlank {
            meta.optJSONObject("behaviorHints")?.optString("defaultVideoId").orEmpty()
        }.ifBlank { meta.optString("id") }
        if (identity != requestedId) return null
        fun text(key: String) = meta.optString(key).trim().takeUnless { it.isBlank() || it == "null" }
        val tmdbId = meta.optString("id").removePrefix("tmdb:").takeIf { it.matches(Regex("[0-9]+")) }
        val kind = if (meta.optString("type") == "series") "tv" else "movie"
        val article = tmdbId?.let { "https://www.themoviedb.org/$kind/$it?language=pl-PL" }
        val overviews = if (kind == "tv" && (meta.optJSONArray("videos")?.length() ?: 0) > 0) {
            Cinemeta.parseEpisodes(meta, requestedId).mapNotNull { episode ->
                episode.overview?.let { episode.id to it }
            }.toMap()
        } else null
        return PolishMovieText(text("name"), text("description"), article, "TMDB",
            text("original_language") ?: text("originalLanguage"), overviews)
            .takeIf { it.name != null || it.description != null || it.episodeOverviews != null }
    }

    private fun lookup(ids: List<String>): Map<String, PolishMovieText> {
        val values = ids.joinToString(" ") { "\"$it\"" }
        val query = """
            SELECT ?imdb ?name ?article WHERE {
              VALUES ?imdb { $values }
              ?item wdt:P345 ?imdb .
              OPTIONAL { ?item rdfs:label ?name . FILTER(LANG(?name) = "pl") }
              OPTIONAL {
                ?article schema:about ?item ; schema:isPartOf <https://pl.wikipedia.org/> .
              }
            }
        """.trimIndent()
        return parseNames(Cinemeta.get(
            "https://query.wikidata.org/sparql?format=json&query=" + URLEncoder.encode(query, "UTF-8"),
            "application/sparql-results+json",
        ))
    }

    internal fun parseNames(body: String): Map<String, PolishMovieText> {
        val bindings = JSONObject(body).optJSONObject("results")?.optJSONArray("bindings") ?: return emptyMap()
        return buildMap {
            for (index in 0 until bindings.length()) {
                val row = bindings.optJSONObject(index) ?: continue
                val id = row.optJSONObject("imdb")?.optString("value").orEmpty()
                if (!imdbId.matches(id)) continue
                val label = row.optJSONObject("name")
                val name = label?.optString("value")?.trim()?.takeIf {
                    label.optString("xml:lang") == "pl" && it.isNotBlank() && it != "null"
                }
                val article = row.optJSONObject("article")?.optString("value")?.takeIf { it.startsWith(ARTICLE_PREFIX) }
                if (name != null || article != null) put(id, PolishMovieText(name, null, article))
            }
        }
    }

    private fun read(context: Context, id: String): Pair<PolishMovieText, Long>? = runCatching {
        val raw = context.getSharedPreferences("polish-metadata-v1", Context.MODE_PRIVATE).getString(id, null)
            ?: return null
        val json = JSONObject(raw)
        fun text(key: String) = json.optString(key).takeUnless { it.isBlank() || it == "null" }
        if (text("source") == "TMDB" && text("locale") != "pl-PL") return null
        val overviews = json.optJSONObject("episode_overviews")?.let { episodes ->
            episodes.keys().asSequence().associateWith(episodes::getString)
        }
        PolishMovieText(text("name"), text("description"), text("article"), text("source") ?: "Wikipedia",
            text("original_language"), overviews) to json.optLong("updated")
    }.getOrNull()

    private fun save(context: Context, id: String, text: PolishMovieText) {
        val json = JSONObject().put("name", text.name).put("description", text.description)
            .put("article", text.article).put("source", text.source).put("locale", "pl-PL")
            .put("original_language", text.originalLanguage).put("updated", System.currentTimeMillis())
        text.episodeOverviews?.let { json.put("episode_overviews", JSONObject(it)) }
        context.getSharedPreferences("polish-metadata-v1", Context.MODE_PRIVATE).edit().putString(id, json.toString()).apply()
    }
}
