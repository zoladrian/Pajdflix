package com.pajdflix.phone

import android.content.SharedPreferences

internal object HomeGenres {
    const val MAX = 6

    val choices = listOf(
        "Action" to "Akcja",
        "Adventure" to "Przygodowy",
        "Animation" to "Animacja",
        "Comedy" to "Komedia",
        "Crime" to "Kryminał",
        "Documentary" to "Dokumentalny",
        "Drama" to "Dramat",
        "Family" to "Familijny",
        "Fantasy" to "Fantasy",
        "History" to "Historyczny",
        "Horror" to "Horror",
        "Music" to "Muzyczny",
        "Mystery" to "Tajemnica",
        "Romance" to "Romans",
        "Sci-Fi" to "Science fiction",
        "Thriller" to "Thriller",
        "War" to "Wojenny",
        "Western" to "Western",
    )

    fun defaults(type: String): List<String> = if (type == "series") {
        listOf("Drama", "Crime", "Comedy", "Sci-Fi")
    } else {
        listOf("Horror", "Thriller", "Comedy", "Crime")
    }

    fun read(prefs: SharedPreferences, type: String): List<String> {
        val raw = prefs.getString(key(type), null) ?: return defaults(type)
        return sanitize(raw.split(','), defaults(type))
    }

    fun write(prefs: SharedPreferences, type: String, selected: List<String>) {
        prefs.edit().putString(key(type), sanitize(selected, defaults(type)).joinToString(",")).apply()
    }

    fun toggle(current: List<String>, id: String, type: String): List<String> {
        val known = choices.any { it.first == id }
        if (!known) return current
        val selected = current.toMutableList()
        if (id in selected) {
            if (selected.size == 1) return selected
            selected.remove(id)
        } else if (selected.size < MAX) {
            selected.add(id)
        }
        return sanitize(selected, defaults(type))
    }

    fun rowTitle(type: String, id: String): String {
        if (type == "series") {
            return when (id) {
                "Drama" -> "Seriale dramatyczne"
                "Crime" -> "Seriale kryminalne"
                "Comedy" -> "Seriale komediowe"
                "Sci-Fi" -> "Seriale science fiction"
                else -> "Seriale: ${label(id)}"
            }
        }
        return when (id) {
            "Horror" -> "Horrory"
            "Thriller" -> "Thrillery"
            "Comedy" -> "Komedie"
            "Crime" -> "Filmy kryminalne"
            else -> label(id)
        }
    }

    fun label(id: String): String = choices.firstOrNull { it.first == id }?.second ?: id

    private fun key(type: String) = if (type == "series") "series-genres" else "movie-genres"

    internal fun sanitize(raw: List<String>, fallback: List<String>): List<String> {
        val kept = raw.map(::canonical).filter { id -> choices.any { it.first == id } }.distinct().take(MAX)
        return kept.ifEmpty { fallback }
    }

    fun matchesCatalogGenre(genres: Set<String>, id: String): Boolean {
        val genre = canonical(id)
        return genres.any { canonical(it).equals(genre, ignoreCase = true) } &&
            (genre != "Comedy" || genres.none { canonical(it) == "Horror" })
    }

    private fun canonical(id: String): String {
        val value = id.trim()
        if (value.equals("Science Fiction", ignoreCase = true) ||
            value.equals("Science-Fiction", ignoreCase = true)) return "Sci-Fi"
        return choices.firstOrNull { (key, label) ->
            key.equals(value, ignoreCase = true) || label.equals(value, ignoreCase = true)
        }?.first ?: value
    }
}
