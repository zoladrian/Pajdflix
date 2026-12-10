package com.pajdflix.phone

import android.content.Context
import android.os.SystemClock
import android.util.Log
import org.json.JSONObject
import java.io.File
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

class PlaybackDiagnostics(context: Context, val selection: PlaybackSelection?) {
    val sessionId: String = selection?.sessionId?.takeIf { it.isNotBlank() } ?: UUID.randomUUID().toString()
    private val startedAt = selection?.clickedAt?.takeIf { it > 0 } ?: SystemClock.elapsedRealtime()
    private val directory = File(context.applicationContext.filesDir, "playback-logs")
    private val configuration = selection?.let(SourceHistory::configuration)
    private val packageInfo = context.packageManager.getPackageInfo(context.packageName, 0)

    fun event(name: String, attempt: Int = 0, candidate: PlaybackCandidate? = null, fields: Map<String, Any?> = emptyMap()) {
        val record = JSONObject().put("schema_version", 1).put("platform", "android")
            .put("startup_policy_version", SharedSourcePolicy.version)
            .put("event", name).put("session_id", sessionId).put("attempt", attempt)
            .put("app_version", packageInfo.versionName).put("build", androidx.core.content.pm.PackageInfoCompat.getLongVersionCode(packageInfo))
            .put("utc_ms", System.currentTimeMillis()).put("elapsed_ms", SystemClock.elapsedRealtime() - startedAt)
            .put("configuration_key", configuration)
        candidate?.let {
            record.put("source_id", it.identity).put("source_provider", it.provider).put("quality", it.quality).put("version", it.version)
                .put("score", it.score).put("seeders", it.seeders).put("size_bytes", it.sizeBytes)
                .put("reported_seeders", it.seeders).put("seeders_source", "addon_reported")
                .put("rank_reasons", org.json.JSONArray(it.reasons))
        }
        fields.forEach { (key, value) -> record.put(key, value) }
        val line = record.toString()
        Log.i("PajdflixStartup", line)
        try {
            writer.execute {
                try {
                    directory.mkdirs()
                    val current = File(directory, "playback.jsonl")
                    if (current.length() + line.toByteArray(Charsets.UTF_8).size > 5 * 1024 * 1024) {
                        val previous = File(directory, "playback.1.jsonl").toPath()
                        val older = File(directory, "playback.2.jsonl").toPath()
                        java.nio.file.Files.deleteIfExists(older)
                        if (java.nio.file.Files.exists(previous)) java.nio.file.Files.move(previous, older)
                        java.nio.file.Files.move(current.toPath(), previous)
                    }
                    val dropped = droppedEvents.getAndSet(0)
                    val serialized = if (dropped == 0) line else JSONObject(line).put("dropped_events", dropped).toString()
                    current.appendText(serialized + "\n", Charsets.UTF_8)
                } catch (_: Exception) {
                    Log.e("PajdflixStartup", "diagnostic_write_failed")
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            droppedEvents.incrementAndGet()
        }
    }

    companion object {
        fun export(context: Context, destination: android.net.Uri) {
            val app = context.applicationContext
            writer.submit {
                val output = requireNotNull(app.contentResolver.openOutputStream(destination))
                java.util.zip.ZipOutputStream(output).use { zip ->
                    File(app.filesDir, "playback-logs").listFiles()?.filter { it.name.matches(Regex("playback(?:\\.[12])?\\.jsonl")) }
                        ?.sortedBy { it.name }?.forEach { file ->
                            zip.putNextEntry(java.util.zip.ZipEntry(file.name))
                            file.inputStream().use { it.copyTo(zip) }
                            zip.closeEntry()
                        }
                }
            }.get()
        }

        private val droppedEvents = AtomicInteger()
        private val writer = ThreadPoolExecutor(1, 1, 0, TimeUnit.SECONDS, ArrayBlockingQueue(512)) { task ->
            Thread(task, "playback-diagnostics").apply { isDaemon = true }
        }
    }
}
