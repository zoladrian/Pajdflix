package com.pajdflix.phone

import android.Manifest
import android.animation.ValueAnimator
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Bundle
import java.net.HttpURLConnection
import java.net.URL
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Share
import androidx.compose.material.icons.outlined.Home
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.RangeSlider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import kotlin.math.roundToInt
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import coil.compose.AsyncImage
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private val Ink = Color(0xFF12100E)
private val Card = Color(0xFF2C241C)
private val Amber = Color(0xFFE4A15A)
private val Paper = Color(0xE6FFFFFF)

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        StreamServer.recover(this)
        val playUrl = intent.getStringExtra("playUrl")
        setContent {
            var showIntro by rememberSaveable {
                mutableStateOf(savedInstanceState == null && playUrl.isNullOrBlank() && ValueAnimator.areAnimatorsEnabled())
            }
            Box(Modifier.fillMaxSize()) {
                Box(Modifier.fillMaxSize().then(if (showIntro) Modifier.clearAndSetSemantics {} else Modifier)) {
                    PhoneApp(playUrl, startRevealed = !showIntro)
                }
                if (showIntro) {
                    BackHandler { showIntro = false }
                    PajdflixIntro { showIntro = false }
                }
            }
        }
    }
}

private enum class Tab(val label: String) {
    Start("Start"),
    Search("Szukaj"),
    // Keep the old value readable in Android's saved activity state.
    Library("Biblioteka"),
    Settings("Ustawienia"),
}

private val MainTabs = listOf(Tab.Start, Tab.Search, Tab.Settings)

private class OpenedTitle(val title: Title)

