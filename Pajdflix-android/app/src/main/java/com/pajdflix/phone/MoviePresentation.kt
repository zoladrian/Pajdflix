package com.pajdflix.phone

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Star
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import coil.compose.AsyncImage

private val DetailInk = Color(0xFF12100E)
private val DetailPaper = Color(0xFFF5F0E9)
private val DetailMuted = Color(0xFFB7A89A)
private val ImdbGold = Color(0xFFF5C518)

@Composable
internal fun ImdbBadge(rating: String, compact: Boolean = false, modifier: Modifier = Modifier) {
    val score = imdbScore(rating) ?: return
    Row(
        modifier = modifier.then(if (compact) Modifier else Modifier
            .clip(RoundedCornerShape(8.dp))
            .background(Color(0x2612100E))
            .border(1.dp, ImdbGold.copy(alpha = 0.35f), RoundedCornerShape(8.dp))
            .padding(horizontal = 8.dp, vertical = 5.dp))
            .semantics(mergeDescendants = true) { contentDescription = "Ocena IMDb: $score na 10" },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (!compact) {
            Text("IMDb", color = DetailInk, fontWeight = FontWeight.Black, fontSize = 10.sp,
                modifier = Modifier.clip(RoundedCornerShape(3.dp)).background(ImdbGold).padding(horizontal = 4.dp, vertical = 2.dp))
        }
        Icon(Icons.Filled.Star, contentDescription = null, tint = if (compact) StartMuted else ImdbGold,
            modifier = Modifier.size(14.dp))
        Text(score, color = if (compact) StartPaper else DetailPaper, fontSize = if (compact) 14.sp else 16.sp,
            fontWeight = FontWeight.Bold)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun MovieHeader(title: Title, displayName: String, genres: List<String>, animatePoster: Boolean) {
    val uriHandler = LocalUriHandler.current
    Box(Modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(Color(0xFF2C241C))) {
        AsyncImage(
            model = title.background ?: title.poster,
            contentDescription = null,
            contentScale = ContentScale.Crop,
            alpha = 0.32f,
            modifier = Modifier.matchParentSize(),
        )
        Box(Modifier.matchParentSize().background(Brush.verticalGradient(listOf(
            DetailInk.copy(alpha = 0.15f), DetailInk.copy(alpha = 0.94f),
        ))))
        Column(Modifier.fillMaxWidth().padding(20.dp), verticalArrangement = Arrangement.spacedBy(16.dp)) {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(if (title.type == "series") "SERIAL" else "FILM", color = Color(0xFFE4A15A),
                    fontSize = 11.sp, fontWeight = FontWeight.Bold, letterSpacing = 2.sp)
                Text(displayName, color = DetailPaper, fontSize = 29.sp, lineHeight = 34.sp, fontWeight = FontWeight.Bold)
                if (displayName != title.name) {
                    Text(title.name, color = DetailMuted, fontSize = 13.sp, lineHeight = 18.sp)
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(16.dp), verticalAlignment = Alignment.CenterVertically) {
                DetailPoster(title, displayName, animatePoster)
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    val facts = listOf(title.year, title.runtime.takeIf { it.isNotBlank() }?.let {
                        if (it.all(Char::isDigit)) "$it min" else it
                    }).filterNotNull().filter { it.isNotBlank() && it != "null" }
                    if (facts.isNotEmpty()) {
                        Text(facts.joinToString("  ·  "), color = DetailPaper, fontSize = 15.sp, fontWeight = FontWeight.Medium)
                    }
                    val id = title.id.substringBefore(':')
                    ImdbBadge(title.rating, modifier = if (Regex("tt[0-9]{7,}").matches(id)) {
                        Modifier.clickable(onClickLabel = "Otwórz stronę filmu w IMDb") {
                            uriHandler.openUri("https://www.imdb.com/title/$id/")
                        }
                    } else Modifier)
                }
            }
            if (genres.isNotEmpty()) {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(7.dp), verticalArrangement = Arrangement.spacedBy(7.dp)) {
                    genres.forEach { genre ->
                        Text(genre, color = DetailPaper, fontSize = 12.sp,
                            modifier = Modifier.clip(RoundedCornerShape(20.dp)).background(Color(0x22FFFFFF))
                                .padding(horizontal = 11.dp, vertical = 6.dp))
                    }
                }
            }
        }
    }
}

@Composable
private fun DetailPoster(title: Title, displayName: String, animate: Boolean) {
    val entrance = remember(title.id, animate) { Animatable(if (animate) 0f else 1f) }
    LaunchedEffect(entrance) {
        if (animate) entrance.animateTo(1f, tween(260, easing = FastOutSlowInEasing))
    }
    Box(Modifier.size(112.dp, 168.dp).clip(RoundedCornerShape(10.dp)).background(Color(0xFF2C241C))) {
        AsyncImage(
            model = title.poster,
            contentDescription = "Plakat: $displayName",
            contentScale = ContentScale.Crop,
            modifier = Modifier.fillMaxSize().graphicsLayer {
                val remaining = 1f - entrance.value
                translationY = 10.dp.toPx() * remaining
                scaleX = 1f - 0.07f * remaining
                scaleY = scaleX
                alpha = 1f - 0.25f * remaining
            },
        )
    }
}

@Composable
internal fun MovieSearchResult(title: Title, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 18.dp, vertical = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(14.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        AsyncImage(title.poster, contentDescription = null, contentScale = ContentScale.Crop,
            modifier = Modifier.size(52.dp, 78.dp).background(StartSurface))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            Text(title.name, color = StartPaper, fontSize = 16.sp, fontWeight = FontWeight.SemiBold,
                maxLines = 2, overflow = TextOverflow.Ellipsis)
            val kind = if (title.type == "series") "Serial" else "Film"
            val caption = if (title.year.isBlank()) kind else "$kind · ${title.year}"
            Text(caption, color = StartMuted, fontSize = 12.sp)
        }
        ImdbBadge(title.rating, compact = true)
    }
}
