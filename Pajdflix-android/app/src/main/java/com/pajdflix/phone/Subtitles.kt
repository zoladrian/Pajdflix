package com.pajdflix.phone

import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import java.nio.ByteBuffer
import java.nio.charset.CodingErrorAction
import java.security.MessageDigest
import java.util.zip.GZIPInputStream
import java.util.zip.ZipInputStream
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.withContext
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.withTimeoutOrNull

data class PlaybackSelection @JvmOverloads constructor(
    val mediaId: String,
    val mediaType: String,
    val version: String?,
    val children: Boolean,
    val qualityPolicy: String = Sources.AUTO,
    val provider: String = "torrentio",
    val candidates: List<PlaybackCandidate> = emptyList(),
    val sessionId: String = "",
    val clickedAt: Long = 0,
    val sourceLookupMs: Long = 0,
    val originalLanguage: String? = null,
    val expectedMovieDurationMs: Long = 0,
) {
    val episodeId: String?
        get() = mediaId.takeIf { mediaType == "series" && EPISODE_ID.matches(it) }

    fun addTo(context: Context, intent: Intent): Intent {
        // The queue can outgrow the Android activity transaction limit.
        if (candidates.isNotEmpty()) {
            val directory = File(context.cacheDir, "playback-queues").apply { mkdirs() }
            val cutoff = System.currentTimeMillis() - 24 * 60 * 60 * 1000L
            directory.listFiles()?.filter { QUEUE_NAME.matches(it.name) && it.lastModified() < cutoff }
                ?.forEach { it.delete() }
            val queue = File.createTempFile("queue-", ".json", directory)
            try {
                val payload = org.json.JSONArray().also { array -> candidates.forEach { array.put(it.json()) } }
                queue.writeText(payload.toString())
            } catch (error: Exception) {
                queue.delete()
                throw error
            }
            intent.putExtra("playback-queue", queue.name)
        }
        return intent.putExtra("media-id", mediaId).putExtra("media-type", mediaType)
            .putExtra("media-version", version).putExtra("media-children", children)
            .putExtra("quality-policy", qualityPolicy).putExtra("source-provider", provider)
            .putExtra("playback-session", sessionId).putExtra("playback-clicked-at", clickedAt)
            .putExtra("source-lookup-ms", sourceLookupMs).putExtra("original-language", originalLanguage)
            .putExtra("movie-duration-ms", expectedMovieDurationMs)
    }

    companion object {
        private val QUEUE_NAME = Regex("queue-[0-9]+\\.json")
        private val EPISODE_ID = Regex("tt[0-9]{7,}:[0-9]+:[0-9]+")

        fun from(context: Context, intent: Intent): PlaybackSelection? {
            val id = intent.getStringExtra("media-id") ?: return null
            val type = intent.getStringExtra("media-type") ?: "movie"
            if (!Regex("tt[0-9]{7,}(:[0-9]+:[0-9]+)?").matches(id) || type !in setOf("movie", "series")) return null
            val candidates = runCatching {
                val name = intent.getStringExtra("playback-queue")?.takeIf(QUEUE_NAME::matches)
                val payload = if (name != null) {
                    File(File(context.cacheDir, "playback-queues"), name).readText()
                } else {
                    intent.getStringExtra("playback-candidates") ?: "[]"
                }
                val array = org.json.JSONArray(payload)
                (0 until array.length()).mapNotNull { array.optJSONObject(it)?.let(PlaybackCandidate::parse) }
            }.getOrDefault(emptyList())
            return PlaybackSelection(id, type, intent.getStringExtra("media-version"), intent.getBooleanExtra("media-children", false),
                intent.getStringExtra("quality-policy") ?: Sources.AUTO, intent.getStringExtra("source-provider") ?: "torrentio",
                candidates, intent.getStringExtra("playback-session").orEmpty(), intent.getLongExtra("playback-clicked-at", 0),
                intent.getLongExtra("source-lookup-ms", 0), intent.getStringExtra("original-language"),
                intent.getLongExtra("movie-duration-ms", 0).coerceIn(0, 12 * 60 * 60_000L))
        }
    }
}

