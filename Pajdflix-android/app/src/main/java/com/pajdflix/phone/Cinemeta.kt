package com.pajdflix.phone

import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

data class Title(
    val id: String,
    val type: String,
    val name: String,
    val poster: String?,
    val year: String,
    val description: String,
    val rating: String,
    val genres: Set<String>,
    val directors: List<String>,
    val cast: List<String>,
    val runtime: String,
    val country: String,
    val background: String? = null,
    val episodes: List<Episode> = emptyList(),
    val originalLanguage: String? = null,
)

data class Episode(
    val id: String,
    val season: Int,
    val number: Int,
    val name: String,
    val thumbnail: String? = null,
    val overview: String? = null,
) {
    val shortLabel: String get() = "S${season}E${number}"
}

data class CatalogRow(val title: String, val items: List<Title>)

object Cinemeta {
    private const val BASE = "https://v3-cinemeta.strem.io"

    val childrenRows = listOf(
        "Family" to "Dziecięce i rodzinne",
        "Animation" to "Animacje dla dzieci",
        "Adventure" to "Rodzinne przygody",
        "Comedy" to "Rodzinne komedie",
    )

    fun board(children: Boolean): List<CatalogRow> = board(children, "movie", HomeGenres.defaults("movie"))

    fun board(children: Boolean, type: String, genres: List<String> = HomeGenres.defaults(type)): List<CatalogRow> {
        val genreRows = catalogGenres(children, type, genres).map { (genre, label) ->
            CatalogRow(label, titlesInGenre(children, type, genre))
        }
        val premieres = runCatching { anticipated(type, children) }.getOrDefault(emptyList())
        return if (premieres.isEmpty()) genreRows else listOf(CatalogRow("Oczekiwane tytuły", premieres)) + genreRows
    }

    internal fun catalogGenres(children: Boolean, type: String, genres: List<String>): List<Pair<String, String>> {
        require(type in setOf("movie", "series"))
        if (children) return childrenRows
        return HomeGenres.sanitize(genres, HomeGenres.defaults(type)).map { id -> id to HomeGenres.rowTitle(type, id) }
    }

    internal fun titlesInGenre(children: Boolean, type: String, genre: String): List<Title> =
        catalog(type, "imdbRating", "genre" to genre)
            .filter { it.id.isNotBlank() && HomeGenres.matchesCatalogGenre(it.genres, genre) && (!children || isForChildren(it)) }
            .distinctBy { it.id }
            .take(18)

    /** Popular titles that already came out this year or last year, with a strong IMDb score. */
    internal fun featured(type: String, children: Boolean): List<Title> =
        anticipated(type, children, allowPopularFallback = true)

    private fun anticipated(type: String, children: Boolean, allowPopularFallback: Boolean = false): List<Title> {
        val address = if (children) {
            "$BASE/catalog/$type/top/genre=${URLEncoder.encode("Family", "UTF-8")}.json"
        } else {
            "$BASE/catalog/$type/top.json"
        }
        val metas = JSONObject(get(address)).optJSONArray("metas") ?: return emptyList()
        val now = java.time.Instant.now()
        val minYear = java.time.Year.now(java.time.ZoneOffset.UTC).value - 1
        val titles = buildList {
            for (index in 0 until metas.length()) {
                val json = metas.optJSONObject(index) ?: continue
                val title = titleFrom(json, type)
                if (title.type != type || title.id.isBlank() || (children && !isForChildren(title))) continue
                val released = runCatching { java.time.Instant.parse(json.optString("released")) }.getOrNull()
                if (released?.isAfter(now) == true) continue
                add(released to title)
            }
        }
        val premieres = titles.filter { (released, title) ->
            released != null && released.atZone(java.time.ZoneOffset.UTC).year >= minYear &&
                (imdbScore(title.rating)?.replace(',', '.')?.toDoubleOrNull() ?: 0.0) >= 7.0
        }.sortedByDescending { it.first }.map { it.second }
        val featured = if (allowPopularFallback && premieres.isEmpty()) titles.map { it.second } else premieres
        return featured.distinctBy { it.id }.take(12)
    }

    fun search(query: String, children: Boolean = false): List<Title> = search(query, children, "movie")

    fun search(query: String, children: Boolean, type: String): List<Title> {
        require(type in setOf("movie", "series"))
        val trimmed = query.trim()
        if (trimmed.isEmpty()) return emptyList()
        val results = catalog(type, "top", "search" to trimmed)
        return (if (children) results.filter(::isForChildren) else results)
            .take(24)
    }

    internal fun mergeSearchResults(movies: List<Title>, series: List<Title>): List<Title> = buildList {
        for (index in 0 until maxOf(movies.size, series.size)) {
            movies.getOrNull(index)?.let(::add)
            series.getOrNull(index)?.let(::add)
        }
    }.distinctBy { it.type to it.id }

    fun meta(type: String, id: String): Title {
        val body = get("$BASE/meta/$type/$id.json")
        val meta = JSONObject(body).getJSONObject("meta")
        return titleFrom(meta, type)
    }

    private fun catalog(type: String, id: String, extra: Pair<String, String>): List<Title> {
        val key = URLEncoder.encode(extra.first, "UTF-8")
        val value = URLEncoder.encode(extra.second, "UTF-8")
        val body = get("$BASE/catalog/$type/$id/$key=$value.json")
        val metas = JSONObject(body).optJSONArray("metas") ?: return emptyList()
        return buildList {
            for (index in 0 until metas.length()) {
                val title = titleFrom(metas.getJSONObject(index), type)
                if (title.type == type) add(title)
            }
        }
    }

