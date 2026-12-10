package com.pajdflix.phone

import android.content.Context
import android.animation.ValueAnimator
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.findViewTreeLifecycleOwner
import coil.compose.AsyncImage
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext

internal val StartInk = Color(0xFF090909)
internal val StartPaper = Color(0xFFEDEDED)
internal val StartMuted = Color(0xFFB4B4B4)
internal val StartLine = Color(0xFF363636)
internal val StartRed = Color(0xFFE64B51)
internal val StartSurface = Color(0xFF191919)

private data class RecentCard(val entry: RecentPlayback, val title: Title, val progress: Float)
internal data class FeaturedTitles(val titles: List<Title>? = null, val failed: Boolean = false)

internal class StartGenreFeed(
    private val context: Context,
    private val scope: CoroutineScope,
    private val children: Boolean,
    movieGenres: List<String>,
    seriesGenres: List<String>,
) {
    private val movies = Cinemeta.catalogGenres(children, "movie", movieGenres)
    private val series = Cinemeta.catalogGenres(children, "series", seriesGenres)
    private val previews = mutableStateMapOf<Pair<String, String>, FeaturedTitles>()
    private val slots = Semaphore(3)

    fun rows(type: String): List<Pair<String, String>> = if (type == "series") series else movies

    fun preview(type: String, genre: String): FeaturedTitles = previews[type to genre] ?: FeaturedTitles()

    fun load(type: String, genre: String) {
        val id = type to genre
        if (id in previews) return
        previews[id] = FeaturedTitles()
        scope.launch {
            val titles = try {
                slots.withPermit { withContext(Dispatchers.IO) { Cinemeta.titlesInGenre(children, type, genre) } }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                previews[id] = FeaturedTitles(failed = true)
                return@launch
            }
            previews[id] = FeaturedTitles(titles)
            if (titles.isNotEmpty()) previews[id] = FeaturedTitles(MovieMetadata.previews(context, titles))
        }
    }
}

@Composable
internal fun rememberStartGenreFeed(children: Boolean, movies: List<String>, series: List<String>): StartGenreFeed =
    key(children, movies, series) {
        val scope = rememberCoroutineScope()
        val context = LocalContext.current.applicationContext
        remember(context, scope) { StartGenreFeed(context, scope, children, movies, series) }
    }

@Composable
internal fun StartPage(
    children: Boolean,
    genres: StartGenreFeed,
    headerModifier: Modifier,
    startRevealed: Boolean,
    onOpenCatalog: (String) -> Unit,
    onOpen: (Title) -> Unit,
) {
    val context = LocalContext.current
    val recent = rememberRecentCards(children)
    val movies = rememberFeatured("movie", children)
    val series = rememberFeatured("series", children)
    Column(Modifier.fillMaxSize()) {
        Box(headerModifier.fillMaxWidth().height(64.dp), contentAlignment = Alignment.Center) {
            PajdflixStartLogo()
        }
        StartDivider()
        LazyColumn(Modifier.weight(1f), contentPadding = PaddingValues(bottom = 18.dp)) {
            if (recent == null || recent.isNotEmpty()) {
                item(key = "recent") {
                    RailHeader("Ostatnio oglądane")
                    if (recent == null) {
                        PosterPlaceholderRail(wide = true)
                    } else ArtworkRail {
                        itemsIndexed(recent, key = { _, card -> card.entry.key }) { index, card ->
                            val episode = card.title.episodes.firstOrNull { it.id == card.entry.videoId }
                            StartCard(
                                name = card.title.name,
                                artwork = episode?.thumbnail ?: card.title.background ?: card.title.poster,
                                caption = card.entry.episodeLabel ?: card.title.year,
                                rating = card.title.rating,
                                progress = card.progress,
                                wide = true,
                                revealDelayMs = minOf(index, 4) * 38,
                                startRevealed = startRevealed,
                                onOpen = {
                                    if (card.entry.type == "series") {
                                        context.getSharedPreferences("pajdflix", Context.MODE_PRIVATE).edit()
                                            .putString("episode:${card.title.id}", card.entry.videoId).apply()
                                    }
                                    onOpen(card.title)
                                },
                            )
                        }
                    }
                }
            }
            item(key = "movies") {
                FeaturedRail("Filmy", movies, startRevealed, onOpen,
                    onAll = { onOpenCatalog("movie") })
            }
            item(key = "series") {
                FeaturedRail("Seriale", series, startRevealed, onOpen,
                    onAll = { onOpenCatalog("series") })
            }
            for ((type, heading) in listOf("movie" to "Filmy według gatunku", "series" to "Seriale według gatunku")) {
                item(key = "$type-genres") {
                    GenreSectionHeader(heading)
                }
                items(genres.rows(type), key = { (genre, _) -> "$type-genre-$genre" }) { (genre, label) ->
                    LaunchedEffect(genres, type, genre) { genres.load(type, genre) }
                    GenreLabel(label)
                    PreviewRail(genres.preview(type, genre), onOpen)
                }
            }
        }
    }
}