internal const val DAMAGED_SUBTITLE_SUFFIX = " (uszkodzone znaki)"

data class PolishSubtitle(val id: String, val label: String, val uri: Uri, val mimeType: String) {
    fun configuration(): MediaItem.SubtitleConfiguration = MediaItem.SubtitleConfiguration.Builder(uri)
        .setId(id).setLanguage("pl").setLabel(label).setMimeType(mimeType)
        .setSelectionFlags(C.SELECTION_FLAG_DEFAULT).build()
}

data class SubtitleSearchResult(
    val subtitles: List<PolishSubtitle>,
    val failedProviders: Set<String>,
    val repair: SubtitleLiveRepair? = null,
)

data class SubtitleLiveRepair(
    val label: String,
    val cues: Map<String, String>,
    val referenceFixes: Int,
    val contextFixes: Int,
    val remaining: Int,
)

internal fun isPolishTrack(language: String?, label: String?): Boolean {
    val code = language?.lowercase(Locale.ROOT)?.substringBefore('-')?.substringBefore('_')
    if (code in setOf("pl", "pol", "polish")) return true
    if (!code.isNullOrBlank() && code != "und") return false
    return Regex("(?:^|[^a-ząćęłńóśźż])(pl|pol|polish|polski|polskie)(?:$|[^a-ząćęłńóśźż])", RegexOption.IGNORE_CASE)
        .containsMatchIn(label.orEmpty())
}

@androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)
object Subtitles {
    private const val LIMIT = 4 * 1024 * 1024
    private const val DAMAGED_CACHE_TTL_MS = 15 * 60 * 1000L
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private class Flight(val updates: MutableStateFlow<List<PolishSubtitle>>, val result: Deferred<SubtitleSearchResult>, var users: Int = 0)
    private val flights = mutableMapOf<String, Flight>()
    private val pinned = mutableMapOf<String, Int>()

    @Synchronized
    fun pin(selection: PlaybackSelection) {
        val key = "${selection.mediaType}:${selection.mediaId}"
        pinned[key] = (pinned[key] ?: 0) + 1
    }

    @Synchronized
    fun unpin(selection: PlaybackSelection) {
        val key = "${selection.mediaType}:${selection.mediaId}"
        val count = (pinned[key] ?: 1) - 1
        if (count == 0) pinned.remove(key) else pinned[key] = count
    }

    private fun indexFile(context: Context, selection: PlaybackSelection): File {
        val hash = MessageDigest.getInstance("SHA-256").digest("${selection.mediaType}:${selection.mediaId}".toByteArray())
            .joinToString("") { "%02x".format(it) }.take(24)
        return File(context.cacheDir, "polish-subtitles/index-$hash.json")
    }

    /** Only previously validated local Polish tracks; no provider round trip on a resumed film. */
    fun cached(context: Context, selection: PlaybackSelection): List<PolishSubtitle> = runCatching {
        val index = indexFile(context, selection)
        if (!index.isFile || index.length() > 32_768) return emptyList()
        index.setLastModified(System.currentTimeMillis())
        val entries = JSONObject(index.readText()).optJSONArray("tracks") ?: return emptyList()
        val directory = index.parentFile?.canonicalFile ?: return emptyList()
        buildList {
            for (i in 0 until minOf(entries.length(), 6)) {
                val entry = entries.optJSONObject(i) ?: continue
                if (entry.optString("language") != "pl") continue
                val name = entry.optString("file")
                if (!name.matches(Regex("[a-f0-9]{24}\\.txt"))) continue
                val file = File(directory, name)
                if (java.nio.file.Files.isSymbolicLink(file.toPath()) || file.canonicalFile.parentFile != directory ||
                    !file.isFile || file.length() !in 1..LIMIT.toLong()) continue
                val bytes = file.readBytes()
                val (cleaned, mime) = runCatching { decode(bytes) }.getOrNull() ?: continue
                if (damagedLetters(cleaned) != 0) continue
                // Older cache entries may still contain provider ads; keep the on-disk file clean.
                if (!bytes.contentEquals(cleaned.toByteArray(Charsets.UTF_8))) atomicWrite(file, cleaned)
                file.setLastModified(System.currentTimeMillis())
                val label = entry.optString("label").takeIf { it.isNotBlank() && it.length <= 80 } ?: "Polskie napisy"
                add(PolishSubtitle("pajdflix-pl-${name.substringBefore('.')}", label, Uri.fromFile(file), mime))
            }
        }
    }.getOrDefault(emptyList())

