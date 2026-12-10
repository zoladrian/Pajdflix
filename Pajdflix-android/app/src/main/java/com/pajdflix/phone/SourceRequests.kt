package com.pajdflix.phone

import kotlinx.coroutines.suspendCancellableCoroutine
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicReference
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

internal object SourceRequests {
    private val executor = Executors.newFixedThreadPool(8) { task -> Thread(task, "source-lookup").apply { isDaemon = true } }

    suspend fun get(address: String): String = suspendCancellableCoroutine { continuation ->
        val active = AtomicReference<HttpURLConnection?>()
        val request = executor.submit {
            var connection: HttpURLConnection? = null
            try {
                if (!continuation.isActive) return@submit
                connection = URL(address).openConnection() as HttpURLConnection
                active.set(connection)
                if (!continuation.isActive) return@submit
                connection.connectTimeout = 8_000
                connection.readTimeout = 12_000
                connection.setRequestProperty("Accept", "application/json")
                connection.setRequestProperty("User-Agent", "Pajdflix/Android")
                check(connection.responseCode in 200..299) { "Dostawca źródeł odpowiedział ${connection.responseCode}" }
                val body = connection.inputStream.bufferedReader(Charsets.UTF_8).use { reader ->
                    val result = StringBuilder()
                    val buffer = CharArray(8_192)
                    while (continuation.isActive) {
                        val count = reader.read(buffer)
                        if (count < 0) break
                        check(result.length + count <= 4 * 1024 * 1024) { "Lista źródeł jest za duża" }
                        result.append(buffer, 0, count)
                    }
                    result.toString()
                }
                if (continuation.isActive) continuation.resume(body)
            } catch (failure: Exception) {
                if (continuation.isActive) continuation.resumeWithException(failure)
            } finally {
                active.set(null)
                connection?.disconnect()
            }
        }
        continuation.invokeOnCancellation {
            active.getAndSet(null)?.disconnect()
            request.cancel(true)
        }
    }
}