@Composable
internal fun CatalogPage(
    children: Boolean,
    type: String,
    genres: List<String>,
    onBack: () -> Unit,
    onOpen: (Title) -> Unit,
) {
    val context = LocalContext.current
    var rows by remember(children, type, genres) { mutableStateOf<List<CatalogRow>?>(null) }
    var failed by remember(children, type, genres) { mutableStateOf(false) }
    LaunchedEffect(children, type, genres) {
        val result = try {
            withContext(Dispatchers.IO) { Cinemeta.board(children, type, genres) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            failed = true
            return@LaunchedEffect
        }
        rows = result
        val enriched = MovieMetadata.previews(context, result.flatMap { it.items }).associateBy { it.id }
        rows = result.map { row -> row.copy(items = row.items.map { enriched[it.id] ?: it }) }
    }
    Column(Modifier.fillMaxSize()) {
        BrowseHeader(if (type == "series") "Seriale" else "Filmy") {
            StartLink("Start", "←", onBack)
        }
        LazyColumn(Modifier.weight(1f), contentPadding = PaddingValues(bottom = 18.dp)) {
            val content = rows.orEmpty().filter { it.items.isNotEmpty() }
            when {
                failed -> item { CatalogueMessage("Nie udało się wczytać katalogu.") }
                rows == null -> item { LoadingRail() }
                content.isEmpty() -> item { CatalogueMessage("Brak tytułów w wybranych gatunkach.") }
                else -> items(content, key = { it.title }) { row ->
                    GenreLabel(row.title)
                    TitleRail(row.items, onOpen)
                    Spacer(Modifier.height(10.dp))
                    StartDivider()
                }
            }
        }
    }
}

@Composable
private fun rememberFeatured(type: String, children: Boolean): FeaturedTitles {
    val context = LocalContext.current
    var preview by remember(type, children) { mutableStateOf(FeaturedTitles()) }
    LaunchedEffect(type, children) {
        val result = try {
            withContext(Dispatchers.IO) { Cinemeta.featured(type, children) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            preview = FeaturedTitles(failed = true)
            return@LaunchedEffect
        }
        preview = FeaturedTitles(result)
        preview = FeaturedTitles(MovieMetadata.previews(context, result))
    }
    return preview
}

@Composable
private fun rememberRecentCards(children: Boolean): List<RecentCard>? {
    val context = LocalContext.current
    val lifecycle = LocalView.current.findViewTreeLifecycleOwner()?.lifecycle
    var resumeCount by remember { mutableIntStateOf(0) }
    var cards by remember(children) { mutableStateOf<List<RecentCard>?>(null) }
    DisposableEffect(lifecycle) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) resumeCount++
        }
        lifecycle?.addObserver(observer)
        onDispose { lifecycle?.removeObserver(observer) }
    }
    LaunchedEffect(resumeCount, children) {
        val previous = cards.orEmpty().associateBy { it.entry.key }
        val entries = withContext(Dispatchers.IO) { RecentPlaybackHistory.recent(context) }
        val cached = withContext(Dispatchers.IO) {
            entries.mapNotNull { entry ->
                val name = PolishMetadata.cached(context, entry.titleId)?.name ?: entry.name
                val title = previous[entry.key]?.title ?: name?.let {
                    Title(entry.titleId, entry.type, it, null, "", "", "",
                        emptySet(), emptyList(), emptyList(), "", "")
                }
                title?.takeIf { !children || Cinemeta.isForChildren(it) }?.let {
                    RecentCard(entry, it, PlaybackProgress.fraction(context, "${entry.type}:${entry.videoId}"))
                }
            }.associateBy { it.entry.key }
        }
        if (cached.isNotEmpty() || entries.isEmpty()) cards = entries.mapNotNull { cached[it.key] }
        cards = coroutineScope {
            entries.map { entry ->
                async(Dispatchers.IO) {
                    val saved = previous[entry.key]?.title?.takeIf { it.background != null || it.poster != null }
                    val title = saved ?: try {
                        Cinemeta.meta(entry.type, entry.titleId).takeIf { it.id == entry.titleId && it.type == entry.type }
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (_: Exception) {
                        null
                    }
                    if (title == null || (children && !Cinemeta.isForChildren(title))) {
                        cached[entry.key]
                    } else {
                        val name = PolishMetadata.cached(context, entry.titleId)?.name ?: entry.name ?: title.name
                        RecentCard(entry, title.copy(name = name),
                            PlaybackProgress.fraction(context, "${entry.type}:${entry.videoId}"))
                    }
                }
            }.awaitAll().filterNotNull()
        }
    }
    return cards
}