    private fun atomicWrite(file: File, content: String) {
        val parent = file.parentFile ?: return
        parent.mkdirs()
        val temporary = File.createTempFile("caption-", ".tmp", parent)
        try {
            temporary.writeText(content, Charsets.UTF_8)
            java.nio.file.Files.move(temporary.toPath(), file.toPath(),
                java.nio.file.StandardCopyOption.ATOMIC_MOVE, java.nio.file.StandardCopyOption.REPLACE_EXISTING)
        } finally { temporary.delete() }
    }

    private fun remember(context: Context, selection: PlaybackSelection, tracks: List<PolishSubtitle>) {
        val entries = org.json.JSONArray()
        tracks.forEach { track ->
            val name = track.uri.path?.let(::File)?.name ?: return@forEach
            entries.put(JSONObject().put("file", name).put("label", track.label).put("language", "pl"))
        }
        atomicWrite(indexFile(context, selection), JSONObject().put("tracks", entries).toString())
        trim(context)
    }

    @Synchronized
    private fun trim(context: Context) {
        val directory = File(context.cacheDir, "polish-subtitles")
        val protected = pinned.keys.flatMap { key ->
            val type = key.substringBefore(':')
            val id = key.substringAfter(':')
            cached(context, PlaybackSelection(id, type, "Napisy PL", false)).mapNotNull { it.uri.path?.let(::File)?.name }
        }.toSet()
        val files = directory.listFiles()?.filter { it.isFile && it.name.matches(Regex("[a-f0-9]{24}\\.txt")) }.orEmpty()
        var bytes = files.sumOf { it.length() }
        files.sortedBy { it.lastModified() }.filter { it.name !in protected }.forEach { file ->
            if (bytes > 32L * 1024 * 1024) {
                val length = file.length()
                if (file.delete()) bytes -= length
            }
        }
        directory.listFiles()?.filter { it.name.startsWith("index-") }?.sortedByDescending { it.lastModified() }
            ?.drop(500)?.forEach { it.delete() }
    }

    private data class Provider(val name: String, val address: String, val referenceCatalog: Boolean = false)
    private sealed interface SearchEvent {
        data class Found(val subtitle: PolishSubtitle, val replacements: Int) : SearchEvent
        data class Finished(val provider: String, val failed: Boolean) : SearchEvent
    }

    fun find(context: Context, selection: PlaybackSelection): List<PolishSubtitle> =
        runBlocking { search(context, selection) {}.subtitles }

    suspend fun search(
        context: Context,
        selection: PlaybackSelection,
        force: Boolean = false,
        onUpdate: suspend (List<PolishSubtitle>) -> Unit,
    ): SubtitleSearchResult = coroutineScope {
        val key = "${selection.mediaType}:${selection.mediaId}"
        val app = context.applicationContext
        val flight = synchronized(flights) {
            if (force && flights[key]?.users == 0) flights.remove(key)?.result?.cancel()
            flights.getOrPut(key) {
                val updates = MutableStateFlow(emptyList<PolishSubtitle>())
                val result = scope.async(start = CoroutineStart.LAZY) {
                    pin(selection)
                    var fallback = emptyList<PolishSubtitle>()
                    try {
                        val initial = withTimeoutOrNull(25_000) {
                            performSearch(app, selection, { fallback = it }, { updates.value = it })
                        } ?: SubtitleSearchResult(updates.value.ifEmpty { fallback }, setOf("timeout"))
                        updates.value = initial.subtitles
                        val damaged = initial.subtitles.singleOrNull()?.takeIf { it.label.endsWith(DAMAGED_SUBTITLE_SUFFIX) }
                        initial.copy(repair = damaged?.let { repairDuringPlayback(selection, it) })
                    } finally {
                        unpin(selection)
                    }
                }
                Flight(updates, result)
            }.also { it.users++ }
        }
        flight.result.start()
        val collector = launch { flight.updates.collect { if (it.isNotEmpty()) onUpdate(it) } }
        try {
            flight.result.await().also { onUpdate(it.subtitles) }
        } finally {
            collector.cancel()
            synchronized(flights) { flight.users-- }
            scope.launch {
                delay(5_000)
                synchronized(flights) {
                    if (flights[key] === flight && flight.users == 0) {
                        flights.remove(key)
                        flight.result.cancel()
                    }
                }
            }
        }
    }

