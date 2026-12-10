package com.pajdflix.phone

import android.content.Context
import android.net.Uri
import com.stremio.mobile.server.JniStreamingServerController
import java.io.File
import java.util.concurrent.Callable
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong

object StreamServer {
    internal const val STARTUP_READER_OPEN = 8

    private const val PARALLEL_PREVIEWS = 3
    private val gate = Any()
    private var loaded = false
    private var recovered = false
    private var activeSession: Long? = null
    private var activeSource: String? = null
    private data class Owner(val session: Long, val attempt: Int)
    private val desired = java.util.concurrent.atomic.AtomicReference<Owner?>()
    private val sequence = AtomicLong()
    private val previewSequence = AtomicLong()
    private val worker = Executors.newSingleThreadExecutor { task -> Thread(task, "stream-cache").apply { isDaemon = true } }

    /** Also called at application startup, before any new torrent can restore old data. */
    fun recover(context: Context) {
        val app = context.applicationContext
        worker.execute {
            runCatching { synchronized(gate) { recoverLocked(app) } }
                .onFailure { android.util.Log.e("PajdflixCache", "Nie udało się usunąć pozostałości poprzedniej sesji", it) }
        }
    }

    private fun recoverLocked(context: Context) {
        if (recovered) return
        ManagedStreamCache.clear(context.cacheDir)
        recovered = true
    }

    @JvmOverloads
    fun beginPlayback(context: Context, diagnostics: PlaybackDiagnostics? = null): Long {
        val app = context.applicationContext
        val session = sequence.incrementAndGet()
        desired.set(Owner(session, 0))
        worker.execute {
            runCatching {
                synchronized(gate) {
                    if (desired.get()?.session != session) return@synchronized
                    val started = android.os.SystemClock.elapsedRealtime()
                    recoverLocked(app)
                    if (activeSession != null) stopAndClear(app)
                    activeSession = session
                    diagnostics?.event("session_cleanup_ready", fields = mapOf("cleanup_ms" to android.os.SystemClock.elapsedRealtime() - started))
                }
            }.onFailure {
                diagnostics?.event("cleanup_failed")
                android.util.Log.e("PajdflixCache", "Nie udało się przygotować sesji", it)
            }
        }
        return session
    }

    @JvmOverloads
    fun endPlayback(context: Context, session: Long, diagnostics: PlaybackDiagnostics? = null) {
        val app = context.applicationContext
        desired.get()?.takeIf { it.session == session }?.let { desired.compareAndSet(it, null) }
        // This queue outlives the Activity. New playback waits for the previous cleanup.
        worker.execute {
            runCatching {
                synchronized(gate) {
                    if (activeSession == session) {
                        val started = android.os.SystemClock.elapsedRealtime()
                        stopAndClear(app)
                        activeSession = null
                        diagnostics?.event("payload_removed", fields = mapOf("cleanup_ms" to android.os.SystemClock.elapsedRealtime() - started))
                    }
                }
            }.onFailure {
                diagnostics?.event("cleanup_failed")
                android.util.Log.e("PajdflixCache", "Sprzątanie zostanie ponowione przy następnym otwarciu", it)
            }
        }
    }

    private data class CleanupTiming(val stopMs: Long, val clearMs: Long)

    private fun stopAndClear(context: Context): CleanupTiming {
        val started = android.os.SystemClock.elapsedRealtime()
        // Stop native writers and release file handles BEFORE deleting their storage.
        if (loaded) JniStreamingServerController.stopServerNative()
        val stopped = android.os.SystemClock.elapsedRealtime()
        activeSource = null
        ManagedStreamCache.clear(context.cacheDir)
        val cleared = android.os.SystemClock.elapsedRealtime()
        android.util.Log.i("PajdflixCache", "Usunięto pobrane dane zakończonej sesji")
        return CleanupTiming(stopped - started, cleared - stopped)
    }

    fun selectAttempt(session: Long, attempt: Int) {
        while (true) {
            val previous = desired.get()
            check(previous?.session == session) { "Sesja odtwarzania została zamknięta." }
            if (desired.compareAndSet(previous, Owner(session, attempt))) return
        }
    }

