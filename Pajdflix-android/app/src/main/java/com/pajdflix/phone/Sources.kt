package com.pajdflix.phone

import android.content.Context
import android.net.Uri
import org.json.JSONObject
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

object Sources {
    const val AUTO = "Automatycznie"
    const val AUTO_PROVIDER = "automatic"
    private data class Provider(val id: String, val base: String)
    private val providers = listOf(
        Provider("torrentio", "https://torrentio.strem.fun"),
        Provider("mediafusion", "https://mediafusionfortheweebs.midnightignite.me"),
        Provider("comet", "https://comet.feels.legal"),
        Provider("peerflix", "https://peerflix.mov"),
        Provider("meteor", "https://meteorfortheweebs.midnightignite.me"),
        Provider("torrentsdb", "https://torrentsdb.com"),
        // StremThru configuration for the public P2P store, with no token.
        Provider("stremthru-torz", "https://stremthru.13377001.xyz/stremio/torz/eyJzdG9yZXMiOlt7ImMiOiJwMnAiLCJ0IjoiIn1dfQ"),
    )
    private val cache = java.util.concurrent.ConcurrentHashMap<String, Pair<Long, List<RawStream>>>()

    fun discover(title: Title, children: Boolean): List<StreamChoice> = runBlocking { discoverAsync(title, children) }

    suspend fun discoverAsync(
        title: Title,
        children: Boolean,
        forceRefresh: Boolean = false,
        onUpdate: (List<StreamChoice>) -> Unit = {},
    ): List<StreamChoice> = discoverAsync(title.id, title.type, children, forceRefresh, onUpdate)

