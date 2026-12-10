package com.pajdflix.phone

import android.net.Uri
import org.json.JSONArray
import org.json.JSONObject

data class PlaybackCandidate(
    val hash: String,
    val fileIndex: String,
    val trackers: List<String>,
    val quality: String?,
    val version: String?,
    val score: Int,
    val seeders: Int?,
    val sizeBytes: Long?,
    val reasons: List<String>,
    val provider: String = "torrentio",
) {
    val identity: String get() = "$provider:$hash:$fileIndex"
    val seasonIdentity: String get() = "${hash.lowercase()}:${fileIndex.toIntOrNull() ?: fileIndex}"

    @JvmOverloads
    fun localUrl(expectedEpisode: String? = null): String = Uri.parse("http://127.0.0.1:11470/$hash/$fileIndex").buildUpon().apply {
        trackers.forEach { appendQueryParameter("tr", it) }
        if (expectedEpisode != null) appendQueryParameter("pajdflix-episode", expectedEpisode)
    }.build().toString()

    fun json(): JSONObject = JSONObject().put("hash", hash).put("file_index", fileIndex)
        .put("trackers", JSONArray(trackers)).put("quality", quality).put("version", version)
        .put("score", score).put("seeders", seeders).put("size_bytes", sizeBytes)
        .put("reasons", JSONArray(reasons)).put("provider", provider)

    companion object {
        fun parse(value: JSONObject): PlaybackCandidate? {
            val hash = value.optString("hash")
            val index = value.optString("file_index")
            if (!hash.matches(Regex("[a-f0-9]{40}")) || !index.matches(Regex("-1|[0-9]{1,9}"))) return null
            fun strings(key: String): List<String> {
                val array = value.optJSONArray(key) ?: return emptyList()
                return (0 until minOf(array.length(), 32)).map { array.optString(it) }
            }
            fun optional(key: String) = value.optString(key).takeUnless { it.isBlank() || it == "null" }
            val trackers = strings("trackers").filter { address ->
                val uri = runCatching { java.net.URI(address) }.getOrNull()
                uri?.scheme in setOf("udp", "http", "https") && !uri?.host.isNullOrBlank()
            }
            return PlaybackCandidate(hash, index, trackers, optional("quality"), optional("version"),
                value.optInt("score"), if (value.isNull("seeders")) null else value.optInt("seeders").takeIf { it >= 0 },
                if (value.isNull("size_bytes")) null else value.optLong("size_bytes").takeIf { it > 0 },
                strings("reasons"), optional("provider") ?: "torrentio")
        }
    }
}
