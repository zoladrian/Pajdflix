package com.pajdflix.phone

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.BrightnessHigh
import androidx.compose.material.icons.filled.FastForward
import androidx.compose.material.icons.filled.FastRewind
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.LockOpen
import androidx.compose.material.icons.filled.SkipNext
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.roundToInt

internal data class SeekFlash(val forward: Boolean, val seconds: Int)

internal class DoubleTapSeekState(private val accumulationWindowMs: Long = 1_200L) {
    private var lastForward: Boolean? = null
    private var lastAtMs = 0L
    private var seconds = 0

    fun seek(forward: Boolean, nowMs: Long, positionMs: Long, durationMs: Long): Pair<Long, Int> {
        seconds = if (lastForward == forward && nowMs - lastAtMs in 0..accumulationWindowMs) seconds + 10 else 10
        lastForward = forward
        lastAtMs = nowMs
        val stepMs = if (forward) 10_000L else -10_000L
        val maximum = durationMs.takeIf { it > 0 } ?: Long.MAX_VALUE
        return (positionMs + stepMs).coerceIn(0L, maximum) to seconds
    }

    fun reset() {
        lastForward = null
        lastAtMs = 0L
        seconds = 0
    }
}

internal class HorizontalScrubState {
    private var originMs = 0L
    private var distance = 0f
    private var targetMs: Long? = null

    fun drag(fraction: Float, positionMs: Long, durationMs: Long): Long? {
        if (durationMs <= 0) return null
        if (targetMs == null) {
            originMs = positionMs
            targetMs = originMs
        }
        distance += fraction
        targetMs = (originMs + (distance * durationMs * 0.55f).toLong()).coerceIn(0L, durationMs)
        return targetMs
    }

    fun finish(): Long? = targetMs.also { reset() }

    fun reset() {
        originMs = 0L
        distance = 0f
        targetMs = null
    }
}

internal fun formatSeekSeconds(seconds: Int): String {
    val abs = kotlin.math.abs(seconds)
    val unit = when {
        abs == 1 -> "sekundę"
        abs % 10 in 2..4 && abs % 100 !in 12..14 -> "sekundy"
        else -> "sekund"
    }
    return "$abs $unit"
}

