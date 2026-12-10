package com.pajdflix.phone

import android.app.PictureInPictureParams
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.text.SpannableStringBuilder
import android.media.AudioManager
import android.media.MediaPlayer
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.provider.Settings
import android.util.Rational
import android.view.OrientationEventListener
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.WindowManager
import android.widget.Toast
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.PopupMenu
import android.widget.TextView
import android.content.res.ColorStateList
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.runtime.getValue
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.ComposeView
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.lifecycleScope
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.Tracks
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.MediaItem
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.common.Timeline
import androidx.media3.common.text.CueGroup
import android.os.SystemClock
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.TransferListener
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.MergingMediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.extractor.ExtractorsFactory
import androidx.media3.ui.CaptionStyleCompat
import androidx.media3.ui.AspectRatioFrameLayout
import androidx.media3.ui.PlayerView
import androidx.media3.ui.PlayerControlView
import androidx.media3.ui.TimeBar
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.isActive

@androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)
class PlayerActivity : ComponentActivity() {
    private var player: ExoPlayer? = null
    private var playerView: PortraitSwipePlayerView? = null
    private var captionsButton: ImageButton? = null
    private var fullscreenButton: ImageButton? = null
    private var released = false
    private var activityVisible = false
    private var resumeOnStart = false
    private var inPip by mutableStateOf(false)
    private var orientationTarget: Int? = null
    private var orientationRelease: OrientationEventListener? = null
    private var controlsVisible by mutableStateOf(true)
    private var resizeMode by mutableStateOf(AspectRatioFrameLayout.RESIZE_MODE_ZOOM)
    private var status by mutableStateOf("Łączenie")
    private var startupBufferedMs by mutableLongStateOf(0L)
    private var startupReceivedBytes by mutableLongStateOf(0L)
    private var startupCheckingDownload by mutableStateOf(false)
    private var startupReceivingData by mutableStateOf(false)
    private var startupLastDataMs: Long? = null
    private var urls = emptyList<String>()
    private var cursor = 0
    private var mediaTitle by mutableStateOf("Film")
    private var selection by mutableStateOf<PlaybackSelection?>(null)
    private var portraitDetails by mutableStateOf(PlayerDetails(null, null, true))
    private var detailsRequestedFor: String? = null
    private var portraitDetailsJob: Job? = null
    private var episodeLookupJob: Job? = null
    private var pendingEpisode by mutableStateOf<Episode?>(null)
    private var episodeNotice by mutableStateOf<String?>(null)
    private var subtitleOptions by mutableStateOf(emptyList<PolishSubtitle>())
    private var captionTracks by mutableStateOf(emptyList<CaptionTrack>())
    private var captionMessage by mutableStateOf<String?>(null)
    private var captionLabel by mutableStateOf("Napisy: sprawdzam…")
    private var captionsDisabled = false
    private var captionsWanted = true
    private var captionsExplicitlyEnabled = false
    private var preferredCaption: String? = null
    private var subtitleJob: Job? = null
    private var loadJob: Job? = null
    private var sourceRefreshJob: Job? = null
    private var searchingForSources by mutableStateOf(false)
    private var pauseAfterLoad by mutableStateOf(false)
    private var readySound: MediaPlayer? = null
    private val searchedSources = mutableSetOf<Pair<String, String>>()
    private val durationRejectedFiles = mutableSetOf<Pair<String, String>>()
    private var streamSession: Long? = null
    private var sourcePreviewJob: kotlinx.coroutines.Job? = null
    private var seasonProbeJob: Job? = null
    private var seasonPreparationEnabled by mutableStateOf(true)
    private val attemptedSeasonEpisodes = mutableSetOf<String>()
    private data class PreparedEpisode(val choices: List<StreamChoice>, val discoveredAt: Long, val verified: Boolean = false) {
        fun fresh(now: Long): Boolean = now - discoveredAt < 15 * 60_000L
    }
    private val preparedEpisodes = mutableMapOf<String, PreparedEpisode>()
    private var sourceHandoffJob: kotlinx.coroutines.Job? = null
    private var firstMinuteAt: Long? = null
    private var firstMinuteState: String? = null
    private var firstMinuteComplete = false
    private var handoffRounds = 0
    private var recentSeek: Pair<Long, Long>? = null
    private var sourceHandoffEnabled = true
    private var sourceRefreshEnabled = true
    private var sourceRefillDeferralEnabled = true
    private val previewedHashes = mutableSetOf<String>()
    private val rescueRetriedHashes = mutableSetOf<String>()
    private val readyPreviewIds = mutableSetOf<String>()
    private val payloadPreviewTimes = mutableMapOf<String, Long>()
    private var progressKey: String? = null
    private var progressReady = false
    private var recentPlaybackRecorded = false
    private var subtitleSearchFinished = false
    private var subtitleSearchError: String? = null
    private var subtitleStartupPending by mutableStateOf(false)
    private var attachedSubtitles = emptyList<PolishSubtitle>()
    private var subtitleLiveRepair: SubtitleLiveRepair? = null
    private var generation = 0
    private var candidates = emptyList<PlaybackCandidate>()
    private val history by lazy { SourceHistory(filesDir) }
    private var diagnostics: PlaybackDiagnostics? = null
    private var watchdog = StartupWatchdog()
    private var attempt = 0
    private var revision = 0
    @Volatile private var activeMediaId = ""
    private val videoBytes = java.util.concurrent.atomic.AtomicLong()
    private val videoTransferStarted = java.util.concurrent.atomic.AtomicBoolean()
    private val firstVideoDataAt = java.util.concurrent.atomic.AtomicLong()
    private val lastVideoDataAt = java.util.concurrent.atomic.AtomicLong()
    private var attemptStartedAt = 0L
    private var startupRetryCandidate: PlaybackCandidate? = null
    private var startupRetryUsed = false
    private val skippedReleaseHashes = mutableSetOf<String>()
    private var firstFrame by mutableStateOf(false)
    private var audioOnly by mutableStateOf(false)
    private var videoPrepared = false
    private var firstCue = false
    private var polishPathLogged = false
    private var watchable = false
    private var confirmed = false
    private var stableMs = 0L
    private var previousPosition = 0L
    private var lastTick = 0L
    private var lastHeartbeat = 0L
    private var resumePosition = 0L
    private var startupPosition by mutableLongStateOf(0L)
    private var startupDuration by mutableLongStateOf(0L)
    private var userPaused = false
    private var internalChange = false
    private var attemptFinished = false
    private var terminal = false
    private var restartAfterRejection = false
    private var startupProblem by mutableStateOf<String?>(null)
    private val showsStartupArtwork: Boolean
        get() = !inPip && pendingEpisode == null && !firstFrame && !(audioOnly && status == "Gra") && startupProblem == null &&
            !status.startsWith("ERROR_CODE_") && status != "Koniec"
    private val failedCaptions = mutableSetOf<String>()
    private var introSegments = emptyList<IntroSegment>()
    private var introFetchedFor: String? = null
    private var introRetryAt = 0L
    private var introJob: Job? = null
    private var skipLabel by mutableStateOf<String?>(null)
    private var activeSkip: IntroSegment? = null
    private var nextEpisodeLabel by mutableStateOf<String?>(null)
    private var nextEpisodeTarget: Episode? = null
    private var seekFlash by mutableStateOf<SeekFlash?>(null)
    private var seekFlashJob: Job? = null
    private val doubleTapSeek = DoubleTapSeekState()
    private var brightnessMeter by mutableStateOf<Float?>(null)
    private var volumeMeter by mutableStateOf<Float?>(null)
    private var scrubHint by mutableStateOf<String?>(null)
    private var speedBoost by mutableStateOf(false)
    private var controlsLocked by mutableStateOf(false)
    private var unlockVisible by mutableStateOf(false)
    private var unlockHintJob: Job? = null
    private var gestureMeterJob: Job? = null
    private val scrubState = HorizontalScrubState()
    private var brightnessOrigin = -1f
    private var volumeAccumulator = 0f
    private var normalSpeed = 1f
    private val audioManager by lazy { getSystemService(AUDIO_SERVICE) as AudioManager }

    private data class CaptionTrack(val label: String, val override: TrackSelectionOverride, val external: Boolean, val selected: Boolean)

    private val gestureCallbacks = object : PlayerGestureCallbacks {
        override fun onSeekDoubleTap(forward: Boolean) = seekDoubleTap(forward)
        override fun onBrightnessDelta(fraction: Float) = adjustBrightness(fraction)
        override fun onVolumeDelta(fraction: Float) = adjustVolume(fraction)
        override fun onScrubDelta(fraction: Float) = scrubByFraction(fraction)
        override fun onSpeedBoost(active: Boolean) = applySpeedBoost(active)
        override fun onSwipeMinimize() { minimizePlayer() }
        override fun onGestureFinished() {
            finishScrub()
            brightnessOrigin = -1f
            volumeAccumulator = 0f
            gestureMeterJob?.cancel()
            gestureMeterJob = lifecycleScope.launch {
                delay(700)
                brightnessMeter = null
                volumeMeter = null
                scrubHint = null
            }
        }
    }