@Composable
private fun FeaturedRail(
    label: String,
    preview: FeaturedTitles,
    startRevealed: Boolean,
    onOpen: (Title) -> Unit,
    onAll: (() -> Unit)? = null,
) {
    Spacer(Modifier.height(10.dp))
    StartDivider()
    RailHeader(label, onAll)
    PreviewRail(preview, onOpen, reveal = true, startRevealed = startRevealed)
}

@Composable
private fun GenreSectionHeader(label: String) {
    Spacer(Modifier.height(28.dp))
    StartDivider()
    Column(Modifier.fillMaxWidth().padding(start = 18.dp, top = 16.dp, end = 18.dp)) {
        Text(label, color = StartPaper, fontFamily = FontFamily.Serif, fontSize = 26.sp,
            modifier = Modifier.semantics { heading() })
        Text(
            "Najwyżej oceniane",
            modifier = Modifier.padding(top = 4.dp),
            color = StartMuted,
            fontFamily = FontFamily.SansSerif,
            fontSize = 12.sp,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun GenreLabel(label: String) {
    Text(
        label,
        modifier = Modifier.fillMaxWidth().padding(start = 18.dp, top = 20.dp, end = 18.dp, bottom = 8.dp),
        color = StartMuted,
        fontFamily = FontFamily.SansSerif,
        fontSize = 16.sp,
        fontWeight = FontWeight.SemiBold,
    )
}

@Composable
private fun PreviewRail(
    preview: FeaturedTitles,
    onOpen: (Title) -> Unit,
    reveal: Boolean = false,
    startRevealed: Boolean = true,
) {
    when {
        preview.failed -> CatalogueMessage("Katalog jest chwilowo niedostępny.")
        preview.titles == null -> if (reveal) PosterPlaceholderRail() else LoadingRail(184.dp)
        preview.titles.isEmpty() -> CatalogueMessage("Brak propozycji.")
        else -> TitleRail(preview.titles, onOpen, reveal, startRevealed)
    }
}

@Composable
private fun RailHeader(label: String, onAll: (() -> Unit)? = null) {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 18.dp).heightIn(min = 52.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, color = StartPaper, fontFamily = FontFamily.Serif, fontSize = 26.sp, modifier = Modifier.weight(1f))
        if (onAll != null) StartLink("Zobacz wszystkie", "→", onAll)
    }
}

@Composable
internal fun BrowseHeader(label: String, modifier: Modifier = Modifier, action: @Composable () -> Unit = {}) {
    Row(
        modifier.fillMaxWidth().padding(horizontal = 18.dp).heightIn(min = 64.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            label,
            color = StartPaper,
            fontFamily = FontFamily.Serif,
            fontSize = 28.sp,
            modifier = Modifier.weight(1f).semantics { heading() },
        )
        action()
    }
    StartDivider()
}

@Composable
internal fun StartLink(label: String, arrow: String, onClick: () -> Unit) {
    Row(
        Modifier.heightIn(min = 48.dp).clickable(role = Role.Button, onClick = onClick).padding(start = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, color = StartPaper, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
        Text(arrow, color = StartRed, fontSize = 16.sp)
    }
}

@Composable
internal fun StartDivider() {
    Spacer(Modifier.padding(horizontal = 18.dp).fillMaxWidth().height(1.dp).background(StartLine))
}

@Composable
private fun TitleRail(
    titles: List<Title>,
    onOpen: (Title) -> Unit,
    reveal: Boolean = false,
    startRevealed: Boolean = true,
) {
    ArtworkRail {
        itemsIndexed(titles, key = { _, title -> title.id }) { index, title ->
            StartCard(title.name, title.poster, title.year, title.rating,
                onOpen = { onOpen(title) },
                revealDelayMs = if (reveal) minOf(index, 4) * 38 else null,
                startRevealed = startRevealed)
        }
    }
}

@Composable
private fun ArtworkRail(content: LazyListScope.() -> Unit) {
    LazyRow(
        contentPadding = PaddingValues(horizontal = 18.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        content = content,
    )
}

@Composable
private fun StartCard(
    name: String,
    artwork: String?,
    caption: String,
    rating: String,
    onOpen: () -> Unit,
    wide: Boolean = false,
    progress: Float = 0f,
    revealDelayMs: Int? = null,
    startRevealed: Boolean = true,
) {
    val motionEnabled = remember { ValueAnimator.areAnimatorsEnabled() }
    val animateArtwork = motionEnabled && revealDelayMs != null && artwork != null
    var artworkLoaded by remember(artwork) { mutableStateOf(false) }
    var revealed by rememberSaveable(artwork) { mutableStateOf(false) }
    val reveal = remember(artwork) { Animatable(if (revealed) 1f else 0f) }
    LaunchedEffect(startRevealed, artworkLoaded, animateArtwork) {
        if (startRevealed && artworkLoaded && animateArtwork && !revealed) {
            delay((revealDelayMs ?: 0).toLong())
            reveal.animateTo(1f, tween(250, easing = FastOutSlowInEasing))
            revealed = true
        }
    }
    Column(Modifier.width(if (wide) 216.dp else 108.dp).clickable(role = Role.Button, onClick = onOpen)) {
        Box(
            Modifier.fillMaxWidth().aspectRatio(if (wide) 16f / 8.1f else 5f / 6f).background(StartSurface),
        ) {
            if (animateArtwork && !artworkLoaded) PosterShimmer(Modifier.fillMaxSize())
            AsyncImage(artwork, contentDescription = null, contentScale = ContentScale.Crop,
                onSuccess = { artworkLoaded = true },
                onError = { artworkLoaded = true },
                modifier = Modifier.fillMaxSize().clipToBounds()
                    .graphicsLayer {
                        if (animateArtwork) {
                            alpha = reveal.value
                            translationY = 14.dp.toPx() * (1f - reveal.value)
                        }
                    })
            ImdbBadge(
                rating,
                compact = true,
                modifier = Modifier.align(Alignment.TopEnd).padding(5.dp)
                    .background(StartInk.copy(alpha = 0.9f)).padding(horizontal = 5.dp, vertical = 2.dp),
            )
            if (progress > 0f) {
                Spacer(Modifier.align(Alignment.BottomStart).fillMaxWidth(progress).height(3.dp)
                    .background(StartRed).semantics {
                        progressBarRangeInfo = ProgressBarRangeInfo(progress, 0f..1f)
                    })
            }
        }
        Text(name, color = StartPaper, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
            lineHeight = 16.sp, minLines = 2, maxLines = 2, overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(top = 6.dp))
        Text(caption.ifBlank { " " }, color = StartMuted, fontSize = 12.sp, lineHeight = 16.sp,
            minLines = 1, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun PosterPlaceholderRail(wide: Boolean = false) {
    ArtworkRail {
        items(if (wide) 3 else 6) {
            Column(Modifier.width(if (wide) 216.dp else 108.dp)) {
                PosterShimmer(Modifier.fillMaxWidth().aspectRatio(if (wide) 16f / 8.1f else 5f / 6f))
                Box(Modifier.padding(top = 9.dp).fillMaxWidth(0.7f).height(10.dp).background(StartSurface))
                Box(Modifier.padding(top = 12.dp).fillMaxWidth(0.3f).height(8.dp).background(StartSurface))
                Spacer(Modifier.height(15.dp))
            }
        }
    }
}

@Composable
private fun PosterShimmer(modifier: Modifier) {
    val motionEnabled = remember { ValueAnimator.areAnimatorsEnabled() }
    val phase = if (motionEnabled) {
        rememberInfiniteTransition(label = "Poster placeholder").animateFloat(
            initialValue = -1f,
            targetValue = 2f,
            animationSpec = infiniteRepeatable(tween(1400, easing = LinearEasing)),
            label = "Shimmer position",
        )
    } else null
    Box(modifier.background(StartSurface).drawBehind {
        val progress = phase?.value ?: return@drawBehind
        val x = progress * size.width
        drawRect(Brush.linearGradient(
            colors = listOf(Color.Transparent, Color.White.copy(alpha = 0.06f), Color.Transparent),
            start = Offset(x - size.width * 0.45f, 0f),
            end = Offset(x + size.width * 0.45f, size.height * 0.5f),
        ))
    })
}

@Composable
private fun CatalogueMessage(message: String) {
    Text(message, color = StartMuted, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 18.dp, vertical = 12.dp))
}

@Composable
private fun LoadingRail(height: Dp = 56.dp) {
    Box(Modifier.fillMaxWidth().height(height), contentAlignment = Alignment.Center) {
        CircularProgressIndicator(Modifier.size(20.dp), color = StartRed, strokeWidth = 2.dp)
    }
}