    suspend fun discoverAsync(
        videoId: String,
        mediaType: String,
        children: Boolean,
        forceRefresh: Boolean = false,
        onUpdate: (List<StreamChoice>) -> Unit = {},
    ): List<StreamChoice> = coroutineScope {
        val kind = if (mediaType == "series") "series" else "movie"
        if (!Regex("tt[0-9]{7,}(:[0-9]+:[0-9]+)?").matches(videoId)) return@coroutineScope emptyList()
        val responses = Channel<Pair<Provider, List<RawStream>?>>(providers.size)
        providers.forEach { provider ->
            launch {
                val streams = try {
                    fetch(provider, kind, videoId, forceRefresh)
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (_: Exception) {
                    null
                }
                android.util.Log.i("PajdflixSources", "${provider.id} $kind $videoId: ${streams?.size ?: "unavailable"}")
                responses.send(provider to streams)
            }
        }

        val received = mutableMapOf<Provider, List<RawStream>>()
        var choices = emptyList<StreamChoice>()
        repeat(providers.size) {
            val (provider, streams) = responses.receive()
            if (streams != null) {
                received[provider] = streams
                if (streams.isNotEmpty()) {
                    val accumulated = providers.flatMap { received[it].orEmpty() }
                    choices = withContext(Dispatchers.Default) { toChoices(accumulated, children, kind) }
                    onUpdate(choices)
                }
            }
        }
        check(received.isNotEmpty()) { "Dostawcy źródeł nie odpowiedzieli. Spróbuj ponownie." }
        choices
    }

    private suspend fun fetch(provider: Provider, kind: String, id: String, forceRefresh: Boolean): List<RawStream>? {
        val key = "${provider.id}:$kind:$id"
        val previous = cache[key]
        if (!forceRefresh && previous != null && System.currentTimeMillis() - previous.first < 120_000) return previous.second
        val timeout = if (provider.id == "torrentio") 15_000L else 6_000L
        val streams = withTimeoutOrNull(timeout) {
            val body = SourceRequests.get("${provider.base}/stream/$kind/$id.json")
            withContext(Dispatchers.Default) { parseStreams(body).map { it.copy(provider = provider.id) } }
        } ?: return null
        if (cache.size >= 120) cache.entries.minByOrNull { it.value.first }?.let { cache.remove(it.key) }
        if (streams.isEmpty()) cache.remove(key) else cache[key] = System.currentTimeMillis() to streams
        return streams
    }

    private fun toChoices(streams: List<RawStream>, children: Boolean, kind: String): List<StreamChoice> {
        val eligible = streams.filterNot { isClip(it.text) }
        val duplicates = eligible.groupBy { it.hash to it.fileIdx }
        val ranked = SharedSourcePolicy.rank(eligible, children, kind == "movie")
        val winners = ranked.groupBy { entry -> eligible[entry.index].let { it.hash to it.fileIdx } }
            .mapValues { (_, entries) ->
                entries.firstOrNull { polishVersion(eligible[it.index].text) != null } ?: entries.first()
            }
        return ranked.mapNotNull { entry ->
            val source = eligible[entry.index]
            val key = source.hash to source.fileIdx
            if (winners[key] != entry) return@mapNotNull null
            val variants = duplicates.getValue(key)
            StreamChoice(
                source.copy(trackers = variants.flatMap { it.trackers }.distinct().take(32), seeders = entry.seeders,
                    provider = variants.first().provider),
                entry.quality, polishVersion(source.text), entry.score, entry.reasons,
            )
        }
    }

    internal fun qualityRange(requested: String?): IntRange? {
        if (requested == null || !requested.contains("..")) return null
        val levels = SharedSourcePolicy.qualityLevels
        val minimum = levels.indexOf(requested.substringBefore(".."))
        val maximum = levels.indexOf(requested.substringAfter(".."))
        return (minimum..maximum).takeIf { minimum >= 0 && minimum <= maximum }
    }

    fun matchesQuality(actual: String?, requested: String?): Boolean {
        if (requested == null || requested == AUTO) return true
        if (actual == null) return false
        return qualityRange(requested)?.let { SharedSourcePolicy.qualityLevels.indexOf(actual) in it }
            ?: (actual == requested)
    }

    fun matchesVersion(actual: String?, requested: String?): Boolean =
        requested != null && (actual == requested || (requested == "Napisy PL" && actual == null))

    fun playbackCandidates(choices: List<StreamChoice>, quality: String?, version: String?): List<PlaybackCandidate> {
        val eligible = choices.filter { matchesVersion(it.version, version) }
        val ordered = SharedSourcePolicy.qualityOrder(eligible.map { it.quality }, quality)
            .map { index ->
                val choice = eligible[index]
                PlaybackCandidate(choice.source.hash, choice.source.fileIdx, choice.source.trackers, choice.quality,
                    choice.version, choice.score, choice.source.seeders,
                    choice.source.sizeBytes ?: sizeGib(choice.source.text)?.let { (it * 1_073_741_824).toLong() },
                    choice.reasons, choice.source.provider)
            }
        // Napisy PL = original-language rip + external captions. Prefer unlabeled originals
        // over torrents that only advertise embedded PL subtitles in the release name.
        if (version != "Napisy PL") return ordered
        return ordered.withIndex()
            .sortedWith(compareBy<IndexedValue<PlaybackCandidate>> { it.value.version != null }.thenBy { it.index })
            .map { it.value }
    }

    fun localUrls(
        context: Context,
        choices: List<StreamChoice>,
        quality: String?,
        version: String?,
    ): List<String> {
        val matching = choices.filter { choice ->
            matchesQuality(choice.quality, quality) &&
                (version == null || matchesVersion(choice.version, version))
        }
        if (matching.isEmpty()) throw IllegalStateException("Brak źródeł dla wybranej jakości i wersji językowej.")
        val base = StreamServer.ensure(context).trimEnd('/')
        return matching.map { choice ->
            val source = choice.source
            val url = Uri.parse("$base/${source.hash}/${source.fileIdx}").buildUpon().apply {
                source.trackers.forEach { appendQueryParameter("tr", it) }
            }.build().toString()
            StreamServer.sign(url)
        }
    }

    fun qualityOptions(choices: List<StreamChoice>): List<String> {
        val available = choices.mapNotNull { it.quality }.toSet()
        return SharedSourcePolicy.qualityLevels.filter { it in available }
    }

    fun versionOptions(choices: List<StreamChoice>): List<String> =
        listOf("Dubbing PL", "Lektor PL", "Napisy PL").filter { version -> choices.any { matchesVersion(it.version, version) } }

    fun preferredVersion(choices: List<StreamChoice>, children: Boolean, preferred: String): String? {
        val available = versionOptions(choices)
        val firstChoice = when {
            children -> "Dubbing PL"
            preferred == "Lektor PL" -> "Lektor PL"
            else -> "Napisy PL"
        }
        return available.firstOrNull { it == firstChoice }
            ?: available.firstOrNull { it == "Lektor PL" }
            ?: available.firstOrNull()
    }

    fun preferredQuality(choices: List<StreamChoice>): String? =
        AUTO.takeIf { qualityOptions(choices).isNotEmpty() }

    fun preferredChoice(choices: List<StreamChoice>, version: String?): StreamChoice? =
        choices.filter { version == null || matchesVersion(it.version, version) }.maxByOrNull { it.score }

    internal fun parseStreams(body: String): List<RawStream> {
        val array = JSONObject(body).getJSONArray("streams")
        return buildList {
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                val hash = item.optString("infoHash").lowercase(Locale.US)
                if (hash.length != 40 || hash.any { it !in '0'..'9' && it !in 'a'..'f' }) continue
                val fileIdx = if (!item.has("fileIdx") || item.isNull("fileIdx")) {
                    "-1"
                } else {
                    item.get("fileIdx").toString()
                }
                if (!fileIdx.matches(Regex("-1|[0-9]{1,9}"))) continue
                val trackerSources = item.optJSONArray("sources")
                val trackers = if (trackerSources == null) {
                    emptyList()
                } else {
                    buildList {
                        for (sourceIndex in 0 until trackerSources.length()) {
                            val source = trackerSources.optString(sourceIndex).trim()
                            if (!source.startsWith("tracker:", ignoreCase = true)) continue
                            val tracker = source.substringAfter(':').trim()
                            val parsed = runCatching { java.net.URI(tracker) }.getOrNull() ?: continue
                            if (parsed.scheme in setOf("udp", "http", "https") && parsed.host != null) {
                                add(tracker)
                            }
                        }
                    }
                }.distinct().take(32)
                add(
                    RawStream(
                        hash = hash,
                        fileIdx = fileIdx,
                        trackers = trackers,
                        text = listOf(item.optString("name"), item.optString("title"), item.optString("description"),
                            item.optJSONObject("behaviorHints")?.optString("filename").orEmpty())
                            .filter { it.isNotBlank() }
                            .joinToString(" "),
                        seeders = item.optLong("seeders", -1).takeIf { it in 0..Int.MAX_VALUE.toLong() }?.toInt(),
                        sizeBytes = item.optJSONObject("behaviorHints")?.optLong("videoSize", -1)?.takeIf { it > 0 },
                    ),
                )
            }
        }
    }