    private val supportsPip: Boolean
        get() = packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)

    private var pipSession: MediaSession? = null

    private fun createPipSession(): MediaSession = MediaSession(this, "PajdflixPiP").apply {
        setCallback(object : MediaSession.Callback() {
            override fun onPlay() {
                val current = player ?: return
                if (!isInPictureInPictureMode || released) return
                if (current.playbackState == Player.STATE_ENDED) current.seekToDefaultPosition()
                current.play()
            }

            override fun onPause() {
                if (isInPictureInPictureMode && !released) player?.pause()
            }
        })
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        updateSystemBars()
        if (supportsPip) pipSession = createPipSession()
        resizeMode = getSharedPreferences("pajdflix", MODE_PRIVATE)
            .getInt("player-resize-mode", AspectRatioFrameLayout.RESIZE_MODE_ZOOM)
        val loadControl = DefaultLoadControl.Builder()
            .setBackBuffer(20_000, true)
            .build()
        val exo = ExoPlayer.Builder(this).setLoadControl(loadControl).build()
        exo.setAudioAttributes(AudioAttributes.DEFAULT, true)
        exo.setHandleAudioBecomingNoisy(true)
        exo.addListener(object : Player.Listener {
            override fun onEvents(player: Player, events: Player.Events) {
                updateKeepScreenOn()
                updatePipParams()
                if (events.contains(Player.EVENT_PLAY_WHEN_READY_CHANGED) ||
                    events.contains(Player.EVENT_PLAYBACK_STATE_CHANGED) ||
                    events.contains(Player.EVENT_IS_PLAYING_CHANGED) ||
                    events.contains(Player.EVENT_MEDIA_ITEM_TRANSITION) ||
                    events.contains(Player.EVENT_PLAYBACK_PARAMETERS_CHANGED) ||
                    events.contains(Player.EVENT_POSITION_DISCONTINUITY) ||
                    events.contains(Player.EVENT_PLAYER_ERROR)
                ) updatePipSession()
            }

            override fun onIsPlayingChanged(isPlaying: Boolean) {
                if (!isPlaying || recentPlaybackRecorded) return
                val current = selection ?: return
                RecentPlaybackHistory.record(this@PlayerActivity, current, mediaTitle)
                recentPlaybackRecorded = true
            }

            override fun onPlaybackStateChanged(playbackState: Int) {
                if (playbackState == Player.STATE_READY && rejectShortMovie(exo)) return
                val failure = exo.playerError
                status = when {
                    failure != null -> failure.errorCodeName
                    playbackState == Player.STATE_READY -> "Gra"
                    playbackState == Player.STATE_BUFFERING -> "Bufor"
                    playbackState == Player.STATE_ENDED -> "Koniec"
                    else -> "Bezczynny"
                }
                if (playbackState == Player.STATE_READY) applyPolishTracks()
                if (playbackState == Player.STATE_READY) progressReady = true
                if (playbackState == Player.STATE_ENDED) recordProgress()
                diagnostics?.event("player_state", attempt, candidates.getOrNull(cursor), mapOf(
                    "state" to playbackState, "position_ms" to exo.currentPosition, "buffered_ms" to exo.totalBufferedDuration,
                    "subtitle_pending" to subtitleStartupPending))
            }

            override fun onPositionDiscontinuity(oldPosition: Player.PositionInfo, newPosition: Player.PositionInfo, reason: Int) {
                if (reason == Player.DISCONTINUITY_REASON_SEEK) {
                    if (firstFrame && oldPosition.mediaItem?.mediaId == activeMediaId &&
                        newPosition.mediaItem?.mediaId == activeMediaId && oldPosition.positionMs != newPosition.positionMs) {
                        resumePosition = newPosition.positionMs
                        recentSeek = SystemClock.elapsedRealtime() to newPosition.positionMs
                    }
                    recordFirstMinuteState("interrupted")
                    recordProgress()
                }
            }

            override fun onTracksChanged(tracks: Tracks) {
                audioOnly = tracks.containsType(C.TRACK_TYPE_AUDIO) && !tracks.containsType(C.TRACK_TYPE_VIDEO)
                applyPolishTracks()
            }

            override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) {
                if (!internalChange && activityVisible && !pauseAfterLoad &&
                    (!subtitleStartupPending || (playWhenReady && firstFrame)) &&
                    reason == Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST) {
                    userPaused = !playWhenReady
                    diagnostics?.event(if (userPaused) "user_paused" else "user_resumed", attempt)
                }
                // A play tap must not skip preparation of the explicitly requested Polish subtitles.
                if (playWhenReady && (subtitleStartupPending || (pauseAfterLoad && !firstFrame))) {
                    val wasInternalChange = internalChange
                    internalChange = true
                    exo.pause()
                    internalChange = wasInternalChange
                }
            }
            override fun onCues(cueGroup: CueGroup) {
                renderRepairedSubtitles()
                if (!firstCue && cueGroup.cues.isNotEmpty()) {
                    firstCue = true
                    diagnostics?.event("first_caption", attempt, candidates.getOrNull(cursor), mapOf("position_ms" to exo.currentPosition))
                }
            }
        })
        exo.addAnalyticsListener(object : AnalyticsListener {
            private fun owns(event: AnalyticsListener.EventTime): Boolean {
                if (event.timeline.isEmpty || event.windowIndex >= event.timeline.windowCount) return false
                return event.timeline.getWindow(event.windowIndex, Timeline.Window()).mediaItem.mediaId == activeMediaId
            }

            override fun onRenderedFirstFrame(eventTime: AnalyticsListener.EventTime, output: Any, renderTimeMs: Long) {
                if (!owns(eventTime) || firstFrame || terminal) return
                if (rejectShortMovie(exo)) return
                firstFrame = true
                if (firstMinuteAt == null) {
                    firstMinuteAt = SystemClock.elapsedRealtime()
                    firstMinuteState = null
                    firstMinuteComplete = false
                    diagnostics?.event("first_frame", attempt, candidates.getOrNull(cursor), mapOf(
                        "position_ms" to exo.currentPosition, "duration_ms" to exo.duration.takeIf { it > 0 }))
                }
                videoPrepared = true
                restartAfterRejection = false
                cancelSourceProbes()
                if (pauseAfterLoad) {
                    pauseAfterLoad = false
                    userPaused = true
                    resumeOnStart = false
                    internalChange = true
                    exo.pause()
                    internalChange = false
                    playerView?.showController()
                    playStartupReadySound()
                }
            }

            override fun onPlayerError(eventTime: AnalyticsListener.EventTime, error: PlaybackException) {
                if (!owns(eventTime) || terminal) return
                if ((error as? ExoPlaybackException)?.rendererName?.contains("TextRenderer") == true) {
                    diagnostics?.event("subtitle_error", attempt, fields = mapOf("error_code" to error.errorCodeName))
                    val selected = captionTracks.firstOrNull { it.selected }?.label
                    subtitleOptions.filter { selected == null || it.label == selected }.forEach { failedCaptions += it.id }
                    subtitleOptions = subtitleOptions.filter { it.id !in failedCaptions }
                    preferredCaption = null
                    subtitleStartupPending = selection?.version == "Napisy PL" && !captionsDisabled && !watchdog.polishWaitExpired
                    if (subtitleOptions.isEmpty()) searchSubtitles(force = true)
                    load(cursor, exo.currentPosition, newAttempt = false)
                } else {
                    val localStatus = generateSequence(error.cause) { it.cause }
                        .filterIsInstance<androidx.media3.datasource.HttpDataSource.InvalidResponseCodeException>()
                        .firstOrNull { it.dataSpec.uri.host in setOf("127.0.0.1", "localhost") }?.responseCode
                    val seek = recentSeek
                    val retryable = when (localStatus) {
                        408, 500, 503, 504 -> true
                        null -> error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED ||
                            error.errorCode == PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT
                        else -> false
                    }
                    recentSeek = null
                    if (retryable && firstFrame && !attemptFinished && seek != null &&
                        SystemClock.elapsedRealtime() - seek.first < 5_000L) {
                        diagnostics?.event("seek_source_retry", attempt, candidates.getOrNull(cursor),
                            mapOf("position_ms" to seek.second, "error_code" to error.errorCodeName, "http_status" to localStatus))
                        // Prepare the failed player at its current position with the same media and play/pause state.
                        exo.prepare()
                        return
                    }
                    failAttempt(when (localStatus) {
                        507 -> "storage_full"
                        422 -> "unverified_episode_file"
                        else -> error.errorCodeName.lowercase()
                    })
                }
            }
        })
        player = exo
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (controlsLocked) {
                    revealUnlockControl()
                    return
                }
                if (!minimizePlayer()) finish()
            }
        })
        openMedia(intent)
        lifecycleScope.launch {
            while (isActive) {
                delay(500)
                monitorStartup()
                updateSkipAndNext()
                prepareUpcomingEpisodes()
            }
        }
        setContent {
            val portrait = !inPip && LocalConfiguration.current.orientation == Configuration.ORIENTATION_PORTRAIT
            LaunchedEffect(portrait, selection?.mediaId?.substringBefore(':')) {
                if (portrait || selection?.mediaType == "series") preparePortraitDetails()
            }
            LaunchedEffect(portraitDetails.title?.id, selection?.mediaId) {
                updateSkipAndNext()
            }
            val problem = if (status.startsWith("ERROR_CODE_")) {
                "Nie udało się odtworzyć filmu. Wybierz inne źródło."
            } else captionMessage?.takeIf { portrait || controlsVisible || subtitleStartupPending }
            val launchingMovie = showsStartupArtwork
            val requestedEpisode = pendingEpisode
            LaunchedEffect(launchingMovie) {
                playerView?.let { view ->
                    view.controllerShowTimeoutMs = controllerTimeout()
                    if (launchingMovie && view.useController) view.showController()
                }
            }
            val loadingSubtitles = subtitleStartupPending && !subtitleSearchFinished
            val screen = Modifier.fillMaxSize()
                .then(if (controlsLocked && !inPip) Modifier.clearAndSetSemantics {} else Modifier)
                .background(Color(0xFF12100E))
            Box(Modifier.fillMaxSize()) {
                Column(if (portrait) screen.safeDrawingPadding() else screen) {
                    val viewport = if (portrait) Modifier.fillMaxWidth().aspectRatio(16f / 9f) else Modifier.fillMaxSize()
                    Box(viewport.background(Color.Black)) {
                        AndroidView(
                            modifier = Modifier.fillMaxSize(),
                            factory = { viewContext ->
                                PortraitSwipePlayerView(viewContext, gestureCallbacks).apply {
                                    this.player = exo
                                    setShowNextButton(false)
                                    setShowPreviousButton(false)
                                    controllerShowTimeoutMs = controllerTimeout()
                                    installStartupArtwork(this)
                                    installControllerButtons(this)
                                    subtitleView?.apply {
                                        setApplyEmbeddedStyles(false)
                                        setStyle(CaptionStyleCompat(android.graphics.Color.WHITE, android.graphics.Color.TRANSPARENT,
                                            android.graphics.Color.TRANSPARENT, CaptionStyleCompat.EDGE_TYPE_OUTLINE, android.graphics.Color.BLACK, null))
                                        setFractionalTextSize(0.045f)
                                        setBottomPaddingFraction(0.1f)
                                    }
                                    setControllerVisibilityListener(PlayerView.ControllerVisibilityListener { visibility ->
                                        controlsVisible = visibility == View.VISIBLE
                                    })
                                    addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> updatePipParams() }
                                    playerView = this
                                    renderRepairedSubtitles()
                                }
                            },
                            update = { view ->
                                view.swipeToMinimize = portrait && supportsPip && !controlsLocked
                                view.gesturesEnabled = !controlsLocked && !inPip
                                view.resizeMode = if (inPip) AspectRatioFrameLayout.RESIZE_MODE_FIT else resizeMode
                                view.useController = !inPip && !controlsLocked
                                view.importantForAccessibility = if (controlsLocked && !inPip) {
                                    View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
                                } else View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
                                view.subtitleView?.setBottomPaddingFraction(if (controlsVisible && !inPip) 0.26f else 0.08f)
                                view.findViewById<View>(androidx.media3.ui.R.id.exo_controls_background)
                                    ?.background?.alpha = if (launchingMovie) 0 else 255
                                showSavedStartupPosition(view)
                                captionsButton?.apply {
                                    contentDescription = captionLabel
                                    imageTintList = ColorStateList.valueOf(if (captionLabel == "Napisy: PL") 0xFFE4A15A.toInt() else android.graphics.Color.WHITE)
                                }
                                fullscreenButton?.apply {
                                    contentDescription = if (portrait) "Pełny ekran" else "Widok pionowy"
                                    setImageResource(if (portrait) androidx.media3.ui.R.drawable.exo_styled_controls_fullscreen_enter
                                        else androidx.media3.ui.R.drawable.exo_styled_controls_fullscreen_exit)
                                }
                            },
                        )
                        if (!inPip && !controlsLocked && pauseAfterLoad && (launchingMovie || searchingForSources)) {
                            FilterChip(
                                selected = false,
                                onClick = {
                                    pauseAfterLoad = false
                                    if (!userPaused && !subtitleStartupPending) {
                                        internalChange = true
                                        exo.playWhenReady = !pauseAfterLoad && activityVisible
                                        internalChange = false
                                    }
                                },
                                label = { Text("Odtwórz, gdy gotowe") },
                                modifier = Modifier.align(Alignment.TopStart).safeDrawingPadding().padding(8.dp),
                            )
                        }
                        if (!inPip && (controlsVisible || searchingForSources) && !controlsLocked) {
                            Row(Modifier.align(Alignment.TopEnd).safeDrawingPadding().padding(8.dp)) {
                                if (!terminal && candidates.getOrNull(cursor) != null) {
                                    val sourceGeneration = generation
                                    val sourceAttempt = attempt
                                    var expanded by remember(sourceGeneration, sourceAttempt) { mutableStateOf(false) }
                                    Box {
                                        IconButton(onClick = { expanded = true }, modifier = Modifier.background(Color(0x99000000), CircleShape)) {
                                            Icon(Icons.Filled.MoreVert, contentDescription = "Opcje źródła", tint = Color.White)
                                        }
                                        DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
                                            DropdownMenuItem(
                                                text = { Text("Pomiń na razie") },
                                                onClick = {
                                                    expanded = false
                                                    if (generation == sourceGeneration && attempt == sourceAttempt) {
                                                        failAttempt("user_skip")
                                                    }
                                                },
                                            )
                                            DropdownMenuItem(
                                                text = { Text("Odrzuć na stałe") },
                                                onClick = {
                                                    expanded = false
                                                    if (generation == sourceGeneration && attempt == sourceAttempt) {
                                                        failAttempt(SourceHistory.USER_REJECTED)
                                                    }
                                                },
                                            )
                                        }
                                    }
                                }
                                IconButton(onClick = ::finish, modifier = Modifier.background(Color(0x99000000), CircleShape)) {
                                    Icon(Icons.Filled.Close, contentDescription = "Zakończ oglądanie", tint = Color.White)
                                }
                            }
                        }
                        if (!inPip && !controlsLocked) {
                            PlayerGestureHud(
                                seekFlash = seekFlash,
                                brightness = brightnessMeter,
                                volume = volumeMeter,
                                scrubHint = scrubHint,
                                speedBoost = speedBoost,
                                skipLabel = skipLabel,
                                nextEpisodeLabel = nextEpisodeLabel.takeIf { requestedEpisode == null },
                                controlsVisible = controlsVisible,
                                onSkip = ::skipActiveSegment,
                                onNextEpisode = ::playNextEpisode,
                                onLock = { setPlayerLocked(true) },
                                modifier = Modifier.fillMaxSize().safeDrawingPadding(),
                            )
                        }
                        if (!inPip && (searchingForSources || requestedEpisode != null || (!launchingMovie && status == "Bufor"))) {
                            Column(
                                modifier = Modifier.align(Alignment.Center).background(Color(0xDD12100E), CircleShape)
                                    .padding(horizontal = 16.dp, vertical = 10.dp)
                                    .semantics { liveRegion = LiveRegionMode.Polite },
                                horizontalAlignment = Alignment.CenterHorizontally,
                            ) {
                                CircularProgressIndicator(color = Color(0xFFE4A15A), modifier = Modifier.size(24.dp))
                                Text(
                                    when {
                                        requestedEpisode != null -> "Szukam źródeł · ${requestedEpisode.shortLabel}"
                                        searchingForSources -> "Nadal szukam źródła…"
                                        else -> "Buforowanie…"
                                    },
                                    color = Color.White, modifier = Modifier.padding(top = 6.dp),
                                )
                            }
                        }
                        if (loadingSubtitles && !inPip && !launchingMovie && requestedEpisode == null) {
                            Text("Przygotowuję polskie napisy…", color = Color.White,
                                modifier = Modifier.align(Alignment.Center).background(Color(0xDD12100E)).padding(12.dp))
                        }
                        val landscapeNotice = episodeNotice ?: problem
                        if (!inPip && !portrait && landscapeNotice != null && requestedEpisode == null) {
                            Text(landscapeNotice, color = Color.White,
                                modifier = Modifier.align(Alignment.BottomCenter).safeDrawingPadding()
                                    .padding(horizontal = 16.dp).padding(bottom = 150.dp).widthIn(max = 520.dp)
                                    .background(Color(0xDD12100E)).padding(12.dp))
                        }
                        startupProblem?.takeIf { !inPip && requestedEpisode == null }?.let { message ->
                            Column(Modifier.align(Alignment.Center)
                                .background(Color(0xEE12100E)).padding(16.dp)) {
                                Text(message, color = Color.White)
                                TextButton(onClick = { retryPlayback() }) { Text("Spróbuj ponownie", color = Color(0xFFE4A15A)) }
                            }
                        }
                    }
                    if (portrait) {
                        PlayerPortraitPanel(mediaTitle, selection, portraitDetails, requestedEpisode,
                            (episodeNotice ?: problem).takeIf { requestedEpisode == null },
                            seasonPreparationEnabled = seasonPreparationEnabled,
                            onSeasonPreparationChanged = { enabled ->
                                seasonPreparationEnabled = enabled
                                if (!enabled) seasonProbeJob?.cancel()
                            },
                            onEpisode = ::openEpisode, modifier = Modifier.fillMaxWidth().weight(1f))
                    }
                }
                if (controlsLocked && !inPip) {
                    PlayerScreenLock(
                        unlockVisible = unlockVisible,
                        onRevealUnlock = ::revealUnlockControl,
                        onUnlock = { setPlayerLocked(false) },
                        modifier = Modifier.matchParentSize(),
                    )
                }
            }
        }
    }

    private fun preparePortraitDetails() {
        val metadata = selection ?: return
        val id = metadata.mediaId.substringBefore(':')
        if (detailsRequestedFor == id) return
        detailsRequestedFor = id
        portraitDetailsJob = lifecycleScope.launch {
            val cached = withContext(Dispatchers.IO) { PolishMetadata.cached(this@PlayerActivity, id) }
            portraitDetails = PlayerDetails(null, cached, true)
            val title = withContext(Dispatchers.IO) { runCatching { Cinemeta.meta(metadata.mediaType, id) }.getOrNull() }
            portraitDetails = PlayerDetails(title, cached, title != null && cached?.description == null)
            val localized = if (title != null && (title.type == "series" || cached?.description == null)) {
                withContext(Dispatchers.IO) { runCatching { PolishMetadata.details(this@PlayerActivity, title) }.getOrNull() }
            } else cached
            portraitDetails = PlayerDetails(title, localized ?: cached, false)
        }
    }

    private fun openEpisode(series: Title, episode: Episode) {
        val current = selection ?: return
        if (current.mediaId == episode.id || pendingEpisode != null) return
        val loadGeneration = generation
        pendingEpisode = episode
        seasonProbeJob?.cancel()
        episodeNotice = null
        episodeLookupJob = lifecycleScope.launch {
            val clickedAt = SystemClock.elapsedRealtime()
            try {
                val choices = preparedEpisodes[episode.id]
                    ?.takeIf { it.fresh(SystemClock.elapsedRealtime()) }?.choices
                    ?: Sources.discoverAsync(series.copy(id = episode.id), current.children)
                val version = current.version ?: Sources.preferredVersion(choices, current.children, "Napisy PL")
                val candidates = Sources.playbackCandidates(choices, current.qualityPolicy, version)
                if (generation != loadGeneration || released) return@launch
                if (candidates.isEmpty()) {
                    episodeNotice = if (Sources.qualityRange(current.qualityPolicy) != null) {
                        "Brak źródeł ${episode.shortLabel} w tym zakresie dla wybranej wersji."
                    } else "Nie znaleziono źródeł ${episode.shortLabel} w wybranej wersji."
                    return@launch
                }
                val next = current.copy(mediaId = episode.id, version = version, candidates = candidates,
                    sessionId = java.util.UUID.randomUUID().toString(), clickedAt = clickedAt,
                    sourceLookupMs = SystemClock.elapsedRealtime() - clickedAt)
                val name = portraitDetails.polish?.name ?: series.name
                val request = withContext(Dispatchers.IO) {
                    next.addTo(this@PlayerActivity, Intent(this@PlayerActivity, PlayerActivity::class.java)
                        .putExtra(EXTRA_URL, candidates.first().localUrl(next.episodeId))
                        .putExtra(EXTRA_TITLE, "$name · ${episode.shortLabel}"))
                }
                if (generation != loadGeneration || released) return@launch
                getSharedPreferences("pajdflix", MODE_PRIVATE).edit().putString("episode:${series.id}", episode.id).apply()
                episodeLookupJob = null
                setIntent(request)
                openMedia(request)
            } catch (cancelled: kotlinx.coroutines.CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                if (generation == loadGeneration) episodeNotice = "Nie udało się uruchomić ${episode.shortLabel}. Spróbuj ponownie."
            } finally {
                if (generation == loadGeneration) {
                    episodeLookupJob = null
                    pendingEpisode = null
                }
            }
        }
    }

    private fun seasonProbeAllowed(): Boolean {
        val current = player ?: return false
        val remaining = current.duration - current.currentPosition
        return seasonPreparationEnabled && activityVisible && pendingEpisode == null && videoPrepared && !terminal &&
            current.isPlaying && remaining > 0 && current.totalBufferedDuration >= minOf(12_000L, remaining)
    }

    private fun prepareUpcomingEpisodes() {
        if (seasonProbeJob?.isActive == true || !seasonProbeAllowed()) return
        val settings = selection?.takeIf { it.mediaType == "series" } ?: return
        val series = portraitDetails.title ?: return
        val current = series.episodes.firstOrNull { it.id == settings.mediaId } ?: return
        val upcoming = series.episodes.filter { it.season == current.season && it.number > current.number }
            .sortedBy { it.number }.ifEmpty {
                series.episodes.filter { it.season == current.season + 1 && it.number == 1 }.take(1)
            }
        val now = SystemClock.elapsedRealtime()
        val episode = upcoming.firstOrNull {
            it.id !in attemptedSeasonEpisodes && preparedEpisodes[it.id]?.let { saved ->
                saved.verified && saved.fresh(now)
            } != true
        } ?: return
        seasonProbeJob = lifecycleScope.launch {
            val choices = try {
                preparedEpisodes[episode.id]?.takeIf { it.fresh(now) }?.choices
                    ?: Sources.discoverAsync(series.copy(id = episode.id), settings.children)
            } catch (cancelled: kotlinx.coroutines.CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                attemptedSeasonEpisodes += episode.id
                return@launch
            }
            if (!seasonProbeAllowed()) return@launch
            val version = settings.version ?: Sources.preferredVersion(choices, settings.children, "Napisy PL")
            val options = Sources.playbackCandidates(choices, settings.qualityPolicy, version)
                .filter { settings.provider == Sources.AUTO_PROVIDER || settings.provider == it.provider }
            val configuration = SourceHistory.configuration(settings.copy(mediaId = episode.id, version = version))
            val candidates = withContext(Dispatchers.IO) {
                history.orderForAutomaticPlayback(configuration, options, episode.id,
                    keepQualityOrder = settings.qualityPolicy != Sources.AUTO)
                    .distinctBy { it.hash }.take(3)
            }
            if (!seasonProbeAllowed()) return@launch
            if (candidates.isNotEmpty()) {
                val prepared = preparedEpisodes[episode.id]?.takeIf { it.choices === choices }
                    ?: PreparedEpisode(choices, SystemClock.elapsedRealtime())
                preparedEpisodes[episode.id] = prepared
                val results = coroutineScope {
                    val probe = async { StreamServer.probeEpisode(candidates, episode.id) }
                    while (!probe.isCompleted && seasonProbeAllowed()) delay(250)
                    if (!seasonProbeAllowed()) {
                        probe.cancel()
                        null
                    } else probe.await()
                } ?: return@launch
                results.forEach { result ->
                    diagnostics?.event("season_source_probe", fields = mapOf(
                        "episode_id" to episode.id, "source_id" to result.id,
                        "metadata_ms" to result.metadataMs, "video_bytes" to result.videoBytes,
                        "video_ms" to result.videoMs,
                    ))
                }
                val byId = candidates.associateBy { it.identity }
                val winners = results.filter { it.videoRate != null }.sortedByDescending { it.videoRate }
                    .mapNotNull { byId[it.id] }
                withContext(Dispatchers.IO) { history.saveSeasonProbes(episode.id, winners) }
                if (winners.isNotEmpty()) preparedEpisodes[episode.id] = prepared.copy(verified = true)
            }
            attemptedSeasonEpisodes += episode.id
        }
    }

    private fun openMedia(request: Intent, fromBeginning: Boolean = false, keepSkipped: Boolean = false,
        resumeOverride: Long? = null) {
        val listed = request.getStringArrayExtra(EXTRA_URLS)?.filter(::allowed).orEmpty()
        val nextUrls = listed.ifEmpty { listOfNotNull(request.getStringExtra(EXTRA_URL)?.takeIf(::allowed)) }
        if (nextUrls.isEmpty()) {
            if (player?.currentMediaItem == null) finish()
            return
        }
        val nextSelection = PlaybackSelection.from(this, request)
        if (!keepSkipped || selection?.mediaId != nextSelection?.mediaId || selection?.mediaType != nextSelection?.mediaType) {
            skippedReleaseHashes.clear()
            durationRejectedFiles.clear()
            searchedSources.clear()
        }
        val currentUrl = player?.currentMediaItem?.localConfiguration?.uri?.toString()
        if (currentUrl in nextUrls && selection == nextSelection) return
        if (selection?.mediaId != nextSelection?.mediaId || selection?.mediaType != nextSelection?.mediaType) {
            pauseAfterLoad = true
        }
        seasonProbeJob?.cancel()
        attemptedSeasonEpisodes.clear()
        sourceRefreshJob?.cancel()
        sourceRefreshJob = null
        searchingForSources = false
        episodeLookupJob?.cancel()
        episodeLookupJob = null
        pendingEpisode = null
        episodeNotice = null
        if (selection?.mediaId?.substringBefore(':') != nextSelection?.mediaId?.substringBefore(':')) {
            portraitDetailsJob?.cancel()
            detailsRequestedFor = null
            portraitDetails = PlayerDetails(null, null, true)
            preparedEpisodes.clear()
        }
        recordProgress()
        val previousDiagnostics = diagnostics
        endDiagnostics("replaced")
        selection?.let(Subtitles::unpin)
        generation++
        firstMinuteAt = null
        activeMediaId = ""
        subtitleJob?.cancel()
        loadJob?.cancel()
        cancelSourceProbes()
        previewedHashes.clear()
        rescueRetriedHashes.clear()
        readyPreviewIds.clear()
        payloadPreviewTimes.clear()
        player?.stop()
        player?.clearMediaItems()
        streamSession?.let { StreamServer.endPlayback(this, it, previousDiagnostics) }
        val progress = PlaybackProgress.key(nextSelection, nextUrls.first())
        progressKey = progress
        progressReady = false
        recentPlaybackRecorded = false
        selection = nextSelection
        diagnostics = PlaybackDiagnostics(this, nextSelection)
        streamSession = StreamServer.beginPlayback(this, diagnostics)
        watchdog = StartupWatchdog()
        val debuggable = applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE != 0
        sourceHandoffEnabled = !debuggable || !java.io.File(filesDir, "disable-source-handoff").exists()
        val sourceTuningEnabled = !debuggable || !java.io.File(filesDir, "disable-source-tuning").exists()
        sourceRefreshEnabled = sourceTuningEnabled && (!debuggable || !java.io.File(filesDir, "disable-source-refresh").exists())
        sourceRefillDeferralEnabled = sourceTuningEnabled && (!debuggable || !java.io.File(filesDir, "disable-source-refill-deferral").exists())
        terminal = false
        restartAfterRejection = fromBeginning
        startupProblem = null
        userPaused = false
        watchable = false
        confirmed = false
        attempt = 0
        startupRetryCandidate = null
        startupRetryUsed = false
        attemptStartedAt = 0L
        failedCaptions.clear()
        lastTick = 0
        lastHeartbeat = 0
        val missingEpisodeId = nextSelection?.mediaType == "series" && nextSelection.episodeId == null
        val eligible = nextSelection?.candidates.orEmpty().filter {
                it.hash !in skippedReleaseHashes && (it.hash to it.fileIndex) !in durationRejectedFiles &&
                Sources.matchesVersion(it.version, nextSelection?.version) &&
                (nextSelection?.provider == Sources.AUTO_PROVIDER || it.provider == nextSelection?.provider) &&
                !missingEpisodeId
        }.distinctBy { it.hash to it.fileIndex }
        val qualityOrdered = SharedSourcePolicy.qualityOrder(eligible.map { it.quality }, nextSelection?.qualityPolicy)
            .map(eligible::get)
        val preferred = nextSelection?.let { history.preferred(SourceHistory.configuration(it), qualityOrdered) }
        candidates = nextSelection?.let {
            val configuration = SourceHistory.configuration(it)
            if (it.provider == Sources.AUTO_PROVIDER && (it.qualityPolicy == Sources.AUTO || it.mediaType == "series")) {
                history.orderForAutomaticPlayback(configuration, qualityOrdered, it.episodeId,
                    keepQualityOrder = it.qualityPolicy != Sources.AUTO)
            } else {
                history.order(configuration, qualityOrdered)
            }
        } ?: qualityOrdered
        val rangeSelected = Sources.qualityRange(nextSelection?.qualityPolicy) != null
        val fallbackUrls = if (candidates.isEmpty() && nextSelection != null) {
            val configuration = SourceHistory.configuration(nextSelection)
            nextUrls.filterNot { raw ->
                val uri = android.net.Uri.parse(raw)
                uri.host in setOf("127.0.0.1", "localhost") && uri.port == 11470 &&
                    uri.pathSegments.firstOrNull()?.let {
                        val fileIndex = uri.pathSegments.getOrNull(1)
                        it in skippedReleaseHashes ||
                            (fileIndex != null && (it to fileIndex) in durationRejectedFiles) ||
                            history.releaseRejected(configuration, it)
                    } == true
            }
        } else nextUrls
        val rejectedAll = candidates.isEmpty() && (missingEpisodeId || qualityOrdered.isNotEmpty() || fallbackUrls.isEmpty())
        urls = if (candidates.isEmpty() && !rangeSelected && !rejectedAll) fallbackUrls else candidates.map { it.localUrl(nextSelection?.episodeId) }
        diagnostics?.event("session_start", fields = mapOf("candidate_count" to eligible.size,
            "candidate_providers" to org.json.JSONArray(eligible.map { it.provider }.distinct()),
            "preferred_hit" to (preferred != null), "preferred_source_id" to preferred,
            "quality_policy" to nextSelection?.qualityPolicy, "version" to nextSelection?.version,
            "source_lookup_ms" to nextSelection?.sourceLookupMs, "clock_origin" to "watch_clicked",
            "source_handoff_enabled" to sourceHandoffEnabled,
            "source_tuning_enabled" to sourceTuningEnabled,
            "source_refresh_enabled" to sourceRefreshEnabled,
            "source_refill_deferral_enabled" to sourceRefillDeferralEnabled,
            "source_limit_ms" to SharedSourcePolicy.sourceLimitMs,
            "polish_path_limit_ms" to StartupWatchdog.POLISH_PATH_LIMIT_MS))
        cursor = 0
        mediaTitle = request.getStringExtra(EXTRA_TITLE).orEmpty().ifBlank { "Film" }
        nextSelection?.let(Subtitles::pin)
        subtitleOptions = emptyList()
        subtitleLiveRepair = null
        captionTracks = emptyList()
        subtitleSearchFinished = false
        subtitleSearchError = null
        subtitleStartupPending = nextSelection?.version == "Napisy PL"
        captionsDisabled = false
        captionsExplicitlyEnabled = false
        preferredCaption = null
        captionMessage = null
        captionLabel = "Napisy: sprawdzam…"
        resumeOnStart = false
        introJob?.cancel()
        introSegments = emptyList()
        introFetchedFor = null
        introRetryAt = 0L
        activeSkip = null
        skipLabel = null
        nextEpisodeLabel = null
        nextEpisodeTarget = null
        seekFlash = null
        if (speedBoost) {
            player?.setPlaybackSpeed(normalSpeed)
            speedBoost = false
        }
        dismissUnlockControl()
        gestureMeterJob?.cancel()
        brightnessOrigin = -1f
        volumeAccumulator = 0f
        brightnessMeter = null
        volumeMeter = null
        scrubHint = null
        scrubState.reset()
        doubleTapSeek.reset()
        player?.apply {
            trackSelectionParameters = trackSelectionParameters.buildUpon()
                .clearOverrides().setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true).build()
        }
        val position = resumeOverride ?: if (fromBeginning) 0L else PlaybackProgress.read(this, progress)
        resumePosition = position
        startupDuration = PlaybackProgress.duration(this, progress)
        diagnostics?.event("resume_loaded", fields = mapOf("position_ms" to position))
        if (urls.isEmpty()) {
            attemptFinished = false
            val reason = when {
                rejectedAll && skippedReleaseHashes.isNotEmpty() -> "user_skip"
                rejectedAll -> SourceHistory.USER_REJECTED
                else -> "quality_range_empty"
            }
            failAttempt(reason)
            return
        }
        load(0, position)
        if (selection?.version == "Napisy PL") searchSubtitles()
        if (nextSelection?.mediaType == "series") preparePortraitDetails()
    }

    private fun controllerTimeout(): Int = if (showsStartupArtwork) 0 else 3_000

    private fun installStartupArtwork(view: PlayerView) {
        // Media3 places its controller above this overlay. The timeline stays visible and touchable.
        view.findViewById<View>(androidx.media3.ui.R.id.exo_controls_background)?.let { scrim ->
            scrim.background = scrim.background?.mutate()
        }
        view.overlayFrameLayout?.addView(
            ComposeView(view.context).apply {
                setContent {
                    if (showsStartupArtwork) {
                        PajdflixMovieLoading(
                            modifier = Modifier.fillMaxSize(),
                            controlsVisible = controlsVisible,
                            episodeLabel = selection?.episodeId?.split(':')?.let { "S${it[1]}E${it[2]}" },
                            bufferedMs = startupBufferedMs,
                            receivedBytes = startupReceivedBytes,
                            checkingDownload = startupCheckingDownload,
                            receivingData = startupReceivingData,
                            subtitleNotice = if (subtitleStartupPending && !subtitleSearchFinished) {
                                "Przygotowuję polskie napisy…"
                            } else null,
                        )
                    }
                }
            },
            FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT),
        )
        view.findViewById<PlayerControlView>(androidx.media3.ui.R.id.exo_controller)
            ?.setProgressUpdateListener { _, _ -> showSavedStartupPosition(view) }
    }

    private fun showSavedStartupPosition(view: PlayerView) {
        val current = player ?: return
        if (!showsStartupArtwork || current.duration > 0) return
        val duration = startupDuration
        val position = if (duration > 0) startupPosition.coerceAtMost(duration) else startupPosition
        (view.findViewById<View>(androidx.media3.ui.R.id.exo_progress) as? TimeBar)?.apply {
            setDuration(if (duration > 0) duration else C.TIME_UNSET)
            setPosition(position)
            setBufferedPosition(position)
        }
        view.findViewById<TextView>(androidx.media3.ui.R.id.exo_position)?.text = formatClock(position)
        view.findViewById<TextView>(androidx.media3.ui.R.id.exo_duration)?.text =
            if (duration > 0) formatClock(duration) else "—:—"
    }

    private fun installControllerButtons(view: PlayerView) {
        val bar = view.findViewById<LinearLayout>(androidx.media3.ui.R.id.exo_basic_controls) ?: return
        val settings = view.findViewById<View>(androidx.media3.ui.R.id.exo_settings)
        val density = resources.displayMetrics.density
        fun button(icon: Int, label: String, action: (ImageButton) -> Unit): ImageButton {
            val item = ImageButton(this).apply {
                setImageResource(icon)
                contentDescription = label
                imageTintList = ColorStateList.valueOf(android.graphics.Color.WHITE)
                scaleType = android.widget.ImageView.ScaleType.CENTER_INSIDE
                val ripple = android.util.TypedValue()
                theme.resolveAttribute(android.R.attr.selectableItemBackgroundBorderless, ripple, true)
                setBackgroundResource(ripple.resourceId)
                val padding = (12 * density).toInt()
                setPadding(padding, padding, padding, padding)
                layoutParams = LinearLayout.LayoutParams((48 * density).toInt(), (48 * density).toInt())
                setOnClickListener { action(this) }
            }
            // A child of Media3's bottom bar inherits its animations, visibility and PiP state.
            bar.addView(item, bar.indexOfChild(settings).coerceAtLeast(0))
            return item
        }
        captionsButton = button(R.drawable.player_captions, captionLabel) { anchor ->
            view.controllerShowTimeoutMs = 0
            PopupMenu(this, anchor).apply {
                fun option(label: String, action: () -> Unit) {
                    menu.add(label).setOnMenuItemClickListener { action(); true }
                }
                captionTracks.filter { !it.external }.forEach { track ->
                    option(track.label) {
                        captionsDisabled = false
                        captionsExplicitlyEnabled = true
                        preferredCaption = track.label
                        applyPolishTracks()
                    }
                }
                subtitleOptions.forEach { subtitle ->
                    option(subtitle.label) {
                        captionsDisabled = false
                        captionsExplicitlyEnabled = true
                        preferredCaption = subtitle.label
                        attachSubtitles()
                        applyPolishTracks()
                    }
                }
                option("Wyszukaj polskie napisy ponownie") {
                    captionsDisabled = false
                    captionsExplicitlyEnabled = true
                    searchSubtitles(force = true)
                }
                option("Wyłącz napisy") {
                    captionsDisabled = true
                    applyPolishTracks()
                    releaseSubtitleStartup()
                }
                setOnDismissListener { view.controllerShowTimeoutMs = controllerTimeout(); view.showController() }
                show()
            }
        }
        button(R.drawable.player_aspect, "Dopasowanie obrazu") {
            cycleResizeMode()
            Toast.makeText(this, when (resizeMode) {
                AspectRatioFrameLayout.RESIZE_MODE_FIT -> "Pełny kadr"
                AspectRatioFrameLayout.RESIZE_MODE_FILL -> "Rozciągnięcie obrazu"
                else -> "Wypełnienie ekranu"
            }, Toast.LENGTH_SHORT).show()
        }
        if (supportsPip) button(R.drawable.player_pip, "Małe okno") { minimizePlayer() }
        fullscreenButton = button(androidx.media3.ui.R.drawable.exo_styled_controls_fullscreen_enter, "Pełny ekran") {
            toggleFullscreen()
        }
    }

    private fun load(index: Int, position: Long = 0L, newAttempt: Boolean = true) {
        if (player == null) return
        val url = urls.getOrNull(index) ?: return
        val session = streamSession ?: return
        val requestGeneration = generation
        startupPosition = position
        if (newAttempt) {
            recentSeek = null
            firstMinuteAt = null
            cancelSourceProbes()
            handoffRounds = 0
            activeMediaId = ""
            videoBytes.set(0)
            videoTransferStarted.set(false)
            firstVideoDataAt.set(0)
            lastVideoDataAt.set(0)
            attemptStartedAt = SystemClock.elapsedRealtime()
            startupBufferedMs = 0L
            startupReceivedBytes = 0L
            startupCheckingDownload = false
            startupReceivingData = false
            startupLastDataMs = null
            progressReady = false
            attempt++
            watchdog.nextAttempt(candidates.getOrNull(index)?.quality.orEmpty())
            firstFrame = false
            videoPrepared = false
            firstCue = false
            polishPathLogged = false
            watchable = false
            confirmed = false
            stableMs = 0
            attemptFinished = false
            diagnostics?.event("attempt_start", attempt, candidates.getOrNull(index), mapOf("resume_ms" to position))
        }
        val requestAttempt = attempt
        StreamServer.selectAttempt(session, requestAttempt)
        status = "Łączenie"
        loadJob?.cancel()
        loadJob = lifecycleScope.launch {
            try {
                val metadata = selection
                val trace = diagnostics
                val (refreshed, cached) = coroutineScope {
                    val captions = async(Dispatchers.IO) {
                        val started = SystemClock.elapsedRealtime()
                        val tracks = metadata?.let { Subtitles.cached(this@PlayerActivity, it) }.orEmpty()
                        trace?.event("subtitle_cache", requestAttempt, fields = mapOf("tracks" to tracks.size,
                            "lookup_ms" to SystemClock.elapsedRealtime() - started))
                        tracks
                    }
                    val prepared = withContext(Dispatchers.IO) { StreamServer.playbackUrl(this@PlayerActivity, session, url, requestAttempt, trace) }
                    prepared to captions.await()
                }
                if (generation != requestGeneration || requestAttempt != attempt || released || terminal) return@launch
                subtitleOptions = (subtitleOptions + cached).filter { it.id !in failedCaptions }.distinctBy { it.id }.take(6)
                setVideoSource(MediaItem.fromUri(refreshed), position, true)
                trace?.event("player_load_dispatched", requestAttempt, candidates.getOrNull(cursor))
                if (newAttempt) startSourcePreviews(requestAttempt)
                PlaybackService.start(this@PlayerActivity, mediaTitle, refreshed, selection)
            } catch (cancelled: kotlinx.coroutines.CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (generation == requestGeneration && requestAttempt == attempt && !terminal) failAttempt("engine_prepare_error")
            }
        }
    }

    private fun recordProgress() {
        val current = player ?: return
        val key = progressKey ?: return
        if (!progressReady || current.currentMediaItem == null) return
        PlaybackProgress.save(this, key, current.currentPosition, current.playbackState == Player.STATE_ENDED,
            current.duration)
    }

    private fun polishReady(): Boolean {
        val current = player ?: return false
        val version = selection?.version ?: return false
        val selectedPolishText = captionTracks.any { it.selected }
        if (version == "Napisy PL") return selectedPolishText && !captionsDisabled
        return current.currentTracks.groups.any { group ->
            group.type == C.TRACK_TYPE_AUDIO && (0 until group.length).any { index ->
                group.isTrackSelected(index) && isPolishTrack(group.getTrackFormat(index).language, group.getTrackFormat(index).label)
            }
        } || selectedPolishText
    }

    private fun monitorStartup() {
        val current = player ?: return
        if (diagnostics == null || terminal) return
        val storage = candidates.getOrNull(cursor)?.let(StreamServer::storageFailure)
        if (storage != null) {
            failAttempt("storage_full", storage)
            return
        }
        val now = SystemClock.elapsedRealtime()
        val delta = if (lastTick == 0L) 0 else (now - lastTick).coerceIn(0, 2_000)
        lastTick = now
        recordFirstMinuteState(when {
            !activityVisible || userPaused || !current.playWhenReady ||
                current.playbackSuppressionReason != Player.PLAYBACK_SUPPRESSION_REASON_NONE -> "interrupted"
            current.playbackState == Player.STATE_BUFFERING -> "buffering"
            current.isPlaying -> "playing"
            else -> "interrupted"
        })
        val plReady = polishReady()
        val polishRequired = selection?.version != null
        if (plReady && !polishPathLogged) {
            polishPathLogged = true
            diagnostics?.event("polish_path_ready", attempt, candidates.getOrNull(cursor))
        }
        val target = if (current.duration > 0) resumePosition.coerceAtMost((current.duration - 1_000).coerceAtLeast(0)) else resumePosition
        val resumed = current.currentPosition >= target - 2_500
        val activeItem = activeMediaId.isNotEmpty() && current.currentMediaItem?.mediaId == activeMediaId
        val bufferedMs = current.totalBufferedDuration.takeIf { activeItem && resumed } ?: 0L
        val receivedBytes = videoBytes.get()
        if (!watchable && firstFrame && current.isPlaying && resumed && (plReady || captionsDisabled || !polishRequired)) {
            watchable = true
            diagnostics?.event("watchable", attempt, candidates.getOrNull(cursor), attemptDataFields() + mapOf("position_ms" to current.currentPosition,
                "resume_ms" to resumePosition, "polish_ready" to plReady, "captions_waived" to captionsDisabled,
                "polish_required" to polishRequired,
                "active_preparation_ms" to watchdog.totalMs))
        }
        val advanced = current.currentPosition - previousPosition
        if (watchable && current.isPlaying && plReady && advanced in 1..maxOf(2_000, delta * 2)) {
            stableMs += delta
        } else if (!confirmed) stableMs = 0
        previousPosition = current.currentPosition
        if (!confirmed && stableMs >= 30_000) {
            confirmed = true
            val metadata = selection
            val candidate = candidates.getOrNull(cursor)
            diagnostics?.event("stable_playback", attempt, candidate, mapOf("stable_ms" to stableMs))
            if (metadata != null && candidate != null) {
                val trace = diagnostics
                val number = attempt
                val store = history
                historyScope.launch {
                    val saved = store.success(SourceHistory.configuration(metadata), candidate)
                    trace?.event("history_confirmed", number, candidate, mapOf("saved" to saved,
                        "reason" to if (saved) "stable_polish_playback" else "unresolved_file_or_write_failure"))
                }
            }
        }
        val rangeFlags = if (!videoPrepared && !watchable) {
            candidates.getOrNull(cursor)?.let { StreamServer.startupRangeFlags(it, selection?.episodeId, watchdog.profile.stallMs) } ?: 0
        } else 0
        val readerOpen = rangeFlags and StreamServer.STARTUP_READER_OPEN != 0
        if (!firstFrame) {
            if (receivedBytes > startupReceivedBytes) startupLastDataMs = now
            startupCheckingDownload = startupCheckingDownload || readerOpen || videoTransferStarted.get()
            startupReceivingData = startupLastDataMs?.let { now - it < 3_000L } == true
            startupBufferedMs = bufferedMs
            startupReceivedBytes = receivedBytes
        }
        val stalledRangeConfirmation = StartupWatchdog.stalledRangeAllowsHandoff(rangeFlags, bufferedMs)
        val confirmAlternative = sourceHandoffEnabled &&
            (stalledRangeConfirmation || (receivedBytes == 0L && bufferedMs == 0L))
        val verifiedAlternative = !confirmAlternative && rangeFlags and 2 != 0 && payloadPreviewIndex(now) != null
        if (now - lastHeartbeat >= 5_000) {
            lastHeartbeat = now
            recordProgress()
            val requestedRange = if (!firstFrame) candidates.getOrNull(cursor)?.let {
                StreamServer.startupRangeDiagnostics(it, selection?.episodeId)
            } else null
            diagnostics?.event("startup_sample", attempt, candidates.getOrNull(cursor), mapOf("state" to current.playbackState,
                "is_playing" to current.isPlaying, "position_ms" to current.currentPosition,
                "buffered_ms" to current.totalBufferedDuration, "polish_ready" to plReady,
                "user_paused" to userPaused, "visible" to activityVisible, "stable_ms" to stableMs,
                "video_transfer_observed" to videoTransferStarted.get(), "received_video_bytes" to videoBytes.get(),
                "first_player_payload_active_ms" to watchdog.firstPayloadMs,
                "video_reader_open" to readerOpen,
                "requested_range" to requestedRange,
                "range_progress_flags" to rangeFlags, "verified_alternative" to verifiedAlternative,
                "stalled_range_empty_buffer" to stalledRangeConfirmation,
                "no_progress_limit_ms" to watchdog.profile.sourceLimitMs,
                "progress_limit_ms" to watchdog.profile.progressLimitMs))
        }
        val active = activityVisible && !userPaused && current.playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE &&
            (current.playWhenReady || subtitleStartupPending || loadJob?.isActive == true || (pauseAfterLoad && !firstFrame))
        val reason = watchdog.tick(now, active,
            videoPrepared, watchable,
            receivedBytes,
            bufferedMs,
            rangeFlags = rangeFlags, verifiedAlternative = verifiedAlternative,
            polishReady = plReady || captionsDisabled || !polishRequired)
        if (reason == "polish_path_timeout" && selection?.version == "Napisy PL") {
            diagnostics?.event("subtitles_pending", attempt, candidates.getOrNull(cursor),
                mapOf("polish_wait_ms" to watchdog.polishWaitMs))
            releaseSubtitleStartup()
            if (!subtitleSearchFinished) captionMessage = "Film gra. Nadal szukam polskich napisów."
        } else if (reason == "no_download_progress") {
            val verified = payloadPreviewIndex(SystemClock.elapsedRealtime())
            if (verified != null) failAttempt(reason, confirmedSource = candidates[verified].identity)
        } else if (reason != null) {
            failAttempt(reason)
        } else if (active && !videoPrepared && !firstFrame) {
            maybeConfirmHandoff(now, bufferedMs, stalledRangeConfirmation)
        }
    }

    private fun recordFirstMinuteState(state: String) {
        val start = firstMinuteAt ?: return
        if (firstMinuteComplete) return
        val elapsed = SystemClock.elapsedRealtime() - start
        firstMinuteComplete = elapsed >= 60_000L
        if (state != firstMinuteState || firstMinuteComplete) {
            firstMinuteState = state
            diagnostics?.event("first_minute_state", attempt, candidates.getOrNull(cursor),
                mapOf("state" to state, "since_frame_ms" to elapsed))
        }
    }

    private fun maybeConfirmHandoff(now: Long, bufferedMs: Long, stalledRange: Boolean) {
        if (!sourceHandoffEnabled || attemptFinished || sourceHandoffJob?.isActive == true ||
            handoffRounds >= SharedSourcePolicy.confirmedHandoffRounds ||
            watchdog.attemptMs < SharedSourcePolicy.confirmedHandoffEarliestMs ||
            (videoBytes.get() > 0 && !stalledRange) || bufferedMs > 0L) return
        val primary = candidates.getOrNull(cursor) ?: return
        val profile = watchdog.profile
        val limit = if (stalledRange) profile.progressLimitMs ?: profile.sourceLimitMs else profile.sourceLimitMs
        val remaining = limit - watchdog.attemptMs
        if (remaining <= 0L) return
        val maxAge = if (sourceRefreshEnabled) SharedSourcePolicy.handoffPreviewMaxAgeMs else SharedSourcePolicy.previewMaxAgeMs
        val backups = probeBackups(primary).asSequence()
            .mapNotNull { backup ->
                val checkedAt = payloadPreviewTimes[backup.identity] ?: return@mapNotNull null
                val age = (now - checkedAt).coerceAtLeast(0L)
                (backup to age).takeIf { age < maxAge }
            }.sortedWith(compareBy<Pair<PlaybackCandidate, Long>> { it.second >= SharedSourcePolicy.previewMaxAgeMs }
                .thenBy { it.first.quality != primary.quality })
            .distinctBy { it.first.hash.lowercase(java.util.Locale.ROOT) }.take(3).toList()
        if (backups.isEmpty()) return
        handoffRounds++
        val requestGeneration = generation
        val requestAttempt = attempt
        val stallMs = profile.stallMs
        diagnostics?.event("source_handoff_started", attempt, primary, mapOf("candidates" to backups.size,
            "confirm_at_zero_payload" to true, "primary_stalled_range" to stalledRange))
        sourceHandoffJob = lifecycleScope.launch {
            val result = StreamServer.confirmHandoffs(primary, backups, remaining, selection?.episodeId,
                sourceRefreshEnabled, stallMs) ?: return@launch
            if (generation != requestGeneration || attempt != requestAttempt || attemptFinished ||
                terminal || released || videoPrepared || firstFrame || userPaused || !activityVisible) return@launch
            val checks = result.getJSONArray("attempts")
            val winner = result.optString("winner").takeUnless { result.isNull("winner") || it.isBlank() }
            diagnostics?.event("source_handoff_finished", attempt, primary, mapOf("winner" to winner, "checks" to checks))
            for (index in 0 until checks.length()) {
                val check = checks.getJSONObject(index)
                val outcome = check.getString("outcome")
                if (outcome == "unavailable" || outcome == "timed_out") {
                    payloadPreviewTimes.remove(check.getString("id"))
                    readyPreviewIds.remove(check.getString("id"))
                }
            }
            val currentBufferedMs = player?.totalBufferedDuration ?: 0L
            val stillStalled = StartupWatchdog.stalledRangeAllowsHandoff(
                StreamServer.startupRangeFlags(primary, selection?.episodeId, stallMs), currentBufferedMs)
            if (winner != null && (videoBytes.get() == 0L || stillStalled) && currentBufferedMs == 0L &&
                candidates.asSequence().drop(cursor + 1).any { it.identity == winner }) {
                failAttempt("confirmed_source_handoff", confirmedSource = winner)
            }
        }
    }

    private fun rejectShortMovie(current: Player): Boolean {
        val metadata = selection?.takeIf { it.mediaType == "movie" } ?: return false
        val source = candidates.getOrNull(cursor) ?: return false
        if (attemptFinished || terminal || activeMediaId.isEmpty() ||
            current.currentMediaItem?.mediaId != activeMediaId ||
            !isMateriallyShortMovie(metadata.expectedMovieDurationMs, current.duration)
        ) return false
        diagnostics?.event("movie_duration_mismatch", attempt, source, mapOf(
            "expected_ms" to metadata.expectedMovieDurationMs, "duration_ms" to current.duration))
        failAttempt("movie_duration_mismatch")
        return true
    }

    private fun failAttempt(initialReason: String, knownStorage: StreamServer.StorageFailure? = null,
        confirmedSource: String? = null) {
        if (terminal || attemptFinished) return
        val decisionAt = SystemClock.elapsedRealtime()
        val candidate = candidates.getOrNull(cursor)
        val manualSkip = initialReason == "user_skip" || initialReason == SourceHistory.USER_REJECTED
        val storage = if (manualSkip) null
            else knownStorage ?: candidate?.let(StreamServer::storageFailure)
        val network = getSystemService(android.net.ConnectivityManager::class.java)
        val reason = when {
            manualSkip -> initialReason
            storage != null || initialReason == "storage_full" -> "storage_full"
            network.activeNetwork == null -> "offline"
            else -> initialReason
        }
        val details = mapOf("reason" to reason, "available_bytes" to storage?.available, "required_bytes" to storage?.required)
        val stoppingAt = SystemClock.elapsedRealtime()
        val current = player
        val position = if (reason == SourceHistory.USER_REJECTED) {
            restartAfterRejection = true
            resumePosition = 0L
            progressReady = false
            0L
        } else if (reason == "movie_duration_mismatch") resumePosition
        else maxOf(resumePosition, current?.currentPosition ?: 0)
        attemptFinished = true
        cancelSourceProbes()
        activeMediaId = ""
        internalChange = true
        current?.stop()
        current?.clearMediaItems()
        internalChange = false
        loadJob?.cancel()
        val stoppedAt = SystemClock.elapsedRealtime()
        val bytes = videoBytes.get()
        val assessment = SharedSourcePolicy.assessAttempt(reason,
            observedZero = bytes == 0L && startupCheckingDownload,
            usefulPayload = firstFrame || bytes >= SharedSourcePolicy.payloadProgressBytes ||
                startupBufferedMs >= SharedSourcePolicy.bufferProgressMs)
        diagnostics?.event("attempt_end", attempt, candidate, details + attemptDataFields() + mapOf("watchable" to watchable,
            "attempt_category" to assessment.category, "active_attempt_ms" to watchdog.attemptMs, "active_preparation_ms" to watchdog.totalMs))
        val historyAt = SystemClock.elapsedRealtime()
        if (reason == SourceHistory.USER_REJECTED || assessment.cooldownMs > 0) {
            selection?.let { metadata -> candidate?.let {
                // This small atomic record must survive a close immediately after failover.
                val configuration = SourceHistory.configuration(metadata)
                if (reason == SourceHistory.USER_REJECTED) {
                    if (!history.reject(configuration, it)) {
                        Toast.makeText(this, "Nie udało się zapisać odrzucenia na stałe.", Toast.LENGTH_LONG).show()
                    }
                } else {
                    history.measuredFailure(configuration, it.identity, reason, assessment)
                }
            } }
        }
        val historyEndedAt = SystemClock.elapsedRealtime()
        if (reason == "movie_duration_mismatch" && candidate != null) {
            val rejectedFile = candidate.hash to candidate.fileIndex
            durationRejectedFiles += rejectedFile
            candidates = candidates.take(cursor + 1) + candidates.drop(cursor + 1)
                .filterNot { (it.hash to it.fileIndex) == rejectedFile }
            urls = candidates.map { it.localUrl(selection?.episodeId) }
        }
        if (manualSkip && candidate != null) {
            if (reason == "user_skip") skippedReleaseHashes.add(candidate.hash)
            if (startupRetryCandidate?.hash == candidate.hash) startupRetryCandidate = null
            candidates = candidates.take(cursor + 1) + candidates.drop(cursor + 1).filterNot { it.hash == candidate.hash }
            urls = candidates.map { it.localUrl(selection?.episodeId) }
        }
        if (!firstFrame && assessment.category == "payload_observed" && startupRetryCandidate == null) {
            startupRetryCandidate = candidate
        }
        if (reason == "video_start_timeout" && cursor + 1 == urls.size && !startupRetryUsed) {
            startupRetryCandidate?.let { retry ->
                startupRetryUsed = true
                candidates = candidates + retry
                urls = urls + retry.localUrl(selection?.episodeId)
                diagnostics?.event("startup_payload_retry", attempt, retry, mapOf("retry_attempt" to attempt + 1))
            }
        }
        if (reason !in setOf("offline", "storage_full", "polish_path_timeout") && cursor + 1 < urls.size) {
            val sameQuality = sameQualityAlternatives()
            val eligible = sameQuality.ifEmpty { (cursor + 1 until candidates.size).toList() }
            val promoted = confirmedSource?.let { id ->
                (cursor + 1 until candidates.size).firstOrNull { candidates[it].identity == id }
            } ?: payloadPreviewIndex(SystemClock.elapsedRealtime()) ?: eligible.firstOrNull {
                candidates[it].identity in readyPreviewIds
            } ?: sameQuality.firstOrNull()
            if (promoted != null && promoted != cursor + 1) {
                diagnostics?.event("source_preview_promotion", attempt, candidates[promoted])
                candidates = candidates.toMutableList().apply { add(cursor + 1, removeAt(promoted)) }
                urls = candidates.map { it.localUrl(selection?.episodeId) }
            }
            diagnostics?.event("failover_timing", attempt, candidate, mapOf("reason" to reason,
                "eligibility_ms" to stoppingAt - decisionAt, "stop_ms" to stoppedAt - stoppingAt,
                "history_ms" to historyEndedAt - historyAt, "ranking_ms" to SystemClock.elapsedRealtime() - historyEndedAt,
                "decision_to_next_ms" to SystemClock.elapsedRealtime() - decisionAt,
                "next_selection_id" to candidates.getOrNull(cursor + 1)?.identity))
            cursor++
            subtitleStartupPending = selection?.version == "Napisy PL" && !captionsDisabled
            load(cursor, position)
            return
        }
        terminal = true
        subtitleJob?.cancel()
        val metadata = selection
        if (!watchable && !manualSkip && metadata != null &&
            reason !in setOf("offline", "storage_full", "polish_path_timeout")) {
            diagnostics?.event("source_queue_exhausted", attempt, candidate, details)
            streamSession?.let { StreamServer.endPlayback(this, it, diagnostics) }
            streamSession = null
            continueSourceSearch(metadata, position)
            return
        }
        status = "Przygotowanie przerwane"
        startupProblem = when (reason) {
            "offline" -> "Brak połączenia z internetem."
            "storage_full" -> storage?.message ?: "Za mało wolnego miejsca na przygotowanie filmu."
            "quality_range_empty" -> "Brak źródeł w tym zakresie dla wybranej wersji."
            SourceHistory.USER_REJECTED -> "Źródło odrzucone. Brak innych dostępnych źródeł dla tego tytułu lub odcinka."
            "user_skip" -> "Źródło pominięte. Brak innych dostępnych źródeł w tej próbie."
            "polish_path_timeout" -> "Nie udało się przygotować wybranej polskiej ścieżki dźwiękowej."
            "original_audio_unavailable" -> "Dostępne źródła nie zawierają rozpoznanej oryginalnej ścieżki dźwiękowej."
            else -> "Dostępne źródła nie uruchomiły filmu w wyznaczonym czasie."
        }
        diagnostics?.event("session_failed", attempt, candidate, details)
        streamSession?.let { StreamServer.endPlayback(this, it, diagnostics) }
        streamSession = null
        PlaybackService.stop(this)
    }

    private fun continueSourceSearch(metadata: PlaybackSelection, position: Long) {
        val requestGeneration = generation
        val configuration = SourceHistory.configuration(metadata)
        val title = mediaTitle
        val rejected = { candidate: PlaybackCandidate ->
            candidate.hash in skippedReleaseHashes || (candidate.hash to candidate.fileIndex) in durationRejectedFiles ||
                history.releaseRejected(configuration, candidate.hash)
        }
        searchedSources.addAll(candidates.map { it.hash to it.fileIndex })
        searchingForSources = true
        status = "Nadal szukam źródła…"
        sourceRefreshJob = lifecycleScope.launch {
            while (generation == requestGeneration && !released) {
                delay(10_000)
                val clickedAt = SystemClock.elapsedRealtime()
                try {
                    val choices = Sources.discoverAsync(metadata.mediaId, metadata.mediaType, metadata.children, forceRefresh = true)
                    val refreshed = Sources.playbackCandidates(choices, metadata.qualityPolicy, metadata.version)
                        .filter { (metadata.provider == Sources.AUTO_PROVIDER || metadata.provider == it.provider) && !rejected(it) }
                    val fresh = refreshed.filterNot { (it.hash to it.fileIndex) in searchedSources }
                    val nextCandidates = fresh.ifEmpty {
                        if (refreshed.isNotEmpty()) searchedSources.clear()
                        refreshed
                    }
                    val first = nextCandidates.firstOrNull() ?: continue
                    val next = metadata.copy(candidates = nextCandidates, sessionId = java.util.UUID.randomUUID().toString(),
                        clickedAt = clickedAt, sourceLookupMs = SystemClock.elapsedRealtime() - clickedAt)
                    val request = withContext(Dispatchers.IO) {
                        next.addTo(this@PlayerActivity, Intent(this@PlayerActivity, PlayerActivity::class.java)
                            .putExtra(EXTRA_URL, first.localUrl(next.episodeId)).putExtra(EXTRA_TITLE, title))
                    }
                    if (generation != requestGeneration || released) return@launch
                    sourceRefreshJob = null
                    setIntent(request)
                    openMedia(request, fromBeginning = restartAfterRejection, keepSkipped = true, resumeOverride = position)
                    return@launch
                } catch (cancelled: kotlinx.coroutines.CancellationException) {
                    throw cancelled
                } catch (_: Exception) {
                    // Await the next refresh when the providers do not respond.
                }
            }
        }
    }

    private fun sameQualityAlternatives(): List<Int> {
        if (watchdog.profile.progressLimitMs == null) return emptyList()
        val quality = candidates.getOrNull(cursor)?.quality ?: return emptyList()
        return (cursor + 1 until candidates.size).filter { candidates[it].quality == quality }
    }

    private fun payloadPreviewIndex(now: Long): Int? {
        val remaining = cursor + 1 until candidates.size
        val sameQuality = sameQualityAlternatives()
        return (sameQuality + remaining.filterNot { it in sameQuality }).firstOrNull {
            payloadPreviewTimes[candidates[it].identity]?.let { checked ->
                now - checked < SharedSourcePolicy.previewMaxAgeMs
            } == true
        }
    }

    private fun probeBackups(primary: PlaybackCandidate): List<PlaybackCandidate> =
        candidates.drop(cursor + 1).filterNot { it.hash.equals(primary.hash, ignoreCase = true) }
            .sortedBy { it.quality != primary.quality }

    private fun cancelSourceProbes() {
        sourcePreviewJob?.cancel()
        sourceHandoffJob?.cancel()
    }

    private fun startSourcePreviews(requestAttempt: Int) {
        if (videoPrepared || terminal) return
        seasonProbeJob?.cancel()
        val metadata = selection ?: return
        if (metadata.provider != Sources.AUTO_PROVIDER ||
            (metadata.qualityPolicy != Sources.AUTO && Sources.qualityRange(metadata.qualityPolicy) == null &&
                watchdog.profile.progressLimitMs == null)) return
        val primary = candidates.getOrNull(cursor) ?: return
        val backups = probeBackups(primary)
        val alternatives = backups.asSequence().filter { it.quality == primary.quality && it.hash !in previewedHashes }
            .distinctBy { it.hash.lowercase(java.util.Locale.ROOT) }.take(SharedSourcePolicy.adaptivePreviewLimit)
            .map { it to true }.toList()
        if (backups.isEmpty()) return
        val now = SystemClock.elapsedRealtime()
        val freshForMs = backups.mapNotNull { payloadPreviewTimes[it.identity] }
            .maxOrNull()?.let { (SharedSourcePolicy.previewMaxAgeMs - (now - it)).coerceAtLeast(0L) } ?: 0L
        val requestGeneration = generation
        sourcePreviewJob = lifecycleScope.launch {
            val publish: (StreamServer.PreviewResult) -> Boolean = publish@{ result ->
                if (generation != requestGeneration || attempt != requestAttempt || attemptFinished ||
                    videoPrepared || terminal || released) return@publish false
                previewedHashes += result.hash
                if (result.ready) readyPreviewIds += result.id else readyPreviewIds -= result.id
                if (result.payloadReady) payloadPreviewTimes[result.id] = SystemClock.elapsedRealtime() - result.ageMs
                diagnostics?.event("source_previews", requestAttempt, fields = mapOf(
                    "count" to 1, "ready" to if (result.ready) 1 else 0,
                    "preview_source_id" to result.id,
                    "ready_source_ids" to org.json.JSONArray(listOfNotNull(result.id.takeIf { result.ready })),
                    "payload_ready_source_ids" to org.json.JSONArray(listOfNotNull(result.id.takeIf { result.payloadReady })),
                    "supplemental" to result.supplemental
                ))
                true
            }
            if (alternatives.isNotEmpty()) {
                StreamServer.previewSources(primary.takeIf { sourceRefillDeferralEnabled }, alternatives,
                    metadata.episodeId, freshForMs, publish = publish)
            }
            delay((8_000L - (SystemClock.elapsedRealtime() - now)).coerceAtLeast(0))
            if (generation != requestGeneration || attempt != requestAttempt || attemptFinished ||
                videoPrepared || terminal || released || !sourceRefillDeferralEnabled || userPaused ||
                videoBytes.get() > 0 || payloadPreviewIndex(SystemClock.elapsedRealtime()) != null ||
                StreamServer.startupRangeFlags(primary, metadata.episodeId, watchdog.profile.stallMs) != 0) return@launch
            val rescue = backups.filter {
                it.hash !in previewedHashes || (it.hash !in rescueRetriedHashes &&
                    it.identity in readyPreviewIds && it.identity !in payloadPreviewTimes)
            }.distinctBy { it.hash }.take(12)
            if (rescue.isNotEmpty()) {
                rescueRetriedHashes += rescue.filter { it.hash in previewedHashes }.map { it.hash }
                diagnostics?.event("source_preview_rescue", requestAttempt, primary,
                    mapOf("candidate_count" to rescue.size))
                StreamServer.previewSources(primary, rescue.map { it to true }, metadata.episodeId, 0,
                    rescue = true, publish = publish)
            }
        }
    }

    private fun retryPlayback() {
        intent.putExtra("playback-session", java.util.UUID.randomUUID().toString())
            .putExtra("playback-clicked-at", SystemClock.elapsedRealtime())
        openMedia(intent, fromBeginning = restartAfterRejection, keepSkipped = true)
    }

    private fun endDiagnostics(reason: String) {
        diagnostics?.let { trace ->
            if (!attemptFinished && attempt > 0) trace.event("attempt_end", attempt, candidates.getOrNull(cursor),
                attemptDataFields() + mapOf("reason" to reason, "attempt_category" to "neutral", "watchable" to watchable, "confirmed" to confirmed))
            trace.event("session_end", attempt, fields = mapOf("reason" to reason,
                "outcome" to when {
                    terminal -> "failed"
                    watchable -> "success"
                    firstFrame && watchdog.polishWaitExpired && selection?.version == "Napisy PL" -> "video_only"
                    else -> "cancelled"
                }))
        }
        diagnostics = null
    }

    private fun attemptDataFields(): Map<String, Any?> = mapOf(
        "first_video_data_ms" to firstVideoDataAt.get().takeIf { attemptStartedAt > 0 && it >= attemptStartedAt }?.minus(attemptStartedAt),
        "last_video_data_age_ms" to lastVideoDataAt.get().takeIf { attemptStartedAt > 0 && it >= attemptStartedAt }?.let {
            SystemClock.elapsedRealtime() - it
        },
    )

    private fun setVideoSource(media: MediaItem, position: Long, play: Boolean) {
        val current = player ?: return
        revision++
        activeMediaId = "$generation:$attempt:$revision"
        startupPosition = position
        firstFrame = false
        val identified = media.buildUpon().setMediaId(activeMediaId).build()
        val sourceId = activeMediaId
        val transfer = object : TransferListener {
            override fun onTransferInitializing(source: DataSource, dataSpec: DataSpec, isNetwork: Boolean) { }
            override fun onTransferStart(source: DataSource, dataSpec: DataSpec, isNetwork: Boolean) {
                if (isNetwork && activeMediaId == sourceId) videoTransferStarted.set(true)
            }
            override fun onBytesTransferred(source: DataSource, dataSpec: DataSpec, isNetwork: Boolean, bytesTransferred: Int) {
                if (isNetwork && activeMediaId == sourceId && bytesTransferred > 0) {
                    val now = SystemClock.elapsedRealtime()
                    firstVideoDataAt.compareAndSet(0, now)
                    lastVideoDataAt.set(now)
                    videoBytes.addAndGet(bytesTransferred.toLong())
                }
            }
            override fun onTransferEnd(source: DataSource, dataSpec: DataSpec, isNetwork: Boolean) { }
        }
        val httpData = DefaultHttpDataSource.Factory().setTransferListener(transfer)
        if (watchdog.profile.progressLimitMs != null && identified.localConfiguration?.uri?.host in setOf("127.0.0.1", "localhost")) {
            httpData.setReadTimeoutMs(watchdog.profile.sourceLimitMs.toInt())
        }
        val videoData = DefaultDataSource.Factory(this, httpData)
        val sources = mutableListOf<MediaSource>(DefaultMediaSourceFactory(videoData).createMediaSource(identified))
        val dataSource = DefaultDataSource.Factory(this)
        subtitleOptions.forEach { option ->
            val format = Format.Builder().setSampleMimeType(option.mimeType).setLanguage("pl")
                .setLabel(option.label).setId(option.id).setSelectionFlags(C.SELECTION_FLAG_DEFAULT).build()
            val extractors = ExtractorsFactory {
                arrayOf(PolishSubtitleExtractor(format))
            }
            sources += ProgressiveMediaSource.Factory(dataSource, extractors)
                .createMediaSource(MediaItem.fromUri(option.uri))
        }
        attachedSubtitles = subtitleOptions
        internalChange = true
        current.setMediaSource(if (sources.size == 1) sources.first() else MergingMediaSource(*sources.toTypedArray()), position)
        current.prepare()
        current.playWhenReady = play && !subtitleStartupPending && !pauseAfterLoad
        internalChange = false
    }

    private fun releaseSubtitleStartup() {
        if (!subtitleStartupPending) return
        subtitleStartupPending = false
        diagnostics?.event("subtitle_gate_released", attempt, candidates.getOrNull(cursor), mapOf("caption_tracks" to captionTracks.size))
        if (userPaused || pauseAfterLoad) return
        internalChange = true
        if (activityVisible) player?.play() else resumeOnStart = true
        internalChange = false
    }

    private fun playStartupReadySound() {
        readySound?.release()
        readySound = null
        val sound = runCatching { MediaPlayer.create(this, R.raw.playback_ready) }.getOrNull() ?: return
        readySound = sound
        fun releaseSound() {
            if (readySound === sound) {
                readySound = null
                sound.release()
            }
        }
        sound.setOnCompletionListener { releaseSound() }
        sound.setOnErrorListener { _, _, _ ->
            releaseSound()
            true
        }
        runCatching { sound.start() }.onFailure { releaseSound() }
    }

    private fun applyPolishTracks() {
        val current = player ?: return
        if (attemptFinished || terminal) return
        val groups = current.currentTracks.groups
        if (groups.isEmpty() && current.playbackState != Player.STATE_READY) return
        val externalMode = selection?.version == "Napisy PL"
        val candidates = buildList {
            groups.filter { it.type == C.TRACK_TYPE_TEXT }.forEach { group ->
                for (index in 0 until group.length) {
                    val format = group.getTrackFormat(index)
                    if (group.isTrackSupported(index) && isPolishTrack(format.language, format.label)) {
                        val external = attachedSubtitles.any { it.id == format.id }
                        add(CaptionTrack(format.label?.takeIf(String::isNotBlank) ?: "Polskie · ścieżka ${size + 1}",
                            TrackSelectionOverride(group.mediaTrackGroup, index), external, group.isTrackSelected(index)))
                    }
                }
            }
        }
        captionTracks = candidates
        val voiceVersion = selection?.version
        val preferSpoken = voiceVersion in setOf("Lektor PL", "Dubbing PL") ||
            (selection?.children == true && voiceVersion != "Napisy PL")
        val audio = groups.filter { it.type == C.TRACK_TYPE_AUDIO }.flatMap { group ->
            (0 until group.length).filter { group.isTrackSupported(it) &&
                isPolishTrack(group.getTrackFormat(it).language, group.getTrackFormat(it).label) }.map { group to it }
        }.sortedByDescending { (group, index) ->
            val label = group.getTrackFormat(index).label.orEmpty().lowercase()
            when (voiceVersion) {
                "Lektor PL" -> label.contains("lektor") || label.contains("voiceover")
                "Dubbing PL" -> label.contains("dub")
                else -> true
            }
        }.firstOrNull()
        val wantText = !captionsDisabled && (captionsExplicitlyEnabled || !preferSpoken || audio == null)
        captionsWanted = wantText
        // Prefer the downloaded external PL track; if Media3 remaps ids after attach,
        // still select any recognized Polish text track instead of disabling captions.
        val chosen = candidates.firstOrNull { it.label == preferredCaption }
            ?: if (externalMode) {
                candidates.firstOrNull { it.external } ?: candidates.firstOrNull()
            } else {
                candidates.firstOrNull { !it.external } ?: candidates.firstOrNull()
            }
        // Napisy PL prefers English dialogue and accepts other audio when needed.
        val originalAudio = if (externalMode) originalAudio(groups) else null
        val originalAudioMissing = externalMode && originalAudio == null &&
            current.playbackState == Player.STATE_READY &&
            groups.any { it.type == C.TRACK_TYPE_AUDIO && it.isSupported }
        val requestedExternal = preferredCaption != null && subtitleOptions.any { it.label == preferredCaption } &&
            candidates.none { it.label == preferredCaption }
        val replaceDamaged = preferredCaption == null && chosen?.label?.endsWith(DAMAGED_SUBTITLE_SUFFIX) == true &&
            subtitleOptions.any { !it.label.endsWith(DAMAGED_SUBTITLE_SUFFIX) }
        if (wantText && (chosen == null || requestedExternal || replaceDamaged) && subtitleOptions.isNotEmpty() &&
            attachedSubtitles != subtitleOptions && current.playbackState == Player.STATE_READY) {
            // Wait for the video header before restarting with downloaded captions; otherwise
            // cancelling the first torrent request can interrupt initial metadata/buffering.
            captionLabel = "Napisy: włączam…"
            attachSubtitles()
            return
        }
        val parameters = current.trackSelectionParameters.buildUpon()
            .clearOverridesOfType(C.TRACK_TYPE_TEXT).clearOverridesOfType(C.TRACK_TYPE_AUDIO)
            .setPreferredTextLanguages("pl", "pol").setSelectUndeterminedTextLanguage(false)
            .setIgnoredTextSelectionFlags(C.SELECTION_FLAG_DEFAULT or C.SELECTION_FLAG_FORCED)
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, !wantText || chosen == null)
        if (wantText && chosen != null) parameters.setOverrideForType(chosen.override)
        if (preferSpoken) {
            parameters.setPreferredAudioLanguages("pl", "pol")
            if (audio != null) parameters.setOverrideForType(TrackSelectionOverride(audio.first.mediaTrackGroup, audio.second))
        } else {
            parameters.setPreferredAudioLanguages()
            if (originalAudio != null) parameters.setOverrideForType(originalAudio)
        }
        val updated = parameters.build()
        if (updated != current.trackSelectionParameters) current.trackSelectionParameters = updated
        when {
            !wantText -> { captionLabel = "Napisy: wyłączone"; captionMessage = null }
            chosen != null -> {
                captionLabel = if (chosen.selected) "Napisy: PL" else "Napisy: włączam…"
                if (chosen.selected && current.playbackState == Player.STATE_READY) releaseSubtitleStartup()
                captionMessage = when {
                    chosen.label == subtitleLiveRepair?.label ->
                        if (subtitleLiveRepair?.remaining == 0) "Uzupełniono brakujące znaki w napisach."
                        else "Uzupełniono część brakujących znaków w napisach."
                    chosen.label.endsWith(DAMAGED_SUBTITLE_SUFFIX) ->
                        "Włączono polskie napisy z uszkodzonymi znakami."
                    preferSpoken && audio == null ->
                        "Brak oznaczonej polskiej ścieżki dźwiękowej — włączono polskie napisy."
                    originalAudioMissing ->
                        "Nie rozpoznano oryginalnej ścieżki dźwiękowej — odtwarzam domyślną. Polskie napisy osobno."
                    else -> null
                }
            }
            !subtitleSearchFinished && selection != null -> {
                captionLabel = "Napisy: szukam…"
                if (originalAudioMissing) {
                    captionMessage = "Nie rozpoznano oryginalnej ścieżki dźwiękowej — odtwarzam domyślną. Szukam polskich napisów."
                }
                searchSubtitles()
            }
            wantText && subtitleOptions.isNotEmpty() && attachedSubtitles != subtitleOptions -> {
                // Captions are ready before the video header; keep waiting for STATE_READY to attach.
                captionLabel = "Napisy: włączam…"
                if (current.playbackState == Player.STATE_READY) attachSubtitles()
            }
            current.playbackState == Player.STATE_READY -> {
                val label = if (subtitleSearchError == null) "Napisy: brak PL" else "Napisy: ponów wyszukiwanie"
                val message = if (externalMode) {
                    buildString {
                        append(subtitleSearchError
                            ?: "Nie udało się pobrać polskich napisów. Możesz oglądać dalej i ponowić próbę w menu „Napisy”.")
                        if (originalAudioMissing) {
                            append(" Nie rozpoznano też oryginalnej ścieżki dźwiękowej.")
                        }
                    }
                } else {
                    subtitleSearchError ?: "Nie znaleziono polskich napisów. Otwórz menu „Napisy”, aby spróbować ponownie."
                }
                if (captionLabel != label) {
                    Toast.makeText(this, message, Toast.LENGTH_LONG).show()
                    if (externalMode) diagnostics?.event("subtitle_unavailable", attempt)
                }
                captionLabel = label
                captionMessage = message
                if (externalMode) releaseSubtitleStartup()
            }
        }
    }

    private fun originalAudio(groups: List<androidx.media3.common.Tracks.Group>): TrackSelectionOverride? {
        fun language(value: String?): String? {
            val raw = value?.trim()?.takeUnless { it.isEmpty() } ?: return null
            return androidx.media3.common.util.Util.normalizeLanguageCode(raw)
                ?.substringBefore('-')
                ?.takeUnless { it.isBlank() || it == "und" }
        }
        val original = language(selection?.originalLanguage)
        val tracks = groups.filter { it.type == C.TRACK_TYPE_AUDIO }.flatMap { group ->
            (0 until group.length).filter(group::isTrackSupported).map { group to it }
        }
        val scored = tracks.mapNotNull { (group, index) ->
            val format = group.getTrackFormat(index)
            val label = format.label.orEmpty()
            val code = language(format.language)
            if (format.roleFlags and (C.ROLE_FLAG_COMMENTARY or C.ROLE_FLAG_DESCRIBES_VIDEO) != 0 ||
                listOf("commentary", "komentarz", "audiodes", "audio description").any { label.contains(it, ignoreCase = true) }) {
                return@mapNotNull null
            }
            val dubbed = format.roleFlags and C.ROLE_FLAG_DUB != 0 || DUBBED_AUDIO.containsMatchIn(label)
            val english = code in setOf("en", "eng", "english") || ((code == null || code in setOf("unknown", "mul")) &&
                !label.contains("subtitl", ignoreCase = true) && !label.contains("napis", ignoreCase = true) &&
                ENGLISH_AUDIO.containsMatchIn(label))
            val priority = when {
                english -> if (dubbed) 5 else 6
                ORIGINAL_AUDIO.containsMatchIn(label) -> 4
                original != null && original == code && !dubbed -> 3
                isPolishTrack(format.language, format.label) -> 0
                !dubbed -> 2
                else -> 1
            }
            val selected = group.isTrackSelected(index) || format.selectionFlags and C.SELECTION_FLAG_DEFAULT != 0
            (priority * 2 + if (selected) 1 else 0) to TrackSelectionOverride(group.mediaTrackGroup, index)
        }
        return scored.maxByOrNull { it.first }?.second
    }

    private fun searchSubtitles(force: Boolean = false) {
        val metadata = selection
        if (metadata == null) {
            subtitleSearchFinished = true
            captionMessage = "Nie można wyszukać napisów bez identyfikatora filmu. Otwórz film z katalogu."
            return
        }
        if (subtitleJob?.isActive == true || (subtitleSearchFinished && !force)) return
        val requestGeneration = generation
        subtitleSearchFinished = false
        subtitleSearchError = null
        captionLabel = "Napisy: szukam…"
        captionMessage = null
        subtitleJob = lifecycleScope.launch(start = kotlinx.coroutines.CoroutineStart.LAZY) {
            val started = SystemClock.elapsedRealtime()
            diagnostics?.event("subtitle_search_start", attempt, fields = mapOf("force" to force))
            val result = Subtitles.search(this@PlayerActivity, metadata, force) { found ->
                if (generation == requestGeneration && !released) {
                    subtitleOptions = found.filter { it.id !in failedCaptions }
                    diagnostics?.event("subtitle_available", attempt, fields = mapOf("tracks" to subtitleOptions.size,
                        "providers" to org.json.JSONArray(subtitleOptions.map { it.label.substringBefore('·').trim() }),
                        "search_ms" to SystemClock.elapsedRealtime() - started))
                    applyPolishTracks()
                }
            }
            if (generation != requestGeneration || released) return@launch
            subtitleSearchFinished = true
            subtitleOptions = result.subtitles.filter { it.id !in failedCaptions }
            subtitleLiveRepair = result.repair
            result.repair?.let { repair ->
                diagnostics?.event("subtitle_repair", attempt, fields = mapOf(
                    "reference_fixes" to repair.referenceFixes, "context_fixes" to repair.contextFixes,
                    "remaining" to repair.remaining))
            }
            diagnostics?.event("subtitle_search_end", attempt, fields = mapOf("tracks" to subtitleOptions.size,
                "failed_providers" to org.json.JSONArray(result.failedProviders), "search_ms" to SystemClock.elapsedRealtime() - started))
            subtitleSearchError = if (result.subtitles.isEmpty() && result.failedProviders.isNotEmpty()) {
                "Część dostawców napisów nie odpowiedziała lub nie udostępniła pliku. Ponów wyszukiwanie w menu napisów."
            } else null
            applyPolishTracks()
            renderRepairedSubtitles()
        }
        subtitleJob?.start()
    }

    private fun attachSubtitles() {
        val current = player ?: return
        if (current.playbackState != Player.STATE_READY) return
        val media = current.currentMediaItem ?: return
        if (attachedSubtitles == subtitleOptions) return
        val position = current.currentPosition
        val shouldPlay = current.playWhenReady
        setVideoSource(media, position, shouldPlay)
    }

    private fun renderRepairedSubtitles() {
        val view = playerView ?: return
        val repair = subtitleLiveRepair ?: return
        val current = player ?: return
        // PlayerView consumes the same cue event. Draw the corrected text after its update,
        // while keeping ExoPlayer's current video source, buffer and subtitle timestamps.
        view.post {
            if (released || player !== current || playerView !== view || subtitleLiveRepair !== repair ||
                captionsDisabled || captionTracks.none { it.selected && it.label == repair.label }) return@post
            val cues = current.currentCues.cues.map { cue ->
                val raw = cue.text ?: return@map cue
                val corrected = repair.cues[raw.toString()] ?: return@map cue
                val styled = SpannableStringBuilder(raw)
                for (index in corrected.indices) {
                    if (raw[index] != corrected[index]) styled.replace(index, index + 1, corrected[index].toString())
                }
                cue.buildUpon().setText(styled).build()
            }
            view.subtitleView?.setCues(cues)
        }
    }

    override fun onStart() {
        super.onStart()
        activityVisible = true
        if (resumeOnStart && !subtitleStartupPending) {
            resumeOnStart = false
            player?.play()
        }
        updateKeepScreenOn()
        updatePipParams()
    }

    override fun onResume() {
        super.onResume()
        if (orientationTarget != null) orientationRelease?.enable()
        updateSystemBars()
    }

    override fun onPause() {
        recordProgress()
        orientationRelease?.disable()
        super.onPause()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        updateSystemBars()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) updateSystemBars()
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        // Android 12+ uses auto-enter for a smooth Home gesture transition.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S && wantsPip()) minimizePlayer()
    }

    override fun onPictureInPictureModeChanged(isInPictureInPictureMode: Boolean, newConfig: Configuration) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        inPip = isInPictureInPictureMode
        dismissUnlockControl()
        updatePipSession()
        if (inPip && orientationTarget != null) restoreSensorOrientation()
        playerView?.apply {
            useController = !inPip && !controlsLocked
            resizeMode = if (inPip) AspectRatioFrameLayout.RESIZE_MODE_FIT else this@PlayerActivity.resizeMode
            if (useController) showController() else hideController()
        }
        updateSystemBars()
        updateKeepScreenOn()
        updatePipParams()
    }

    override fun onStop() {
        recordProgress()
        activityVisible = false
        seasonProbeJob?.cancel()
        // PiP remains started while visible. A stopped window must not keep playing audio.
        resumeOnStart = player?.playWhenReady == true
        player?.pause()
        updateKeepScreenOn()
        super.onStop()
        if (isInPictureInPictureMode) finish()
    }

    private fun updateSystemBars() {
        if (isInPictureInPictureMode) return
        WindowCompat.getInsetsController(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            if (resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT) {
                show(WindowInsetsCompat.Type.systemBars())
            } else {
                hide(WindowInsetsCompat.Type.systemBars())
            }
        }
    }

    private fun updateKeepScreenOn() {
        val current = player
        val keepOn = activityVisible && current != null &&
            (current.playWhenReady || (subtitleStartupPending && !subtitleSearchFinished)) &&
            current.playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE &&
            (current.playbackState == Player.STATE_READY || current.playbackState == Player.STATE_BUFFERING)
        if (keepOn) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    }

    private fun cycleResizeMode() {
        resizeMode = when (resizeMode) {
            AspectRatioFrameLayout.RESIZE_MODE_ZOOM -> AspectRatioFrameLayout.RESIZE_MODE_FIT
            AspectRatioFrameLayout.RESIZE_MODE_FIT -> AspectRatioFrameLayout.RESIZE_MODE_FILL
            else -> AspectRatioFrameLayout.RESIZE_MODE_ZOOM
        }
        getSharedPreferences("pajdflix", MODE_PRIVATE).edit().putInt("player-resize-mode", resizeMode).apply()
        playerView?.showController()
    }

    private fun setPlayerLocked(locked: Boolean) {
        controlsLocked = locked
        playerView?.apply {
            gesturesEnabled = !locked && !inPip
            useController = !locked && !inPip
            if (locked) hideController() else showController()
        }
        if (locked) {
            seekFlashJob?.cancel()
            gestureMeterJob?.cancel()
            seekFlash = null
            brightnessMeter = null
            volumeMeter = null
            scrubHint = null
            brightnessOrigin = -1f
            volumeAccumulator = 0f
            scrubState.reset()
            doubleTapSeek.reset()
            revealUnlockControl()
        } else {
            dismissUnlockControl()
        }
    }

    private fun revealUnlockControl() {
        unlockVisible = true
        unlockHintJob?.cancel()
        unlockHintJob = lifecycleScope.launch {
            delay(2_800)
            unlockVisible = false
        }
    }

    private fun dismissUnlockControl() {
        unlockHintJob?.cancel()
        unlockVisible = false
    }

    private fun seekDoubleTap(forward: Boolean) {
        val current = player ?: return
        val now = SystemClock.elapsedRealtime()
        val (target, seconds) = doubleTapSeek.seek(forward, now, current.currentPosition, current.duration)
        current.seekTo(target)
        seekFlash = SeekFlash(forward, seconds)
        seekFlashJob?.cancel()
        seekFlashJob = lifecycleScope.launch {
            delay(900)
            seekFlash = null
        }
        playerView?.hideController()
    }

    private fun adjustBrightness(fraction: Float) {
        gestureMeterJob?.cancel()
        if (fraction == 0f) playerView?.hideController()
        val layout = window.attributes
        if (brightnessOrigin < 0f) {
            val current = layout.screenBrightness.takeIf { it >= 0f }
                ?: runCatching {
                    Settings.System.getInt(contentResolver, Settings.System.SCREEN_BRIGHTNESS) / 255f
                }.getOrDefault(0.5f)
            brightnessOrigin = current.coerceIn(0.01f, 1f)
        }
        val next = (brightnessOrigin + fraction * 1.15f).coerceIn(0.01f, 1f)
        brightnessOrigin = next
        layout.screenBrightness = next
        window.attributes = layout
        brightnessMeter = next
        volumeMeter = null
        scrubHint = null
    }

    private fun adjustVolume(fraction: Float) {
        gestureMeterJob?.cancel()
        if (fraction == 0f) playerView?.hideController()
        val max = audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(1)
        val currentLevel = audioManager.getStreamVolume(AudioManager.STREAM_MUSIC)
        volumeAccumulator += fraction * max * 1.4f
        val change = volumeAccumulator.toInt()
        if (change != 0) {
            val target = (currentLevel + change).coerceIn(0, max)
            audioManager.setStreamVolume(AudioManager.STREAM_MUSIC, target, 0)
            volumeAccumulator -= change
        }
        val level = audioManager.getStreamVolume(AudioManager.STREAM_MUSIC) / max.toFloat()
        volumeMeter = level
        brightnessMeter = null
        scrubHint = null
    }

    private fun scrubByFraction(fraction: Float) {
        gestureMeterJob?.cancel()
        val current = player ?: return
        val target = scrubState.drag(fraction, current.currentPosition, current.duration) ?: return
        scrubHint = formatClock(target) + " / " + formatClock(current.duration)
        brightnessMeter = null
        volumeMeter = null
    }

    private fun finishScrub() {
        val target = scrubState.finish() ?: return
        player?.seekTo(target)
    }

    private fun applySpeedBoost(active: Boolean) {
        val current = player ?: return
        if (active) {
            if (!speedBoost) normalSpeed = current.playbackParameters.speed
            current.setPlaybackSpeed(2f)
            speedBoost = true
            playerView?.hideController()
        } else if (speedBoost) {
            current.setPlaybackSpeed(normalSpeed)
            speedBoost = false
        }
    }

    private fun formatClock(ms: Long): String {
        val total = (ms / 1000L).coerceAtLeast(0)
        val hours = total / 3600
        val minutes = (total % 3600) / 60
        val seconds = total % 60
        return if (hours > 0) "%d:%02d:%02d".format(hours, minutes, seconds)
        else "%d:%02d".format(minutes, seconds)
    }

    private fun updateSkipAndNext() {
        val current = player
        if (current == null || released || inPip) {
            skipLabel = null
            activeSkip = null
            nextEpisodeLabel = null
            return
        }
        maybeFetchIntroSegments(current.duration)
        val position = current.currentPosition
        val segment = TheIntroDb.active(position, introSegments)
        activeSkip = segment
        skipLabel = segment?.label()
        val episodes = portraitDetails.title?.episodes.orEmpty()
        val index = episodes.indexOfFirst { it.id == selection?.mediaId }
        val next = episodes.getOrNull(index + 1)
        nextEpisodeTarget = next
        val ended = current.playbackState == Player.STATE_ENDED
        val credits = introSegments.firstOrNull { it.type == "credits" || it.type == "outro" }
        // Od kilku sekund przed napisami końcowymi aż do końca odcinka.
        val fromCredits = credits != null && position >= (credits.startMs - NEXT_EPISODE_LEAD_MS)
        val nearEndFallback = credits == null && current.duration > 0 &&
            position >= (current.duration - NEXT_EPISODE_FALLBACK_MS).coerceAtLeast(0L)
        nextEpisodeLabel = when {
            next == null -> null
            ended || fromCredits || nearEndFallback -> "Następny odcinek"
            else -> null
        }
    }

    private fun maybeFetchIntroSegments(durationMs: Long) {
        val metadata = selection ?: return
        if (durationMs <= 0 || introFetchedFor == metadata.mediaId || introJob?.isActive == true) return
        if (SystemClock.elapsedRealtime() < introRetryAt) return
        val requestGeneration = generation
        val mediaKey = metadata.mediaId
        val seasonEpisode = mediaKey.substringAfter(':', "").split(':')
            .mapNotNull { it.toIntOrNull() }
            .takeIf { it.size == 2 }
        introJob = lifecycleScope.launch {
            val segments = withContext(Dispatchers.IO) {
                TheIntroDb.fetch(
                    mediaId = mediaKey,
                    season = seasonEpisode?.getOrNull(0),
                    episode = seasonEpisode?.getOrNull(1),
                    durationMs = durationMs,
                )
            }
            if (generation != requestGeneration || released || selection?.mediaId != mediaKey) return@launch
            if (segments == null) {
                introRetryAt = SystemClock.elapsedRealtime() + INTRO_RETRY_MS
                return@launch
            }
            introFetchedFor = mediaKey
            introRetryAt = 0L
            introSegments = segments
            updateSkipAndNext()
        }
    }

    private fun skipActiveSegment() {
        val segment = activeSkip ?: return
        player?.seekTo(segment.endMs)
        skipLabel = null
        activeSkip = null
    }

    private fun playNextEpisode() {
        val series = portraitDetails.title ?: return
        val episode = nextEpisodeTarget ?: return
        openEpisode(series, episode)
    }

    private fun toggleFullscreen() {
        val toLandscape = resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT
        orientationTarget = if (toLandscape) Configuration.ORIENTATION_LANDSCAPE else Configuration.ORIENTATION_PORTRAIT
        if (orientationRelease == null) {
            orientationRelease = object : OrientationEventListener(this) {
                override fun onOrientationChanged(orientation: Int) {
                    val physicalOrientation = when (orientation) {
                        in 60..120, in 240..300 -> Configuration.ORIENTATION_LANDSCAPE
                        in 0..25, in 335..359 -> Configuration.ORIENTATION_PORTRAIT
                        else -> return
                    }
                    if (physicalOrientation == orientationTarget) restoreSensorOrientation()
                }
            }
        }
        if (orientationRelease?.canDetectOrientation() == true) orientationRelease?.enable()
        requestedOrientation = if (toLandscape) ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            else ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
    }

    private fun restoreSensorOrientation() {
        orientationTarget = null
        orientationRelease?.disable()
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR
    }

    private fun wantsPip(): Boolean {
        val current = player ?: return false
        return activityVisible && !isFinishing &&
            (current.playWhenReady || (subtitleStartupPending && !subtitleSearchFinished)) && current.playerError == null &&
            (current.playbackState == Player.STATE_READY || current.playbackState == Player.STATE_BUFFERING)
    }

    private fun pipParams(): PictureInPictureParams {
        val current = player
        val size = current?.videoSize
        val ratio = if (size != null && size.width > 0 && size.height > 0) {
            // Leave a margin inside Android's 1:2.39 .. 2.39:1 limits after rounding.
            (size.width * size.pixelWidthHeightRatio / size.height).coerceIn(0.42f, 2.38f)
        } else 16f / 9f
        return PictureInPictureParams.Builder().apply {
            setAspectRatio(Rational((ratio * 10_000).toInt(), 10_000))
            val rect = Rect()
            if (playerView?.getGlobalVisibleRect(rect) == true && !rect.isEmpty) setSourceRectHint(rect)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) setAutoEnterEnabled(wantsPip())
        }.build()
    }

    private fun updatePipSession() {
        val session = pipSession ?: return
        val current = player
        if (!isInPictureInPictureMode || released || current?.currentMediaItem == null || current.playerError != null) {
            if (session.isActive) session.isActive = false
            return
        }
        // Keep pause available while buffering, but let the position stay still until playback starts.
        val playing = current.playWhenReady && current.playbackState != Player.STATE_ENDED
        val state = if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE)
                .setState(state, current.currentPosition, if (current.isPlaying) current.playbackParameters.speed else 0f)
                .build(),
        )
        if (!session.isActive) session.isActive = true
    }

    private fun updatePipParams() {
        if (supportsPip && !isFinishing && !isDestroyed) setPictureInPictureParams(pipParams())
    }

    private fun minimizePlayer(): Boolean {
        if (!supportsPip || isInPictureInPictureMode || isFinishing || player?.currentMediaItem == null || player?.playerError != null) return false
        val entered = enterPictureInPictureMode(pipParams())
        if (!entered) {
            Toast.makeText(this, "Zezwól na obraz w obrazie w ustawieniach aplikacji", Toast.LENGTH_LONG).show()
        }
        return entered
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        openMedia(intent)
    }

    override fun onDestroy() {
        pipSession?.release()
        pipSession = null
        releasePlayer()
        super.onDestroy()
    }

    private fun releasePlayer() {
        seasonProbeJob?.cancel()
        if (released) return
        readySound?.release()
        readySound = null
        recordProgress()
        val closingDiagnostics = diagnostics
        endDiagnostics("closed")
        selection?.let(Subtitles::unpin)
        released = true
        generation++
        subtitleJob?.cancel()
        loadJob?.cancel()
        portraitDetailsJob?.cancel()
        sourceRefreshJob?.cancel()
        episodeLookupJob?.cancel()
        introJob?.cancel()
        seekFlashJob?.cancel()
        gestureMeterJob?.cancel()
        dismissUnlockControl()
        orientationRelease?.disable()
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        playerView?.player = null
        playerView = null
        captionsButton = null
        fullscreenButton = null
        player?.release()
        player = null
        streamSession?.let { StreamServer.endPlayback(this, it, closingDiagnostics) }
        streamSession = null
        PlaybackService.stop(this)
    }

    companion object {
        private val historyScope = kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.SupervisorJob() + Dispatchers.IO)
        private val ENGLISH_AUDIO = Regex("\\b(?:english|eng)\\b", RegexOption.IGNORE_CASE)
        private val ORIGINAL_AUDIO = Regex(
            """(?:^|[^a-z0-9ąćęłńóśźż])(original|org|orig|eng|english|anglais|voa|ovo|omU)(?:$|[^a-z0-9ąćęłńóśźż])""",
            RegexOption.IGNORE_CASE,
        )
        private val DUBBED_AUDIO = Regex(
            """(?:^|[^a-z0-9ąćęłńóśźż])(dub|dubbing|dubbed|lektor|lektorem|voice[\s-]?over|narrat)(?:$|[^a-z0-9ąćęłńóśźż])""",
            RegexOption.IGNORE_CASE,
        )
        private const val NEXT_EPISODE_LEAD_MS = 8_000L
        private const val NEXT_EPISODE_FALLBACK_MS = 20_000L
        private const val INTRO_RETRY_MS = 15_000L
        const val EXTRA_URL = "url"
        const val EXTRA_URLS = "urls"
        const val EXTRA_TITLE = "title"

        fun allowed(url: String): Boolean {
            return url.startsWith("https://") ||
                url.startsWith("http://127.0.0.1:") ||
                url.startsWith("http://localhost:")
        }
    }
}