    internal fun titleFrom(json: JSONObject, fallbackType: String): Title {
        fun text(key: String) = json.optString(key).trim().takeUnless { it == "null" }.orEmpty()
        return Title(
            id = text("id"),
            type = text("type").ifBlank { fallbackType },
            name = text("name").ifBlank { "Bez tytułu" },
            poster = text("poster").ifBlank { null },
            year = text("year").ifBlank { text("releaseInfo").take(4) },
            description = text("description"),
            rating = imdbRating(json),
            genres = buildSet {
                json.optJSONArray("genres")?.let { genres ->
                    for (index in 0 until genres.length()) {
                        genres.optString(index).trim().takeIf(String::isNotEmpty)?.let(::add)
                    }
                }
                json.optJSONArray("links")?.let { links ->
                    for (index in 0 until links.length()) {
                        val link = links.optJSONObject(index) ?: continue
                        val category = link.optString("category").trim()
                        if (category.equals("Genre", true) || category.equals("Genres", true)) {
                            link.optString("name").trim().takeIf(String::isNotEmpty)?.let(::add)
                        }
                    }
                }
            },
            directors = json.optJSONArray("director")?.let { values ->
                buildList { for (index in 0 until values.length()) add(values.optString(index)) }
            }.orEmpty(),
            cast = json.optJSONArray("cast")?.let { values ->
                buildList { for (index in 0 until values.length()) add(values.optString(index)) }
            }.orEmpty(),
            runtime = json.optString("runtime").takeUnless { it == "null" }.orEmpty(),
            country = json.optString("country").takeUnless { it == "null" }.orEmpty(),
            background = json.optString("background").takeUnless { it.isBlank() || it == "null" },
            episodes = parseEpisodes(json),
            originalLanguage = text("original_language").ifBlank { text("originalLanguage") }.ifBlank { null },
        )
    }

    internal fun parseEpisodes(meta: JSONObject): List<Episode> = parseEpisodes(meta, meta.optString("id"))

    internal fun parseEpisodes(meta: JSONObject, imdbId: String): List<Episode> {
        if (meta.optString("type") != "series" || !imdbId.matches(Regex("tt[0-9]{7,}"))) return emptyList()
        val videos = meta.optJSONArray("videos") ?: return emptyList()
        val tmdbId = meta.optString("id").takeIf { it.matches(Regex("tmdb:[0-9]+")) }
        val acceptedIds = listOfNotNull(imdbId, tmdbId).joinToString("|") { Regex.escape(it) }
        val identity = Regex("(?:$acceptedIds):([0-9]+):([0-9]+)")
        return buildList {
            for (i in 0 until videos.length()) {
                val video = videos.optJSONObject(i) ?: continue
                val id = video.optString("id")
                val match = identity.matchEntire(id) ?: continue
                val season = match.groupValues[1].toIntOrNull() ?: continue
                val number = match.groupValues[2].toIntOrNull()?.takeIf { it > 0 } ?: continue
                if (video.has("season") && video.optInt("season", -1) != season) continue
                if (video.has("episode") && video.optInt("episode", -1) != number) continue
                val released = runCatching { java.time.Instant.parse(video.optString("released")) }.getOrNull()
                if (released?.isAfter(java.time.Instant.now()) == true) continue
                val name = video.optString("title").takeUnless { it.isBlank() || it == "null" }
                    ?: video.optString("name").takeUnless { it.isBlank() || it == "null" }
                    ?: "Odcinek $number"
                val thumbnail = video.optString("thumbnail").takeUnless { it.isBlank() || it == "null" }
                val overview = sequenceOf("overview", "description")
                    .mapNotNull { (video.opt(it) as? String)?.trim() }
                    .firstOrNull { it.isNotEmpty() && !it.equals("null", ignoreCase = true) }
                val episodeId = if (tmdbId != null && id.startsWith("$tmdbId:")) "$imdbId:$season:$number" else id
                add(Episode(episodeId, season, number, name, thumbnail, overview))
            }
        }.distinctBy { it.id }.sortedWith(compareBy<Episode> { it.season == 0 }.thenBy { it.season }.thenBy { it.number })
    }

    /** Stremio metadata may carry IMDb in links instead of the top-level field. */
    internal fun imdbRating(json: JSONObject): String {
        json.optString("imdbRating").takeIf { imdbScore(it) != null }?.let { return it }
        val links = json.optJSONArray("links") ?: return ""
        for (index in 0 until links.length()) {
            val link = links.optJSONObject(index) ?: continue
            if (link.optString("category").equals("imdb", ignoreCase = true)) {
                link.optString("name").takeIf { imdbScore(it) != null }?.let { return it }
            }
        }
        return ""
    }

    internal fun isForChildren(title: Title): Boolean = title.genres.any { it in CHILD_GENRES }

    private val CHILD_GENRES = setOf("Family", "Animation")

    internal fun get(address: String, accept: String = "application/json"): String {
        val connection = URL(address).openConnection() as HttpURLConnection
        connection.connectTimeout = 12000
        connection.readTimeout = 12000
        connection.setRequestProperty("Accept", accept)
        connection.setRequestProperty("User-Agent", "Pajdflix/1.0 (Android)")
        try {
            if (connection.responseCode !in 200..299) {
                error("Nie udało się pobrać metadanych (${connection.responseCode})")
            }
            return connection.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
        } finally {
            connection.disconnect()
        }
    }
}
