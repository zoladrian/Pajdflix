package com.pajdflix.phone

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp

internal data class PlayerDetails(val title: Title?, val polish: PolishMovieText?, val loading: Boolean)

@Composable
internal fun PlayerPortraitPanel(
    displayName: String,
    selection: PlaybackSelection?,
    details: PlayerDetails,
    pendingEpisode: Episode?,
    notice: String?,
    seasonPreparationEnabled: Boolean,
    onSeasonPreparationChanged: (Boolean) -> Unit,
    onEpisode: (Title, Episode) -> Unit,
    modifier: Modifier = Modifier,
) {
    val title = details.title
    val episodes = remember(title, details.polish) {
        val catalog = title?.episodes.orEmpty()
        details.polish?.describeEpisodes(catalog) ?: catalog
    }
    val current = episodes.find { it.id == selection?.mediaId }
    val selected = pendingEpisode ?: current
    var displayedSeason by rememberSaveable(selection?.mediaId) { mutableStateOf<Int?>(null) }
    val seasons = episodes.map { it.season }.distinct()
    val season = pendingEpisode?.season ?: displayedSeason ?: current?.season ?: seasons.firstOrNull()
    val summary = details.polish?.description ?: title?.description?.takeUnless(String::isBlank)
    val heading = details.polish?.name ?: title?.name ?: displayName
    val amber = Color(0xFFE4A15A)
    LazyColumn(modifier, contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        item {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(heading, color = Color.White, style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.Bold)
                if (selected != null) {
                    Text("Sezon ${selected.season} · Odcinek ${selected.number} · ${selected.name}", color = amber)
                }
                if (summary != null) {
                    Text(summary, color = Color(0xFFDBD0C6), style = MaterialTheme.typography.bodyMedium)
                } else if (selection != null) {
                    Text(if (details.loading) "Wczytuję opis…" else "Opis jest niedostępny.", color = Color(0xFFB7A89A))
                }
                selected?.overview?.takeIf { it.isNotBlank() && it != summary }?.let { overview ->
                    Text(overview, color = Color(0xFFB7A89A), style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
        if (notice != null) item { Text(notice, color = amber, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
        if (selection?.mediaType == "series") {
            item {
                Text("Odcinki", color = Color.White, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                FilterChip(selected = seasonPreparationEnabled,
                    onClick = { onSeasonPreparationChanged(!seasonPreparationEnabled) },
                    label = { Text("Przygotowuj sezon") })
            }
            if (season != null && title != null) {
                item { EpisodeSeasons(seasons, season, enabled = pendingEpisode == null) { displayedSeason = it } }
                items(episodes.filter { it.season == season }, key = { it.id }) { episode ->
                    EpisodeRow(episode, selected = episode.id == selected?.id,
                        enabled = pendingEpisode == null && episode.id != selection.mediaId) { onEpisode(title, episode) }
                }
            } else {
                item { Text(if (details.loading) "Wczytuję listę odcinków…" else "Lista odcinków jest niedostępna.",
                    color = Color(0xFFB7A89A)) }
            }
        }
    }
}
