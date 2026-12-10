package com.pajdflix.phone

import android.content.Context
import java.security.MessageDigest

object PlaybackProgress {
    internal const val PREFERENCES = "playback-progress-v1"
    internal fun key(selection: PlaybackSelection?, url: String): String {
        if (selection != null) return "${selection.mediaType}:${selection.mediaId}"
        // Do not persist addresses or access tokens for directly opened links.
        return "link:" + MessageDigest.getInstance("SHA-256").digest(url.toByteArray())
            .joinToString("") { "%02x".format(it) }
    }

    fun read(context: Context, key: String): Long = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
        .getLong(key, 0L).coerceAtLeast(0L)

    internal fun duration(context: Context, key: String): Long =
        context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE).getLong("duration:$key", 0L)

    fun fraction(context: Context, key: String): Float {
        val prefs = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
        val duration = prefs.getLong("duration:$key", 0)
        if (duration <= 0) return 0f
        return (prefs.getLong(key, 0).toDouble() / duration).coerceIn(0.0, 1.0).toFloat()
    }

    @JvmOverloads
    fun save(context: Context, key: String, position: Long, ended: Boolean, duration: Long = 0L) {
        val edit = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE).edit()
            .putLong(key, if (ended) 0L else position.coerceAtLeast(0L))
        if (duration > 0 && !key.startsWith("link:")) edit.putLong("duration:$key", duration)
        edit.apply()
    }
}
