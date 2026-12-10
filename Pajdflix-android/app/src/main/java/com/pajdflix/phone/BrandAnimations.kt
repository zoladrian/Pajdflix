package com.pajdflix.phone

import android.animation.ValueAnimator
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.media3.exoplayer.DefaultLoadControl
import kotlin.math.PI
import kotlin.math.cos
import kotlinx.coroutines.delay

private val BrandRed = Color(0xFFE50914)
private const val IntroDurationMs = 3_000

private fun smoothStep(fraction: Float): Float {
    val t = fraction.coerceIn(0f, 1f)
    return t * t * (3f - 2f * t)
}

private fun DrawScope.drawBrandWordmark(mark: Painter, letters: Painter, shift: Float, reveal: Float, markAlpha: Float) {
    val scale = size.width / 660f
    translate(left = (303f - 264f * shift) * scale) {
        with(mark) { draw(Size(54f * scale, size.height), alpha = markAlpha) }
    }
    clipRect(left = 100f * scale, right = (100f + 485f * reveal) * scale) {
        with(letters) { draw(size) }
    }
}

@Composable
internal fun PajdflixIntro(onFinished: () -> Unit) {
    val clock = remember { Animatable(0f) }
    val mark = painterResource(R.drawable.pajdflix_intro_mark)
    val letters = painterResource(R.drawable.pajdflix_intro_letters)
    LaunchedEffect(Unit) {
        clock.animateTo(IntroDurationMs.toFloat(), tween(IntroDurationMs, easing = LinearEasing))
        onFinished()
    }
    BoxWithConstraints(
        Modifier.fillMaxSize().background(Color.Black)
            .clickable(role = Role.Button, onClickLabel = "Pomiń intro", onClick = onFinished)
            .semantics { contentDescription = "Intro Pajdflix" },
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.width(minOf(maxWidth * 0.9f, maxHeight * 3f, 1_200.dp)).aspectRatio(3f)) {
            val elapsed = clock.value
            val shift = smoothStep((elapsed - 1_100f) / 1_150f)
            val reveal = smoothStep((elapsed - 1_250f) / 1_100f)
            drawBrandWordmark(mark, letters, shift, reveal, smoothStep(elapsed / 500f))
        }
    }
}

@Composable
internal fun PajdflixStartLogo() {
    val expansion = remember { Animatable(0f) }
    var playRequest by remember { mutableIntStateOf(0) }
    val expandedHitArea by remember { derivedStateOf { expansion.value > 0.22f } }
    val motionEnabled = remember { ValueAnimator.areAnimatorsEnabled() }
    val mark = painterResource(R.drawable.pajdflix_intro_mark)
    val letters = painterResource(R.drawable.pajdflix_intro_letters)
    LaunchedEffect(playRequest) {
        if (playRequest == 0) return@LaunchedEffect
        if (motionEnabled) expansion.animateTo(1f, tween(640, easing = LinearEasing))
        else expansion.snapTo(1f)
        delay(10_000)
        if (motionEnabled) expansion.animateTo(0f, tween(540, easing = LinearEasing))
        else expansion.snapTo(0f)
    }
    BoxWithConstraints(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
        val wordWidth = minOf(maxWidth, 192.dp)
        Canvas(Modifier.width(wordWidth).aspectRatio(3f)) {
            val phase = expansion.value
            drawBrandWordmark(mark, letters, smoothStep(phase),
                smoothStep((phase - 0.12f) / 0.88f), markAlpha = 1f)
        }
        Box(
            Modifier.width(if (expandedHitArea) wordWidth else 48.dp).height(48.dp)
                .clickable(role = Role.Button, onClickLabel = "Pokaż pełne logo") { playRequest++ }
                .semantics { contentDescription = "Pajdflix" },
        )
    }
}

private fun pulse(elapsed: Float, period: Float): Float =
    1f - 0.275f * (1f - cos(2 * PI * elapsed / period).toFloat())

@Composable
internal fun PajdflixMovieLoading(modifier: Modifier, controlsVisible: Boolean, episodeLabel: String?, subtitleNotice: String?,
    bufferedMs: Long, receivedBytes: Long, checkingDownload: Boolean, receivingData: Boolean) {
    val motionEnabled = remember { ValueAnimator.areAnimatorsEnabled() }
    val cycle = if (motionEnabled) {
        rememberInfiniteTransition(label = "Pajdflix loading").animateFloat(
            initialValue = 0f,
            targetValue = 26_000f,
            animationSpec = infiniteRepeatable(tween(26_000, easing = LinearEasing)),
            label = "Loading clock",
        )
    } else null
    val ring = painterResource(R.drawable.pajdflix_loading_ring)
    val mark = painterResource(R.drawable.pajdflix_loading_mark)
    BoxWithConstraints(modifier.background(Color(0xFF050505))) {
        val availableHeight = if (controlsVisible) (maxHeight / 2 - 20.dp).coerceAtLeast(0.dp) else maxHeight
        val artFraction = if (availableHeight < 110.dp) {
            if (subtitleNotice == null) 0.34f else 0.20f
        } else if (subtitleNotice == null) 0.50f else 0.38f
        val artSize = minOf(110.dp, availableHeight * artFraction, maxWidth * 0.6f)
        val gap = minOf(24.dp, availableHeight * 0.1f)
        val bufferBarWidth = minOf(180.dp, maxWidth * 0.70f)
        Column(
            modifier = Modifier.align(Alignment.TopCenter).height(availableHeight),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Canvas(Modifier.size(artSize)) {
                val elapsed = cycle?.value ?: 0f
                drawCircle(BrandRed.copy(alpha = 0.09f), radius = size.width * 51f / 120f,
                    style = Stroke(size.width * 3f / 120f))
                rotate(360f * (elapsed % 1_300f) / 1_300f) { with(ring) { draw(size) } }
                with(mark) { draw(size, alpha = pulse(elapsed, 2_600f)) }
            }
            Spacer(Modifier.height(gap))
            val stage = when {
                checkingDownload -> "Sprawdzanie pobierania…"
                episodeLabel != null -> "Przygotowywanie odcinka…"
                else -> "Przygotowywanie filmu…"
            }
            Text(
                episodeLabel?.let { "$it · $stage" } ?: stage,
                color = Color(0xFFD5D5D5),
                fontSize = 12.sp,
                textAlign = TextAlign.Center,
            )
            if (checkingDownload && availableHeight >= 72.dp) {
                val targetMs = DefaultLoadControl.DEFAULT_BUFFER_FOR_PLAYBACK_MS
                LinearProgressIndicator(
                    progress = { (bufferedMs.toFloat() / targetMs).coerceIn(0f, 1f) },
                    modifier = Modifier.padding(top = 8.dp).width(bufferBarWidth),
                    color = BrandRed,
                    trackColor = Color(0xFF353535),
                )
                val transfer = if (receivingData) "Dane docierają" else "Czekam na dane"
                val buffer = if (bufferedMs > 0) "  ·  Bufor %.1f s".format(bufferedMs / 1_000.0) else ""
                val bytes = if (receivedBytes > 0) "  ·  %.1f MiB".format(receivedBytes / 1_048_576.0) else ""
                Text(transfer + buffer + bytes, modifier = Modifier.padding(top = 3.dp), color = StartMuted,
                    fontSize = 11.sp, textAlign = TextAlign.Center)
            }
            subtitleNotice?.let {
                Text(it, modifier = Modifier.padding(start = 12.dp, top = 6.dp, end = 12.dp),
                    color = StartMuted, fontSize = 11.sp, textAlign = TextAlign.Center)
            }
        }
    }
}