    private fun polishVersion(text: String): String? {
        val words = text.lowercase(Locale.US).split(Regex("[^a-z0-9ąćęłńóśźż]+")).filter { it.isNotEmpty() }
        val hasPolish = words.any { it in setOf("pl", "pol", "polish", "polski", "polskie", "polskim",
            "pldub", "dubpl", "plsub", "subpl") } ||
            text.contains("🇵🇱")
        if (!hasPolish) return null
        val has = { token: String -> words.contains(token) }
        val dub = has("dubbing") || has("dub") || has("dubbed") || has("pldub") || has("dubpl")
        val lector = has("lektor") || has("lektorem") || has("voiceover")
        val subs = has("napisy") || has("plsub") || has("subpl") ||
            has("sub") || has("subs") || has("subbed") || has("subtitles")
        return when {
            dub && !subs -> "Dubbing PL"
            lector && !subs -> "Lektor PL"
            subs -> "Napisy PL"
            else -> null
        }
    }

    private fun sizeGib(text: String): Double? {
        val match = Regex("""(\d+(?:[.,]\d+)?)\s*(GB|MB|GiB|MiB)""", RegexOption.IGNORE_CASE).find(text)
            ?: return null
        val value = match.groupValues[1].replace(',', '.').toDoubleOrNull() ?: return null
        return if (match.groupValues[2].startsWith("M", ignoreCase = true)) value / 1024.0 else value
    }

    private fun isClip(text: String): Boolean {
        val words = text.lowercase(Locale.US).split(Regex("[^a-z0-9]+")).filter { it.isNotEmpty() }
        if (words.contains("trailer") || words.contains("teaser") || words.contains("zwiastun")) {
            return words.size < 8
        }
        return text.contains("official trailer", ignoreCase = true) ||
            text.contains("music video", ignoreCase = true)
    }


}

internal data class RawStream(
    val hash: String,
    val fileIdx: String,
    val trackers: List<String>,
    val text: String,
    val seeders: Int? = null,
    val sizeBytes: Long? = null,
    val provider: String = "torrentio",
)

data class StreamChoice internal constructor(
    internal val source: RawStream,
    val quality: String?,
    val version: String?,
    val score: Int,
    val reasons: List<String> = emptyList(),
)