@Composable
internal fun PlayerGestureHud(
    seekFlash: SeekFlash?,
    brightness: Float?,
    volume: Float?,
    scrubHint: String?,
    speedBoost: Boolean,
    skipLabel: String?,
    nextEpisodeLabel: String?,
    controlsVisible: Boolean,
    onSkip: () -> Unit,
    onNextEpisode: () -> Unit,
    onLock: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(modifier.fillMaxSize()) {
        AnimatedVisibility(
            visible = seekFlash != null,
            enter = fadeIn(),
            exit = fadeOut(),
            modifier = Modifier
                .align(if (seekFlash?.forward == true) Alignment.CenterEnd else Alignment.CenterStart)
                .fillMaxHeight()
                .fillMaxWidth(0.42f)
                .background(Color(0x55000000)),
        ) {
            val flash = seekFlash
            Column(
                Modifier.fillMaxSize(),
                verticalArrangement = Arrangement.Center,
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Icon(
                    if (flash?.forward == true) Icons.Filled.FastForward else Icons.Filled.FastRewind,
                    contentDescription = null,
                    tint = Color.White,
                    modifier = Modifier.size(40.dp),
                )
                Text(
                    text = formatSeekSeconds(flash?.seconds ?: 10),
                    color = Color.White,
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }

        if (brightness != null) {
            GestureMeter(
                icon = Icons.Filled.BrightnessHigh,
                label = "Jasność",
                progress = brightness,
                modifier = Modifier.align(Alignment.CenterStart).padding(start = 16.dp),
            )
        }
        if (volume != null) {
            GestureMeter(
                icon = if (volume == 0f) Icons.AutoMirrored.Filled.VolumeOff else Icons.AutoMirrored.Filled.VolumeUp,
                label = "Głośność",
                progress = volume,
                modifier = Modifier.align(Alignment.CenterEnd).padding(end = 16.dp),
            )
        }
        if (scrubHint != null) {
            Text(
                scrubHint,
                color = Color.White,
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold,
                modifier = Modifier
                    .align(Alignment.Center)
                    .background(Color(0xDD12100E), RoundedCornerShape(12.dp))
                    .padding(horizontal = 16.dp, vertical = 10.dp),
            )
        }
        AnimatedVisibility(
            visible = speedBoost,
            enter = fadeIn(),
            exit = fadeOut(),
            modifier = Modifier.align(Alignment.TopCenter).padding(top = 48.dp),
        ) {
            Text(
                "2×",
                color = Color.White,
                fontSize = 18.sp,
                fontWeight = FontWeight.Bold,
                modifier = Modifier
                    .background(Color(0xDD12100E), RoundedCornerShape(20.dp))
                    .padding(horizontal = 14.dp, vertical = 8.dp),
            )
        }

        if (controlsVisible) {
            IconButton(
                onClick = onLock,
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .padding(8.dp)
                    .background(Color(0xBB12100E), CircleShape),
            ) {
                Icon(Icons.Filled.LockOpen, contentDescription = "Zablokuj ekran", tint = Color.White)
            }
        }

        Column(
            Modifier
                .align(Alignment.BottomEnd)
                .padding(end = 16.dp, bottom = if (controlsVisible) 120.dp else 72.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            horizontalAlignment = Alignment.End,
        ) {
            if (skipLabel != null) {
                TextButton(
                    onClick = onSkip,
                    modifier = Modifier
                        .background(Color(0xDD1A1714), RoundedCornerShape(24.dp))
                        .widthIn(min = 140.dp),
                ) {
                    Text(skipLabel, color = Color.White, fontWeight = FontWeight.SemiBold)
                }
            }
            if (nextEpisodeLabel != null) {
                TextButton(
                    onClick = onNextEpisode,
                    modifier = Modifier
                        .background(Color(0xDD1A1714), RoundedCornerShape(24.dp))
                        .widthIn(min = 140.dp),
                ) {
                    Icon(Icons.Filled.SkipNext, contentDescription = null, tint = Color(0xFFE4A15A))
                    Text("  $nextEpisodeLabel", color = Color.White, fontWeight = FontWeight.SemiBold)
                }
            }
        }
    }
}

@Composable
internal fun PlayerScreenLock(
    unlockVisible: Boolean,
    onRevealUnlock: () -> Unit,
    onUnlock: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(modifier) {
        Box(
            Modifier
                .fillMaxSize()
                .semantics {
                    contentDescription = "Ekran zablokowany"
                    if (!unlockVisible) {
                        onClick(label = "Pokaż przycisk odblokowania") {
                            onRevealUnlock()
                            true
                        }
                    }
                }
                .pointerInput(onRevealUnlock) {
                    awaitEachGesture {
                        val down = awaitFirstDown()
                        down.consume()
                        var tap = true
                        val slop = viewConfiguration.touchSlop
                        do {
                            val event = awaitPointerEvent()
                            val pointer = event.changes.firstOrNull { it.id == down.id }
                            if (event.changes.size != 1 || pointer == null ||
                                (pointer.position - down.position).getDistance() > slop ||
                                pointer.uptimeMillis - down.uptimeMillis >= viewConfiguration.longPressTimeoutMillis
                            ) tap = false
                            event.changes.forEach { it.consume() }
                        } while (event.changes.any { it.pressed })
                        if (tap) onRevealUnlock()
                    }
                },
        )
        AnimatedVisibility(
            visible = unlockVisible,
            enter = fadeIn(),
            exit = fadeOut(),
            modifier = Modifier
                .align(Alignment.TopCenter)
                .safeDrawingPadding()
                .padding(top = 12.dp),
        ) {
            TextButton(
                enabled = unlockVisible,
                onClick = onUnlock,
                colors = ButtonDefaults.textButtonColors(containerColor = Color(0xEF211B16)),
            ) {
                Icon(Icons.Filled.Lock, contentDescription = null, tint = Color(0xFFE4A15A),
                    modifier = Modifier.size(18.dp))
                Text("Odblokuj ekran", color = Color.White, fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(start = 8.dp))
            }
        }
    }
}

@Composable
private fun GestureMeter(
    icon: ImageVector,
    label: String,
    progress: Float,
    modifier: Modifier = Modifier,
) {
    val level = progress.coerceIn(0f, 1f)
    val percentage = (level * 100).roundToInt()
    Column(
        modifier
            .clearAndSetSemantics { contentDescription = "$label, $percentage%" }
            .background(Color(0xEF211B16), RoundedCornerShape(24.dp))
            .padding(horizontal = 10.dp, vertical = 10.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
        Box(
            Modifier
                .size(width = 6.dp, height = 56.dp)
                .clip(CircleShape)
                .background(Color(0x40FFFFFF)),
        ) {
            Box(
                Modifier
                    .align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .fillMaxHeight(level)
                    .background(Color(0xFFE4A15A), CircleShape),
            )
        }
        Text("$percentage%", color = Color.White, fontSize = 11.sp, lineHeight = 14.sp,
            fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center,
            modifier = Modifier.widthIn(min = 29.dp))
    }
}