    @JvmOverloads
    fun playbackUrl(context: Context, session: Long, raw: String, attempt: Int = 0, diagnostics: PlaybackDiagnostics? = null): String {
        val app = context.applicationContext
        val queuedAt = android.os.SystemClock.elapsedRealtime()
        val owner = Owner(session, attempt)
        return worker.submit(Callable {
            synchronized(gate) {
                diagnostics?.event("server_queue_entered", attempt, fields = mapOf("queue_ms" to android.os.SystemClock.elapsedRealtime() - queuedAt))
                check(activeSession == session && desired.get() == owner) { "Próba odtwarzania została zamknięta." }
                val enteredAt = android.os.SystemClock.elapsedRealtime()
                val uri = Uri.parse(raw)
                if (uri.scheme == "http" && uri.host in setOf("127.0.0.1", "localhost") && uri.port == 11470) {
                    val identity = uri.encodedPath
                    val cleanup = if (activeSource != null && activeSource != identity) stopAndClear(app) else null
                    val cleanedAt = android.os.SystemClock.elapsedRealtime()
                    check(desired.get() == owner)
                    val base = ensure(app)
                    check(desired.get() == owner)
                    val refreshed = Uri.parse(base).buildUpon().encodedPath(uri.encodedPath).apply {
                        uri.queryParameterNames.filter { it !in setOf("_secure_cap", "_secure_exp") }.forEach { name ->
                            uri.getQueryParameters(name).forEach { appendQueryParameter(name, it) }
                        }
                    }.build().toString()
                    // A server restart creates a new capability. Old signed URLs cannot be reused.
                    val signed = sign(refreshed)
                    activeSource = identity
                    diagnostics?.event("server_prepared", attempt, fields = mapOf("queue_ms" to enteredAt - queuedAt,
                        "cleanup_ms" to cleanedAt - enteredAt, "stop_ms" to cleanup?.stopMs, "clear_ms" to cleanup?.clearMs,
                        "engine_ms" to android.os.SystemClock.elapsedRealtime() - cleanedAt))
                    signed
                } else raw
            }
        }).get()
    }

    fun ensure(context: Context): String = synchronized(gate) {
        if (!loaded) {
            try {
                System.loadLibrary("stream_server")
            } catch (failure: UnsatisfiedLinkError) {
                throw IllegalStateException("Silnik torrentów nie jest w tej kompilacji telefonu.", failure)
            }
            loaded = true
        }
        val app = context.applicationContext
        recoverLocked(app)
        val config = File(app.filesDir, "stream-config").apply { mkdirs() }
        val cache = File(app.cacheDir, "stream").apply { mkdirs() }
        JniStreamingServerController.startServerNative(
            app,
            config.absolutePath,
            cache.absolutePath,
            11470,
        )
    }

    fun sign(raw: String): String = synchronized(gate) {
        check(loaded) { "Silnik torrentów nie jest uruchomiony." }
        val signed = JniStreamingServerController.authorizeLocalMediaUrlNative(raw)
        if (!signed.contains("_secure_cap=")) {
            throw IllegalStateException("Silnik nie podpisał adresu źródła.")
        }
        signed
    }

    data class PreviewResult(val hash: String, val id: String, val ready: Boolean, val payloadReady: Boolean,
        val ageMs: Long, val supplemental: Boolean, val metadataMs: Long?, val videoBytes: Long?, val videoMs: Long?) {
        val videoRate: Long? get() {
            val bytes = videoBytes ?: return null
            val elapsed = videoMs ?: return null
            return (bytes * 1000 / elapsed.coerceAtLeast(1)).takeIf { payloadReady && bytes > 0 }
        }
    }

    suspend fun probeEpisode(candidates: List<PlaybackCandidate>, episodeId: String): List<PreviewResult> {
        val request = org.json.JSONArray(candidates.take(PARALLEL_PREVIEWS).map { previewCandidate(it, episodeId) })
        var results = emptyList<PreviewResult>()
        sourcePreviewRequest(request.toString(), 12_500L) { message ->
            val items = org.json.JSONArray(message)
            results = (0 until items.length()).map { previewResult(items.getJSONObject(it), 0L, false) }
            false
        }
        return results
    }

    data class StorageFailure(val available: Long, val required: Long, val message: String)

    fun storageFailure(candidate: PlaybackCandidate): StorageFailure? = try {
        JniStreamingServerController.recentStorageFailureNative(candidate.hash)?.let { response ->
            val data = org.json.JSONObject(response)
            StorageFailure(data.getLong("available_bytes"), data.getLong("required_bytes"), data.getString("message"))
        }
    } catch (_: UnsatisfiedLinkError) {
        null
    }

    fun startupRangeFlags(candidate: PlaybackCandidate, expectedEpisode: String?, stallMs: Long): Int = try {
        JniStreamingServerController.startupRangeFlagsNative(
            // Episode verification can correct the addon's file index in a season pack.
            candidate.hash, if (expectedEpisode != null) -1 else candidate.fileIndex.toIntOrNull() ?: -1,
            stallMs,
        )
    } catch (_: UnsatisfiedLinkError) {
        0
    }

    fun startupRangeDiagnostics(candidate: PlaybackCandidate, expectedEpisode: String?): org.json.JSONObject? = try {
        JniStreamingServerController.startupRangeDiagnosticsNative(
            candidate.hash, if (expectedEpisode != null) -1 else candidate.fileIndex.toIntOrNull() ?: -1,
        )?.let { org.json.JSONObject(it) }
    } catch (_: UnsatisfiedLinkError) {
        null
    }