@Composable
private fun PhoneApp(playUrl: String?, startRevealed: Boolean) {
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences("pajdflix", Context.MODE_PRIVATE) }
    var children by remember { mutableStateOf(prefs.getBoolean("children", false)) }
    var savedTab by rememberSaveable { mutableStateOf(Tab.Start) }
    val tab = if (savedTab == Tab.Library) Tab.Start else savedTab
    var catalog by rememberSaveable { mutableStateOf<String?>(null) }
    val screenState = rememberSaveableStateHolder()
    var preferredVersion by remember { mutableStateOf(prefs.getString("preferred-version", "Napisy PL") ?: "Napisy PL") }
    var movieGenres by remember { mutableStateOf(HomeGenres.read(prefs, "movie")) }
    var seriesGenres by remember { mutableStateOf(HomeGenres.read(prefs, "series")) }
    val startGenres = rememberStartGenreFeed(children, movieGenres, seriesGenres)
    val search = rememberSearch(children)
    var opened by remember { mutableStateOf<OpenedTitle?>(null) }
    val motionEnabled = remember { ValueAnimator.areAnimatorsEnabled() }
    val focus = LocalFocusManager.current
    val openDetails: (Title) -> Unit = { title ->
        if (opened == null) {
            focus.clearFocus()
            opened = OpenedTitle(title)
        }
    }
    val selectTab: (Tab) -> Unit = { item ->
        if (item == Tab.Start) catalog = null
        if (item != tab) {
            focus.clearFocus()
            savedTab = item
        }
    }
    val headerSwipe = tabSwipeHeader { step ->
        MainTabs.getOrNull(MainTabs.indexOf(tab) + step)?.let(selectTab)
    }
    val askNotifications = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { }
    BackHandler(enabled = opened != null || (tab == Tab.Start && catalog != null)) {
        if (opened != null) opened = null else catalog = null
    }
    LaunchedEffect(playUrl) {
        if (playUrl?.startsWith("https://") == true) {
            ensurePlaybackPermission(context, askNotifications)
            play(context, playUrl, "Link")
        }
    }

    Box(Modifier.fillMaxSize().background(StartInk).statusBarsPadding().navigationBarsPadding()) {
        Column(Modifier.fillMaxSize().then(if (opened != null) Modifier.clearAndSetSemantics {} else Modifier)) {
            Box(Modifier.weight(1f).fillMaxWidth()) {
                BrowseTabTransition(tab) { page ->
                    val headerModifier = if (page == tab) headerSwipe else Modifier
                    when (page) {
                        Tab.Start, Tab.Library -> {
                            val type = catalog
                            screenState.SaveableStateProvider(type ?: "start") {
                                if (type == null) {
                                    StartPage(children, startGenres, headerModifier, startRevealed,
                                        onOpenCatalog = { catalog = it }, onOpen = openDetails)
                                } else {
                                    CatalogPage(
                                        children, type,
                                        genres = if (type == "series") seriesGenres else movieGenres,
                                        onBack = { catalog = null }, onOpen = openDetails,
                                    )
                                }
                            }
                        }
                        Tab.Search -> SearchPage(
                            state = search,
                            headerModifier = headerModifier,
                            onOpen = openDetails,
                        )
                        Tab.Settings -> screenState.SaveableStateProvider("settings") {
                            SettingsPage(
                                headerModifier = headerModifier,
                                children = children,
                                onChildren = {
                                    children = it
                                    prefs.edit().putBoolean("children", it).apply()
                                },
                                preferredVersion = preferredVersion,
                                onPreferredVersion = {
                                    preferredVersion = it
                                    prefs.edit().putString("preferred-version", it).apply()
                                },
                                movieGenres = movieGenres,
                                seriesGenres = seriesGenres,
                                onMovieGenres = {
                                    movieGenres = it
                                    HomeGenres.write(prefs, "movie", it)
                                },
                                onSeriesGenres = {
                                    seriesGenres = it
                                    HomeGenres.write(prefs, "series", it)
                                },
                            )
                        }
                    }
                }
            }
            StartNavigation(tab, selectTab)
        }
        AnimatedContent(
            targetState = opened,
            modifier = Modifier.fillMaxSize().then(if (opened != null) Modifier.background(Ink) else Modifier),
            transitionSpec = {
                val enter = if (motionEnabled && targetState != null) fadeIn(tween(215)) else EnterTransition.None
                val exit = if (motionEnabled && initialState != null) fadeOut(tween(260)) else ExitTransition.None
                enter togetherWith exit
            },
            label = "Title details",
        ) { detail ->
            if (detail == null) {
                Spacer(Modifier.fillMaxSize())
            } else {
                Box(Modifier.fillMaxSize().background(Ink).pointerInput(Unit) {
                    awaitPointerEventScope { while (true) awaitPointerEvent() }
                }) {
                    DetailsPage(
                        seed = detail.title,
                        animatePoster = motionEnabled,
                        children = children,
                        preferredVersion = preferredVersion,
                        onBack = { opened = null },
                        onPlayLink = { urls, name, selection ->
                            ensurePlaybackPermission(context, askNotifications)
                            play(context, urls, name, selection)
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun BrowseTabTransition(tab: Tab, content: @Composable (Tab) -> Unit) {
    val motionEnabled = remember { ValueAnimator.areAnimatorsEnabled() }
    val offset = with(LocalDensity.current) { 26.dp.roundToPx() }
    AnimatedContent(
        targetState = tab,
        modifier = Modifier.fillMaxSize().clipToBounds(),
        transitionSpec = {
            val enter = if (motionEnabled) {
                val direction = if (targetState.ordinal > initialState.ordinal) 1 else -1
                fadeIn(tween(190), initialAlpha = 0.62f) +
                    slideInHorizontally(tween(220, easing = FastOutSlowInEasing)) { direction * offset }
            } else EnterTransition.None
            enter togetherWith ExitTransition.None
        },
        label = "Browse tab",
    ) { page -> content(page) }
}

@Composable
private fun StartNavigation(selected: Tab, onSelect: (Tab) -> Unit) {
    Row(
        Modifier.fillMaxWidth().background(StartInk).padding(horizontal = 16.dp).selectableGroup(),
    ) {
        val destinations = listOf(
            Tab.Start to Icons.Outlined.Home,
            Tab.Search to Icons.Outlined.Search,
            Tab.Settings to Icons.Outlined.Settings,
        )
        for ((item, icon) in destinations) {
            val current = selected == item
            val color = if (current) StartPaper else StartMuted
            Column(
                Modifier.weight(1f).selectable(selected = current, role = Role.Tab) { onSelect(item) },
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Spacer(Modifier.fillMaxWidth().height(2.dp).background(if (current) StartRed else StartLine))
                Column(
                    Modifier.fillMaxWidth().heightIn(min = 60.dp).padding(vertical = 6.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(3.dp, Alignment.CenterVertically),
                ) {
                    Icon(icon, contentDescription = null, tint = color, modifier = Modifier.size(20.dp))
                    Text(item.label, color = color,
                        fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

private fun play(context: Context, url: String, title: String) {
    play(context, listOf(url), title)
}

private fun play(context: Context, urls: List<String>, title: String, selection: PlaybackSelection? = null) {
    val clean = urls.filter { PlayerActivity.allowed(it) }
    if (clean.isEmpty()) return
    val intent = Intent(context, PlayerActivity::class.java)
            .putExtra(PlayerActivity.EXTRA_URL, clean.first())
            .putExtra(PlayerActivity.EXTRA_URLS, clean.toTypedArray())
            .putExtra(PlayerActivity.EXTRA_TITLE, title)
    selection?.addTo(context, intent)
    context.startActivity(intent)
}

private fun ensurePlaybackPermission(
    context: Context,
    ask: androidx.activity.compose.ManagedActivityResultLauncher<String, Boolean>,
) {
    val granted = ContextCompat.checkSelfPermission(
        context,
        Manifest.permission.POST_NOTIFICATIONS,
    ) == PackageManager.PERMISSION_GRANTED
    if (!granted) ask.launch(Manifest.permission.POST_NOTIFICATIONS)
}

private enum class SearchFilter(val label: String, val type: String?) {
    All("Wszystkie", null),
    Movies("Filmy", "movie"),
    Series("Seriale", "series"),
}

@Composable
private fun rememberSearch(children: Boolean): SearchState {
    val state = remember(children) { SearchState() }
    val context = LocalContext.current
    LaunchedEffect(state, state.request) {
        val term = state.submittedQuery
        if (term.isBlank()) return@LaunchedEffect
        state.busy = true
        state.results = emptyList()
        state.failedTypes = emptySet()
        val found = mutableMapOf<String, List<Title>?>()
        coroutineScope {
            for (type in listOf("movie", "series")) {
                launch {
                    found[type] = withContext(Dispatchers.IO) {
                        try {
                            Cinemeta.search(term, children, type)
                        } catch (cancelled: CancellationException) {
                            throw cancelled
                        } catch (_: Exception) {
                            null
                        }
                    }
                    state.failedTypes = found.filterValues { it == null }.keys
                    state.results = Cinemeta.mergeSearchResults(found["movie"].orEmpty(), found["series"].orEmpty())
                }
            }
        }
        state.busy = false
        state.results = MovieMetadata.previews(context, state.results)
    }
    return state
}

private class SearchState {
    var query by mutableStateOf("")
    var submittedQuery by mutableStateOf("")
    var request by mutableIntStateOf(0)
    var filter by mutableStateOf(SearchFilter.All)
    var results by mutableStateOf<List<Title>>(emptyList())
    var failedTypes by mutableStateOf<Set<String>>(emptySet())
    var busy by mutableStateOf(false)
    val listState = LazyListState()
}

@Composable
private fun SearchPage(
    state: SearchState,
    headerModifier: Modifier,
    onOpen: (Title) -> Unit,
) {
    val filter = state.filter
    val visibleResults = if (filter.type == null) state.results else state.results.filter { it.type == filter.type }
    val focus = LocalFocusManager.current
    val submit = {
        if (state.query.isNotBlank()) {
            state.submittedQuery = state.query.trim()
            state.listState.requestScrollToItem(0)
            state.request++
            focus.clearFocus()
        }
    }
    Column(Modifier.fillMaxSize().imePadding()) {
        BrowseHeader("Szukaj", headerModifier)
        TextField(
            value = state.query,
            onValueChange = { state.query = it },
            singleLine = true,
            placeholder = { Text("Tytuł filmu lub serialu") },
            trailingIcon = {
                IconButton(onClick = submit, enabled = state.query.isNotBlank()) {
                    Icon(Icons.Outlined.Search, contentDescription = "Szukaj",
                        tint = if (state.query.isNotBlank()) StartRed else StartMuted)
                }
            },
            modifier = Modifier.fillMaxWidth().padding(start = 18.dp, top = 16.dp, end = 18.dp),
            shape = RectangleShape,
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
            keyboardActions = KeyboardActions(onSearch = { submit() }),
            colors = TextFieldDefaults.colors(
                focusedContainerColor = StartSurface,
                unfocusedContainerColor = StartSurface,
                focusedTextColor = StartPaper,
                unfocusedTextColor = StartPaper,
                focusedPlaceholderColor = StartMuted,
                unfocusedPlaceholderColor = StartMuted,
                focusedIndicatorColor = StartRed,
                unfocusedIndicatorColor = StartLine,
                cursorColor = StartRed,
            ),
        )
        Row(Modifier.fillMaxWidth().padding(start = 18.dp, top = 8.dp, end = 18.dp).selectableGroup()) {
            SearchFilter.entries.forEach { option ->
                BrowseOption(option.label, selected = filter == option, Modifier.weight(1f)) { state.filter = option }
            }
        }
        if (state.busy) {
            Box(Modifier.fillMaxWidth().padding(vertical = 14.dp), contentAlignment = Alignment.Center) {
                CircularProgressIndicator(color = StartRed, strokeWidth = 2.dp, modifier = Modifier.size(20.dp))
            }
        }
        if (state.submittedQuery.isNotBlank() && !state.busy && visibleResults.isEmpty()) {
            val unavailable = filter.type?.let { it in state.failedTypes } ?: (state.failedTypes.size == 2)
            Text(if (unavailable) "Nie udało się pobrać wyników." else "Brak wyników.",
                color = StartMuted, modifier = Modifier.padding(horizontal = 18.dp, vertical = 20.dp))
        }
        LazyColumn(Modifier.weight(1f), state = state.listState, contentPadding = PaddingValues(top = 4.dp, bottom = 12.dp)) {
            items(visibleResults, key = { "${it.type}:${it.id}" }) { title ->
                MovieSearchResult(title, onClick = { onOpen(title) })
                StartDivider()
            }
        }
    }
}

@Composable
private fun BrowseOption(label: String, selected: Boolean, modifier: Modifier, onSelect: () -> Unit) {
    Column(modifier.selectable(selected = selected, role = Role.Tab, onClick = onSelect)) {
        Box(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 4.dp, vertical = 8.dp),
            contentAlignment = Alignment.Center) {
            Text(label, color = if (selected) StartPaper else StartMuted, fontSize = 13.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal)
        }
        Spacer(Modifier.fillMaxWidth().height(2.dp).background(if (selected) StartRed else StartLine))
    }
}

@Composable
private fun DetailsPage(
    seed: Title,
    animatePoster: Boolean,
    children: Boolean,
    preferredVersion: String,
    onBack: () -> Unit,
    onPlayLink: (List<String>, String, PlaybackSelection?) -> Unit,
) {
    var title by remember(seed.id) { mutableStateOf(seed) }
    var choices by remember(seed.id, children) { mutableStateOf<List<StreamChoice>?>(null) }
    var selectedQuality by rememberSaveable(seed.id, children) { mutableStateOf<String?>(null) }
    var selectedVersion by remember(seed.id, children) { mutableStateOf<String?>(null) }
    var busy by remember(seed.id) { mutableStateOf(false) }
    var sourceError by remember(seed.id, children) { mutableStateOf<String?>(null) }
    var sourceRetry by remember(seed.id, children) { mutableIntStateOf(0) }
    var refreshSourcesFor by remember(seed.id, children) { mutableStateOf<String?>(null) }
    var sourcesLoading by remember(seed.id, children) { mutableStateOf(false) }
    var descriptionExpanded by remember(seed.id) { mutableStateOf(false) }
    var descriptionOverflows by remember(seed.id) { mutableStateOf(false) }
    var polishText by remember(seed.id) { mutableStateOf<PolishMovieText?>(null) }
    var polishLoading by remember(seed.id) { mutableStateOf(true) }
    var detailLoading by remember(seed.id) { mutableStateOf(true) }
    var sourcesFor by remember(seed.id, children) { mutableStateOf<String?>(null) }
    var sourceLookupMs by remember(seed.id, children) { mutableStateOf(0L) }
    val scroll = rememberScrollState()
    val context = LocalContext.current
    val detailPrefs = remember(context) { context.getSharedPreferences("pajdflix", Context.MODE_PRIVATE) }
    var selectedEpisodeId by remember(seed.id) { mutableStateOf(detailPrefs.getString("episode:${seed.id}", null)) }
    val episodes = remember(title.episodes, polishText) {
        polishText?.describeEpisodes(title.episodes) ?: title.episodes
    }
    val episode = episodes.firstOrNull { it.id == selectedEpisodeId }
    val playbackTitle = if (title.type == "series") episode?.let { title.copy(id = it.id) } else title
    val uriHandler = LocalUriHandler.current
    val scope = rememberCoroutineScope()
    LaunchedEffect(seed.id) {
        polishText = withContext(Dispatchers.IO) { PolishMetadata.cached(context, seed.id) }
        launch {
            title = withContext(Dispatchers.IO) {
                runCatching { MovieMetadata.details(context, seed) }.getOrDefault(seed)
            }
            detailLoading = false
        }
        val localized = withContext(Dispatchers.IO) {
            runCatching { PolishMetadata.details(context, seed) }.getOrNull()
        }
        if (localized != null) polishText = localized
        polishLoading = false
    }
    LaunchedEffect(title.episodes) {
        if (title.type == "series" && title.episodes.isNotEmpty() && title.episodes.none { it.id == selectedEpisodeId }) {
            selectedEpisodeId = title.episodes.firstOrNull()?.id
        }
    }
    LaunchedEffect(title.id, playbackTitle?.id, children, preferredVersion, sourceRetry) {
        val target = playbackTitle
        choices = null
        sourcesLoading = target != null
        sourcesFor = target?.id
        sourceError = null
        selectedVersion = null
        if (Sources.qualityRange(selectedQuality) == null) selectedQuality = null
        if (target == null) {
            choices = emptyList()
            return@LaunchedEffect
        }
        try {
            val lookupStarted = android.os.SystemClock.elapsedRealtime()
            val forceRefresh = refreshSourcesFor == target.id
            refreshSourcesFor = null
            val found = Sources.discoverAsync(target, children, forceRefresh = forceRefresh) { update ->
                sourceLookupMs = android.os.SystemClock.elapsedRealtime() - lookupStarted
                choices = update
                if (selectedVersion !in Sources.versionOptions(update)) {
                    selectedVersion = Sources.preferredVersion(update, children, preferredVersion)
                }
                if (Sources.qualityRange(selectedQuality) == null && selectedQuality != Sources.AUTO &&
                    selectedQuality !in Sources.qualityOptions(update.filter { Sources.matchesVersion(it.version, selectedVersion) })) {
                    selectedQuality = Sources.preferredQuality(update.filter { Sources.matchesVersion(it.version, selectedVersion) })
                }
            }
            if (choices == null) choices = found
            if (found.isEmpty()) {
                sourceError = if (target.type == "series") "Brak źródeł dla tego odcinka."
                    else "Nie znaleziono źródeł dla tego tytułu."
            }
        } catch (cancelled: kotlinx.coroutines.CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            choices = emptyList()
            sourceError = if (target.type == "series") "Nie udało się pobrać źródeł."
                else failure.message ?: "Nie udało się pobrać źródeł."
        } finally {
            if (currentCoroutineContext().isActive) sourcesLoading = false
        }
    }
    LaunchedEffect(playbackTitle?.id, selectedVersion, preferredVersion, children) {
        val target = playbackTitle ?: return@LaunchedEffect
        if (selectedVersion == "Napisy PL" || (selectedVersion == null && !children && preferredVersion == "Napisy PL")) {
            Subtitles.search(context, PlaybackSelection(target.id, target.type, "Napisy PL", children)) { }
        }
    }
    val availableChoices = choices.orEmpty()
    val qualityRange = Sources.qualityRange(selectedQuality)
    val qualityOptions = Sources.qualityOptions(
        availableChoices.filter { selectedVersion == null || Sources.matchesVersion(it.version, selectedVersion) },
    ).let { if (availableChoices.isEmpty() && qualityRange == null) it else listOf(Sources.AUTO, QUALITY_RANGE_LABEL) + it }
    val versionOptions = Sources.versionOptions(
        availableChoices.filter { qualityRange != null || Sources.matchesQuality(it.quality, selectedQuality) },
    )
    val lookupForSelection = playbackTitle != null && sourcesFor == playbackTitle.id
    val hasMatchingSource = lookupForSelection && availableChoices.any {
        Sources.matchesQuality(it.quality, selectedQuality) && Sources.matchesVersion(it.version, selectedVersion)
    }
    val displayName = polishText?.name ?: title.name
    val plot = polishText?.description ?: if (polishLoading) "Wczytuję polski opis…" else "Polski opis tego tytułu nie jest jeszcze dostępny."
    val series = title.type == "series"
    val watchEnabled = !busy && choices != null && hasMatchingSource
    val waitingForSources = playbackTitle != null && (!lookupForSelection || sourcesLoading)
    val watchLoading = busy || (waitingForSources && !hasMatchingSource)
    val canRetry = lookupForSelection && !busy && !sourcesLoading && !hasMatchingSource
    val seriesNotice = if (series && lookupForSelection && !busy) {
        sourceError ?: if (canRetry) {
            if (selectedVersion == null) "Brak źródeł w obsługiwanej wersji językowej."
            else if (qualityRange != null) "Brak źródeł w tym zakresie dla wybranej wersji."
            else "Brak źródeł w wybranej jakości lub wersji językowej."
        } else null
    } else null
    val retrySources: () -> Unit = retry@{
        val target = playbackTitle ?: return@retry
        if (busy || sourcesLoading || sourcesFor != target.id || (series && selectedEpisodeId != target.id)) {
            return@retry
        }
        sourcesLoading = true
        sourceError = null
        refreshSourcesFor = target.id
        sourceRetry++
    }
    val watchAction = when {
        busy -> "Startuję…"
        watchLoading -> "Wyszukiwanie źródeł…"
        else -> "Oglądaj"
    }
    val watchLabel = episode?.let { "$watchAction · ${it.shortLabel}" } ?: watchAction
    val onWatch: () -> Unit = watch@{
        val target = playbackTitle ?: return@watch
        if (busy || !watchEnabled || (series && selectedEpisodeId != target.id)) return@watch
        val candidates = Sources.playbackCandidates(availableChoices, selectedQuality, selectedVersion)
        if (candidates.isEmpty()) return@watch
        if (episode != null) detailPrefs.edit().putString("episode:${title.id}", episode.id).apply()
        val name = if (episode == null) displayName else "$displayName · ${episode.shortLabel}"
        val request = PlaybackSelection(target.id, target.type, selectedVersion, children,
            selectedQuality ?: Sources.AUTO, provider = Sources.AUTO_PROVIDER, candidates = candidates,
            sessionId = java.util.UUID.randomUUID().toString(), clickedAt = android.os.SystemClock.elapsedRealtime(),
            sourceLookupMs = sourceLookupMs,
            originalLanguage = polishText?.originalLanguage ?: title.originalLanguage,
            expectedMovieDurationMs = if (target.type == "movie") movieDurationMs(target.runtime, target.id) else 0)
        busy = true
        scope.launch {
            try {
                val ordered = withContext(Dispatchers.IO) {
                    SourceHistory(context.filesDir).order(SourceHistory.configuration(request), candidates)
                }
                val first = ordered.firstOrNull()
                if (first == null) {
                    sourceError = "Brak innych źródeł po odrzuceniu wydań dla tego tytułu lub odcinka."
                    return@launch
                }
                onPlayLink(listOf(first.localUrl(request.episodeId)), name, request.copy(candidates = ordered))
                kotlinx.coroutines.delay(750)
            } catch (cancelled: kotlinx.coroutines.CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                sourceError = "Nie udało się przekazać źródeł do odtwarzacza. Spróbuj ponownie."
            } finally {
                busy = false
            }
        }
    }
    Column(Modifier.fillMaxSize().imePadding()) {
        Column(
            Modifier
                .weight(1f)
                .fillMaxWidth()
                .verticalScroll(scroll)
                .padding(16.dp),
        ) {
            Text(
                "Wróć",
                color = Amber,
                modifier = Modifier
                    .clickable(onClick = onBack)
                    .padding(vertical = 12.dp)
                    .fillMaxWidth(),
            )
            MovieHeader(title, displayName, title.genres.map(::genreLabel).filter { it.isNotBlank() }, animatePoster)
            TextButton(
                onClick = {
                    val link = Uri.Builder()
                        .scheme("https")
                        .authority("web.stremio.com")
                        .path("/")
                        .encodedFragment("/detail/${Uri.encode(title.type)}/${Uri.encode(title.id)}")
                        .build()
                    val share = Intent(Intent.ACTION_SEND).apply {
                        type = "text/plain"
                        putExtra(Intent.EXTRA_TEXT, link.toString())
                    }
                    context.startActivity(Intent.createChooser(share, null))
                },
            ) {
                Icon(Icons.Filled.Share, contentDescription = null, tint = Amber, modifier = Modifier.size(18.dp))
                Spacer(Modifier.width(8.dp))
                Text("Udostępnij", color = Amber)
            }
            Text(
                if (title.type == "series") "O serialu" else "O filmie",
                color = Paper,
                fontSize = 20.sp,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.padding(top = 18.dp),
            )
            Text(
                plot,
                color = Paper,
                fontSize = 15.sp,
                lineHeight = 24.sp,
                maxLines = if (descriptionExpanded) Int.MAX_VALUE else 7,
                overflow = TextOverflow.Ellipsis,
                onTextLayout = { if (!descriptionExpanded) descriptionOverflows = it.hasVisualOverflow },
                modifier = Modifier.padding(top = 8.dp),
            )
            if (descriptionExpanded || descriptionOverflows) {
                Text(
                    if (descriptionExpanded) "Pokaż mniej" else "Czytaj cały opis",
                    color = Amber,
                    modifier = Modifier.clickable { descriptionExpanded = !descriptionExpanded }.padding(top = 6.dp),
                )
            }
            polishText?.article?.takeIf { polishText?.description != null }?.let { article ->
                Text(if (polishText?.source == "TMDB") "Opis: TMDB" else "Opis: Wikipedia · CC BY-SA", color = Color(0xFFB7A89A), fontSize = 11.sp,
                    modifier = Modifier.clickable(onClickLabel = "Otwórz źródło opisu") { uriHandler.openUri(article) }
                        .padding(vertical = 10.dp))
            }
            val credits = buildList {
                val directors = title.directors.filter { it.isNotBlank() }
                if (directors.isNotEmpty()) add("Reżyseria: ${directors.take(3).joinToString()}")
                if (title.country.isNotBlank()) add("Kraj: ${title.country}")
                val cast = title.cast.filter { it.isNotBlank() }
                if (cast.isNotEmpty()) add("Obsada: ${cast.take(6).joinToString()}")
            }
            credits.forEach { line ->
                Text(line, color = Color(0xFFB7A89A), modifier = Modifier.padding(top = 8.dp))
            }
            if (title.type == "series") {
                if (title.episodes.isEmpty()) {
                    Text(
                        if (detailLoading) "Wczytuję listę odcinków…" else "Lista odcinków nie jest dostępna.",
                        color = Paper,
                        modifier = Modifier.padding(top = 16.dp),
                    )
                } else {
                    EpisodeBrowser(
                        episodes = episodes,
                        selectedId = episode?.id,
                        enabled = !busy,
                        onSelected = { selectedEpisodeId = it.id },
                        modifier = Modifier.padding(top = 16.dp),
                    )
                }
            }
            Column(
                modifier = Modifier.fillMaxWidth().padding(top = 16.dp).clip(RoundedCornerShape(16.dp))
                    .background(Card).padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Text(
                    if (title.type == "series") "Jakość i język" else "Wybierz wersję filmu",
                    color = Paper,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                )
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    StreamDropdown(
                        label = "Jakość obrazu",
                        selected = if (qualityRange != null) QUALITY_RANGE_LABEL else selectedQuality,
                        options = qualityOptions,
                        modifier = Modifier.weight(1f),
                        enabled = qualityOptions.size > 1 && !busy,
                        onSelected = { quality ->
                            if (quality == QUALITY_RANGE_LABEL) {
                                val levels = SharedSourcePolicy.qualityLevels
                                if (qualityRange == null) selectedQuality = "${levels.first()}..${levels.last()}"
                            } else {
                                selectedQuality = quality
                                val matching = availableChoices.filter { Sources.matchesQuality(it.quality, quality) }
                                if (selectedVersion !in Sources.versionOptions(matching)) {
                                    selectedVersion = Sources.preferredVersion(matching, children, preferredVersion)
                                }
                            }
                            sourceError = null
                        },
                    )
                    StreamDropdown(
                        label = "Wersja językowa",
                        selected = selectedVersion,
                        options = versionOptions,
                        modifier = Modifier.weight(1f),
                        enabled = versionOptions.size > 1 && !busy,
                        onSelected = { version ->
                            selectedVersion = version
                            val matching = availableChoices.filter { Sources.matchesVersion(it.version, version) }
                            if (qualityRange == null && selectedQuality != Sources.AUTO && selectedQuality !in Sources.qualityOptions(matching)) {
                                selectedQuality = Sources.preferredQuality(matching)
                            }
                            sourceError = null
                        },
                    )
                }
                if (qualityRange != null) {
                    QualityRangePicker(qualityRange, enabled = !busy) { minimum, maximum ->
                        val levels = SharedSourcePolicy.qualityLevels
                        selectedQuality = "${levels[minimum]}..${levels[maximum]}"
                        sourceError = null
                    }
                }
                if (!series) {
                    if (qualityRange != null && canRetry && sourceError == null) {
                        Text("Brak źródeł w tym zakresie dla wybranej wersji.", color = Color(0xFFFFB4A6), fontSize = 13.sp)
                    }
                    DetailWatchButton(watchLabel, watchEnabled, watchLoading, onWatch)
                }
            }
            if (!series && sourceError != null) {
                Text(
                    sourceError!!,
                    color = Color(0xFFE57373),
                    fontSize = 14.sp,
                    modifier = Modifier.padding(top = 12.dp),
                )
                if (canRetry) {
                    TextButton(onClick = retrySources) { Text("Szukaj źródeł ponownie", color = Amber) }
                }
            }
            Spacer(Modifier.height(24.dp))
        }
        if (series) {
            Column(
                Modifier
                    .fillMaxWidth()
                    .background(Card)
                    .padding(horizontal = 16.dp, vertical = 8.dp),
            ) {
                if (seriesNotice != null) {
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            seriesNotice,
                            color = Color(0xFFFFB4A6),
                            fontSize = 13.sp,
                            lineHeight = 17.sp,
                            modifier = Modifier
                                .weight(1f)
                                .padding(vertical = 8.dp)
                                .semantics { liveRegion = LiveRegionMode.Polite },
                        )
                        if (canRetry) {
                            TextButton(onClick = retrySources) {
                                Text("Szukaj ponownie", color = Amber)
                            }
                        }
                    }
                }
                DetailWatchButton(watchLabel, watchEnabled, watchLoading, onWatch)
            }
        }
    }
}

@Composable
private fun DetailWatchButton(label: String, enabled: Boolean, loading: Boolean, onClick: () -> Unit) {
    Button(
        onClick = onClick,
        enabled = enabled,
        modifier = Modifier.fillMaxWidth().height(52.dp),
        shape = RoundedCornerShape(12.dp),
        colors = ButtonDefaults.buttonColors(
            containerColor = Amber,
            contentColor = Ink,
            disabledContainerColor = Color(0xFF3A332C),
            disabledContentColor = Color(0xFF8A7D72),
        ),
    ) {
        if (loading) {
            CircularProgressIndicator(modifier = Modifier.size(18.dp), color = Amber, strokeWidth = 2.dp)
            Spacer(Modifier.width(6.dp))
        }
        Text(label, maxLines = 1, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
private fun EpisodeBrowser(
    episodes: List<Episode>,
    selectedId: String?,
    enabled: Boolean,
    onSelected: (Episode) -> Unit,
    modifier: Modifier = Modifier,
) {
    val seasons = episodes.map { it.season }.distinct()
    val selected = episodes.firstOrNull { it.id == selectedId } ?: episodes.first()
    val inSeason = episodes.filter { it.season == selected.season }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("Odcinki", color = Paper, fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
        EpisodeSeasons(seasons, selected.season, enabled) { season ->
            episodes.firstOrNull { it.season == season }?.let(onSelected)
        }
        inSeason.forEach { item ->
            EpisodeRow(item, selected = item.id == selected.id, enabled = enabled, onClick = { onSelected(item) })
        }
    }
}

@Composable
internal fun EpisodeSeasons(seasons: List<Int>, selected: Int, enabled: Boolean, onSelected: (Int) -> Unit) {
    if (seasons.size <= 1) return
    LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        items(seasons) { season ->
            val active = season == selected
            Text(
                if (season == 0) "Specjalne" else "Sezon $season",
                color = if (active) Ink else Paper,
                fontSize = 13.sp,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier
                    .clip(RoundedCornerShape(20.dp))
                    .background(if (active) Amber else Color(0xFF1C1814))
                    .border(1.dp, if (active) Amber else Color(0xFF5C5148), RoundedCornerShape(20.dp))
                    .clickable(enabled = enabled) { onSelected(season) }
                    .padding(horizontal = 14.dp, vertical = 8.dp),
            )
        }
    }
}

@Composable
internal fun EpisodeRow(episode: Episode, selected: Boolean, enabled: Boolean, onClick: () -> Unit) {
    val generic = episode.name.equals("Odcinek ${episode.number}", ignoreCase = true) ||
        episode.name.equals("Episode ${episode.number}", ignoreCase = true)
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(if (selected) Color(0xFF3A2E22) else Color(0xFF1C1814))
            .border(1.dp, if (selected) Amber else Color(0xFF3A332C), RoundedCornerShape(14.dp))
            .clickable(enabled = enabled, onClick = onClick)
            .padding(8.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            Modifier.size(112.dp, 68.dp).clip(RoundedCornerShape(8.dp)).background(Color(0xFF2C241C)),
            contentAlignment = Alignment.Center,
        ) {
            if (episode.thumbnail != null) {
                AsyncImage(
                    episode.thumbnail,
                    contentDescription = null,
                    contentScale = ContentScale.Crop,
                    modifier = Modifier.fillMaxSize(),
                )
            }
            Text(
                episode.number.toString(),
                color = Paper,
                fontSize = 13.sp,
                fontWeight = FontWeight.Bold,
                modifier = Modifier
                    .align(Alignment.BottomStart)
                    .padding(4.dp)
                    .clip(RoundedCornerShape(4.dp))
                    .background(Color(0xCC12100E))
                    .padding(horizontal = 5.dp, vertical = 1.dp),
            )
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            if (!generic) {
                Text("Odcinek ${episode.number}", color = Amber, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
            }
            Text(
                if (generic) "Odcinek ${episode.number}" else episode.name,
                color = Paper,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            episode.overview?.let { overview ->
                Text(overview, color = Color(0xFFB7A89A), fontSize = 12.sp, lineHeight = 16.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

private const val QUALITY_RANGE_LABEL = "Zakres jakości"

@Composable
private fun QualityRangePicker(range: IntRange, enabled: Boolean, onRangeChanged: (Int, Int) -> Unit) {
    val levels = SharedSourcePolicy.qualityLevels
    val labels = remember(levels) { levels.map { if (it == "1440p") "2K" else it } }
    val value = if (range.first == range.last) labels[range.first] else "${labels[range.first]} – ${labels[range.last]}"
    Column(Modifier.fillMaxWidth()) {
        Text(value, color = Paper, fontWeight = FontWeight.Medium, fontSize = 14.sp)
        RangeSlider(
            value = range.first.toFloat()..range.last.toFloat(),
            onValueChange = { onRangeChanged(it.start.roundToInt(), it.endInclusive.roundToInt()) },
            modifier = Modifier.fillMaxWidth().semantics { contentDescription = "$QUALITY_RANGE_LABEL $value" },
            enabled = enabled,
            valueRange = 0f..levels.lastIndex.toFloat(),
            steps = levels.size - 2,
            colors = SliderDefaults.colors(thumbColor = Amber, activeTrackColor = Amber, inactiveTrackColor = Color(0xFF5C5148)),
        )
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            labels.forEachIndexed { index, label ->
                Text(label, color = if (index in range) Paper else StartMuted, fontSize = 11.sp)
            }
        }
    }
}

@Composable
private fun StreamDropdown(
    label: String,
    selected: String?,
    options: List<String>,
    modifier: Modifier = Modifier,
    enabled: Boolean,
    onSelected: (String) -> Unit,
) {
    var expanded by remember(options, selected) { mutableStateOf(false) }
    val density = LocalDensity.current
    var fieldWidth by remember { mutableStateOf(0.dp) }
    val canOpen = enabled && options.size > 1
    Box(modifier) {
        Column(
            Modifier
                .fillMaxWidth()
                .onSizeChanged { fieldWidth = with(density) { it.width.toDp() } }
                .clip(RoundedCornerShape(12.dp))
                .background(Color(0xFF1C1814))
                .border(1.dp, Color(0xFF5C5148), RoundedCornerShape(12.dp))
                .clickable(enabled = canOpen) { expanded = true }
                .padding(horizontal = 12.dp, vertical = 8.dp),
        ) {
            Text(
                label,
                color = Color(0xFFB7A89A),
                fontSize = 11.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Row(
                Modifier.fillMaxWidth().padding(top = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    selected ?: "—",
                    color = if (enabled) Paper else Paper.copy(alpha = 0.55f),
                    fontSize = 15.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Icon(
                    Icons.Filled.KeyboardArrowDown,
                    contentDescription = null,
                    tint = if (canOpen) Amber else Color(0xFF8A7D72),
                    modifier = Modifier.size(20.dp),
                )
            }
        }
        DropdownMenu(
            expanded = expanded,
            onDismissRequest = { expanded = false },
            modifier = Modifier.width(fieldWidth),
            containerColor = Color(0xFF2C241C),
        ) {
            options.forEach { option ->
                DropdownMenuItem(
                    text = {
                        Text(
                            option,
                            color = if (option == selected) Amber else Paper,
                            fontWeight = if (option == selected) FontWeight.SemiBold else FontWeight.Normal,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    },
                    onClick = {
                        expanded = false
                        onSelected(option)
                    },
                )
            }
        }
    }
}

private fun genreLabel(name: String): String = when (name) {
    "Action" -> "Akcja"
    "Adventure" -> "Przygodowy"
    "Animation" -> "Animacja"
    "Comedy" -> "Komedia"
    "Crime" -> "Kryminał"
    "Documentary" -> "Dokumentalny"
    "Drama" -> "Dramat"
    "Family" -> "Familijny"
    "Fantasy" -> "Fantasy"
    "History" -> "Historyczny"
    "Horror" -> "Horror"
    "Music" -> "Muzyczny"
    "Mystery" -> "Tajemnica"
    "Romance" -> "Romans"
    "Science Fiction", "Sci-Fi" -> "Science fiction"
    "Thriller" -> "Thriller"
    "War" -> "Wojenny"
    "Western" -> "Western"
    else -> name
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun GenrePicker(
    title: String,
    selected: List<String>,
    onToggle: (String) -> Unit,
) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(title, color = StartPaper, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            HomeGenres.choices.forEach { (id, label) ->
                val active = id in selected
                Box(
                    Modifier.heightIn(min = 48.dp)
                        .toggleable(value = active, role = Role.Checkbox, onValueChange = { onToggle(id) })
                        .padding(vertical = 5.dp)
                        .background(if (active) StartSurface else StartInk)
                        .border(1.dp, if (active) StartRed else StartLine)
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(label, color = if (active) StartPaper else StartMuted, fontSize = 13.sp)
                }
            }
        }
    }
}

@Composable
private fun SettingsPage(
    headerModifier: Modifier,
    children: Boolean,
    onChildren: (Boolean) -> Unit,
    preferredVersion: String,
    onPreferredVersion: (String) -> Unit,
    movieGenres: List<String>,
    seriesGenres: List<String>,
    onMovieGenres: (List<String>) -> Unit,
    onSeriesGenres: (List<String>) -> Unit,
) {
    val context = LocalContext.current
    var engine by remember { mutableStateOf("Silnik torrentów: uruchamiam…") }
    val scope = rememberCoroutineScope()
    var exportStatus by remember { mutableStateOf<String?>(null) }
    val exportLogs = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/zip")) { uri ->
        if (uri != null) scope.launch {
            exportStatus = "Zapisuję diagnostykę…"
            exportStatus = try {
                withContext(Dispatchers.IO) { PlaybackDiagnostics.export(context, uri) }
                "Zapisano diagnostykę odtwarzania."
            } catch (_: Exception) { "Nie udało się zapisać diagnostyki." }
        }
    }
    LaunchedEffect(Unit) {
        engine = withContext(Dispatchers.IO) { engineStatus(context) }
    }
    val version = remember(context) { context.packageManager.getPackageInfo(context.packageName, 0).versionName.orEmpty() }
    Column(Modifier.fillMaxSize()) {
        BrowseHeader("Ustawienia", headerModifier)
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(vertical = 18.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            SettingsSection("Katalog") {
                Row(
                    Modifier.fillMaxWidth().heightIn(min = 48.dp)
                        .toggleable(value = children, role = Role.Switch, onValueChange = onChildren),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("Treści dziecięce", color = StartPaper, modifier = Modifier.weight(1f))
                    Switch(
                        checked = children,
                        onCheckedChange = null,
                        colors = SwitchDefaults.colors(
                            checkedThumbColor = StartRed,
                            checkedTrackColor = StartSurface,
                            checkedBorderColor = StartRed,
                            uncheckedThumbColor = StartMuted,
                            uncheckedTrackColor = StartSurface,
                            uncheckedBorderColor = StartLine,
                        ),
                    )
                }
                Text(
                    "Wybierz od 1 do 6 gatunków dla filmów i seriali na Starcie. Tryb dziecięcy ma osobne kategorie.",
                    color = StartMuted,
                    fontSize = 12.sp,
                    lineHeight = 17.sp,
                )
                GenrePicker(
                    title = "Kategorie filmów",
                    selected = movieGenres,
                    onToggle = { onMovieGenres(HomeGenres.toggle(movieGenres, it, "movie")) },
                )
                GenrePicker(
                    title = "Kategorie seriali",
                    selected = seriesGenres,
                    onToggle = { onSeriesGenres(HomeGenres.toggle(seriesGenres, it, "series")) },
                )
            }
            StartDivider()
            SettingsSection("Odtwarzanie") {
                Text("Domyślna wersja filmu", color = StartPaper, fontSize = 15.sp)
                Row(Modifier.fillMaxWidth().selectableGroup()) {
                    for (option in listOf("Napisy PL", "Lektor PL")) {
                        BrowseOption(option, selected = preferredVersion == option, Modifier.weight(1f)) {
                            onPreferredVersion(option)
                        }
                    }
                }
            }
            StartDivider()
            SettingsSection("Diagnostyka") {
                Text(engine, color = StartMuted, fontSize = 13.sp)
                StartLink("Zapisz diagnostykę odtwarzania", "↓") {
                    exportLogs.launch("pajdflix-diagnostyka.zip")
                }
                exportStatus?.let { Text(it, color = StartPaper, fontSize = 13.sp) }
                Text("Wersja aplikacji: $version", color = StartMuted, fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun SettingsSection(title: String, content: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier.fillMaxWidth().padding(horizontal = 18.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            title,
            color = StartPaper,
            fontFamily = FontFamily.Serif,
            fontSize = 22.sp,
            modifier = Modifier.semantics { heading() },
        )
        content()
    }
}

private fun engineStatus(context: Context): String {
    return try {
        val base = StreamServer.ensure(context).trimEnd('/')
        val connection = (URL("$base/heartbeat").openConnection() as HttpURLConnection).apply {
            connectTimeout = 4000
            readTimeout = 4000
            instanceFollowRedirects = false
        }
        val code = connection.responseCode
        connection.disconnect()
        if (code == 200 || code == 401) {
            "Silnik torrentów działa. Seedowanie jest wyłączone."
        } else {
            "Silnik torrentów odpowiedział kodem $code."
        }
    } catch (failure: Exception) {
        failure.message ?: "Silnik torrentów nie wystartował."
    }
}