    /** Query the providers concurrently and publish the first validated local track immediately. */
    private suspend fun performSearch(
        context: Context,
        selection: PlaybackSelection,
        onFallback: (List<PolishSubtitle>) -> Unit,
        onUpdate: suspend (List<PolishSubtitle>) -> Unit,
    ): SubtitleSearchResult = coroutineScope {
        val found = linkedMapOf<String, PolishSubtitle>()
        withContext(Dispatchers.IO) { cached(context, selection) }.forEach { found[it.id] = it }
        if (found.isNotEmpty()) onUpdate(found.values.toList())
        val config = URLEncoder.encode("""{"languages":["pol"],"maxSubtitles":3}""", "UTF-8")
        val id = URLEncoder.encode(selection.mediaId, "UTF-8")
        val resource = "subtitles/${selection.mediaType}/$id.json"
        val providers = buildList {
            add(Provider("SubSense", "https://subsense.nepiraw.com/$config/$resource"))
            add(Provider("OpenSubtitles", "https://opensubtitles-v3.strem.io/$resource"))
            add(Provider("Absolute Cinema", "https://cinema.debrid.in/$resource"))
            SharedSourcePolicy.subtitleReferenceLookup(selection.mediaId)?.let {
                add(Provider("The Subtitle DB", it, referenceCatalog = true))
            }
        }
        val events = Channel<SearchEvent>(Channel.UNLIMITED)
        providers.forEach { provider ->
            launch(Dispatchers.IO) {
                var failed = false
                try {
                    val body = SourceRequests.get(provider.address)
                    val addresses = if (provider.referenceCatalog) {
                        SharedSourcePolicy.subtitleReferenceUrls(selection.mediaId, body)
                    } else parseCandidates(body)
                    android.util.Log.i("PajdflixSubtitles", "${provider.name}: ${addresses.size} Polish candidates for ${selection.mediaId}")
                    addresses.take(if (provider.referenceCatalog) 3 else addresses.size).forEachIndexed { index, address ->
                        ensureActive()
                        try {
                            val hash = MessageDigest.getInstance("SHA-256").digest(address.toByteArray())
                                .joinToString("") { "%02x".format(it) }.take(24)
                            val directory = File(context.cacheDir, "polish-subtitles").apply { mkdirs() }
                            val file = File(directory, "$hash.txt")
                            val cached = if (file.isFile && file.length() in 1..LIMIT.toLong()) {
                                runCatching { decode(file.readBytes()) }.getOrNull()?.takeIf { (content, _) ->
                                    damagedLetters(content) == 0 ||
                                        System.currentTimeMillis() - file.lastModified() < DAMAGED_CACHE_TTL_MS
                                }
                            } else null
                            val (content, mimeType) = cached ?: decode(download(address))
                            val replacements = damagedLetters(content)
                            val label = if (replacements == 0) "${provider.name} · polskie ${index + 1}"
                                else "${provider.name} · polskie$DAMAGED_SUBTITLE_SUFFIX"
                            ensureActive()
                            if (cached == null || replacements == 0) atomicWrite(file, content)
                            events.send(SearchEvent.Found(PolishSubtitle("pajdflix-pl-$hash",
                                label, Uri.fromFile(file), mimeType), replacements))
                        } catch (cancelled: CancellationException) {
                            throw cancelled
                        } catch (_: Exception) {
                            failed = true
                        }
                    }
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (_: Exception) {
                    failed = true
                } finally {
                    events.trySend(SearchEvent.Finished(provider.name, failed))
                }
            }
        }
        val failed = linkedSetOf<String>()
        var fallback: SearchEvent.Found? = null
        var finished = 0
        while (finished < providers.size) {
            when (val event = events.receive()) {
                is SearchEvent.Found -> if (event.replacements == 0) {
                    if (event.subtitle.id !in found && found.size < 6) {
                        found[event.subtitle.id] = event.subtitle
                        onUpdate(found.values.toList())
                        withContext(Dispatchers.IO) { runCatching { remember(context, selection, found.values.toList()) } }
                    }
                } else if (found.isEmpty() && event.replacements < (fallback?.replacements ?: Int.MAX_VALUE)) {
                    fallback = event
                    onFallback(listOf(event.subtitle))
                }
                is SearchEvent.Finished -> {
                    finished++
                    if (event.failed) failed += event.provider
                }
            }
        }
        events.close()
        SubtitleSearchResult(found.values.toList().ifEmpty { listOfNotNull(fallback?.subtitle) }, failed)
    }

    internal fun damagedLetters(text: String): Int {
        val replacements = text.count { it == '\uFFFD' }
        return if (replacements >= 8 && replacements * 200 >= text.count { it.isLetter() }) replacements else 0
    }

    private suspend fun repairDuringPlayback(selection: PlaybackSelection, track: PolishSubtitle): SubtitleLiveRepair? {
        try {
            if (track.mimeType != MimeTypes.APPLICATION_SUBRIP && track.mimeType != MimeTypes.TEXT_VTT) return null
            val raw = File(track.uri.path ?: return null).readText(Charsets.UTF_8)
            val references = mutableListOf<String>()
            val lookup = SharedSourcePolicy.subtitleReferenceLookup(selection.mediaId)
            if (lookup != null) {
                withTimeoutOrNull(12_000) {
                    val body = runCatching { SourceRequests.get(lookup) }.getOrElse {
                        if (it is CancellationException) throw it
                        return@withTimeoutOrNull
                    }
                    for (batch in SharedSourcePolicy.subtitleReferenceUrls(selection.mediaId, body).chunked(3)) {
                        coroutineScope {
                            val completed = Channel<String?>(batch.size)
                            batch.forEach { address ->
                                launch(Dispatchers.IO) {
                                    completed.send(runCatching { decode(download(address)).first }.getOrNull())
                                }
                            }
                            repeat(batch.size) {
                                completed.receive()?.takeIf { damagedLetters(it) == 0 }?.let(references::add)
                            }
                            completed.close()
                        }
                    }
                }
            }
            val fixed = SharedSourcePolicy.repairSubtitles(raw, references)
            if (fixed.referenceFixes + fixed.contextFixes == 0) return null
            val cues = cueTextReplacements(raw, fixed.text, track.mimeType)
            return SubtitleLiveRepair(track.label, cues, fixed.referenceFixes, fixed.contextFixes, fixed.remaining)
                .takeIf { cues.isNotEmpty() }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Exception) {
            android.util.Log.w("PajdflixSubtitles", "Could not repair Polish subtitles", error)
            return null
        }
    }

    internal fun parseCandidates(body: String): List<String> {
        val array = JSONObject(body).optJSONArray("subtitles") ?: return emptyList()
        return buildList {
            for (index in 0 until array.length()) {
                val item = array.optJSONObject(index) ?: continue
                if (!isPolishTrack(item.optString("lang"), null)) continue
                val address = item.optString("url")
                val url = runCatching { URL(address) }.getOrNull() ?: continue
                if (url.protocol == "https" && url.host.isNotBlank()) add(address)
            }
        }.distinct()
    }

    private fun download(address: String): ByteArray {
        val connection = URL(address).openConnection() as HttpURLConnection
        connection.connectTimeout = 8_000
        connection.readTimeout = 10_000
        connection.setRequestProperty("User-Agent", "Pajdflix/1.0 (Android)")
        try {
            check(connection.responseCode in 200..299 && connection.url.protocol == "https")
            return connection.inputStream.use(::readLimited)
        } finally {
            connection.disconnect()
        }
    }

    internal fun decode(bytes: ByteArray): Pair<String, String> {
        require(bytes.size <= LIMIT)
        val unpacked = when {
            bytes.size >= 2 && bytes[0] == 0x1f.toByte() && bytes[1] == 0x8b.toByte() ->
                GZIPInputStream(ByteArrayInputStream(bytes)).use(::readLimited)
            bytes.size >= 4 && bytes[0] == 'P'.code.toByte() && bytes[1] == 'K'.code.toByte() -> {
                var found: ByteArray? = null
                ZipInputStream(ByteArrayInputStream(bytes)).use { zip ->
                    var entry = zip.nextEntry
                    var scanned = 0
                    var total = 0
                    while (entry != null && scanned++ < 32) {
                        if (!entry.isDirectory) {
                            val payload = readLimited(zip)
                            total += payload.size
                            require(total <= LIMIT) { "Archiwum napisów jest za duże" }
                            if (entry.name.substringAfterLast('.').lowercase(Locale.ROOT) in setOf("srt", "vtt", "ass", "ssa")) {
                                found = payload
                                break
                            }
                        }
                        entry = zip.nextEntry
                    }
                }
                requireNotNull(found) { "Archiwum nie zawiera napisów" }
            }
            else -> bytes
        }
        val text = when {
            unpacked.size >= 2 && unpacked[0] == 0xff.toByte() && unpacked[1] == 0xfe.toByte() -> String(unpacked, Charsets.UTF_16LE)
            unpacked.size >= 2 && unpacked[0] == 0xfe.toByte() && unpacked[1] == 0xff.toByte() -> String(unpacked, Charsets.UTF_16BE)
            else -> runCatching {
                Charsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT).decode(ByteBuffer.wrap(unpacked)).toString()
            }.getOrElse { String(unpacked, charset("windows-1250")) }
        }.removePrefix("\uFEFF").trim()
        val mime = when {
            text.startsWith("WEBVTT") -> MimeTypes.TEXT_VTT
            text.contains("[Events]", ignoreCase = true) && text.contains("Dialogue:", ignoreCase = true) -> MimeTypes.TEXT_SSA
            Regex("(?m)^\\s*\\d{1,2}:\\d{2}:\\d{2}[,.]\\d{3}\\s*-->\\s*\\d{1,2}:\\d{2}:\\d{2}[,.]\\d{3}").containsMatchIn(text) -> MimeTypes.APPLICATION_SUBRIP
            else -> error("Plik nie zawiera obsługiwanych napisów")
        }
        val cleaned = when (mime) {
            MimeTypes.APPLICATION_SUBRIP, MimeTypes.TEXT_VTT -> SharedSourcePolicy.stripSubtitlePromotions(text)
            else -> text
        }
        if (mime == MimeTypes.APPLICATION_SUBRIP || mime == MimeTypes.TEXT_VTT) {
            require(Regex("(?m)^\\s*(?:\\d{1,2}:)?\\d{2}:\\d{2}[,.]\\d{3}\\s*-->").containsMatchIn(cleaned)) {
                "Dostawca zwrócił komunikat zamiast napisów filmu"
            }
        }
        return cleaned to mime
    }

    private fun readLimited(input: InputStream): ByteArray {
        val output = ByteArrayOutputStream()
        val buffer = ByteArray(8_192)
        while (true) {
            val count = input.read(buffer)
            if (count < 0) break
            require(output.size() + count <= LIMIT) { "Plik napisów jest za duży" }
            output.write(buffer, 0, count)
        }
        return output.toByteArray()
    }
}