    private fun previewCandidate(candidate: PlaybackCandidate, expectedEpisode: String?): org.json.JSONObject =
        org.json.JSONObject().put("id", candidate.identity).put("hash", candidate.hash)
                .put("file_index", candidate.fileIndex.toIntOrNull()?.takeIf { it >= 0 })
                .put("trackers", org.json.JSONArray(candidate.trackers))
                .put("expected_episode", expectedEpisode)

    private fun previewPrimary(candidate: PlaybackCandidate, expectedEpisode: String?): org.json.JSONObject =
        org.json.JSONObject().put("hash", candidate.hash).put("episode", expectedEpisode)
            .put("file_index", candidate.fileIndex.toIntOrNull()?.takeIf { it >= 0 })

    suspend fun previewSources(primary: PlaybackCandidate?, candidates: List<Pair<PlaybackCandidate, Boolean>>, expectedEpisode: String?,
        freshPayloadForMs: Long, rescue: Boolean = false, publish: (PreviewResult) -> Boolean) {
        val previews = org.json.JSONArray(candidates.map { (candidate, eligible) ->
            previewCandidate(candidate, expectedEpisode).put("eligible", eligible)
        })
        val primaryRequest = primary?.let { previewPrimary(it, expectedEpisode) }
        val request = org.json.JSONObject().put("previews", previews).put("fresh_payload_for_ms", freshPayloadForMs)
            .put("primary", primaryRequest).put("rescue", rescue)
        val accepted = sourcePreviewRequest(request.toString(), 23_500L) { message ->
            if (message == "null") return@sourcePreviewRequest false
            val update = org.json.JSONObject(message)
            publish(previewResult(update.getJSONObject("preview"), update.getLong("age_ms"),
                update.getBoolean("supplemental")))
        }
        if (!accepted) {
            val legacy = org.json.JSONArray(candidates.take(PARALLEL_PREVIEWS).map { (candidate, _) ->
                previewCandidate(candidate, expectedEpisode)
            })
            sourcePreviewRequest(legacy.toString(), 12_500L) { message ->
                val items = org.json.JSONArray(message)
                for (index in 0 until items.length()) {
                    if (!publish(previewResult(items.getJSONObject(index), 0L, false))) break
                }
                false
            }
        }
    }

    private fun previewResult(item: org.json.JSONObject, ageMs: Long, supplemental: Boolean): PreviewResult =
        PreviewResult(item.getString("hash"), item.getString("id"), item.getBoolean("ready"),
            item.optBoolean("payload_ready"), ageMs, supplemental, item.optionalLong("metadata_ms"),
            item.optJSONObject("video_sample")?.optionalLong("bytes"),
            item.optJSONObject("video_sample")?.optionalLong("elapsed_ms"))

    private fun org.json.JSONObject.optionalLong(key: String): Long? =
        optLong(key, -1).takeIf { it >= 0 }

    suspend fun confirmHandoffs(primary: PlaybackCandidate, candidates: List<Pair<PlaybackCandidate, Long>>,
        remainingMs: Long, expectedEpisode: String?, allowRefresh: Boolean, startupStallMs: Long): org.json.JSONObject? {
        val items = org.json.JSONArray(candidates.map { (candidate, ageMs) ->
            previewCandidate(candidate, expectedEpisode).put("age_ms", ageMs.takeIf { allowRefresh })
                .put("valid_for_ms", (SharedSourcePolicy.previewMaxAgeMs - ageMs).coerceAtLeast(0L))
        })
        val request = org.json.JSONObject().put("primary_hash", primary.hash).put("candidates", items)
            .put("remaining_ms", remainingMs)
        request.put("zero_payload_primary", previewPrimary(primary, expectedEpisode).put("startup_stall_ms", startupStallMs))
        var result: org.json.JSONObject? = null
        sourcePreviewRequest(request.toString(), remainingMs + 400L) { message ->
            result = org.json.JSONObject(message)
            false
        }
        return result
    }

    private suspend fun sourcePreviewRequest(request: String, timeoutMs: Long, consume: (String) -> Boolean): Boolean {
        val token = previewSequence.incrementAndGet()
        try {
            if (!JniStreamingServerController.startSourcePreviewNative(token, request)) return false
        } catch (_: UnsatisfiedLinkError) {
            return false
        }
        try {
            kotlinx.coroutines.withTimeoutOrNull(timeoutMs) {
                while (true) {
                    val result = JniStreamingServerController.takeSourcePreviewNative(token)
                    if (result == null) kotlinx.coroutines.delay(200)
                    else if (!consume(result)) break
                }
            }
        } finally {
            JniStreamingServerController.cancelSourcePreviewNative(token)
        }
        return true
    }
}
