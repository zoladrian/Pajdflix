use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow};
use playback_mpv::{
    EndReason, HdrMode, OmniphonyAudioSettings, PlaybackCommand, PlaybackController, PlaybackEvent,
    PlaybackRuntime, PlaybackState, PlayerConfig, PreviewConfig, PreviewRuntime, RenderContext,
    RenderOutcome, RenderSource, SpatialAudioMode, ThumbnailConfig, ThumbnailRuntime,
    ThumbnailSource,
};
use slint::{
    BorrowedOpenGLTextureBuilder, BorrowedOpenGLTextureOrigin, ComponentHandle, ModelRc,
    SharedString, VecModel, winit_030::WinitWindowAccessor,
};
use stremio_core::{
    models::{
        common::Loadable,
        player::{Player, Selected, VideoParams},
    },
    runtime::{
        Runtime, RuntimeAction,
        msg::{Action, ActionLoad, ActionPlayer, ActionStreamingServer, PlayOnDeviceArgs},
    },
    types::{
        addon::{ResourcePath, ResourceRequest},
        resource::{StreamSource, Subtitles},
        streaming_server::StatisticsRequest,
        streams::{AudioTrack, StreamItemState, StreamsBucket, StreamsItemKey, SubtitleTrack},
    },
};
use tokio_util::sync::CancellationToken;

use crate::{AppModel, AppModelField, MainWindow, NavigationController, NavigationIntent};
use crate::{
    EpisodeItem,
    models::{Fingerprint, SyncFingerprint},
};
use core_env::DesktopEnv;

const PLAYER_DEVICE: &str = "libmpv";

type SharedPlaybackState = Arc<RwLock<Arc<PlaybackState>>>;
type SharedShaderCoordinator = Arc<Mutex<crate::shaders::ShaderCoordinator>>;

fn dispatch_shader_update(
    controller: &PlaybackController,
    ui: &slint::Weak<MainWindow>,
    update: crate::shaders::ShaderUpdate,
) {
    if let Some(command) = update.command {
        tracing::info!(
            request_id = command.request_id,
            shader_count = command.paths.len(),
            "configuring MPV video shaders"
        );
        log_command(controller.send(PlaybackCommand::ConfigureVideoShaders {
            request_id: command.request_id,
            paths: command.paths,
        }));
    }

    let projection = update.projection;
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui.upgrade() {
            ui.set_player_active_shader_preset(projection.active_preset.index() as i32);
            ui.set_player_shader_preset_available(ModelRc::new(VecModel::from(
                projection.availability.to_vec(),
            )));
            ui.set_player_shader_status(SharedString::from(projection.status));
        }
    });
}

fn lock_shader_coordinator(
    coordinator: &SharedShaderCoordinator,
) -> std::sync::MutexGuard<'_, crate::shaders::ShaderCoordinator> {
    coordinator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct PlaybackEventInbox {
    queue: Mutex<VecDeque<PlaybackEvent>>,
    notify: tokio::sync::Notify,
    closed: AtomicBool,
}

#[cfg(test)]
mod tests {
    use super::{
        ExternalSubtitle, PlaybackEvent, PlaybackEventInbox, PlaybackState, PolishSubtitleSearch, SessionState,
        UNKNOWN_SUBTITLE_ORIGIN, addon_origin, subtitle_track_label,
    };
    use std::sync::Arc;

    fn state_at(time: f64) -> PlaybackEvent {
        let mut state = PlaybackState::default();
        state.time = time;
        PlaybackEvent::State(Arc::new(state))
    }

    #[tokio::test]
    async fn inbox_coalesces_adjacent_states_without_reordering_control_events() {
        let inbox = PlaybackEventInbox::default();
        inbox.push(state_at(1.0));
        inbox.push(state_at(2.0));
        inbox.push(PlaybackEvent::FileLoaded { load_token: 0, duration_seconds: None });
        inbox.push(state_at(3.0));

        match inbox.recv().await {
            Some(PlaybackEvent::State(state)) => assert_eq!(state.time, 2.0),
            event => panic!("expected latest coalesced state, got {event:?}"),
        }
        assert!(matches!(
            inbox.recv().await,
            Some(PlaybackEvent::FileLoaded { load_token: 0, .. })
        ));
        match inbox.recv().await {
            Some(PlaybackEvent::State(state)) => assert_eq!(state.time, 3.0),
            event => panic!("expected state after control event, got {event:?}"),
        }
    }

    #[tokio::test]
    async fn shutdown_drains_then_closes_the_inbox() {
        let inbox = PlaybackEventInbox::default();
        inbox.push(PlaybackEvent::Warning("before shutdown".to_owned()));
        inbox.push(PlaybackEvent::Shutdown);

        assert!(matches!(
            inbox.recv().await,
            Some(PlaybackEvent::Warning(_))
        ));
        assert!(matches!(inbox.recv().await, Some(PlaybackEvent::Shutdown)));
        assert!(inbox.recv().await.is_none());
    }

    fn external_subtitle(url: &str) -> ExternalSubtitle {
        ExternalSubtitle {
            url: url.to_owned(),
            title: Some(url.to_owned()),
            language: Some("eng".to_owned()),
            origin: "OpenSubtitles v3".to_owned(),
        }
    }

    fn subtitle_track(title: Option<&str>, language: Option<&str>) -> playback_mpv::SubtitleTrack {
        playback_mpv::SubtitleTrack {
            id: "1".to_owned(),
            title: title.map(ToOwned::to_owned),
            language: language.map(ToOwned::to_owned),
            codec: None,
            selected: false,
            external: true,
            source_url: None,
        }
    }

    #[test]
    fn a_url_label_falls_back_to_the_language_name() {
        assert_eq!(
            subtitle_track_label(&subtitle_track(
                Some("https://opensubtitles.example/abc.srt"),
                Some("eng"),
            )),
            "English"
        );
    }

    #[test]
    fn a_real_label_is_kept_verbatim() {
        assert_eq!(
            subtitle_track_label(&subtitle_track(Some("English (SDH)"), Some("eng"))),
            "English (SDH)"
        );
    }

    #[test]
    fn a_blank_label_falls_back_to_the_language_name() {
        assert_eq!(
            subtitle_track_label(&subtitle_track(Some("   "), Some("spa"))),
            "Spanish"
        );
    }

    #[test]
    fn an_unknown_addon_transport_gets_a_neutral_origin() {
        let addons = [(
            "https://opensubtitles.example/manifest.json".to_owned(),
            "OpenSubtitles v3".to_owned(),
        )];

        assert_eq!(
            addon_origin("https://opensubtitles.example/manifest.json", &addons),
            "OpenSubtitles v3"
        );
        assert_eq!(
            addon_origin("https://removed.example/manifest.json", &addons),
            UNKNOWN_SUBTITLE_ORIGIN
        );
    }

    #[test]
    fn subtitles_wait_for_the_media_and_are_only_added_once_per_load() {
        let mut session = SessionState::default();
        session.register_subtitles([
            external_subtitle("https://example.com/english.srt"),
            external_subtitle("https://example.com/english.srt"),
        ]);

        assert!(session.take_pending_subtitles().is_empty());
        assert_eq!(session.on_file_loaded().len(), 1);
        assert!(session.take_pending_subtitles().is_empty());
    }

    #[test]
    fn subtitles_are_added_again_after_a_same_source_recovery() {
        let mut session = SessionState::default();
        session.register_subtitles([external_subtitle("https://example.com/addon-subtitle.srt")]);

        assert_eq!(session.on_file_loaded().len(), 1);
        let previous_key = session.subtitle_load_key();
        session.begin_subtitle_reload();
        assert_ne!(session.subtitle_load_key(), previous_key);
        assert!(session.take_pending_subtitles().is_empty());
        assert_eq!(session.on_file_loaded().len(), 1);
    }

    #[test]
    fn damaged_subtitle_waits_for_other_providers_and_downloads() {
        let mut search = PolishSubtitleSearch {
            providers_pending: true,
            downloads_pending: 1,
            fallback: Some((
                external_subtitle("https://example.com/damaged.srt"),
                crate::subtitle_download::LocalSubtitle { url: "file:///damaged.srt".into(), replacements: 90 },
            )),
            ..PolishSubtitleSearch::default()
        };
        assert!(search.take_fallback().is_none());
        search.providers_pending = false;
        assert!(search.take_fallback().is_none());
        search.downloads_pending = 0;
        search.intact_found = true;
        assert!(search.take_fallback().is_none());
        search.intact_found = false;
        assert_eq!(search.take_fallback().unwrap().1.replacements, 90);
        assert!(search.take_fallback().is_none());
    }
}

impl PlaybackEventInbox {
    fn push(&self, event: PlaybackEvent) {
        let closes_inbox = matches!(&event, PlaybackEvent::Shutdown);
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(&event, PlaybackEvent::State(_))
            && matches!(queue.back(), Some(PlaybackEvent::State(_)))
        {
            if let Some(latest) = queue.back_mut() {
                *latest = event;
            }
        } else {
            queue.push_back(event);
        }
        drop(queue);

        if closes_inbox {
            self.closed.store(true, Ordering::Release);
            self.notify.notify_waiters();
        } else {
            self.notify.notify_one();
        }
    }

    async fn recv(&self) -> Option<PlaybackEvent> {
        loop {
            let notified = self.notify.notified();
            if let Some(event) = self
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front()
            {
                return Some(event);
            }
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            notified.await;
        }
    }
}

#[derive(Default)]
struct PlayerUiProjectionCache {
    previous: Option<Arc<PlaybackState>>,
}

#[derive(Default)]
struct UiStateScheduler {
    pending: AtomicBool,
    generation: AtomicU64,
    projection: Mutex<PlayerUiProjectionCache>,
}

#[derive(Clone, PartialEq)]
struct DiscordActivity {
    state: String,
    details: String,
    image: Option<String>,
    start_timestamp: Option<i64>,
    end_timestamp: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ExternalSubtitle {
    url: String,
    title: Option<String>,
    language: Option<String>,
    /// Name of the add-on that supplied this track, shown as the menu's second
    /// line the way stremio-web renders `t(track.origin)`.
    origin: String,
}

impl ExternalSubtitle {
    fn language_key(&self) -> String {
        crate::subtitle_policy::language_key(self.language.as_deref().unwrap_or(""))
    }

    fn from_resource(subtitle: &Subtitles, origin: &str) -> Self {
        let url = subtitle.url.to_string();
        let title = subtitle
            .label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| Some(url.clone()));
        let language = Some(subtitle.lang.trim())
            .filter(|language| !language.is_empty())
            .map(ToOwned::to_owned);
        Self {
            url,
            title,
            language,
            origin: origin.to_owned(),
        }
    }
}

/// URL to add-on name for every external subtitle handed to MPV. MPV only
/// reports `external-filename` back on the track, so this is the only way to
/// map a track to the add-on that supplied it.
static SUBTITLE_ORIGINS: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

fn subtitle_origins() -> &'static RwLock<HashMap<String, String>> {
    SUBTITLE_ORIGINS.get_or_init(Default::default)
}

/// Shown for subtitles carried on the stream itself rather than fetched from an
/// add-on's subtitles resource.
const STREAM_SUBTITLE_ORIGIN: &str = "Stream";
/// Fallback when an add-on's transport URL is no longer in the profile, e.g. it
/// was uninstalled while the player was open.
const UNKNOWN_SUBTITLE_ORIGIN: &str = "Addon";

fn addon_origin(base: &str, addon_names: &[(String, String)]) -> String {
    addon_names
        .iter()
        .find(|(transport_url, _)| transport_url == base)
        .map_or_else(
            || UNKNOWN_SUBTITLE_ORIGIN.to_owned(),
            |(_, name)| name.clone(),
        )
}

fn subtitle_origin(source_url: Option<&str>) -> Option<String> {
    let source_url = source_url?;
    subtitle_origins()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(source_url)
        .cloned()
}

/// Subtitle menu choice for mpv `sub-speed`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum SubtitleSpeedMode {
    /// Follow `subtitle_sync`: only a subtitle that overruns the video is sped up.
    #[default]
    Auto,
    /// Fixed speed chosen in the subtitle menu.
    Manual(f64),
}

impl SubtitleSpeedMode {
    /// Next entry when the menu button is pressed.
    fn next(self) -> Self {
        use crate::subtitle_sync::{NTSC_ON_PAL, PAL_ON_NTSC};
        match self {
            Self::Auto => Self::Manual(1.0),
            Self::Manual(speed) if (speed - 1.0).abs() < 1e-4 => Self::Manual(NTSC_ON_PAL),
            Self::Manual(speed) if (speed - NTSC_ON_PAL).abs() < 1e-4 => Self::Manual(PAL_ON_NTSC),
            Self::Manual(_) => Self::Auto,
        }
    }

    /// Text on the subtitle menu button.
    fn label(self, fit: crate::subtitle_sync::Fit) -> String {
        use crate::subtitle_sync::Fit;
        match (self, fit) {
            (Self::Auto, Fit::Speed(speed)) => {
                format!("Auto: {}", crate::subtitle_sync::speed_description(speed))
            }
            (Self::Auto, _) => "Auto".to_owned(),
            (Self::Manual(speed), _) => {
                let description = crate::subtitle_sync::speed_description(speed);
                let mut chars = description.chars();
                chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
            }
        }
    }
}

#[derive(Default)]
struct SessionState {
    startup_trace: Option<crate::startup_diagnostics::StartupTrace>,
    pending_startup_comparison: Option<(stremio_core::models::player::Selected, StartupComparison)>,
    pending_startup_wait: Option<Selected>,
    skipped_releases: Vec<Selected>,
    startup_retry_candidate: Option<String>,
    startup_retry_used: bool,
    startup_user_paused: bool,
    startup_ready_pending: bool,
    startup_timeout_reported: bool,
    startup_http_capture: Option<stream_server::startup_ranges::PlaybackHttpCapture>,
    resume_after_retry: bool,
    url: Option<String>,
    source_file_hash: Option<String>,
    source_file_index: Option<usize>,
    source_episode_id: Option<String>,
    source_episode_date: Option<u32>,
    source_episode_runtime: Option<String>,
    rejected_episode_load: Option<u64>,
    source_file_selection: Option<String>,
    source_file_approval: Option<stream_server::source_file_review::SourceApproval>,
    watched_play_noted: bool,
    subtitle_catalog: Vec<ExternalSubtitle>,
    loaded_subtitle_urls: HashSet<String>,
    subtitle_epoch: u64,
    playback_end: stream_ranking::playback_policy::PlaybackEnd,
    loaded_video_id: String,
    polish_subtitle_search: PolishSubtitleSearch,
    media_loaded: bool,
    manual_subtitle_selection: bool,
    manual_audio_selection: bool,
    last_children_audio_choice: Option<Option<String>>,
    original_audio_language: Option<String>,
    last_auto_subtitle_choice: Option<(Option<String>, Option<String>)>,
    /// mpv `sub-speed` sent for this load; `None` = not sent yet (always send once).
    subtitle_speed_applied: Option<f64>,
    /// Subtitle menu choice; `Auto` follows `subtitle_sync`.
    subtitle_speed_mode: SubtitleSpeedMode,
    /// Track whose automatic speed correction was already announced.
    subtitle_speed_announced: Option<String>,
    /// Last text pushed to the subtitle menu's speed button.
    subtitle_speed_label: Option<String>,
    /// Cue timings of external subtitles already handed to mpv (language, timing),
    /// so the same subtitle from two add-ons is listed once.
    added_subtitle_timings: Vec<(String, crate::subtitle_sync::Timing)>,
    last_time: u64,
    last_time_dispatch: Option<Instant>,
    last_paused: Option<bool>,
    last_video_params: Option<VideoParams>,
    load_requested_at: Option<Instant>,
    /// Background watch that fails over when a torrent stays at ~0 download.
    stall_watch_task: Option<tokio::task::JoinHandle<()>>,
    source_preview_task: Option<tokio::task::JoinHandle<()>>,
    source_handoff_task: Option<tokio::task::JoinHandle<()>>,
    next_episode_preparation: Option<crate::next_episode::Pending>,
    next_episode_preparation_skipped: Option<String>,
    season_preparation: Option<crate::next_episode::SeasonPreparation>,
    season_preparation_disabled: bool,
    last_discord_activity: Option<DiscordActivity>,
    last_discord_projection_at: Option<Instant>,
    last_discord_paused: Option<bool>,
    // OS media-session throttle: metadata is keyed on (generation, duration, title, image) so
    // it refreshes on an episode switch, duration update, or when metadata/poster arrives.
    last_media_meta_key: Option<(u64, i64, String, Option<String>)>,
    last_media_playing: Option<bool>,
    last_media_push_at: Option<Instant>,
    tidb_segments: Vec<crate::theintrodb::TidbSegment>,
    tidb_fetched_id: Option<String>,
    tidb_task: Option<tokio::task::JoinHandle<()>>,
    playback_generation: u64,
    last_skip_button_state: Option<SkipButtonState>,
    video_hash_resolved: bool,
    cached_video_hash: Option<String>,
    episode_selector_meta_id: Option<String>,
    episode_selector_video_id: Option<String>,
    episode_selector_season: Option<i32>,
    episode_selector_fingerprint: Option<SyncFingerprint>,
    recovery: crate::player_features::RecoveryState,
    recovery_task: Option<tokio::task::JoinHandle<()>>,
    sleep_timer: Option<crate::player_features::SleepTimerState>,
    sleep_task: Option<tokio::task::JoinHandle<()>>,
    preserve_end_timer_for_next_load: bool,
    last_capture_path: Option<PathBuf>,
    stream_switch_position: Option<f64>,
    startup_position: Option<f64>,
    pending_startup_position: Option<(String, f64)>,
    pending_pause_restore: Option<bool>,
    reload_requested: bool,
    /// Ranked auto-failover attempts for the current title/session.
    /// Next pending load came from ranked failover (keep the attempt budget).
    failover_in_flight: bool,
    guarded_failover: Option<GuardedFailover>,
    last_user_seek: Option<UserSeek>,
}

#[derive(Clone, Copy)]
struct UserSeek {
    at: Instant,
    target: f64,
    paused: bool,
}

#[derive(Clone)]
pub(crate) struct GuardedFailover {
    selection_id: String,
    generation: u64,
    load_token: u64,
    recovery_position: Option<f64>,
    recovery_seek_at: Option<Instant>,
    reason: &'static str,
    measured: bool,
    payload_retry: bool,
}

#[derive(Default)]
struct PolishSubtitleSearch {
    media_id: Option<String>,
    providers_pending: bool,
    downloads_pending: usize,
    intact_found: bool,
    fallback_added: bool,
    subdl_started: bool,
    subdl_pending: bool,
    subdl_attached: bool,
    manual_subdl: Option<crate::subtitle_download::LocalSubtitle>,
    pending_subdl_url: Option<String>,
    reported_providers: HashSet<(String, &'static str)>,
    fallback: Option<(ExternalSubtitle, crate::subtitle_download::LocalSubtitle)>,
}

impl PolishSubtitleSearch {
    fn take_fallback(&mut self) -> Option<(ExternalSubtitle, crate::subtitle_download::LocalSubtitle)> {
        if self.providers_pending || self.downloads_pending != 0 || self.intact_found || self.fallback_added {
            return None;
        }
        let fallback = self.fallback.take()?;
        self.fallback_added = true;
        Some(fallback)
    }
}

const DAMAGED_SUBTITLE_LABEL: &str = "Polskie · uszkodzone znaki";
const REPAIRED_SUBTITLE_LABEL: &str = "Polskie · po naprawie";
const SUBDL_MANUAL_LABEL: &str = "Polskie · synchronizacja niepotwierdzona";
const SUBDL_VERIFIED_LABEL: &str = "Polskie · dopasowane wydanie";

impl SessionState {
    fn has_skipped_release(&self, selected: &Selected) -> bool {
        self.skipped_releases.iter().any(|skipped| {
            same_playback_target(skipped, selected)
                && crate::next_episode::matches_rejected_source(&skipped.stream, &selected.stream)
        })
    }

    fn clear_playback(&mut self) {
        *self = Self {
            playback_generation: self.playback_generation.wrapping_add(1),
            subtitle_epoch: self.subtitle_epoch.wrapping_add(1),
            season_preparation_disabled: self.season_preparation_disabled,
            ..Self::default()
        };
    }

    fn subtitle_load_key(&self) -> (u64, u64) {
        (self.playback_generation, self.subtitle_epoch)
    }

    fn record_user_seek(&mut self, target: f64, paused: bool) {
        self.last_user_seek = Some(UserSeek { at: Instant::now(), target, paused });
        self.last_time = target.round().max(0.0) as u64;
    }

    fn begin_subtitle_source(&mut self) {
        self.last_user_seek = None;
        self.subtitle_catalog.clear();
        self.manual_subtitle_selection = false;
        self.manual_audio_selection = false;
        self.last_children_audio_choice = None;
        self.begin_subtitle_reload();
        self.polish_subtitle_search.providers_pending = false;
        self.polish_subtitle_search.media_id = None;
    }

    fn begin_subtitle_reload(&mut self) {
        self.startup_timeout_reported = false;
        if let (Some(trace), Some(capture)) =
            (self.startup_trace.as_mut(), self.startup_http_capture.take())
        {
            trace.observe_source_metrics(None, Some(capture.snapshot().body_bytes), None);
        }
        if self.guarded_failover.take().is_some() {
            self.failover_in_flight = false;
        }
        self.loaded_subtitle_urls.clear();
        self.subtitle_epoch = self.subtitle_epoch.wrapping_add(1);
        self.playback_end.begin(self.subtitle_epoch);
        self.polish_subtitle_search = PolishSubtitleSearch {
            media_id: self.polish_subtitle_search.media_id.take(),
            providers_pending: self.polish_subtitle_search.providers_pending,
            ..PolishSubtitleSearch::default()
        };
        self.media_loaded = false;
        self.last_auto_subtitle_choice = None;
        self.subtitle_speed_applied = None;
        self.subtitle_speed_mode = SubtitleSpeedMode::Auto;
        self.subtitle_speed_announced = None;
        self.subtitle_speed_label = None;
        self.added_subtitle_timings.clear();
        subtitle_origins()
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn startup_http_url(&mut self, url: String) -> String {
        let (url, capture) = crate::local_media::tag_startup_http(url, self.source_file_hash.as_deref());
        self.startup_http_capture = capture;
        if let Some(trace) = self.startup_trace.as_ref() {
            let mut details = self.startup_http_details();
            details["input_kind"] = serde_json::json!(if self.startup_http_capture.is_some() {
                "local_torrent_http"
            } else {
                match url::Url::parse(&url).as_ref().map(url::Url::scheme) {
                    Ok("http" | "https") => "untagged_http",
                    Ok("file") => "file",
                    Ok("magnet") => "magnet",
                    _ => "other",
                }
            });
            trace.event("player_load_prepared", details);
        }
        url
    }

    fn startup_http_details(&self) -> serde_json::Value {
        let capture = self.startup_http_capture.as_ref();
        serde_json::json!({
            "load_token": self.subtitle_epoch,
            "http_capture_id": capture.map(|capture| capture.id()),
            "startup_http": capture.map(|capture| capture.snapshot()),
        })
    }

    fn trace_player_load_failure(&self, event_source: &str, error: Option<&str>) {
        if let Some(trace) = self.startup_trace.as_ref().filter(|trace| !trace.first_frame) {
            let mut details = self.startup_http_details();
            details["event_source"] = serde_json::json!(event_source);
            details["mpv_error_code"] = serde_json::json!(error
                .and_then(|message| message.strip_prefix("libmpv operation failed ("))
                .and_then(|message| message.split_once(')'))
                .and_then(|(code, _)| code.parse::<i32>().ok()));
            trace.event("player_load_failed", details);
        }
    }

    fn trace_player_load_dispatch(&self, load_token: u64, queued: bool) {
        if self.subtitle_epoch == load_token
            && let Some(trace) = self.startup_trace.as_ref().filter(|trace| !trace.first_frame)
        {
            let event = if queued { "player_load_dispatched" } else { "player_load_queue_failed" };
            trace.event(event, self.startup_http_details());
        }
    }

    fn register_subtitles(&mut self, subtitles: impl IntoIterator<Item = ExternalSubtitle>) {
        for subtitle in subtitles {
            if !self
                .subtitle_catalog
                .iter()
                .any(|known| known.url == subtitle.url)
            {
                self.subtitle_catalog.push(subtitle);
            }
        }
    }

    fn on_file_loaded(&mut self) -> Vec<ExternalSubtitle> {
        self.media_loaded = true;
        self.take_pending_subtitles()
    }

    fn take_pending_subtitles(&mut self) -> Vec<ExternalSubtitle> {
        if !self.media_loaded {
            return Vec::new();
        }
        let mut pending = Vec::new();
        for subtitle in &self.subtitle_catalog {
            if self.loaded_subtitle_urls.insert(subtitle.url.clone()) {
                if subtitle.language_key() == "pol" {
                    self.polish_subtitle_search.downloads_pending += 1;
                }
                pending.push(subtitle.clone());
            }
        }
        pending
    }
}

/// Core requests subtitles from every installed add-on that offers the resource
/// (`AggrRequest::AllOfResource`), so `player.subtitles` holds one entry per
/// add-on. Take them all, tagging each with the add-on's name for the menu.
fn collect_player_subtitles(
    player: &Player,
    addon_names: &[(String, String)],
) -> Vec<ExternalSubtitle> {
    let mut subtitles = Vec::new();
    if let Some(selected) = player.selected.as_ref() {
        subtitles.extend(
            selected
                .stream
                .subtitles
                .iter()
                .map(|subtitle| ExternalSubtitle::from_resource(subtitle, STREAM_SUBTITLE_ORIGIN)),
        );
    }
    for resource in &player.subtitles {
        let Some(Loadable::Ready(addon_subtitles)) = resource.content.as_ref() else {
            continue;
        };
        let origin = addon_origin(resource.request.base.as_str(), addon_names);
        subtitles.extend(
            addon_subtitles
                .iter()
                .map(|subtitle| ExternalSubtitle::from_resource(subtitle, &origin)),
        );
    }
    subtitles
}

fn send_external_subtitles(
    controller: &PlaybackController,
    subtitles: Vec<ExternalSubtitle>,
    ui: &slint::Weak<MainWindow>,
    session: &Arc<Mutex<SessionState>>,
    load_key: (u64, u64),
) {
    let prefer_polish = crate::config::with_config(|config| config.children_recommendations)
        || crate::playback::PlaybackSelections::global()
            .and_then(|s| s.current_version())
            .is_some();
    // Leave English in the menu and try every Polish candidate before using a damaged one.
    let mut subtitles = subtitles;
    subtitles.sort_by_key(|subtitle| subtitle.language_key() != "pol");
    let mut eng_count = 0usize;
    for subtitle in subtitles {
        let key = subtitle.language_key();
        match key.as_str() {
            "pol" => {}
            "eng" => {
                let eng_limit = if prefer_polish { 2 } else { 6 };
                if eng_count >= eng_limit {
                    continue;
                }
                eng_count += 1;
            }
            _ => continue,
        }
        let controller = controller.clone();
        let session = session.clone();
        let ui = ui.clone();
        let directory = crate::paths::get().root().join("cache/subtitles");
        tokio::spawn(async move {
            let source = crate::local_media::media_url_for_player(subtitle.url.clone());
            tracing::info!(
                language = ?subtitle.language,
                origin = %subtitle.origin,
                "external subtitle fetch starting (GET/download only; contents are not uploaded)"
            );
            let result = crate::subtitle_download::local_source(&source, &directory).await;
            if let Err(error) = &result {
                tracing::warn!(%error, language = ?subtitle.language, origin = %subtitle.origin, "external subtitle download failed");
            }
            // Read cue times outside the session lock (one small local file, cached).
            let timing = result.as_ref().ok()
                .and_then(|local| crate::subtitle_sync::timing_for_url(&local.url));
            let mut current = lock_session(&session);
            if current.subtitle_load_key() != load_key || !current.media_loaded { return; }
            let search = &mut current.polish_subtitle_search;
            if key == "pol" {
                search.downloads_pending -= 1;
            }
            if let Ok(source) = result {
                if source.replacements == 0 {
                    let select = key == "pol" && !search.intact_found && prefer_polish;
                    if key == "pol" {
                        search.intact_found = true;
                        search.fallback = None;
                    }
                    let duplicate = timing.is_some_and(|timing| current.added_subtitle_timings.iter()
                        .any(|(language, added)| *language == key && added.same_cues(&timing)));
                    if duplicate {
                        tracing::info!(language = %key, origin = %subtitle.origin,
                            "subtitle_sync_duplicate_skipped: the same cues are already in the menu");
                    } else {
                        if let Some(timing) = timing {
                            current.added_subtitle_timings.push((key.clone(), timing));
                        }
                        add_external_subtitle(&controller, &ui, subtitle, source, select && !current.manual_subtitle_selection);
                    }
                } else if key == "pol" && !search.intact_found && search.fallback.as_ref()
                    .is_none_or(|(_, previous)| source.replacements < previous.replacements)
                {
                    search.fallback = Some((subtitle, source));
                }
            }
            add_damaged_subtitle_if_needed(&controller, &ui, &session, &mut current, prefer_polish);
            drop(current);
            maybe_lookup_subdl(&controller, &ui, &session, load_key, false, false);
        });
    }
    let mut current = lock_session(session);
    if current.subtitle_load_key() == load_key && current.media_loaded {
        add_damaged_subtitle_if_needed(controller, ui, session, &mut current, prefer_polish);
    }
    drop(current);
    maybe_lookup_subdl(controller, ui, session, load_key, false, false);
}

fn maybe_lookup_subdl(
    controller: &PlaybackController,
    ui: &slint::Weak<MainWindow>,
    session: &Arc<Mutex<SessionState>>,
    load_key: (u64, u64),
    allow_pending_addons: bool,
    retry: bool,
) {
    use stream_ranking::playback_policy::SubtitleRelease;
    let prefer_polish = crate::playback::PlaybackSelections::global().and_then(|s| s.current_version())
        == Some(stream_ranking::polish_versions::Version::Subtitles);
    if !prefer_polish && !retry { return; }
    let (media_id, filename) = {
        let mut current = lock_session(session);
        if current.subtitle_load_key() != load_key || !current.media_loaded { return; }
        let filename = current.source_file_hash.as_deref().and_then(|hash| {
            stream_server::resolved_playback_filename(hash, current.source_file_index, current.source_episode_id.as_deref())
        });
        let search = &mut current.polish_subtitle_search;
        let Some(media_id) = search.media_id.clone() else { return; };
        if search.intact_found || search.subdl_attached || search.subdl_pending
            || !retry && (search.subdl_started
                || !allow_pending_addons && (search.providers_pending || search.downloads_pending != 0))
        {
            return;
        }
        search.subdl_started = true;
        search.subdl_pending = true;
        (media_id, filename)
    };
    let controller = controller.clone();
    let ui = ui.clone();
    let session = session.clone();
    core_env::spawn_on_runtime(async move {
        let directory = crate::paths::get().root().join("cache/subtitles");
        let result = crate::subdl::lookup(&media_id, filename.as_deref(), &directory).await;
        let mut current = lock_session(&session);
        if current.subtitle_load_key() != load_key || !current.media_loaded { return; }
        let can_select = prefer_polish && !current.manual_subtitle_selection;
        let search = &mut current.polish_subtitle_search;
        search.subdl_pending = false;
        let message = match result {
            crate::subdl::Lookup::Found(release, local) => {
                if search.intact_found { return; }
                let verified = release == SubtitleRelease::Verified;
                tracing::info!(media_id, provider = "SubDL", verified, "Polish subtitle fallback ready");
                if verified {
                    search.pending_subdl_url = Some(local.url.clone());
                    add_subdl_track(&controller, &ui, local, SUBDL_VERIFIED_LABEL, can_select);
                    "Znaleziono polskie napisy do tego wydania."
                } else {
                    search.manual_subdl = Some(local);
                    "W menu napisów są polskie napisy z niepotwierdzoną synchronizacją."
                }
            }
            crate::subdl::Lookup::Unavailable(outcome) => {
                tracing::info!(media_id, provider = "SubDL", outcome, "Polish subtitle fallback unavailable");
                if !retry || search.intact_found { return; }
                match outcome {
                    "missing_key" => "Do wyszukania w SubDL potrzebny jest klucz SUBDL_API_KEY.",
                    "no_polish" => "SubDL nie znalazł polskich napisów do tego tytułu.",
                    _ => "Nie udało się pobrać polskich napisów z SubDL.",
                }
            }
        };
        drop(current);
        let _ = slint::invoke_from_event_loop(move || {
            let current = lock_session(&session);
            if current.subtitle_load_key() == load_key && let Some(ui) = ui.upgrade() {
                ui.set_player_manual_subdl_available(current.polish_subtitle_search.manual_subdl.is_some());
                ui.set_player_status_message(message.into());
            }
        });
    });
}

fn add_subdl_track(
    controller: &PlaybackController,
    ui: &slint::Weak<MainWindow>,
    local: crate::subtitle_download::LocalSubtitle,
    title: &str,
    select: bool,
) {
    let subtitle = ExternalSubtitle {
        url: local.url.clone(),
        title: Some(title.to_owned()),
        language: Some("pol".to_owned()),
        origin: "SubDL".to_owned(),
    };
    add_external_subtitle(controller, ui, subtitle, local, select);
}

fn add_damaged_subtitle_if_needed(
    controller: &PlaybackController,
    ui: &slint::Weak<MainWindow>,
    owner: &Arc<Mutex<SessionState>>,
    session: &mut SessionState,
    prefer_polish: bool,
) {
    if let Some((mut subtitle, source)) = session.polish_subtitle_search.take_fallback() {
        let raw_url = source.url.clone();
        let mut repaired = subtitle.clone();
        subtitle.title = Some(DAMAGED_SUBTITLE_LABEL.to_owned());
        add_external_subtitle(controller, ui, subtitle, source, prefer_polish && !session.manual_subtitle_selection);
        repaired.title = Some(REPAIRED_SUBTITLE_LABEL.to_owned());
        let media_id = session.polish_subtitle_search.media_id.clone();
        let load_key = session.subtitle_load_key();
        let owner = owner.clone();
        let controller = controller.clone();
        let ui = ui.clone();
        tokio::spawn(async move {
            let directory = crate::paths::get().root().join("cache/subtitles");
            let source = match crate::subtitle_download::repair_damaged(&raw_url, media_id.as_deref(), &directory).await {
                Ok(Some(source)) => source,
                Ok(None) => return,
                Err(error) => {
                    tracing::debug!(%error, "cannot repair damaged Polish subtitle");
                    return;
                }
            };
            let current = lock_session(&owner);
            if current.subtitle_load_key() == load_key && current.media_loaded && !current.polish_subtitle_search.intact_found {
                add_external_subtitle(&controller, &ui, repaired, source, prefer_polish && !current.manual_subtitle_selection);
            }
        });
    }
}

fn add_external_subtitle(
    controller: &PlaybackController,
    ui: &slint::Weak<MainWindow>,
    subtitle: ExternalSubtitle,
    source: crate::subtitle_download::LocalSubtitle,
    select: bool,
) {
    tracing::info!(
        language = ?subtitle.language,
        origin = %subtitle.origin,
        local = source.url.starts_with("file:"),
        replacements = source.replacements,
        select,
        "external subtitle ready for mpv sub-add from local cache"
    );
    subtitle_origins().write().unwrap_or_else(|e| e.into_inner()).insert(source.url.clone(), subtitle.origin);
    send_or_show(controller, PlaybackCommand::AddSubtitle {
        url: source.url,
        title: subtitle.title,
        language: subtitle.language,
        select,
    }, ui);
}

#[derive(Clone)]
struct PlayerEpisodeProjection {
    id: String,
    title: String,
    released: String,
    thumbnail_url: String,
    season: i32,
    episode_num: i32,
    is_upcoming: bool,
    is_watched: bool,
    is_scheduled: bool,
    progress: f32,
    can_play: bool,
}

struct PlayerEpisodeSelectorProjection {
    fingerprint: SyncFingerprint,
    meta_id: String,
    seasons: Vec<i32>,
    active_season: i32,
    active_episode_idx: i32,
    active_video_id: String,
    has_next_episode: bool,
    next_episode_title: String,
    next_episode_thumbnail_url: String,
    series_name: String,
    series_runtime: String,
    series_release_year: String,
    series_description: String,
    series_logo_url: String,
    active_season_watched: bool,
    episodes: Vec<PlayerEpisodeProjection>,
}

#[cfg_attr(feature = "profiling", hotpath::measure)]
pub(crate) fn format_player_title(
    player: &Player,
    library: Option<&stremio_core::types::library::LibraryBucket>,
) -> Option<String> {
    let selected = player.selected.as_ref()?;
    let stream_request = selected.stream_request.as_ref()?;
    let video_id = &stream_request.path.id;

    if let Some(Loadable::Ready(meta_item)) =
        player.meta_item.as_ref().and_then(|m| m.content.as_ref())
    {
        let meta_name = &meta_item.preview.name;
        if meta_name.trim().is_empty() {
            return None;
        }
        if meta_item.preview.behavior_hints.default_video_id.is_some() {
            return Some(meta_name.clone());
        }
        if let Some(video) = meta_item.videos.iter().find(|v| v.id == *video_id) {
            if let Some(series_info) = &video.series_info {
                if !video.title.is_empty() && video.title != *meta_name {
                    return Some(format!(
                        "{} - {} ({}x{})",
                        meta_name, video.title, series_info.season, series_info.episode
                    ));
                } else {
                    return Some(format!(
                        "{} ({}x{})",
                        meta_name, series_info.season, series_info.episode
                    ));
                }
            } else if !video.title.is_empty() && video.title != *meta_name {
                return Some(format!("{} - {}", meta_name, video.title));
            } else {
                return Some(meta_name.clone());
            }
        }
        return Some(meta_name.clone());
    }

    if let Some(library) = library {
        let meta_id = stream_request
            .path
            .id
            .split(':')
            .next()
            .unwrap_or(&stream_request.path.id);
        if let Some(lib_item) = library
            .items
            .get(&stream_request.path.id)
            .or_else(|| library.items.get(meta_id))
        {
            return Some(lib_item.name.clone());
        }
    }

    None
}

fn selected_player_video_id(player: &Player) -> String {
    player
        .selected
        .as_ref()
        .and_then(|selected| selected.stream_request.as_ref())
        .map(|request| request.path.id.clone())
        .unwrap_or_default()
}

fn release_quality(stream: &stremio_core::types::resource::Stream) -> &'static str {
    stream_ranking::quality_tab(stream_ranking::parse_stream(&stream_ranking::RankInput {
        id: String::new(),
        name: stream.name.clone().unwrap_or_default(),
        description: stream.description.clone().unwrap_or_default(),
        addon: String::new(),
        original_index: 0,
        size_bytes: None,
        seeders: None,
        debrid: None,
        http: false,
    }).quality_height)
}

fn stream_within_quality_range(stream: &stremio_core::types::resource::Stream) -> bool {
    crate::playback::PlaybackSelections::global().and_then(|choices| choices.quality_range())
        .is_none_or(|range| range.contains(release_quality(stream)))
}

/// Keep player chrome (title, stream label, episode highlight) in sync after binge /
/// next-episode loads. `play_next` updates core selection but used to leave the
/// Slint title/stream name stuck on the episode that started the binge.
fn apply_player_selection_chrome(
    ui: &MainWindow,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
) {
    let Ok(model) = core.model() else {
        return;
    };
    let player = &model.player;
    let video_id = selected_player_video_id(player);
    if video_id.is_empty() {
        return;
    }
    if let Some(title) =
        format_player_title(player, Some(&model.ctx.library)).filter(|title| !title.is_empty())
    {
        ui.set_player_title(title.into());
    }
    if let Some(selected) = player.selected.as_ref() {
        let stream_name = selected
            .stream
            .description
            .as_deref()
            .or(selected.stream.name.as_deref())
            .unwrap_or_default();
        if !stream_name.is_empty() {
            ui.set_player_stream_name(stream_name.into());
        }
        ui.set_player_torrent_warning(matches!(
            selected.stream.source,
            StreamSource::Torrent { .. }
        ));
        ui.set_player_vpn_notice(crate::vpn::selected_recommends_vpn(selected));
        // Derive quality from the playing release so binge doesn't keep ep1's chip.
        let parsed_quality = release_quality(&selected.stream);
        if parsed_quality != "Auto" && !ui.get_detail_quality_range_active() {
            ui.set_detail_active_stream_quality(parsed_quality.into());
        }
        if let Some((_, _, version)) = crate::playback::PlaybackSelections::global()
            .and_then(|choices| choices.history_context(selected))
        {
            if !version.is_empty() {
                ui.set_detail_active_stream_version(version.into());
            }
        }
    }
    ui.set_player_active_video_id(video_id.clone().into());
    let Some(meta_item) = player
        .meta_item
        .as_ref()
        .and_then(|resource| resource.content.as_ref())
        .and_then(Loadable::ready)
    else {
        return;
    };
    let Some(video) = meta_item.videos.iter().find(|video| video.id == video_id) else {
        return;
    };
    let season = video
        .series_info
        .as_ref()
        .map(|info| info.season as i32)
        .unwrap_or_else(|| ui.get_player_active_season());
    // Playlist rows are season-scoped — match that index, not the raw meta.videos order.
    let index = crate::models::details::series_videos(meta_item, season)
        .iter()
        .position(|candidate| candidate.id == video_id)
        .unwrap_or_default() as i32;
    ui.set_player_active_season(season);
    ui.set_player_active_episode_idx(index);
    ui.set_detail_active_episode_idx(index);
    if ui.get_detail_active_season() != season {
        ui.set_detail_active_season(season);
        ui.invoke_details_season_changed(season);
    }
    crate::models::details::note_active_series_episode(meta_item, &video_id);
}

fn player_episode_selector_projection(
    player: &Player,
    streams: &StreamsBucket,
    requested_season: Option<i32>,
) -> Option<PlayerEpisodeSelectorProjection> {
    let meta_item = player
        .meta_item
        .as_ref()?
        .content
        .as_ref()
        .and_then(Loadable::ready)?;
    let seasons = crate::models::details::ordered_series_seasons(meta_item);
    if seasons.is_empty() {
        return None;
    }

    let active_video_id = selected_player_video_id(player);
    let selected_season = player
        .series_info
        .as_ref()
        .map(|info| info.season as i32)
        .or_else(|| {
            meta_item
                .videos
                .iter()
                .find(|video| video.id == active_video_id)
                .and_then(|video| video.series_info.as_ref())
                .map(|info| info.season as i32)
        });
    let active_season = requested_season
        .filter(|season| seasons.contains(season))
        .or_else(|| selected_season.filter(|season| seasons.contains(season)))
        .unwrap_or(seasons[0]);
    let videos = crate::models::details::series_videos(meta_item, active_season);
    let is_scheduled = meta_item.preview.behavior_hints.has_scheduled_videos;
    let now = chrono::Utc::now();
    let mut fingerprint = Fingerprint::new();
    fingerprint.str(&meta_item.preview.id);
    fingerprint.usize(seasons.len());
    for season in &seasons {
        fingerprint.u64(*season as u64);
    }
    fingerprint.u64(active_season as u64);
    fingerprint.str(&active_video_id);
    fingerprint.bool(player.next_video.is_some());
    let next_episode_title = player
        .next_video
        .as_ref()
        .map(|video| {
            let base_title = if video.title.is_empty() {
                format!(
                    "Episode {}",
                    video.series_info.as_ref().map(|i| i.episode).unwrap_or(1)
                )
            } else {
                video.title.clone()
            };
            if let Some(info) = &video.series_info {
                format!("{base_title} (S{}E{})", info.season, info.episode)
            } else {
                base_title
            }
        })
        .unwrap_or_default();
    let next_episode_thumbnail_url = player
        .next_video
        .as_ref()
        .and_then(|video| video.thumbnail.clone())
        .or_else(|| meta_item.preview.poster.as_ref().map(ToString::to_string))
        .unwrap_or_default();
    let series_name = meta_item.preview.name.clone();
    let series_runtime = meta_item.preview.runtime.clone().unwrap_or_default();
    let series_release_year = meta_item
        .preview
        .released
        .map(|released| released.format("%Y").to_string())
        .unwrap_or_default();
    let series_description = meta_item.preview.description.clone().unwrap_or_default();
    let series_logo_url = meta_item
        .preview
        .logo
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    fingerprint.str(&next_episode_title);
    fingerprint.str(&next_episode_thumbnail_url);
    fingerprint.str(&series_name);
    fingerprint.str(&series_runtime);
    fingerprint.str(&series_release_year);
    fingerprint.str(&series_description);
    fingerprint.str(&series_logo_url);

    let episodes = videos
        .into_iter()
        .map(|video| {
            let episode_num = video
                .series_info
                .as_ref()
                .map(|info| info.episode as i32)
                .unwrap_or_default();
            let released = video
                .released
                .map(|date| date.format("%b %d, %Y").to_string())
                .unwrap_or_default();
            let thumbnail_url = video
                .thumbnail
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default();
            let is_upcoming = is_scheduled
                && video
                    .released
                    .map(|released| released > now)
                    .unwrap_or(false);
            let is_watched = player
                .watched
                .as_ref()
                .map(|watched| watched.get_video(&video.id))
                .unwrap_or_default();
            let progress = player
                .library_item
                .as_ref()
                .filter(|item| item.state.video_id.as_deref() == Some(video.id.as_str()))
                .map(|item| item.progress() as f32)
                .unwrap_or_default();
            let can_play = streams.items.contains_key(&StreamsItemKey {
                meta_id: meta_item.preview.id.clone(),
                video_id: video.id.clone(),
            });

            fingerprint.str(&video.id);
            fingerprint.str(&video.title);
            fingerprint.str(&released);
            fingerprint.str(&thumbnail_url);
            fingerprint.u64(episode_num as u64);
            fingerprint.bool(is_upcoming);
            fingerprint.bool(is_watched);
            fingerprint.bool(is_scheduled);
            fingerprint.bool(can_play);

            PlayerEpisodeProjection {
                id: video.id.clone(),
                title: video.title.clone(),
                released,
                thumbnail_url,
                season: active_season,
                episode_num,
                is_upcoming,
                is_watched,
                is_scheduled,
                progress,
                can_play,
            }
        })
        .collect::<Vec<_>>();
    let active_episode_idx = episodes
        .iter()
        .position(|episode| episode.id == active_video_id)
        .unwrap_or_default() as i32;
    let active_season_watched =
        !episodes.is_empty() && episodes.iter().all(|episode| episode.is_watched);

    Some(PlayerEpisodeSelectorProjection {
        fingerprint: fingerprint.finish(),
        meta_id: meta_item.preview.id.clone(),
        seasons,
        active_season,
        active_episode_idx,
        active_video_id,
        has_next_episode: player.next_video.is_some(),
        next_episode_title,
        next_episode_thumbnail_url,
        series_name,
        series_runtime,
        series_release_year,
        series_description,
        series_logo_url,
        active_season_watched,
        episodes,
    })
}

fn apply_player_episode_selector(
    ui: &MainWindow,
    ui_weak: &slint::Weak<MainWindow>,
    projection: PlayerEpisodeSelectorProjection,
) {
    let next_episode_thumbnail_url = url::Url::parse(&projection.next_episode_thumbnail_url).ok();
    let next_episode_poster =
        crate::image_cache::get_poster_image(&next_episode_thumbnail_url, ui_weak);
    let series_logo_url = url::Url::parse(&projection.series_logo_url).ok();
    let series_logo = crate::image_cache::get_poster_image(&series_logo_url, ui_weak);
    let episodes = projection
        .episodes
        .into_iter()
        .map(|episode| {
            let thumbnail_url = url::Url::parse(&episode.thumbnail_url).ok();
            EpisodeItem {
                id: episode.id.into(),
                title: episode.title.into(),
                released: episode.released.into(),
                thumbnail_url: thumbnail_url
                    .as_ref()
                    .map(url::Url::as_str)
                    .unwrap_or_default()
                    .into(),
                thumbnail: crate::image_cache::get_poster_image(&thumbnail_url, ui_weak),
                season: episode.season,
                episode_num: episode.episode_num,
                is_upcoming: episode.is_upcoming,
                is_watched: episode.is_watched,
                is_scheduled: episode.is_scheduled,
                progress: episode.progress,
                can_play: episode.can_play,
            }
        })
        .collect::<Vec<_>>();

    ui.set_player_is_series(true);
    ui.set_player_seasons(ModelRc::new(VecModel::from(projection.seasons)));
    ui.set_player_active_season(projection.active_season);
    ui.set_player_episodes(ModelRc::new(VecModel::from(episodes)));
    ui.set_player_active_episode_idx(projection.active_episode_idx);
    ui.set_player_active_video_id(projection.active_video_id.into());
    ui.set_player_has_next_episode(projection.has_next_episode);
    ui.set_player_next_episode_title(projection.next_episode_title.into());
    ui.set_player_next_episode_poster(next_episode_poster);
    ui.set_player_series_name(projection.series_name.as_str().into());
    ui.set_player_next_series_name(projection.series_name.into());
    ui.set_player_series_runtime(projection.series_runtime.into());
    ui.set_player_series_release_year(projection.series_release_year.into());
    ui.set_player_series_description(projection.series_description.into());
    ui.set_player_series_logo_url(projection.series_logo_url.into());
    ui.set_player_series_logo(series_logo);
    ui.set_player_active_season_watched(projection.active_season_watched);
}

fn clear_player_episode_selector(ui: &MainWindow) {
    ui.set_player_is_series(false);
    ui.set_player_seasons(ModelRc::new(VecModel::from(Vec::<i32>::new())));
    ui.set_player_episodes(ModelRc::new(VecModel::from(Vec::<EpisodeItem>::new())));
    ui.set_player_active_video_id("".into());
    ui.set_player_active_episode_idx(0);
    ui.set_player_has_next_episode(false);
    ui.set_player_next_episode_title("".into());
    ui.set_player_next_episode_poster(slint::Image::default());
    ui.set_player_series_name("".into());
    ui.set_player_next_series_name("".into());
    ui.set_player_series_runtime("".into());
    ui.set_player_series_release_year("".into());
    ui.set_player_series_description("".into());
    ui.set_player_series_logo_url("".into());
    ui.set_player_series_logo(slint::Image::default());
    ui.set_player_active_season_watched(false);
    ui.set_player_show_playlist_drawer(false);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SkipButtonState {
    Hidden,
    Intro,
    Recap,
    Credits,
    Outro,
    Preview,
}

impl SkipButtonState {
    fn label(self) -> &'static str {
        match self {
            Self::Hidden => "",
            Self::Intro => "Skip Intro",
            Self::Recap => "Skip Recap",
            Self::Credits => "Skip Credits",
            Self::Outro => "Skip Outro",
            Self::Preview => "Skip Preview",
        }
    }

    fn is_visible(self) -> bool {
        self != Self::Hidden
    }
}

fn embedded_chapter_skip(state: &PlaybackState) -> Option<(SkipButtonState, f64)> {
    state
        .chapters
        .iter()
        .find(|chapter| state.time >= chapter.start && state.time < chapter.end)
        .and_then(|chapter| {
            let title = chapter.title.to_ascii_lowercase();
            let kind = crate::config::with_config(|config| {
                if config.tidb_show_recap
                    && (title.contains("recap") || title.contains("previously"))
                {
                    SkipButtonState::Recap
                } else if config.tidb_show_intro
                    && (title.contains("intro") || title.contains("opening"))
                {
                    SkipButtonState::Intro
                } else if config.tidb_show_credits && title.contains("outro") {
                    SkipButtonState::Outro
                } else if config.tidb_show_credits
                    && (title.contains("credit") || title.contains("ending"))
                {
                    SkipButtonState::Credits
                } else if config.tidb_show_preview && title.contains("preview") {
                    SkipButtonState::Preview
                } else {
                    SkipButtonState::Hidden
                }
            });
            kind.is_visible().then_some((kind, chapter.end))
        })
}

struct StatisticsPoll {
    key: (String, Option<u16>, Option<String>),
    cancellation: CancellationToken,
}

pub(crate) struct StartupComparison {
    pub id: String,
    pub mode: crate::startup_diagnostics::StartupMode,
    pub clicked_at: Instant,
}

impl StartupComparison {
    fn into_trace(self) -> crate::startup_diagnostics::StartupTrace {
        let mut trace = crate::startup_diagnostics::StartupTrace::new(Some(self.clicked_at), self.mode);
        trace.select_comparison(self.id);
        trace.source_preference = "selected_release";
        trace
    }
}

#[derive(Clone)]
pub struct NativePlaybackBridge {
    controller: PlaybackController,
    omniphony_decoder_available: bool,
    core: Arc<Runtime<DesktopEnv, AppModel>>,
    state: SharedPlaybackState,
    session: Arc<Mutex<SessionState>>,
    statistics_poll: Arc<Mutex<Option<StatisticsPoll>>>,
    discord_rpc: Arc<crate::discord::DiscordRpc>,
    media_session: Arc<crate::media_session::MediaSession>,
    autohide_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    runtime_handle: tokio::runtime::Handle,
    shaders: SharedShaderCoordinator,
    thumbnails: crate::thumbnail_preview::ThumbnailPreview,
    previews: crate::preview_player::PreviewPlayer,
    capture_directory: Arc<PathBuf>,
    capture_sequence: Arc<AtomicU64>,
}

pub struct NativePlayback {
    runtime: PlaybackRuntime,
    thumbnail_runtime: Option<ThumbnailRuntime>,
    preview_runtime: Option<PreviewRuntime>,
    bridge: NativePlaybackBridge,
    event_task: tokio::task::JoinHandle<()>,
}

pub(crate) struct PreparedPlaybackFiles {
    config_dir: PathBuf,
    capture_directory: PathBuf,
    shader_readiness: [bool; crate::shaders::SHADER_PRESET_COUNT],
}

pub(crate) async fn prepare_playback_files() -> anyhow::Result<PreparedPlaybackFiles> {
    tokio::task::spawn_blocking(|| {
        let config_dir = resolve_config_dir();
        std::fs::create_dir_all(&config_dir).with_context(|| {
            format!(
                "could not create MPV config directory {}",
                config_dir.display()
            )
        })?;
        if let Err(error) = crate::shaders::ensure_anime4k_shaders(&config_dir) {
            tracing::warn!(%error, "could not prepare the bundled video shaders");
        }
        if let Err(error) = crate::thumbnail_preview::disable_legacy_script(&config_dir) {
            tracing::warn!(%error, "could not disable the obsolete generated ThumbFast script");
        }
        let shader_readiness = crate::shaders::preset_readiness(&config_dir.join("shaders"));
        let capture_directory = crate::player_features::prepare_capture_directory()
            .context("could not prepare the frame capture directory")?;
        Ok(PreparedPlaybackFiles {
            config_dir,
            capture_directory,
            shader_readiness,
        })
    })
    .await
    .context("MPV file preparation task stopped")?
}

impl NativePlayback {
    #[expect(
        clippy::too_many_arguments,
        reason = "startup wiring passes each independent collaborator (UI, core, navigation, presence integrations, runtime) once; a bundle struct would only be built and destructured at this single call site"
    )]
    pub fn start(
        ui: &MainWindow,
        core: &Arc<Runtime<DesktopEnv, AppModel>>,
        hardware_decoding: bool,
        navigation: NavigationController,
        discord_rpc: Arc<crate::discord::DiscordRpc>,
        media_session: Arc<crate::media_session::MediaSession>,
        runtime_handle: tokio::runtime::Handle,
        prepared_files: PreparedPlaybackFiles,
    ) -> anyhow::Result<Self> {
        let state = Arc::new(RwLock::new(Arc::new(PlaybackState::default())));
        let session = Arc::new(Mutex::new(SessionState::default()));
        let statistics_poll = Arc::new(Mutex::new(None));
        let controller_slot = Arc::new(OnceLock::<PlaybackController>::new());
        let ui_state_scheduler = Arc::new(UiStateScheduler::default());
        let autohide_task = Arc::new(Mutex::new(None));

        let PreparedPlaybackFiles {
            config_dir,
            capture_directory,
            shader_readiness,
        } = prepared_files;
        tracing::info!(
            hardware_decoding,
            config_dir = %config_dir.display(),
            "initializing native MPV playback"
        );
        let app_config = crate::config::load_config();
        let thumbnails = crate::thumbnail_preview::ThumbnailPreview::new(
            app_config.thumbnail_previews_enabled,
            ui.as_weak(),
        );
        let thumbnail_events = thumbnails.clone();
        let thumbnail_runtime = match ThumbnailRuntime::start(
            ThumbnailConfig {
                hardware_decoding,
                ..ThumbnailConfig::default()
            },
            move |event| {
                thumbnail_events.handle_event(event);
            },
        ) {
            Ok(runtime) => {
                thumbnails.attach_controller(runtime.controller());
                Some(runtime)
            }
            Err(error) => {
                tracing::warn!(%error, "timeline thumbnail decoder could not be initialized");
                thumbnails.worker_failed(error.to_string());
                None
            }
        };
        let previews = crate::preview_player::PreviewPlayer::new(
            app_config.hover_trailer_previews_enabled,
            ui.as_weak(),
        );
        let preview_events = previews.clone();
        let preview_runtime = match PreviewRuntime::start(
            PreviewConfig {
                hardware_decoding,
                ytdl_path: resolve_ytdl_path(),
                ..PreviewConfig::default()
            },
            move |event| {
                preview_events.handle_event(event);
            },
        ) {
            Ok(runtime) => {
                previews.attach_controller(runtime.controller());
                Some(runtime)
            }
            Err(error) => {
                tracing::warn!(%error, "hover trailer preview decoder could not be initialized");
                previews.worker_failed(error.to_string());
                None
            }
        };
        let desired_shader_preset =
            crate::shaders::preset_from_config(app_config.active_shader_preset);
        let shader_coordinator = Arc::new(Mutex::new(
            crate::shaders::ShaderCoordinator::with_readiness(
                desired_shader_preset,
                shader_readiness,
            ),
        ));
        tracing::info!(
            desired_preset = ?desired_shader_preset,
            shaders_enabled = app_config.shaders_enabled,
            "loaded video shader preference"
        );
        let download_config_dir = config_dir.clone();
        let spatial_audio_sofa_path = resolve_spatial_audio_sofa_path(&config_dir);
        let omniphony_config_path = config_dir.join("omniphony").join("config.yaml");
        let event_inbox = Arc::new(PlaybackEventInbox::default());
        let runtime_event_inbox = event_inbox.clone();
        let runtime = PlaybackRuntime::start(
            PlayerConfig {
                config_dir: Some(config_dir),
                hardware_decoding,
                spatial_audio_sofa_path,
                omniphony_config_path: Some(omniphony_config_path),
                ytdl_path: resolve_ytdl_path(),
            },
            move |event| {
                runtime_event_inbox.push(event);
            },
        )
        .context("could not initialize the MPV playback engine")?;
        let omniphony_decoder_available = runtime.omniphony_decoder_available();
        let controller = runtime.controller();
        controller_slot
            .set(controller.clone())
            .map_err(|_| anyhow!("MPV controller was initialized twice"))?;
        if let Ok(model) = core.model() {
            let settings = &model.ctx.profile.settings;
            log_command(controller.send(PlaybackCommand::SetSubtitleScale(
                f64::from(settings.subtitles_size) / 100.0,
            )));
            log_command(
                controller.send(PlaybackCommand::SetSubtitlePosition(f64::from(
                    100_u8.saturating_sub(settings.subtitles_offset),
                ))),
            );
            ui.set_player_seek_step_seconds(settings.seek_time_duration as f32 / 1_000.0);
            ui.set_player_short_seek_step_seconds(
                settings.seek_short_time_duration as f32 / 1_000.0,
            );
            ui.set_player_subtitle_size_percent(f32::from(settings.subtitles_size));
            ui.set_player_subtitle_offset_percent(f32::from(settings.subtitles_offset));
        }
        let shader_ui = ui.as_weak();
        let initial_shader_update = {
            let mut coordinator = lock_shader_coordinator(&shader_coordinator);
            coordinator.initial_update()
        };
        dispatch_shader_update(&controller, &shader_ui, initial_shader_update);

        if !crate::shaders::anime4k_presets_ready(&shader_readiness) {
            let download_started = {
                let mut coordinator = lock_shader_coordinator(&shader_coordinator);
                coordinator.set_download_state(true, None)
            };
            dispatch_shader_update(&controller, &shader_ui, download_started);

            let download_controller = controller.clone();
            let download_coordinator = shader_coordinator.clone();
            let download_ui = shader_ui.clone();
            runtime_handle.spawn(async move {
                let error = crate::shaders::download_shaders_if_needed(&download_config_dir)
                    .await
                    .err()
                    .map(|error| error.to_string());
                let update = {
                    let mut coordinator = lock_shader_coordinator(&download_coordinator);
                    coordinator
                        .complete_download(&download_config_dir.join("shaders"), error.clone())
                };
                if let Some(error) = error {
                    tracing::warn!(%error, "Anime4K shader download failed");
                }
                dispatch_shader_update(&download_controller, &download_ui, update);
            });
        }
        install_renderer(
            ui,
            runtime.render_source(),
            state.clone(),
            session.clone(),
            controller.clone(),
            shader_coordinator.clone(),
        )?;

        let event_state = state.clone();
        let event_session = session.clone();
        let event_core = core.clone();
        let event_ui = ui.as_weak();
        let event_controller = controller_slot.clone();
        let event_scheduler = ui_state_scheduler.clone();
        let event_discord_rpc = discord_rpc.clone();
        let event_media_session = media_session.clone();
        let event_autohide_task = autohide_task.clone();
        let event_runtime_handle = runtime_handle.clone();
        let event_shader_coordinator = shader_coordinator.clone();
        let event_thumbnails = thumbnails.clone();
        let event_task = runtime_handle.spawn(async move {
            while let Some(event) = event_inbox.recv().await {
                handle_event(
                    event,
                    &event_state,
                    &event_session,
                    &event_core,
                    &event_controller,
                    &event_ui,
                    &event_scheduler,
                    &event_discord_rpc,
                    &event_media_session,
                    &event_autohide_task,
                    &event_runtime_handle,
                    &event_shader_coordinator,
                    &event_thumbnails,
                );
            }
            tracing::debug!("MPV application event pump stopped");
        });
        tracing::info!("native MPV playback initialized");

        let bridge = NativePlaybackBridge {
            controller,
            omniphony_decoder_available,
            core: core.clone(),
            state,
            session,
            statistics_poll,
            discord_rpc,
            media_session,
            autohide_task: autohide_task.clone(),
            runtime_handle,
            shaders: shader_coordinator,
            thumbnails,
            previews,
            capture_directory: Arc::new(capture_directory),
            capture_sequence: Arc::new(AtomicU64::new(1)),
        };
        bridge.install_callbacks(ui, core, navigation);
        Ok(Self {
            runtime,
            thumbnail_runtime,
            preview_runtime,
            bridge,
            event_task,
        })
    }

    pub fn bridge(&self) -> NativePlaybackBridge {
        self.bridge.clone()
    }

    pub fn shutdown(self) -> anyhow::Result<()> {
        self.bridge.cancel_statistics_poll();
        self.bridge.cancel_background_tasks();
        let _ = self.bridge.discord_rpc.disconnect();
        let thumbnail_result = self
            .thumbnail_runtime
            .map(ThumbnailRuntime::shutdown)
            .transpose();
        let preview_result = self
            .preview_runtime
            .map(PreviewRuntime::shutdown)
            .transpose();
        let result = self.runtime.shutdown().map_err(Into::into);
        self.event_task.abort();
        thumbnail_result.context("thumbnail worker did not shut down cleanly")?;
        preview_result.context("hover preview worker did not shut down cleanly")?;
        result
    }
}

impl NativePlaybackBridge {
    pub(crate) fn invalidate_pending_autoplay(&self) {
        let mut current = lock_session(&self.session);
        current.playback_end.invalidate();
        if let Some(task) = current.recovery_task.take() {
            task.abort();
        }
    }

    pub(crate) fn guarded_failover_for(&self, id: &str) -> Option<GuardedFailover> {
        let mut current = lock_session(&self.session);
        let pending = current.guarded_failover.as_ref()?;
        if pending.selection_id == id {
            Some(pending.clone())
        } else {
            current.guarded_failover = None;
            current.failover_in_flight = false;
            current.stream_switch_position = None;
            current.pending_pause_restore = None;
            None
        }
    }

    pub(crate) fn abandon_guarded_failover(&self, pending: &GuardedFailover, reason: &'static str) {
        let mut current = lock_session(&self.session);
        if current.playback_generation == pending.generation && current.subtitle_epoch == pending.load_token
            && current.guarded_failover.as_ref().is_some_and(|current| current.selection_id == pending.selection_id)
        {
            current.guarded_failover = None;
            current.failover_in_flight = false;
            current.stream_switch_position = None;
            current.pending_pause_restore = None;
            if let Some(trace) = current.startup_trace.as_ref() {
                trace.event("failover_cancelled", serde_json::json!({"reason":reason}));
            }
        }
    }

    pub(crate) fn commit_guarded_failover(
        &self,
        pending: &GuardedFailover,
        next: &stremio_core::models::player::Selected,
    ) -> bool {
        let mut current = lock_session(&self.session);
        if current.playback_generation != pending.generation || current.subtitle_epoch != pending.load_token
            || !current.failover_in_flight
            || current.guarded_failover.as_ref().is_none_or(|current| current.selection_id != pending.selection_id)
        {
            return false;
        }
        current.guarded_failover = None;
        let allowed = if let Some(position) = pending.recovery_position {
            recovery_switch_allowed(&current, &self.state, position, pending.recovery_seek_at)
        } else {
            startup_switch_allowed(&current, pending.generation)
        };
        let same_episode = current.source_episode_id.as_deref().is_none_or(|episode| {
            next.stream_request.as_ref().is_some_and(|request| {
                request.path.r#type == "series" && request.path.id == episode
            })
        });
        let late_payload = pending.reason == "confirmed_source_handoff" && current.startup_trace.as_ref().is_some_and(|trace| {
            let playback = read_state(&self.state);
            if playback.buffered_until > playback.time.max(trace.resume_seconds) {
                return true;
            }
            let range = current.source_file_hash.as_deref().map(|hash| {
                let file = if let Some(episode) = current.source_episode_id.as_deref() {
                    stream_server::resolved_episode_file(hash, episode, current.source_file_index)
                } else { current.source_file_index };
                let stall_ms = stream_ranking::startup::fast_startup(&trace.quality).stall_ms;
                let progress = stream_server::startup_ranges::sample_in_window(hash, file, stall_ms);
                (progress, stall_ms, current.source_episode_id.is_none() || file.is_some())
            });
            let still_stalled = range.as_ref().is_some_and(|(progress, stall_ms, file_verified)| {
                *file_verified && stream_ranking::startup::stalled_range_allows_handoff(progress.flags(*stall_ms), 0)
            });
            !still_stalled && (trace.has_seen_video_data()
                || range.is_some_and(|(progress, _, _)| progress.first_video_data.is_some()))
        });
        if !allowed || !same_episode || late_payload {
            current.failover_in_flight = false;
            current.stream_switch_position = None;
            current.pending_pause_restore = None;
            if let Some(trace) = current.startup_trace.as_ref() {
                trace.event("failover_cancelled", serde_json::json!({"reason":pending.reason}));
            }
            return false;
        }
        if let Some(position) = pending.recovery_position {
            current.stream_switch_position = Some(position);
        }
        if pending.payload_retry {
            current.startup_retry_used = true;
            if let Some(trace) = current.startup_trace.as_ref() {
                trace.event("startup_payload_retry", serde_json::json!({
                    "selection_id":pending.selection_id, "retry_attempt":trace.attempt + 1
                }));
            }
        }
        drop(current);
        record_ranked_failover(&self.session, pending.reason, &pending.selection_id, pending.measured);
        true
    }

    pub(crate) fn cancel_pending_failover(&self, ui: &slint::Weak<MainWindow>, reason: &'static str) {
        let mut current = lock_session(&self.session);
        if !std::mem::take(&mut current.failover_in_flight) { return; }
        cancel_stall_watch(&mut current);
        drop(current);
        if continue_startup_source_search(ui, &self.session, &self.core, reason) {
            return;
        }
        if let Some(trace) = lock_session(&self.session).startup_trace.as_ref() {
            trace.event("session_failed", serde_json::json!({"reason":reason}));
        }
        show_player_error(ui, "Nie uruchomiono kolejnego źródła. Wybierz inne albo spróbuj ponownie.".to_owned());
    }

    pub(crate) fn set_startup_comparison(&self, comparison: Option<(stremio_core::models::player::Selected, StartupComparison)>) {
        lock_session(&self.session).pending_startup_comparison = comparison;
    }

    pub(crate) fn set_startup_wait(&self, selection: Option<Selected>) {
        lock_session(&self.session).pending_startup_wait = selection;
    }

    pub fn omniphony_decoder_available(&self) -> bool {
        self.omniphony_decoder_available
    }

    /// Handle onto the hover trailer preview engine for UI callback wiring.
    pub fn previews(&self) -> crate::preview_player::PreviewPlayer {
        self.previews.clone()
    }

    pub fn set_spatial_audio_mode(&self, mode: SpatialAudioMode) {
        log_command(
            self.controller
                .send(PlaybackCommand::SetSpatialAudioMode(mode)),
        );
    }

    pub fn configure_omniphony_audio(&self, settings: OmniphonyAudioSettings) {
        log_command(
            self.controller
                .send(PlaybackCommand::ConfigureOmniphonyAudio(settings)),
        );
    }

    pub fn recenter_omniphony_head(&self) {
        log_command(self.controller.send(PlaybackCommand::RecenterOmniphonyHead));
    }

    pub fn stop_for_profile_switch(&self) {
        self.cancel_statistics_poll();
        self.cancel_background_tasks();
        {
            let mut session = lock_session(&self.session);
            cancel_sleep_timer(&mut session);
            session.clear_playback();
        }
        log_command(self.controller.send(PlaybackCommand::Stop));
        self.thumbnails.leave();
    }

    pub fn current_source(&self) -> Option<String> {
        lock_session(&self.session).url.clone()
    }

    pub fn current_external_subtitle(&self) -> Option<String> {
        lock_session(&self.session)
            .loaded_subtitle_urls
            .iter()
            .next()
            .cloned()
    }

    pub fn play_local_file(
        &self,
        ui: &MainWindow,
        navigation: &NavigationController,
        path: &std::path::Path,
        title: &str,
    ) {
        let Some(url) = path.to_str().map(ToOwned::to_owned) else {
            ui.set_error_message("Ścieżka do pliku zawiera nieprawidłowe znaki.".into());
            return;
        };
        if !path.is_file() {
            ui.set_error_message("Pobrany plik multimedialny nie jest już dostępny.".into());
            return;
        }
        // Personal files are never torrent cache. Unload the previous Core source
        // so its hash, statistics and deletion policy cannot follow this file.
        unload_player(
            &self.controller,
            &self.core,
            &self.statistics_poll,
            &self.session,
            &self.discord_rpc,
            &self.thumbnails,
        );
        {
            let mut session = lock_session(&self.session);
            if let Some(task) = session.recovery_task.take() {
                task.abort();
            }
            if let Some(task) = session.tidb_task.take() {
                task.abort();
            }
            cancel_sleep_timer(&mut session);
            session.playback_generation = session.playback_generation.wrapping_add(1);
            session.url = Some(url.clone());
            session.loaded_video_id.clear();
            session.source_file_hash = None;
            session.source_file_index = None;
            session.source_episode_id = None;
            session.source_episode_date = None;
            session.source_episode_runtime = None;
            session.source_file_selection = None;
            session.source_file_approval = None;
            session.begin_subtitle_source();
            session.last_time = 0;
            session.last_paused = None;
            session.load_requested_at = Some(Instant::now());
            session.startup_ready_pending = true;
            session.recovery.reset_for_source();
            session.episode_selector_meta_id = None;
            session.episode_selector_video_id = None;
            session.episode_selector_fingerprint = None;
        }
        navigation.dispatch_and_project(ui, NavigationIntent::OpenPlayer);
        ui.set_player_play_when_ready(false);
        ui.set_player_title(title.into());
        ui.set_player_stream_name("Local media".into());
        ui.set_player_torrent_metrics("".into());
        ui.set_player_torrent_warning(false);
        ui.set_player_vpn_notice(false);
        ui.set_player_is_series(false);
        ui.set_player_end_prompt_step(0);
        ui.set_player_loading(true);
        ui.set_player_startup_position_seconds(0.0);
        ui.set_player_startup_duration_estimate(0.0);
        ui.set_player_duration_seconds(0.0);
        ui.set_player_error("".into());
        ui.set_player_download_progress_known(false);
        ui.set_player_download_speed("".into());
        ui.set_player_stream_progress(0.0);
        ui.set_player_buffering_percent(0.0);
        ui.set_player_startup_download(Default::default());
        ui.set_player_buffering(false);
        clear_unsafe_source_prompt(ui);
        ui.set_player_video_frame(slint::Image::default());
        ui.set_player_has_video_frame(false);
        ui.set_player_manual_subdl_available(false);
        ui.set_player_ab_loop_a(-1.0);
        ui.set_player_ab_loop_b(-1.0);
        update_stream_state(&self.core, |stream_state| {
            stream_state.audio_track = None;
            stream_state.subtitle_track = None;
            stream_state.subtitle_delay = None;
            stream_state.audio_delay = None;
        });
        log_command(
            self.controller
                .send(PlaybackCommand::SetAbLoop { a: None, b: None }),
        );
        log_command(self.controller.send(PlaybackCommand::Load {
            url: crate::local_media::media_url_for_player(url),
            start_at: None,
            load_token: lock_session(&self.session).subtitle_epoch,
            wait_without_limit: false,
        }));
    }

    #[cfg_attr(feature = "profiling", hotpath::measure)]
    fn sync_episode_selector(
        &self,
        player: &Player,
        streams: &StreamsBucket,
        ui: &slint::Weak<MainWindow>,
    ) {
        let meta_id = player
            .meta_item
            .as_ref()
            .and_then(|resource| resource.content.as_ref().and_then(Loadable::ready))
            .map(|meta_item| meta_item.preview.id.clone());
        let Some(meta_id) = meta_id else {
            return;
        };
        let active_video_id = selected_player_video_id(player);

        let requested_season = {
            let mut session = lock_session(&self.session);
            if session.episode_selector_meta_id.as_deref() != Some(meta_id.as_str())
                || session.episode_selector_video_id.as_deref() != Some(active_video_id.as_str())
            {
                session.episode_selector_meta_id = Some(meta_id.clone());
                session.episode_selector_video_id = Some(active_video_id);
                session.episode_selector_season =
                    player.series_info.as_ref().map(|info| info.season as i32);
                session.episode_selector_fingerprint = None;
            }
            session.episode_selector_season
        };
        let Some(projection) =
            player_episode_selector_projection(player, streams, requested_season)
        else {
            let mut fingerprint = Fingerprint::new();
            fingerprint.str(&meta_id);
            fingerprint.bool(false);
            let fingerprint = fingerprint.finish();
            {
                let mut session = lock_session(&self.session);
                session.episode_selector_season = None;
                if session.episode_selector_fingerprint == Some(fingerprint) {
                    return;
                }
                session.episode_selector_fingerprint = Some(fingerprint);
            }
            let expected_video_id = selected_player_video_id(player);
            let session = self.session.clone();
            let ui_weak = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let selector_is_current = {
                    let session = lock_session(&session);
                    session.episode_selector_meta_id.as_deref() == Some(meta_id.as_str())
                        && session.episode_selector_video_id.as_deref()
                            == Some(expected_video_id.as_str())
                        && session.episode_selector_season.is_none()
                };
                if selector_is_current && let Some(ui) = ui_weak.upgrade() {
                    clear_player_episode_selector(&ui);
                }
            });
            return;
        };

        {
            let mut session = lock_session(&self.session);
            session.episode_selector_season = Some(projection.active_season);
            if session.episode_selector_fingerprint == Some(projection.fingerprint) {
                return;
            }
            session.episode_selector_fingerprint = Some(projection.fingerprint);
        }

        let expected_meta_id = projection.meta_id.clone();
        let expected_season = projection.active_season;
        let expected_video_id = projection.active_video_id.clone();
        let session = self.session.clone();
        let ui_weak = ui.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let selector_is_current = {
                let session = lock_session(&session);
                session.episode_selector_meta_id.as_deref() == Some(expected_meta_id.as_str())
                    && session.episode_selector_video_id.as_deref()
                        == Some(expected_video_id.as_str())
                    && session.episode_selector_season == Some(expected_season)
            };
            if selector_is_current && let Some(ui) = ui_weak.upgrade() {
                apply_player_episode_selector(&ui, &ui_weak, projection);
            }
        });
    }

    fn select_episode_season(
        &self,
        player: &Player,
        streams: &StreamsBucket,
        season: i32,
        ui: &slint::Weak<MainWindow>,
    ) {
        let Some(projection) = player_episode_selector_projection(player, streams, Some(season))
        else {
            return;
        };
        {
            let mut session = lock_session(&self.session);
            session.episode_selector_meta_id = Some(projection.meta_id);
            session.episode_selector_video_id = Some(projection.active_video_id.clone());
            session.episode_selector_season = Some(projection.active_season);
            session.episode_selector_fingerprint = None;
        }
        self.sync_episode_selector(player, streams, ui);
    }

    fn step_episode_season(
        &self,
        player: &Player,
        streams: &StreamsBucket,
        direction: i32,
        ui: &slint::Weak<MainWindow>,
    ) {
        let requested_season = lock_session(&self.session).episode_selector_season;
        let Some(projection) =
            player_episode_selector_projection(player, streams, requested_season)
        else {
            return;
        };
        let season = crate::models::details::adjacent_series_season(
            &projection.seasons,
            projection.active_season,
            direction,
        );
        self.select_episode_season(player, streams, season, ui);
    }

    pub(crate) fn refresh_discord_activity(&self) {
        let state = read_state(&self.state).clone();
        if !state.loaded {
            return;
        }
        let media = self.core.model().ok().and_then(|model| {
            project_core_playback_state(&model, 0, false, true, false, false).media
        });
        if let Some(media) = media.as_ref() {
            publish_discord_playback(&state, &self.session, &self.discord_rpc, media, true);
        }
    }

    #[tracing::instrument(skip_all)]
    #[cfg_attr(feature = "profiling", hotpath::measure)]
    pub fn sync_player(
        &self,
        player: &Player,
        streams: &StreamsBucket,
        addon_names: &[(String, String)],
        ui: &slint::Weak<MainWindow>,
        navigation: &NavigationController,
    ) {
        // Per-model-update while the player is visible, so it is a `debug_span!`
        // for the same reason as the event loop's spans.
        let _span = tracing::debug_span!("sync_player").entered();
        if !navigation.is_player_visible() {
            return;
        }
        if player.selected.as_ref().is_some_and(|selected| lock_session(&self.session).has_skipped_release(selected)) {
            return;
        }
        if player.selected.as_ref().is_some_and(crate::preferred_source::release_rejected) {
            let already_handled = lock_session(&self.session).startup_trace.as_ref().is_some_and(|trace| trace.source_rejected);
            if !already_handled {
                show_player_error(ui, "To źródło zostało odrzucone.".to_owned());
            }
            return;
        }
        let route_revision = navigation.snapshot().revision;
        let source = source_file_identity(player);
        let source_hash = source.as_ref().map(|(hash, _)| hash.clone());
        let source_file_index = player.selected.as_ref().and_then(|selected| match &selected.stream.source {
            StreamSource::Torrent { file_idx, .. } => file_idx.map(|index| index as usize),
            _ => None,
        });
        let source_selection = source.map(|(_, selection)| selection);
        let source_episode_id = torrent_episode_id(player).map(str::to_owned);
        let player_meta = player.meta_item.as_ref()
            .and_then(|resource| resource.content.as_ref().and_then(Loadable::ready));
        let metadata_runtime = player_meta.and_then(|meta| {
            let request = player.selected.as_ref()?.meta_request.as_ref()?;
            if meta.preview.id != request.path.id { return None; }
            meta.preview.runtime.as_deref()
        });
        let source_episode_runtime = source_episode_id.as_ref()
            .and(player_meta).and_then(|meta| meta.preview.runtime.clone());
        let source_episode_date = source_episode_id.as_deref().and_then(|id| {
            let session = lock_session(&self.session);
            if session.url.is_some() && session.source_file_selection == source_selection
                && !session.reload_requested
            {
                return session.source_episode_date;
            }
            drop(session);
            let Some(Loadable::Ready(meta)) = player.meta_item.as_ref()
                .and_then(|resource| resource.content.as_ref()) else { return None; };
            crate::playback::episode_air_date(meta, id)
        });
        {
            let mut session = lock_session(&self.session);
            if session.source_file_selection != source_selection {
                session.source_file_approval = None;
                if let Some(ui) = ui.upgrade() {
                    clear_unsafe_source_prompt(&ui);
                }
            }
        }
        self.sync_statistics_poll(player);
        if let Some(ui_upgraded) = ui.upgrade() {
            let estimate = metadata_runtime.and_then(stream_ranking::torrent_selection::runtime_minutes)
                .map_or(0.0, |minutes| f32::from(minutes) * 60.0);
            ui_upgraded.set_player_startup_duration_estimate(estimate);
            let model_guard = self.core.model().ok();
            let library = model_guard.as_ref().map(|m| &m.ctx.library);
            let playing_id = selected_player_video_id(player);
            if let Some(formatted_title) = format_player_title(player, library)
                && !formatted_title.is_empty()
                && ui_upgraded.get_player_title().as_str() != formatted_title
            {
                ui_upgraded.set_player_title(formatted_title.into());
            }
            // Binge/next loads update core selection without going through the
            // stream-picker callbacks that normally refresh stream-name chrome.
            let pending_position = {
                let current = lock_session(&self.session);
                (!playing_id.is_empty() && current.loaded_video_id != playing_id).then(|| {
                    current.pending_startup_position.as_ref()
                        .filter(|(id, _)| id == &playing_id).map(|(_, seconds)| *seconds)
                })
            };
            if let Some(position) = pending_position {
                ui_upgraded.set_player_duration_seconds(0.0);
                ui_upgraded.set_player_startup_position_seconds(position.or_else(|| resume_time(player)).unwrap_or_default() as f32);
            }
            if !playing_id.is_empty()
                && ui_upgraded.get_player_active_video_id().as_str() != playing_id
            {
                apply_player_selection_chrome(&ui_upgraded, &self.core);
            } else if let Some(selected) = player.selected.as_ref() {
                let stream_name = selected
                    .stream
                    .description
                    .as_deref()
                    .or(selected.stream.name.as_deref())
                    .unwrap_or_default();
                if !stream_name.is_empty()
                    && ui_upgraded.get_player_stream_name().as_str() != stream_name
                {
                    ui_upgraded.set_player_stream_name(stream_name.into());
                }
            }
        }
        let Some(Loadable::Ready((stream_urls, converted))) = player.stream.as_ref() else {
            self.sync_episode_selector(player, streams, ui);
            if let Some(Loadable::Err(error)) = player.stream.as_ref() {
                let message = format!("Could not resolve this stream: {error}");
                if finish_unresolved_comparison(&self.session, player.selected.as_ref(), ui, &message) {
                    return;
                }
                fail_over_or_show_error(
                    ui,
                    &self.core,
                    &self.session,
                    message,
                );
            }
            return;
        };
        let Some(url) = youtube_watch_url(converted).or_else(|| {
            let mut url = stream_urls.streaming_url.clone()?;
            if matches!(&converted.source, stremio_core::types::streams::ConvertedStreamSource::Torrent { .. })
                && let Some(request) = player.selected.as_ref().and_then(|selected| selected.stream_request.as_ref())
                && request.path.r#type == "series"
            {
                url.query_pairs_mut().append_pair(
                    stream_ranking::torrent_selection::PLAYBACK_EPISODE_QUERY,
                    &request.path.id,
                );
                if let Some(selections) = crate::playback::PlaybackSelections::global() {
                    for name in selections.names_for_episode(&request.path.id) {
                        url.query_pairs_mut().append_pair(
                            stream_ranking::torrent_selection::PLAYBACK_SERIES_NAME_QUERY, &name,
                        );
                    }
                }
                if let Some(date) = source_episode_date {
                    url.query_pairs_mut().append_pair(
                        stream_ranking::torrent_selection::PLAYBACK_EPISODE_DATE_QUERY,
                        &date.to_string(),
                    );
                }
            }
            Some(url.to_string())
        })
        else {
            let message = "This stream does not provide a playable URL.";
            if finish_unresolved_comparison(&self.session, player.selected.as_ref(), ui, message) {
                return;
            }
            fail_over_or_show_error(
                ui,
                &self.core,
                &self.session,
                message.to_owned(),
            );
            return;
        };

        let resume_at = resume_time(player);
        let playing_video_id = selected_player_video_id(player);
        let pending_load = {
            let mut session = lock_session(&self.session);
            if navigation.snapshot().revision != route_revision || !navigation.is_player_visible() {
                return;
            }
            if session
                .next_episode_preparation
                .as_ref()
                .is_some_and(|pending| !pending.belongs_to(&playing_video_id))
            {
                session.next_episode_preparation = None;
            }
            if session.next_episode_preparation_skipped.as_ref()
                .is_some_and(|skipped| skipped != &playing_video_id)
            {
                session.next_episode_preparation_skipped = None;
            }
            if session.source_file_selection != source_selection {
                if let Some(previous_hash) = session.source_file_hash.as_deref() {
                    if !session.watched_play_noted {
                        if source_hash.as_deref() != Some(previous_hash) {
                            stream_server::cache_cleaner::abandon_source(previous_hash);
                        }
                    } else {
                        let filename = stream_server::resolved_playback_filename(
                            previous_hash, session.source_file_index, session.source_episode_id.as_deref(),
                        ).or_else(|| read_state(&self.state).filename.clone());
                        crate::watched_cache::note_closed(previous_hash, filename.as_deref());
                    }
                }
                session.watched_play_noted = false;
            }
            if let Some(hash) = source_hash.as_deref() {
                stream_server::playback_cache::set_playing(hash, true);
            }
            session.source_file_hash = source_hash;
            session.source_file_index = source_file_index;
            session.source_episode_id = source_episode_id;
            session.source_episode_date = source_episode_date;
            session.source_episode_runtime = source_episode_runtime;
            session.original_audio_language = player.meta_item.as_ref()
                .and_then(|resource| resource.content.as_ref())
                .and_then(|content| match content {
                    Loadable::Ready(meta) => {
                        let hints = &meta.preview.behavior_hints.other;
                        hints.get("originalLanguage").or_else(|| hints.get("original_language"))
                            .and_then(serde_json::Value::as_str).map(str::to_owned)
                    }
                    _ => None,
                });
            session.source_file_selection = source_selection;
            let comparison = take_startup_comparison(&mut session, player.selected.as_ref());
            let testing = comparison.is_some();
            let wait_without_limit = session.pending_startup_wait.as_ref().is_some_and(|selected| Some(selected) == player.selected.as_ref());
            if wait_without_limit { session.pending_startup_wait = None; }
            if !testing && !wait_without_limit && session.url.as_deref() == Some(url.as_str())
                && session.loaded_video_id == playing_video_id && !session.reload_requested
            {
                None
            } else {
                session.reload_requested = false;
                if let Some(task) = session.tidb_task.take() {
                    task.abort();
                }
                if let Some(task) = session.recovery_task.take() {
                    task.abort();
                }
                session.recovery.reset_for_source();
                let preserve_end_timer = session.preserve_end_timer_for_next_load;
                session.preserve_end_timer_for_next_load = false;
                if !preserve_end_timer
                    && session.sleep_timer.as_ref().is_some_and(|timer| {
                        matches!(
                            timer.mode,
                            crate::player_features::SleepMode::EndOfCurrent
                                | crate::player_features::SleepMode::EndOfNext
                        )
                    })
                {
                    cancel_sleep_timer(&mut session);
                }
                session.playback_generation = session.playback_generation.wrapping_add(1);
                session.url = Some(url.clone());
                let same_video = session.loaded_video_id == playing_video_id;
                if !same_video {
                    session.skipped_releases.clear();
                }
                if !same_video || testing {
                    session.startup_position = None;
                }
                if let Some((id, seconds)) = session.pending_startup_position.take()
                    && id == playing_video_id && !testing
                {
                    session.startup_position = Some(seconds);
                }
                session.loaded_video_id.clone_from(&playing_video_id);
                session.begin_subtitle_source();
                let switch_position = session.stream_switch_position.take().filter(|_| same_video);
                if !same_video {
                    session.pending_pause_restore = None;
                }
                let start_at = if testing {
                    session.pending_pause_restore = None;
                    None
                } else {
                    switch_position.or(resume_at)
                };
                let requested_position = session.startup_position.or(start_at).unwrap_or_default();
                session.last_time = requested_position.round().max(0.0) as u64;
                session.last_time_dispatch = None;
                session.last_paused = None;
                session.last_video_params = None;
                session.video_hash_resolved = false;
                session.cached_video_hash = None;
                session.load_requested_at = Some(Instant::now());
                session.last_discord_activity = None;
                session.last_discord_projection_at = None;
                session.last_discord_paused = None;
                session.tidb_fetched_id = None;
                session.tidb_segments.clear();
                let clicked_at = crate::playback::PlaybackSelections::global().and_then(|s| s.take_startup_clicked_at());
                // A source that fails before it loads (e.g. an addon's link to a web page)
                // still hands over to the next one: keep that session's trace, or start it here.
                if session.failover_in_flight && !testing && session.startup_trace.is_some() {
                    session.failover_in_flight = false;
                } else {
                    if let Some(trace) = session.startup_trace.take() {
                        trace.event("session_end", serde_json::json!({"reason":"replaced", "outcome":trace.outcome()}));
                    }
                    if let Some(selections) = crate::playback::PlaybackSelections::global() {
                        selections.reset_source_previews();
                    }
                    let trace = if let Some(comparison) = comparison {
                        comparison.into_trace()
                    } else {
                        let mode = crate::config::with_config(|config| config.playback_startup_mode);
                        let mut trace = crate::startup_diagnostics::StartupTrace::new(clicked_at, mode);
                        trace.source_preference = crate::playback::PlaybackSelections::global()
                            .map(|selections| selections.source_preference())
                            .unwrap_or_default().key();
                        trace.apply_test_settings();
                        trace
                    };
                    session.failover_in_flight = false;
                    session.startup_ready_pending = !trace.is_test_run();
                    session.startup_trace = Some(trace);
                    session.startup_retry_candidate = None;
                    session.startup_retry_used = false;
                    session.startup_user_paused = false;
                    stream_server::disk_pressure::clear();
                }
                if let Some(trace) = session.startup_trace.as_mut() {
                    trace.wait_without_limit = wait_without_limit;
                    let selected = player.selected.as_ref();
                    let context = selected.and_then(|selected| crate::playback::PlaybackSelections::global()?.history_context(selected));
                    let (configuration, _quality_policy, version) = context.map(|(key,q,v)| (Some(key),q,v)).unwrap_or_default();
                    let details = crate::playback::PlaybackSelections::global().map(|s| s.startup_details()).unwrap_or_default();
                    let quality = details.get("quality").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
                    if trace.attempt == 0 { trace.event("session_start", serde_json::json!({
                        "clock_origin":"watch_clicked", "source_previews_enabled":source_previews_enabled(),
                        "source_tuning_enabled":source_tuning_enabled(),
                        "source_refresh_enabled":source_refresh_enabled(),
                        "source_refill_deferral_enabled":source_refill_deferral_enabled(),
                        "source_handoff_enabled":source_handoff_enabled(),
                        "live_handoff_confirmation_ms":trace.preview_schedule.live_handoff_confirmation_ms()
                    })); }
                    // Keep the add-on release identity even if debrid resolves it
                    // into a temporary HTTPS URL before reaching the player.
                    let source_id = selected.and_then(|selected| crate::playback::PlaybackSelections::global()?.source_identity_for(selected))
                        .or_else(|| selected.and_then(crate::preferred_source::identity));
                    trace.begin_attempt(requested_position, configuration,
                        source_id, quality, version);
                    let (transport, host) = match selected.map(|selected| &selected.stream.source) {
                        Some(StreamSource::Torrent { .. }) => ("torrent", None),
                        Some(StreamSource::Url { url }) if matches!(url.scheme(), "http" | "https") => ("http", url.host_str()),
                        _ => ("other", None),
                    };
                    let release = details.get("release").and_then(serde_json::Value::as_str)
                        .filter(|release| !release.trim().is_empty())
                        .or_else(|| selected.and_then(|selected| selected.stream.name.as_deref()))
                        .unwrap_or_default();
                    let provider = details.get("provider").and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    trace.add_source_metrics(release, provider, transport, host);
                    let mut details = details;
                    if let Some(details) = details.as_object_mut() {
                        details.insert("effective_transport".into(), serde_json::json!(transport));
                    }
                    trace.event("candidate_rank", details);
                }
                let player_url = session.startup_http_url(url.clone());
                Some((session.playback_generation, session.subtitle_epoch, player_url, start_at,
                    session.startup_position, wait_without_limit))
            }
        };
        if let Some((generation, load_token, url, start_at, startup_position, wait_without_limit)) = pending_load {
            // Track IDs and cue delays belong to the previous file/subtitle pack.
            // Leaving them lets restore_stream_state re-apply a stale aid/sid or
            // a sticky sub-delay that no longer matches the new rip.
            update_stream_state(&self.core, |stream_state| {
                stream_state.audio_track = None;
                stream_state.subtitle_track = None;
                stream_state.subtitle_delay = None;
                stream_state.audio_delay = None;
            });
            log_command(
                self.controller
                    .send(PlaybackCommand::SetAbLoop { a: None, b: None }),
            );
            self.thumbnails.begin_load(generation);
            let load_queued = send_or_show(
                &self.controller,
                PlaybackCommand::Load {
                    url: crate::local_media::media_url_for_player(url),
                    start_at: start_at.filter(|_| startup_position.is_none()),
                    load_token,
                    wait_without_limit,
                },
                ui,
            );
            if load_queued && let Some(seconds) = startup_position {
                log_command(self.controller.send(PlaybackCommand::SeekWhenLoaded { seconds, load_token }));
            }
            {
                let current = lock_session(&self.session);
                if current.playback_generation == generation {
                    current.trace_player_load_dispatch(load_token, load_queued);
                }
            }
            if lock_session(&self.session).startup_trace.is_some() {
                arm_stall_failover_watch(ui.clone(), self.session.clone(), self.state.clone(), self.controller.clone(), self.core.clone(), generation);
            } else {
                cancel_stall_watch(&mut lock_session(&self.session));
            }
            let ui_for_update = ui.clone();
            let navigation_for_update = navigation.clone();
            let session_for_update = self.session.clone();
            let state_for_update = self.state.clone();
            let playback = read_state(&self.state);
            let volume = playback.volume as f32;
            let muted = playback.muted;
            let _ = slint::invoke_from_event_loop(move || {
                if navigation_for_update.snapshot().revision != route_revision
                    || !navigation_for_update.is_player_visible()
                {
                    return;
                }
                if let Some(ui) = ui_for_update.upgrade() {
                    let position = {
                        let current = lock_session(&session_for_update);
                        if current.playback_generation != generation { return; }
                        current.startup_position.or(start_at).unwrap_or_default()
                    };
                    let duration = {
                        let state = read_state(&state_for_update);
                        if state.load_token == load_token { state.duration.max(0.0) } else { 0.0 }
                    };
                    ui.set_player_startup_position_seconds(position as f32);
                    ui.set_player_duration_seconds(duration as f32);
                    ui.set_player_total_time_str(format_time(duration).into());
                    ui.set_player_error("".into());
                    ui.set_player_searching_sources(false);
                    ui.set_player_video_frame(slint::Image::default());
                    ui.set_player_has_video_frame(false);
                    ui.set_player_manual_subdl_available(false);
                    ui.set_player_loading(true);
                    ui.set_player_buffering(false);
                    ui.set_player_buffering_percent(0.0);
                    ui.set_player_startup_download(Default::default());
                    ui.set_player_download_progress_known(false);
                    ui.set_player_download_speed("".into());
                    ui.set_player_stream_progress(0.0);
                    ui.set_player_ab_loop_a(-1.0);
                    ui.set_player_ab_loop_b(-1.0);
                    // Delays belong to the previous rip/subtitle pack.
                    ui.set_player_subtitle_delay_seconds(0.0);
                    ui.set_player_audio_delay_seconds(0.0);
                    // Re-assert UI mute/volume from the live mpv mirror so a
                    // sticky mute in either direction cannot desync the chrome.
                    ui.set_player_volume(volume);
                    ui.set_player_muted(muted);
                }
            });
        }
        show_source_file_review(ui, &self.core, &self.session);
        self.sync_episode_selector(player, streams, ui);
        if !navigation.is_player_visible() {
            return;
        }
        let (subtitle_generation, pending_subtitles) = {
            let mut session = lock_session(&self.session);
            if session.polish_subtitle_search.media_id.is_none() {
                session.polish_subtitle_search.media_id = player.selected.as_ref()
                    .and_then(|selected| selected.stream_request.as_ref())
                    .map(|request| request.path.id.clone());
            }
            session.polish_subtitle_search.providers_pending = player.subtitles.iter()
                .any(|resource| matches!(&resource.content, None | Some(Loadable::Loading)));
            let search = &mut session.polish_subtitle_search;
            for resource in &player.subtitles {
                let outcome = match &resource.content {
                    Some(Loadable::Ready(tracks)) if tracks.iter().any(|track|
                        crate::subtitle_policy::language_key(&track.lang) == "pol") => "has_polish",
                    Some(Loadable::Ready(_)) => "no_polish",
                    Some(Loadable::Err(_)) => "provider_error",
                    _ => continue,
                };
                let base = resource.request.base.as_str();
                if search.reported_providers.insert((base.to_owned(), outcome)) {
                    tracing::info!(media_id = ?search.media_id, provider = %addon_origin(base, addon_names),
                        outcome, "addon subtitle search completed");
                }
            }
            session.register_subtitles(collect_player_subtitles(player, addon_names));
            (session.subtitle_load_key(), session.take_pending_subtitles())
        };
        send_external_subtitles(&self.controller, pending_subtitles, ui, &self.session, subtitle_generation);
    }

    fn install_callbacks(
        &self,
        ui: &MainWindow,
        core: &Arc<Runtime<DesktopEnv, AppModel>>,
        navigation: NavigationController,
    ) {
        let pip_controller = Rc::new(RefCell::new(
            crate::player_features::PipController::default(),
        ));

        ui.on_player_activity({
            let bridge = self.clone();
            let weak_ui = ui.as_weak();
            move || {
                if let Some(ui) = weak_ui.upgrade() {
                    reset_autohide_timer(&ui, &bridge.autohide_task, &bridge.runtime_handle);
                }
            }
        });

        ui.on_player_toggle_pause({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let session = self.session.clone();
            move || {
                let player_paused = read_state(&state).paused;
                let paused = {
                    let mut current = lock_session(&session);
                    let can_pause = current.startup_trace.as_ref()
                        .map_or(current.media_loaded, |trace| trace.first_frame);
                    let paused = stream_ranking::playback_policy::pause_target(can_pause, player_paused);
                    current.startup_user_paused = paused;
                    if let Some(restore) = current.pending_pause_restore.as_mut() {
                        *restore = paused;
                    }
                    if let Some(trace) = current.startup_trace.as_ref() {
                        trace.event("pause_requested", serde_json::json!({
                            "first_frame_seen":can_pause, "player_paused":player_paused, "requested_paused":paused
                        }));
                    }
                    paused
                };
                log_command(controller.send(PlaybackCommand::SetPaused(paused)));
            }
        });

        ui.on_player_refresh_startup_source_stats({
            let session = self.session.clone();
            let weak_ui = ui.as_weak();
            let previous_rows = RefCell::new(Vec::new());
            move || {
                let Some(ui) = weak_ui.upgrade() else { return; };
                let (rows, scale) = {
                    let current = lock_session(&session);
                    startup_source_rows(current.startup_trace.as_ref())
                };
                let mut previous_rows = previous_rows.borrow_mut();
                if *previous_rows != rows {
                    previous_rows.clone_from(&rows);
                    ui.set_player_startup_source_rows(ModelRc::new(VecModel::from(rows)));
                    ui.set_player_startup_source_scale(scale);
                }
            }
        });

        ui.on_player_seek({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let session = self.session.clone();
            let core = core.clone();
            let weak_ui = ui.as_weak();
            move |progress| {
                let state = read_state(&state).clone();
                if !progress.is_finite() || !state.duration.is_finite() || state.duration <= 0.0 { return; }
                let time = state.duration * f64::from(progress.clamp(0.0, 1.0));
                if let Some(ui) = weak_ui.upgrade() && !ui.get_player_has_video_frame() {
                    let load_token = lock_session(&session).subtitle_epoch;
                    if load_token == state.load_token {
                        set_startup_position(&ui, &session, &controller, time);
                    }
                    return;
                }
                lock_session(&session).record_user_seek(time, state.paused);
                log_command(controller.send(PlaybackCommand::SeekAbsolute(time)));
                dispatch_player(
                    &core,
                    ActionPlayer::Seek {
                        time: time.round().max(0.0) as u64,
                        duration: state.duration.round().max(0.0) as u64,
                        device: PLAYER_DEVICE.to_owned(),
                    },
                );
            }
        });

        ui.on_player_startup_seek({
            let controller = self.controller.clone();
            let session = self.session.clone();
            let weak_ui = ui.as_weak();
            move |seconds| {
                if let Some(ui) = weak_ui.upgrade() {
                    set_startup_position(&ui, &session, &controller, f64::from(seconds));
                }
            }
        });

        ui.on_player_seek_relative({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let session = self.session.clone();
            let core = core.clone();
            move |seconds| {
                let state = read_state(&state).clone();
                let time = (state.time + f64::from(seconds)).clamp(0.0, state.duration.max(0.0));
                lock_session(&session).record_user_seek(time, state.paused);
                log_command(controller.send(PlaybackCommand::SeekRelative(f64::from(seconds))));
                dispatch_player(
                    &core,
                    ActionPlayer::Seek {
                        time: time.round().max(0.0) as u64,
                        duration: state.duration.round().max(0.0) as u64,
                        device: PLAYER_DEVICE.to_owned(),
                    },
                );
            }
        });

        ui.on_player_change_volume({
            let controller = self.controller.clone();
            move |volume| {
                log_command(controller.send(PlaybackCommand::SetVolume(f64::from(volume))))
            }
        });

        ui.on_player_toggle_mute({
            let controller = self.controller.clone();
            let state = self.state.clone();
            move || {
                let muted = !read_state(&state).muted;
                log_command(controller.send(PlaybackCommand::SetMuted(muted)));
            }
        });

        ui.on_player_change_audio({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let core = core.clone();
            let session = self.session.clone();
            move |index| {
                lock_session(&session).manual_audio_selection = true;
                let track = usize::try_from(index)
                    .ok()
                    .and_then(|index| read_state(&state).audio_tracks.get(index).cloned());
                let track_id = track.as_ref().map(|track| track.id.clone());
                log_command(controller.send(PlaybackCommand::SetAudioTrack(track_id)));
                update_stream_state(&core, |stream_state| {
                    stream_state.audio_track = track.map(|track| AudioTrack {
                        id: track.id,
                        language: track.language,
                    });
                });
            }
        });

        ui.on_player_change_subtitle({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let core = core.clone();
            let session = self.session.clone();
            move |index| {
                let (track, duration, previous) = {
                    let snapshot = read_state(&state);
                    let track = usize::try_from(index)
                        .ok()
                        .and_then(|index| snapshot.subtitle_tracks.get(index).cloned());
                    (track, snapshot.duration, snapshot.active_subtitle_track.clone())
                };
                let track_id = track.as_ref().map(|track| track.id.clone());
                {
                    let mut current = lock_session(&session);
                    current.manual_subtitle_selection = true;
                    // A speed chosen by hand belongs to the subtitle it fixed;
                    // another subtitle starts again from the automatic choice.
                    if track_id != previous {
                        current.subtitle_speed_mode = SubtitleSpeedMode::Auto;
                    }
                }
                tracing::info!(
                    track = ?track_id,
                    language = ?track.as_ref().and_then(|track| track.language.clone()),
                    origin = ?track.as_ref().and_then(|track| subtitle_origin(track.source_url.as_deref())),
                    fit = track.as_ref().map_or("none", |track| subtitle_fit(track, duration).log_name()),
                    "subtitle_track_changed_by_user"
                );
                log_command(controller.send(PlaybackCommand::SetSubtitleTrack(track_id)));
                update_stream_state(&core, |stream_state| {
                    stream_state.subtitle_track = track.map(|track| SubtitleTrack {
                        id: track.id,
                        embedded: !track.external,
                        language: track.language,
                    });
                });
            }
        });

        ui.on_player_retry_polish_subtitles({
            let controller = self.controller.clone();
            let session = self.session.clone();
            let weak = ui.as_weak();
            move || {
                let key = lock_session(&session).subtitle_load_key();
                maybe_lookup_subdl(&controller, &weak, &session, key, true, true);
            }
        });
        ui.on_player_use_manual_subdl({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let session = self.session.clone();
            let weak = ui.as_weak();
            move || {
                let mut current = lock_session(&session);
                if !current.media_loaded { return; }
                let Some(local) = current.polish_subtitle_search.manual_subdl.as_ref() else { return; };
                let url = local.url.clone();
                let replacements = local.replacements;
                let track = read_state(&state).subtitle_tracks.iter()
                    .find(|track| track.title.as_deref() == Some(SUBDL_MANUAL_LABEL))
                    .map(|track| track.id.clone());
                current.manual_subtitle_selection = true;
                if let Some(track) = track {
                    log_command(controller.send(PlaybackCommand::SetSubtitleTrack(Some(track))));
                } else {
                    add_subdl_track(&controller, &weak, crate::subtitle_download::LocalSubtitle { url, replacements },
                        SUBDL_MANUAL_LABEL, true);
                }
            }
        });

        ui.on_player_change_secondary_subtitle({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let weak = ui.as_weak();
            move |index| {
                let snapshot = read_state(&state).clone();
                let track_id = usize::try_from(index)
                    .ok()
                    .and_then(|index| snapshot.subtitle_tracks.get(index))
                    .map(|track| track.id.clone());
                if track_id.as_ref() == snapshot.active_subtitle_track.as_ref() {
                    queue_player_status(&weak, "Primary and secondary subtitles must be different");
                    return;
                }
                log_command(controller.send(PlaybackCommand::SetSecondarySubtitleTrack(track_id)));
            }
        });

        ui.on_player_change_subtitle_delay({
            let controller = self.controller.clone();
            let core = core.clone();
            move |seconds| {
                let milliseconds = (f64::from(seconds) * 1_000.0).round() as i64;
                tracing::info!(milliseconds, "subtitle_delay_changed_by_user");
                log_command(controller.send(PlaybackCommand::SetSubtitleDelay(milliseconds)));
                update_stream_state(&core, |stream_state| {
                    stream_state.subtitle_delay = Some(milliseconds);
                });
            }
        });

        ui.on_player_cycle_subtitle_speed({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let session = self.session.clone();
            let weak = ui.as_weak();
            move || {
                {
                    let mut current = lock_session(&session);
                    current.subtitle_speed_mode = current.subtitle_speed_mode.next();
                }
                let snapshot = read_state(&state).clone();
                apply_subtitle_speed(&snapshot, &session, &controller, &weak);
            }
        });

        ui.on_player_change_subtitle_size({
            let controller = self.controller.clone();
            let core = core.clone();
            move |percent| {
                let percent = percent.clamp(50.0, 250.0);
                log_command(controller.send(PlaybackCommand::SetSubtitleScale(
                    f64::from(percent) / 100.0,
                )));
                update_stream_state(&core, |stream_state| {
                    stream_state.subtitle_size = Some(percent);
                });
            }
        });

        ui.on_player_change_subtitle_offset({
            let controller = self.controller.clone();
            let core = core.clone();
            move |percent| {
                let percent = percent.clamp(0.0, 100.0);
                log_command(
                    controller.send(PlaybackCommand::SetSubtitlePosition(f64::from(
                        100.0 - percent,
                    ))),
                );
                update_stream_state(&core, |stream_state| {
                    stream_state.subtitle_offset = Some(percent);
                });
            }
        });

        ui.on_player_change_secondary_subtitle_size({
            let controller = self.controller.clone();
            move |percent| {
                let percent = percent.clamp(50.0, 200.0);
                log_command(controller.send(PlaybackCommand::SetSecondarySubtitleScale(
                    f64::from(percent) / 100.0,
                )));
            }
        });

        ui.on_player_change_secondary_subtitle_offset({
            let controller = self.controller.clone();
            move |percent| {
                let percent = percent.clamp(0.0, 100.0);
                log_command(
                    controller.send(PlaybackCommand::SetSecondarySubtitlePosition(f64::from(
                        100.0 - percent,
                    ))),
                );
            }
        });

        ui.on_player_change_audio_delay({
            let controller = self.controller.clone();
            let core = core.clone();
            move |seconds| {
                let milliseconds = (f64::from(seconds) * 1_000.0).round() as i64;
                log_command(controller.send(PlaybackCommand::SetAudioDelay(milliseconds)));
                update_stream_state(&core, |stream_state| {
                    stream_state.audio_delay = Some(milliseconds);
                });
            }
        });

        ui.on_player_change_speed({
            let controller = self.controller.clone();
            let core = core.clone();
            move |speed| {
                log_command(controller.send(PlaybackCommand::SetSpeed(f64::from(speed))));
                update_stream_state(&core, |stream_state| {
                    stream_state.playback_speed = Some(speed);
                });
            }
        });

        ui.on_player_change_video_scale({
            let controller = self.controller.clone();
            move |mode| {
                let mode = u8::try_from(mode).unwrap_or_default() % 3;
                log_command(controller.send(PlaybackCommand::SetVideoScale(mode)));
            }
        });

        ui.on_player_change_shader_preset({
            let controller = self.controller.clone();
            let ui_weak = ui.as_weak();
            let shader_coordinator = self.shaders.clone();
            move |preset_idx| {
                let preset = crate::shaders::preset_from_ui(preset_idx);
                let update = {
                    let mut coordinator = lock_shader_coordinator(&shader_coordinator);
                    coordinator.select(preset)
                };
                let Some(update) = update else {
                    return;
                };
                dispatch_shader_update(&controller, &ui_weak, update);

                let mut cfg = crate::config::load_config();
                cfg.active_shader_preset = preset as u8;
                cfg.shaders_enabled = preset != crate::shaders::ShaderPreset::Off;
                crate::config::save_config(&cfg);
            }
        });

        ui.on_player_set_ab_loop_point({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let weak = ui.as_weak();
            move |action| {
                let snapshot = read_state(&state).clone();
                let time = snapshot.time.max(0.0);
                let (a, b) = match action {
                    0 => {
                        let b = snapshot.ab_loop_b.filter(|b| *b - time >= 0.25);
                        (Some(time), b)
                    }
                    1 => {
                        let Some(a) = snapshot.ab_loop_a else {
                            queue_player_status(&weak, "Set point A before point B");
                            return;
                        };
                        if time - a < 0.25 {
                            queue_player_status(
                                &weak,
                                "Point B must be at least 0.25 seconds after A",
                            );
                            return;
                        }
                        (Some(a), Some(time))
                    }
                    2 => (None, None),
                    _ => return,
                };
                log_command(controller.send(PlaybackCommand::SetAbLoop { a, b }));
            }
        });

        ui.on_player_set_sleep_timer({
            let controller = self.controller.clone();
            let session = self.session.clone();
            let runtime_handle = self.runtime_handle.clone();
            let weak = ui.as_weak();
            move |value| {
                let mode = crate::player_features::SleepMode::from_ui_value(value);
                {
                    let mut current = lock_session(&session);
                    cancel_sleep_timer(&mut current);
                }
                let Some(mode) = mode else {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_player_sleep_timer_label("".into());
                        ui.set_player_status_message("Sleep timer cancelled".into());
                    }
                    return;
                };

                let timer = crate::player_features::SleepTimerState::new(mode);
                let cancellation = timer.cancellation.clone();
                let label = timer.mode.label();
                lock_session(&session).sleep_timer = Some(timer);
                if let Some(ui) = weak.upgrade() {
                    ui.set_player_sleep_timer_label(label.into());
                    ui.set_player_status_message("Sleep timer set".into());
                }

                let crate::player_features::SleepMode::After(duration) = mode else {
                    return;
                };
                let controller = controller.clone();
                let session_for_task = session.clone();
                let weak_for_task = weak.clone();
                let task = runtime_handle.spawn(async move {
                    tokio::select! {
                        _ = cancellation.cancelled() => return,
                        _ = tokio::time::sleep(duration) => {}
                    }
                    log_command(controller.send(PlaybackCommand::SetPaused(true)));
                    {
                        let mut current = lock_session(&session_for_task);
                        current.sleep_timer = None;
                        current.sleep_task = None;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_for_task.upgrade() {
                            ui.set_player_sleep_timer_label("".into());
                            ui.set_player_status_message("Sleep timer finished".into());
                        }
                    });
                });
                lock_session(&session).sleep_task = Some(task);
            }
        });

        ui.on_player_capture_frame({
            let controller = self.controller.clone();
            let directory = self.capture_directory.clone();
            let sequence = self.capture_sequence.clone();
            let weak = ui.as_weak();
            move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let request_id = sequence.fetch_add(1, Ordering::Relaxed);
                let episode = ui.get_player_active_video_id();
                let path = crate::player_features::capture_path(
                    directory.as_path(),
                    ui.get_player_title().as_str(),
                    (!episode.is_empty()).then_some(episode.as_str()),
                    chrono::Utc::now(),
                    request_id,
                );
                log_command(controller.send(PlaybackCommand::CaptureFrame {
                    request_id,
                    path,
                    include_subtitles: true,
                }));
            }
        });

        ui.on_player_reveal_last_capture({
            let session = self.session.clone();
            move || {
                let path = lock_session(&session).last_capture_path.clone();
                let Some(path) = path else {
                    return;
                };
                let reveal_target = path.parent().unwrap_or(path.as_path());
                if let Err(error) = open::that(reveal_target) {
                    tracing::error!(%error, path = %reveal_target.display(), "failed to reveal frame capture");
                }
            }
        });

        ui.on_player_cycle_hdr_mode({
            let controller = self.controller.clone();
            let weak = ui.as_weak();
            move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let (mode, index) = match ui.get_player_hdr_mode() {
                    0 => (HdrMode::Passthrough, 1),
                    1 => (HdrMode::ToneMap, 2),
                    2 => (HdrMode::Disabled, 3),
                    _ => (HdrMode::Auto, 0),
                };
                ui.set_player_hdr_mode(index);
                log_command(controller.send(PlaybackCommand::SetHdrMode(mode)));
            }
        });

        ui.on_player_toggle_pip({
            let weak = ui.as_weak();
            let pip_controller = pip_controller.clone();
            move || {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let active = ui
                    .window()
                    .with_winit_window(|window| pip_controller.borrow_mut().toggle(window))
                    .unwrap_or(false);
                ui.set_player_pip_active(active);
                ui.set_is_fullscreen(!active && ui.window().is_fullscreen());
                ui.invoke_close_player_menus();
            }
        });

        ui.on_player_watch_unsafe_source({
            let core = core.clone();
            let session = self.session.clone();
            let weak = ui.as_weak();
            move || {
                let Some((hash, _)) = current_source_file_review(&core, &session) else {
                    return;
                };
                let Some(ui) = weak.upgrade() else { return };
                if ui.get_player_unsafe_source_hash().as_str() != hash {
                    return;
                }
                let mut current = lock_session(&session);
                if current.source_file_hash.as_deref() != Some(hash.as_str()) {
                    return;
                }
                let Some(approval) = stream_server::source_file_review::approve(&hash) else {
                    return;
                };
                if let Some(task) = current.recovery_task.take() {
                    task.abort();
                }
                current.source_file_approval = Some(approval);
                current.recovery.reset_for_source();
                drop(current);
                tracing::warn!(info_hash = %hash, "User acknowledged suspicious media filename for this playback source");
                clear_unsafe_source_prompt(&ui);
                ui.invoke_player_retry_playback();
            }
        });

        ui.on_player_end_prompt_rewatch({
            let session = self.session.clone();
            let state = self.state.clone();
            let controller = self.controller.clone();
            let weak = ui.as_weak();
            move || {
                if let Some(hash) = lock_session(&session).source_file_hash.clone() {
                    crate::watched_cache::note_played(&hash, read_state(&state).filename.as_deref());
                }
                if let Some(ui) = weak.upgrade() {
                    ui.set_player_end_prompt_step(0);
                }
                log_command(controller.send(PlaybackCommand::SeekAbsolute(0.0)));
                log_command(controller.send(PlaybackCommand::SetPaused(false)));
            }
        });

        ui.on_player_end_prompt_wont_rewatch({
            let weak = ui.as_weak();
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_player_end_prompt_step(0);
                    ui.invoke_player_close();
                }
            }
        });

        ui.on_player_end_prompt_keep({
            let weak = ui.as_weak();
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_player_end_prompt_step(0);
                    ui.invoke_player_close();
                }
            }
        });

        ui.on_player_end_prompt_delete({
            let session = self.session.clone();
            let state = self.state.clone();
            let weak = ui.as_weak();
            move || {
                let (hash, filename, whole_title) = {
                    let hash = lock_session(&session).source_file_hash.clone();
                    let filename = read_state(&state).filename.clone();
                    let whole_title = weak
                        .upgrade()
                        .is_none_or(|ui| !ui.get_player_is_series());
                    (hash, filename, whole_title)
                };
                if let Some(ui) = weak.upgrade() {
                    ui.set_player_end_prompt_step(0);
                    ui.invoke_player_close();
                }
                if let Some(hash) = hash {
                    crate::watched_cache::delete_cached_media(
                        &hash,
                        filename.as_deref(),
                        whole_title,
                    );
                }
            }
        });

        ui.on_player_skip_unsafe_source({
            let session = self.session.clone();
            let weak = ui.as_weak();
            move || {
                let Some(ui) = weak.upgrade() else { return };
                if ui.get_player_unsafe_source_hash().is_empty() {
                    return;
                }
                {
                    let mut current = lock_session(&session);
                    if let Some(task) = current.recovery_task.take() {
                        task.abort();
                    }
                }
                if skip_to_next_ranked_source(&ui, &session) {
                    return;
                }
                clear_unsafe_source_prompt(&ui);
                ui.invoke_player_close();
            }
        });

        ui.on_player_retry_playback({
            let controller = self.controller.clone();
            let core = self.core.clone();
            let state = self.state.clone();
            let session = self.session.clone();
            let weak = ui.as_weak();
            let runtime_handle = self.runtime_handle.clone();
            move || {
                let rejection = lock_session(&session).startup_trace.as_ref().filter(|trace| trace.source_rejected)
                    .map(|trace| !trace.source_skipped);
                if let Some(permanent) = rejection {
                    if let Some(ui) = weak.upgrade() { ui.invoke_player_reject_source(permanent); }
                    return;
                }
                let (wait_without_limit, pending_wait) = {
                    let current = lock_session(&session);
                    let pending = current.pending_startup_wait.is_some();
                    (pending || current.startup_trace.as_ref().is_some_and(|trace| trace.wait_without_limit), pending)
                };
                // Re-enter normal selection/load so a retry gets a fresh
                // startup budget and tries the exact confirmed release first.
                if (!wait_without_limit || pending_wait)
                    && let (Some(ui), Some(selections), Ok(model)) =
                    (weak.upgrade(), crate::playback::PlaybackSelections::global(), core.model())
                    && let Some(active) = model.player.selected.as_ref()
                        .and_then(|selection| selection.stream_request.as_ref())
                    && let Some(id) = {
                        let current = selections.current_selection_id();
                        let matches_active = |id: &str| selections.resolve(id).is_some_and(|(selected, _)| {
                            selected.stream_request.as_ref().is_some_and(|request| request.path.eq_no_extra(&active.path))
                        });
                        if matches_active(&current) {
                            Some(current)
                        } else if wait_without_limit {
                            None
                        } else {
                            selections.best_stream_id(
                                ui.get_detail_active_stream_quality().as_str(),
                                ui.get_detail_active_stream_provider().as_str(),
                            ).filter(|id| matches_active(id))
                        }
                    }
                {
                    {
                        let mut current = lock_session(&session);
                        current.resume_after_retry = true;
                        current.failover_in_flight = false;
                        current.guarded_failover = None;
                        current.startup_user_paused = false;
                    }
                    ui.set_player_error("".into());
                    ui.set_player_loading(true);
                    ui.set_player_status_message("Ponownie przygotowuję film…".into());
                    selections.log_ranked_play(&id, "play_ranked_retry", None);
                    if wait_without_limit { ui.invoke_play_stream_without_limit(id.into()); }
                    else { ui.invoke_play_stream(id.into()); }
                    return;
                }
                if pending_wait { return; }
                let snapshot = read_state(&state).clone();
                let (url, start_at, load_token, generation, watch_startup) = {
                    let mut current = lock_session(&session);
                    if current.url.is_none() { return; }
                    current.failover_in_flight = false;
                    current.guarded_failover = None;
                    current.startup_user_paused = false;
                    current.playback_generation = current.playback_generation.wrapping_add(1);
                    current.load_requested_at = Some(Instant::now());
                    current.begin_subtitle_reload();
                    let start_at = (snapshot.duration > 0.0).then_some(current.last_time.saturating_sub(3) as f64);
                    if let Some(trace) = current.startup_trace.as_mut() {
                        trace.begin_attempt(start_at.unwrap_or_default(), trace.configuration.clone(),
                            trace.source_id.clone(), trace.quality.clone(), trace.version.clone());
                    }
                    let url = current.url.clone().map(|url| current.startup_http_url(url));
                    (url, start_at, current.subtitle_epoch, current.playback_generation,
                        current.startup_trace.is_some())
                };
                let Some(url) = url else {
                    return;
                };
                if let Some(ui) = weak.upgrade() {
                    ui.set_player_error("".into());
                    ui.set_player_loading(true);
                    ui.set_player_manual_subdl_available(false);
                    ui.set_player_has_video_frame(false);
                    ui.set_player_video_frame(slint::Image::default());
                    ui.set_player_buffering(false);
                    ui.set_player_buffering_percent(0.0);
                    ui.set_player_startup_download(Default::default());
                    ui.set_player_status_message("Retrying the same source…".into());
                }
                let result = controller.send(PlaybackCommand::Load {
                    url: crate::local_media::media_url_for_player(url),
                    start_at,
                    load_token,
                    wait_without_limit,
                });
                lock_session(&session).trace_player_load_dispatch(load_token, result.is_ok());
                log_command(result);
                if watch_startup {
                    let _runtime = runtime_handle.enter();
                    arm_stall_failover_watch(weak.clone(), session.clone(), state.clone(), controller.clone(), core.clone(), generation);
                }
            }
        });

        ui.on_player_reject_source({
            let core = self.core.clone();
            let session = self.session.clone();
            let controller = self.controller.clone();
            let statistics_poll = self.statistics_poll.clone();
            let weak = ui.as_weak();
            move |permanent| {
                if let Some(ui) = weak.upgrade() {
                    reject_playing_source(&ui, &core, &session, &controller, &statistics_poll, permanent);
                }
            }
        });

        ui.on_player_choose_another_stream({
            let weak = ui.as_weak();
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_player_close();
                }
            }
        });

        ui.on_player_return_to_details({
            let weak = ui.as_weak();
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_detail_in_stream_view(false);
                    ui.invoke_player_close();
                }
            }
        });

        ui.on_player_seek_hover({
            let state = self.state.clone();
            let thumbnails = self.thumbnails.clone();
            move |progress| {
                let duration = read_state(&state).duration;
                thumbnails.hover(progress, duration);
            }
        });

        ui.on_player_seek_leave({
            let thumbnails = self.thumbnails.clone();
            move || thumbnails.leave()
        });

        ui.on_player_copy_stream_link({
            let session = self.session.clone();
            move || {
                let url = lock_session(&session).url.clone();
                let Some(url) = url else {
                    tracing::warn!("cannot copy stream link before a stream is loaded");
                    return;
                };
                let url = crate::local_media::media_url_for_player(url);
                match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(url)) {
                    Ok(()) => tracing::info!("stream link copied to clipboard"),
                    Err(error) => tracing::error!(%error, "failed to copy stream link"),
                }
            }
        });

        ui.on_player_copy_magnet_link({
            let core = core.clone();
            move || {
                let link = core.model().ok().and_then(|model| {
                    let selected = model.player.selected.as_ref()?;
                    let deep_links = stremio_core::deep_links::StreamDeepLinks::from((
                        &selected.stream,
                        model.streaming_server.base_url.as_ref(),
                        &model.ctx.profile.settings,
                    ));
                    deep_links.external_player.magnet.clone().or_else(|| {
                        if let StreamSource::Torrent { info_hash, .. } = &selected.stream.source {
                            Some(format!("magnet:?xt=urn:btih:{}", hex::encode(info_hash)))
                        } else {
                            None
                        }
                    })
                });
                let Some(link) = link else {
                    tracing::warn!("no magnet link is available for the current stream");
                    return;
                };
                match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(link)) {
                    Ok(()) => tracing::info!("magnet link copied to clipboard"),
                    Err(error) => tracing::error!(%error, "failed to copy magnet link"),
                }
            }
        });

        ui.on_player_download_subs({
            let session = self.session.clone();
            move || {
                let subtitle_url = lock_session(&session)
                    .loaded_subtitle_urls
                    .iter()
                    .next()
                    .cloned();
                let Some(subtitle_url) = subtitle_url else {
                    tracing::warn!("no downloadable external subtitle is loaded");
                    return;
                };
                let subtitle_url = crate::local_media::media_url_for_player(subtitle_url);
                if let Err(error) = open::that(&subtitle_url) {
                    tracing::error!(%error, %subtitle_url, "failed to open subtitle URL");
                }
            }
        });

        ui.on_player_open_external_player({
            let session = self.session.clone();
            move || {
                let url = lock_session(&session).url.clone();
                let Some(url) = url else {
                    tracing::warn!("cannot open an external player before a stream is loaded");
                    return;
                };
                let url = crate::local_media::media_url_for_player(url);
                if let Err(error) = open::that(&url) {
                    tracing::error!(%error, %url, "failed to open stream in an external player");
                }
            }
        });

        ui.on_player_refresh_cast_devices({
            let core = core.clone();
            move || {
                core.dispatch(RuntimeAction {
                    field: Some(AppModelField::StreamingServer),
                    action: Action::StreamingServer(ActionStreamingServer::RefreshPlaybackDevices),
                });
            }
        });

        ui.on_player_cast_device({
            let core = core.clone();
            let session = self.session.clone();
            move |device| {
                let session = lock_session(&session);
                let Some(source) = session.url.clone() else {
                    tracing::warn!("cannot cast before a stream is loaded");
                    return;
                };
                let time = Some(session.last_time);
                drop(session);
                core.dispatch(RuntimeAction {
                    field: Some(AppModelField::StreamingServer),
                    action: Action::StreamingServer(ActionStreamingServer::PlayOnDevice(
                        PlayOnDeviceArgs {
                            device: device.to_string(),
                            source,
                            time,
                        },
                    )),
                });
            }
        });

        ui.on_player_download_video({
            let session = self.session.clone();
            move || {
                let url = lock_session(&session).url.clone();
                let Some(url) = url else {
                    tracing::warn!("cannot download video before a stream is loaded");
                    return;
                };
                if let Err(error) = open::that(&url) {
                    tracing::error!(%error, %url, "failed to open video download URL");
                }
            }
        });

        ui.on_player_season_changed({
            let bridge = self.clone();
            let core = core.clone();
            let weak = ui.as_weak();
            move |season| {
                let snapshot = core
                    .model()
                    .ok()
                    .map(|model| (model.player.clone(), model.ctx.streams.clone()));
                if let Some((player, streams)) = snapshot {
                    bridge.select_episode_season(&player, &streams, season, &weak);
                }
            }
        });

        ui.on_player_season_step({
            let bridge = self.clone();
            let core = core.clone();
            let weak = ui.as_weak();
            move |direction| {
                let snapshot = core
                    .model()
                    .ok()
                    .map(|model| (model.player.clone(), model.ctx.streams.clone()));
                if let Some((player, streams)) = snapshot {
                    bridge.step_episode_season(&player, &streams, direction, &weak);
                }
            }
        });

        ui.on_player_toggle_episode_watched({
            let core = core.clone();
            move |video_id| {
                let selection = core.model().ok().and_then(|model| {
                    let player = &model.player;
                    let meta_item = player
                        .meta_item
                        .as_ref()?
                        .content
                        .as_ref()
                        .and_then(Loadable::ready)?;
                    let video = meta_item
                        .videos
                        .iter()
                        .find(|video| video.id == video_id.as_str())?
                        .clone();
                    let watched = player
                        .watched
                        .as_ref()
                        .map(|watched| watched.get_video(&video.id))
                        .unwrap_or_default();
                    Some((video, !watched))
                });
                if let Some((video, watched)) = selection {
                    dispatch_player(&core, ActionPlayer::MarkVideoAsWatched(video, watched));
                }
            }
        });

        ui.on_player_mark_season_watched({
            let core = core.clone();
            move |season| {
                if season <= 0 {
                    return;
                }
                let season_u32 = season as u32;
                let selection = core.model().ok().and_then(|model| {
                    let player = &model.player;
                    let meta_item = player
                        .meta_item
                        .as_ref()?
                        .content
                        .as_ref()
                        .and_then(Loadable::ready)?;
                    let season_videos: Vec<_> = meta_item
                        .videos
                        .iter()
                        .filter(|v| {
                            v.series_info
                                .as_ref()
                                .map(|info| info.season == season_u32)
                                .unwrap_or(false)
                        })
                        .cloned()
                        .collect();
                    if season_videos.is_empty() {
                        return None;
                    }
                    let all_watched = season_videos.iter().all(|v| {
                        player
                            .watched
                            .as_ref()
                            .map(|w| w.get_video(&v.id))
                            .unwrap_or_default()
                    });
                    Some((season_videos, !all_watched))
                });
                if let Some((videos, target_watched)) = selection {
                    for video in videos {
                        dispatch_player(
                            &core,
                            ActionPlayer::MarkVideoAsWatched(video, target_watched),
                        );
                    }
                }
            }
        });

        ui.on_player_prepare_next_episode({
            let core = core.clone();
            let session = self.session.clone();
            let state = self.state.clone();
            let weak = ui.as_weak();
            move || {
                let request = core.model().ok().and_then(|model| {
                    let video_id = selected_player_video_id(&model.player);
                    let request = crate::next_episode::Request::new(
                        &model.player,
                        model.ctx.profile.addons.clone(),
                    )?;
                    Some((video_id, request))
                });
                let Some((from_video_id, request)) = request else {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_player_next_episode_preparation_finished(true);
                    }
                    return;
                };
                let mut current = lock_session(&session);
                if from_video_id.is_empty()
                    || current.next_episode_preparation_skipped.as_ref() == Some(&from_video_id)
                    || current.next_episode_preparation.as_ref()
                        .is_some_and(|pending| pending.belongs_to(&from_video_id))
                {
                    return;
                }
                let video_id = request.video_id().to_owned();
                let cached = current.season_preparation.as_ref().and_then(|season| season.get(&video_id));
                let status_video_id = from_video_id.clone();
                let state = state.clone();
                let preparation_ui = weak.clone();
                let preparation_session = session.clone();
                let generation = current.playback_generation;
                if let Some(ui) = weak.upgrade() {
                    ui.set_player_status_message("Szukam źródła kolejnego odcinka…".into());
                }
                let (send, result) = tokio::sync::watch::channel(None);
                let task = tokio::spawn(async move {
                    let prepared = request
                        .prepare_with_prefetch(cached, Some(&move || {
                            let current = read_state(&state);
                            current.loaded
                                && !current.loading
                                && !current.buffering
                                && !current.seeking
                                && crate::next_episode::buffer_allows_probe(
                                    current.time,
                                    current.duration,
                                    current.buffered_until,
                                )
                        }), |selected| { send.send_replace(Some(selected.clone())); })
                        .await;
                    let message = match &prepared {
                        Some(prepared) if prepared.verified => "Początek kolejnego odcinka pobrany.",
                        Some(_) => "Źródło kolejnego odcinka wybrane.",
                        None => "Nie udało się przygotować źródła kolejnego odcinka.",
                    };
                    if send.send(prepared).is_ok() {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = preparation_ui.upgrade()
                                && ui.get_show_player()
                                && ui.get_player_active_video_id().as_str() == status_video_id
                            {
                                let still_current = {
                                    let current = lock_session(&preparation_session);
                                    current.playback_generation == generation
                                        && current.next_episode_preparation_skipped.as_ref() != Some(&status_video_id)
                                };
                                if !still_current {
                                    return;
                                }
                                ui.set_player_next_episode_preparation_finished(true);
                                ui.set_player_status_message(message.into());
                            }
                        });
                    }
                });
                current.next_episode_preparation = Some(
                    crate::next_episode::Pending::new(from_video_id, video_id, result, task),
                );
            }
        });

        ui.on_player_skip_next_episode_preparation({
            let weak = ui.as_weak();
            let session = self.session.clone();
            move || {
                let Some(ui) = weak.upgrade() else { return; };
                let video_id = ui.get_player_active_video_id().to_string();
                if video_id.is_empty() {
                    return;
                }
                {
                    let mut current = lock_session(&session);
                    current.next_episode_preparation_skipped = Some(video_id.clone());
                    if current.next_episode_preparation.as_ref()
                        .is_some_and(|pending| pending.belongs_to(&video_id))
                    {
                        current.next_episode_preparation = None;
                    }
                }
                ui.set_player_next_episode_preparation_finished(true);
                ui.set_player_status_message("Pominięto pobieranie kolejnego odcinka.".into());
            }
        });

        ui.on_player_season_preparation_changed({
            let core = core.clone();
            let session = self.session.clone();
            let state = self.state.clone();
            let runtime = self.runtime_handle.clone();
            move |enabled| {
                {
                    let mut current = lock_session(&session);
                    current.season_preparation_disabled = !enabled;
                    if !enabled { current.season_preparation = None; }
                }
                if enabled { prepare_current_season(&core, &session, &state, &runtime); }
            }
        });

        ui.on_player_next_episode({
            let core = core.clone();
            let controller = self.controller.clone();
            let weak = ui.as_weak();
            let statistics_poll = self.statistics_poll.clone();
            let session = self.session.clone();
            let navigation = navigation.clone();
            let discord_rpc = self.discord_rpc.clone();
            let thumbnails = self.thumbnails.clone();
            let pip_controller = pip_controller.clone();
            move || {
                lock_session(&session).playback_end.invalidate();
                if play_next(&core, &session, None) {
                    if let Some(ui) = weak.upgrade() {
                        apply_player_selection_chrome(&ui, &core);
                    }
                    return;
                }
                let selection = core.model().ok().and_then(|model| {
                    let player = &model.player;
                    let next_video = player.next_video.as_ref()?;
                    let video_id = next_video.id.clone();
                    let meta_id = player
                        .meta_item
                        .as_ref()?
                        .content
                        .as_ref()
                        .and_then(Loadable::ready)?
                        .preview
                        .id
                        .clone();
                    let saved_stream = model
                        .ctx
                        .streams
                        .items
                        .get(&StreamsItemKey {
                            meta_id: meta_id.clone(),
                            video_id: video_id.clone(),
                        })
                        .cloned();
                    let (season, index) = player
                        .meta_item
                        .as_ref()
                        .and_then(|resource| resource.content.as_ref().and_then(Loadable::ready))
                        .and_then(|meta_item| {
                            meta_item
                                .videos
                                .iter()
                                .enumerate()
                                .find(|(_, video)| video.id == video_id)
                        })
                        .map(|(idx, video)| {
                            let s = video.series_info.as_ref().map(|info| info.season as i32);
                            (s, idx as i32)
                        })
                        .unwrap_or((None, 0));
                    Some((meta_id, video_id, saved_stream, season, index))
                });
                let Some((meta_id, video_id, saved_stream, season, index)) = selection else {
                    return;
                };
                if let (Some(ui), Some(saved_stream)) = (weak.upgrade(), saved_stream)
                    && stream_within_quality_range(&saved_stream.stream)
                    && crate::deep_link::open_saved_stream(&ui, &core, &navigation, saved_stream)
                {
                    return;
                }

                unload_player(
                    &controller,
                    &core,
                    &statistics_poll,
                    &session,
                    &discord_rpc,
                    &thumbnails,
                );
                if let Some(ui) = weak.upgrade() {
                    if !navigation.is_player_visible() {
                        return;
                    }
                    let _ = ui.window().with_winit_window(|window| {
                        pip_controller.borrow_mut().exit(window);
                    });
                    ui.set_player_pip_active(false);
                    if let Some(season) = season {
                        ui.set_detail_active_season(season);
                        ui.invoke_details_season_changed(season);
                    }
                    navigation.dispatch_and_project(
                        &ui,
                        NavigationIntent::OpenDetails { media_id: meta_id },
                    );
                    ui.set_player_active_episode_idx(index);
                    ui.set_detail_active_episode_idx(index);
                    ui.invoke_details_episode_changed(index, video_id.into());
                    ui.set_player_loading(false);
                    ui.set_player_buffering(false);
                    ui.set_player_has_video_frame(false);
                    ui.set_player_video_frame(slint::Image::default());
                    clear_player_episode_selector(&ui);
                }
            }
        });

        ui.on_player_play_saved_episode({
            let core = core.clone();
            let controller = self.controller.clone();
            let weak = ui.as_weak();
            let statistics_poll = self.statistics_poll.clone();
            let session = self.session.clone();
            let navigation = navigation.clone();
            let discord_rpc = self.discord_rpc.clone();
            let thumbnails = self.thumbnails.clone();
            let pip_controller = pip_controller.clone();
            move |video_id| {
                let video_id = video_id.to_string();
                let selection = core.model().ok().and_then(|model| {
                    let player = &model.player;
                    let is_current = selected_player_video_id(player) == video_id;
                    let is_next = player
                        .next_video
                        .as_ref()
                        .is_some_and(|video| video.id == video_id);
                    let meta_id = player
                        .meta_item
                        .as_ref()?
                        .content
                        .as_ref()
                        .and_then(Loadable::ready)?
                        .preview
                        .id
                        .clone();
                    let saved_stream = model
                        .ctx
                        .streams
                        .items
                        .get(&StreamsItemKey {
                            meta_id: meta_id.clone(),
                            video_id: video_id.clone(),
                        })
                        .cloned();
                    let (season, index) = player
                        .meta_item
                        .as_ref()
                        .and_then(|resource| resource.content.as_ref().and_then(Loadable::ready))
                        .and_then(|meta_item| {
                            meta_item
                                .videos
                                .iter()
                                .enumerate()
                                .find(|(_, video)| video.id == video_id)
                        })
                        .map(|(idx, video)| {
                            let s = video.series_info.as_ref().map(|info| info.season as i32);
                            (s, idx as i32)
                        })
                        .unwrap_or((None, 0));
                    Some((is_current, is_next, meta_id, saved_stream, season, index))
                });
                let Some((is_current, is_next, meta_id, saved_stream, season, index)) = selection
                else {
                    return;
                };
                if is_current {
                    return;
                }
                lock_session(&session).playback_end.invalidate();
                if is_next && play_next(&core, &session, None) {
                    if let Some(ui) = weak.upgrade() {
                        apply_player_selection_chrome(&ui, &core);
                    }
                    return;
                }
                if !is_next && play_season_episode(&core, &session, &video_id) {
                    if let Some(ui) = weak.upgrade() {
                        apply_player_selection_chrome(&ui, &core);
                    }
                    return;
                }
                if let (Some(ui), Some(saved_stream)) = (weak.upgrade(), saved_stream)
                    && stream_within_quality_range(&saved_stream.stream)
                    && crate::deep_link::open_saved_stream(&ui, &core, &navigation, saved_stream)
                {
                    return;
                }

                // Fallback: If no saved stream or play_next returned false, switch to Details for this episode
                unload_player(
                    &controller,
                    &core,
                    &statistics_poll,
                    &session,
                    &discord_rpc,
                    &thumbnails,
                );
                if let Some(ui) = weak.upgrade() {
                    if !navigation.is_player_visible() {
                        return;
                    }
                    let _ = ui.window().with_winit_window(|window| {
                        pip_controller.borrow_mut().exit(window);
                    });
                    ui.set_player_pip_active(false);
                    if let Some(season) = season {
                        ui.set_detail_active_season(season);
                        ui.invoke_details_season_changed(season);
                    }
                    navigation.dispatch_and_project(
                        &ui,
                        NavigationIntent::OpenDetails { media_id: meta_id },
                    );
                    ui.set_player_active_episode_idx(index);
                    ui.set_detail_active_episode_idx(index);
                    ui.invoke_details_episode_changed(index, video_id.into());
                    ui.set_player_loading(false);
                    ui.set_player_buffering(false);
                    ui.set_player_has_video_frame(false);
                    ui.set_player_video_frame(slint::Image::default());
                    clear_player_episode_selector(&ui);
                }
            }
        });

        ui.on_player_play_episode({
            let core = core.clone();
            let controller = self.controller.clone();
            let weak = ui.as_weak();
            let statistics_poll = self.statistics_poll.clone();
            let session = self.session.clone();
            let navigation = navigation.clone();
            let discord_rpc = self.discord_rpc.clone();
            let thumbnails = self.thumbnails.clone();
            let pip_controller = pip_controller.clone();
            move |index, video_id| {
                let video_id = video_id.to_string();
                let selection = core.model().ok().map(|model| {
                    let player = &model.player;
                    let is_current = selected_player_video_id(player) == video_id;
                    let is_next = player
                        .next_video
                        .as_ref()
                        .is_some_and(|video| video.id == video_id);
                    let meta_id = player
                        .meta_item
                        .as_ref()
                        .and_then(|resource| resource.content.as_ref().and_then(Loadable::ready))
                        .map(|meta_item| meta_item.preview.id.clone());
                    let season = player
                        .meta_item
                        .as_ref()
                        .and_then(|resource| resource.content.as_ref().and_then(Loadable::ready))
                        .and_then(|meta_item| {
                            meta_item.videos.iter().find(|video| video.id == video_id)
                        })
                        .and_then(|video| video.series_info.as_ref())
                        .map(|info| info.season as i32);
                    (is_current, is_next, meta_id, season)
                });
                let (is_current, is_next, meta_id, season) = selection.unwrap_or_default();
                if is_current {
                    return;
                }
                lock_session(&session).playback_end.invalidate();
                if is_next && play_next(&core, &session, None) {
                    if let Some(ui) = weak.upgrade() {
                        apply_player_selection_chrome(&ui, &core);
                    }
                    return;
                }
                if !is_next && play_season_episode(&core, &session, &video_id) {
                    if let Some(ui) = weak.upgrade() {
                        apply_player_selection_chrome(&ui, &core);
                    }
                    return;
                }

                unload_player(
                    &controller,
                    &core,
                    &statistics_poll,
                    &session,
                    &discord_rpc,
                    &thumbnails,
                );
                if let Some(ui) = weak.upgrade() {
                    if !navigation.is_player_visible() {
                        return;
                    }
                    let _ = ui.window().with_winit_window(|window| {
                        pip_controller.borrow_mut().exit(window);
                    });
                    ui.set_player_pip_active(false);
                    if let Some(season) = season {
                        ui.set_detail_active_season(season);
                        ui.invoke_details_season_changed(season);
                    }
                    if let Some(meta_id) = meta_id {
                        navigation.dispatch_and_project(
                            &ui,
                            NavigationIntent::OpenDetails { media_id: meta_id },
                        );
                    } else {
                        navigation.dispatch_and_project(&ui, NavigationIntent::Back);
                    }
                    ui.set_player_active_episode_idx(index);
                    ui.set_detail_active_episode_idx(index);
                    ui.invoke_details_episode_changed(index, video_id.into());
                    ui.set_player_loading(false);
                    ui.set_player_buffering(false);
                    ui.set_player_has_video_frame(false);
                    ui.set_player_video_frame(slint::Image::default());
                    clear_player_episode_selector(&ui);
                }
            }
        });

        ui.on_player_close({
            let controller = self.controller.clone();
            let core = core.clone();
            let weak = ui.as_weak();
            let statistics_poll = self.statistics_poll.clone();
            let session = self.session.clone();
            let navigation = navigation.clone();
            let discord_rpc = self.discord_rpc.clone();
            let media_session = self.media_session.clone();
            let autohide_task = self.autohide_task.clone();
            let thumbnails = self.thumbnails.clone();
            let pip_controller = pip_controller.clone();
            move || {
                // Release the OS media controls and wake lock up front, so an exit
                // that emits no further playback state can't strand either.
                media_session.clear();
                crate::taskbar_media::set_state(crate::taskbar_media::ButtonState::Hidden);
                let series_episode = core.model().ok().and_then(|model| {
                    let selected = model.player.selected.as_ref()?;
                    let episode = selected.stream_request.as_ref().filter(|request| request.path.r#type == "series")?;
                    let meta = selected.meta_request.as_ref()?;
                    Some((meta.path.id.clone(), episode.path.id.clone()))
                });
                if let Some(ui) = weak.upgrade() {
                    if !navigation.is_player_visible() {
                        return;
                    }
                    // Invalidate pending source selections before doing any cleanup.
                    navigation.dispatch_and_project(&ui, NavigationIntent::Back);
                    let _ = ui.window().with_winit_window(|window| {
                        pip_controller.borrow_mut().exit(window);
                    });
                    ui.set_player_pip_active(false);
                    ui.invoke_close_player_menus();
                    // Never leave the player with the pointer hidden after exit.
                    set_player_cursor_hidden(&ui, false);
                    ui.set_player_loading(false);
                    ui.set_player_searching_sources(false);
                    ui.set_player_buffering(false);
                    ui.set_player_end_prompt_step(0);
                    ui.set_player_vpn_notice(false);
                    ui.set_player_has_video_frame(false);
                    ui.set_player_video_frame(slint::Image::default());
                    clear_player_episode_selector(&ui);
                }
                if let Some(handle) = lock_autohide_task(&autohide_task).take() {
                    handle.abort();
                }
                unload_player(
                    &controller,
                    &core,
                    &statistics_poll,
                    &session,
                    &discord_rpc,
                    &thumbnails,
                );
                if let (Some(ui), Some((meta_id, episode_id))) = (weak.upgrade(), series_episode) {
                    crate::models::details::restore_episode_on_player_return(&ui, &core, &navigation, &meta_id, &episode_id);
                }
            }
        });

        ui.on_player_skip_segment({
            let controller = self.controller.clone();
            let state = self.state.clone();
            let session = self.session.clone();
            let core = core.clone();
            move || {
                let state_val = read_state(&state).clone();
                let mut session_lock = lock_session(&session);
                let active_segment = crate::theintrodb::check_active_segment(
                    state_val.time,
                    &session_lock.tidb_segments,
                )
                .map(|segment| (segment.segment_type.as_str(), segment.end_secs));

                if let Some((segment_type, end_secs)) = active_segment {
                    tracing::info!(%segment_type, end_secs, "skipping TheIntroDB segment");
                    session_lock.record_user_seek(end_secs, state_val.paused);
                    log_command(controller.send(PlaybackCommand::SeekAbsolute(end_secs)));
                    dispatch_player(
                        &core,
                        ActionPlayer::Seek {
                            time: end_secs.round().max(0.0) as u64,
                            duration: state_val.duration.round().max(0.0) as u64,
                            device: PLAYER_DEVICE.to_owned(),
                        },
                    );
                } else if let Some((chapter_kind, end_secs)) = embedded_chapter_skip(&state_val) {
                    tracing::info!(?chapter_kind, end_secs, "skipping embedded chapter");
                    session_lock.record_user_seek(end_secs, state_val.paused);
                    log_command(controller.send(PlaybackCommand::SeekAbsolute(end_secs)));
                    dispatch_player(
                        &core,
                        ActionPlayer::Seek {
                            time: end_secs.round().max(0.0) as u64,
                            duration: state_val.duration.round().max(0.0) as u64,
                            device: PLAYER_DEVICE.to_owned(),
                        },
                    );
                }
            }
        });

        ui.on_player_toggle_fullscreen({
            let weak = ui.as_weak();
            let pip_controller = pip_controller.clone();
            move || {
                if let Some(ui) = weak.upgrade() {
                    if pip_controller.borrow().is_active() {
                        let _ = ui.window().with_winit_window(|window| {
                            pip_controller.borrow_mut().exit(window);
                        });
                        ui.set_player_pip_active(false);
                    }
                    crate::callbacks::set_app_fullscreen(&ui, !ui.window().is_fullscreen());
                }
            }
        });
    }

    fn sync_statistics_poll(&self, player: &Player) {
        let request = player.selected.as_ref().and_then(|selected| {
            let StreamSource::Torrent {
                info_hash,
                file_idx,
                ..
            } = &selected.stream.source
            else {
                return None;
            };
            Some((hex::encode(info_hash), *file_idx, torrent_episode_id(player).map(str::to_owned)))
        });
        let Some(request) = request else {
            self.cancel_statistics_poll();
            return;
        };
        let key = request.clone();
        {
            let current = lock_statistics_poll(&self.statistics_poll);
            if current.as_ref().is_some_and(|poll| poll.key == key) {
                return;
            }
        }
        self.cancel_statistics_poll();
        let cancellation = CancellationToken::new();
        *lock_statistics_poll(&self.statistics_poll) = Some(StatisticsPoll {
            key,
            cancellation: cancellation.clone(),
        });
        let (hash, requested_index, episode) = request;
        let core = self.core.clone();
        self.runtime_handle.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = cancellation.cancelled() => break,
                    _ = interval.tick() => {
                        let resolved = episode.as_deref()
                            .and_then(|episode| stream_server::resolved_episode_file(
                                &hash, episode, requested_index.map(usize::from)
                            ))
                            .and_then(|index| u16::try_from(index).ok());
                        core.dispatch(RuntimeAction {
                            field: None,
                            action: Action::StreamingServer(
                                ActionStreamingServer::GetStatistics(StatisticsRequest {
                                    info_hash: hash.clone(),
                                    file_idx: resolved.or(requested_index).unwrap_or_default(),
                                })
                            ),
                        })
                    },
                }
            }
        });
    }

    fn cancel_statistics_poll(&self) {
        cancel_statistics_poll(&self.statistics_poll);
    }

    pub fn set_thumbnail_previews_enabled(&self, enabled: bool) {
        let current_source = if enabled && read_state(&self.state).loaded {
            let session = lock_session(&self.session);
            session.url.as_ref().map(|url| ThumbnailSource {
                generation: session.playback_generation,
                url: url.clone(),
                initial_position: session.last_time as f64,
            })
        } else {
            None
        };
        self.thumbnails.set_enabled(enabled, current_source);
    }

    /// Preserve same-media playback state across an explicit in-player source
    /// change. The next resolved URL consumes this snapshot exactly once.
    pub fn prepare_stream_switch(&self) {
        let state = read_state(&self.state).clone();
        let mut session = lock_session(&self.session);
        let rejected = session.startup_trace.as_ref().is_some_and(|trace| trace.source_rejected && !trace.source_skipped);
        let position = if rejected {
            0.0
        } else if state.loaded && !state.loading && !state.buffering && !state.seeking {
            state.time.max(0.0)
        } else {
            session.stream_switch_position.unwrap_or(session.last_time as f64)
        };
        session.stream_switch_position = Some(position);
        let retrying = std::mem::take(&mut session.resume_after_retry);
        session.pending_pause_restore = Some(if retrying || rejected {
            false
        } else if session.failover_in_flight {
            session.startup_user_paused
        } else {
            state.paused
        });
        session.last_time = position.round().max(0.0) as u64;
        session.recovery.reset_for_source();
        session.reload_requested = true;
        session.playback_generation = session.playback_generation.wrapping_add(1);
        session.subtitle_epoch = session.subtitle_epoch.wrapping_add(1);
        session.playback_end.invalidate();
        session.media_loaded = false;
        cancel_stall_watch(&mut session);
        if let Some(task) = session.recovery_task.take() {
            task.abort();
        }
        drop(session);
        log_command(self.controller.send(PlaybackCommand::Stop));
    }

    fn cancel_background_tasks(&self) {
        let mut session = lock_session(&self.session);
        session.next_episode_preparation = None;
        session.next_episode_preparation_skipped = None;
        if let Some(task) = session.tidb_task.take() {
            task.abort();
        }
        if let Some(task) = session.recovery_task.take() {
            task.abort();
        }
        cancel_sleep_timer(&mut session);
        drop(session);
        if let Some(task) = lock_autohide_task(&self.autohide_task).take() {
            task.abort();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecoveryDisposition {
    Scheduled,
    InFlight,
    Exhausted,
    Unavailable,
}

fn schedule_automatic_recovery(
    state: &PlaybackState,
    session: &Arc<Mutex<SessionState>>,
    controller: &Arc<OnceLock<PlaybackController>>,
    ui: &slint::Weak<MainWindow>,
    runtime_handle: &tokio::runtime::Handle,
    seek: Option<UserSeek>,
) -> RecoveryDisposition {
    let Some(controller) = controller.get().cloned() else {
        return RecoveryDisposition::Unavailable;
    };
    let (generation, url, start_at, wait_without_limit) = {
        let mut current = lock_session(session);
        if current
            .recovery_task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return RecoveryDisposition::InFlight;
        }
        current.recovery_task = None;
        if !current.recovery.claim_automatic_retry() {
            return RecoveryDisposition::Exhausted;
        }
        let Some(url) = current.url.clone() else {
            return RecoveryDisposition::Unavailable;
        };
        let start_at = seek.map(|seek| seek.target)
            .or_else(|| (state.duration > 0.0).then_some(current.last_time.saturating_sub(3) as f64));
        if let (Some(seek), Some(trace)) = (seek, current.startup_trace.as_ref()) {
            trace.event("seek_recovery_scheduled", serde_json::json!({"target_seconds":seek.target}));
        }
        (current.playback_generation, url, start_at,
            current.startup_trace.as_ref().is_some_and(|trace| trace.wait_without_limit))
    };

    let task_session = session.clone();
    let task_ui = ui.clone();
    let task = runtime_handle.spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let current_source = {
            let mut current = lock_session(&task_session);
            let current_source = current.playback_generation == generation
                && current.url.as_deref() == Some(url.as_str());
            if current_source {
                current.load_requested_at = Some(Instant::now());
                current.begin_subtitle_reload();
            }
            current.recovery_task = None;
            current_source
        };
        if !current_source {
            tracing::debug!(generation, "discarded stale playback recovery callback");
            return;
        }
        let _ = slint::invoke_from_event_loop(move || {
            if lock_session(&task_session).playback_generation != generation {
                return;
            }
            if let Some(ui) = task_ui.upgrade() {
                if !ui.get_show_player() {
                    return;
                }
                ui.set_player_error("".into());
                ui.set_player_loading(true);
                ui.set_player_has_video_frame(false);
                ui.set_player_video_frame(slint::Image::default());
                ui.set_player_buffering(false);
                ui.set_player_buffering_percent(0.0);
                ui.set_player_startup_download(Default::default());
                ui.set_player_status_message(if seek.is_some() {
                    "Wznawianie od wybranego miejsca…"
                } else {
                    "Retrying the same source (1/1)…"
                }.into());
                ui.set_player_manual_subdl_available(false);
                let (url, load_token, startup_position) = {
                    let mut current = lock_session(&task_session);
                    if let Some(seek) = seek {
                        current.pending_pause_restore = Some(seek.paused);
                    }
                    let url = if current.startup_trace.as_ref().is_some_and(|trace| !trace.first_frame) {
                        current.startup_http_url(url)
                    } else {
                        url
                    };
                    (url, current.subtitle_epoch, current.startup_position)
                };
                let result = controller.send(PlaybackCommand::Load {
                    url: crate::local_media::media_url_for_player(url),
                    start_at: start_at.filter(|_| startup_position.is_none()),
                    load_token,
                    wait_without_limit,
                });
                lock_session(&task_session).trace_player_load_dispatch(load_token, result.is_ok());
                log_command(result);
                if let Some(seconds) = startup_position {
                    log_command(controller.send(PlaybackCommand::SeekWhenLoaded { seconds, load_token }));
                }
            }
        });
    });
    lock_session(session).recovery_task = Some(task);
    RecoveryDisposition::Scheduled
}

fn retry_current_source_after_seek(
    error: Option<&str>,
    state: &SharedPlaybackState,
    session: &Arc<Mutex<SessionState>>,
    controller: &Arc<OnceLock<PlaybackController>>,
    ui: &slint::Weak<MainWindow>,
    runtime_handle: &tokio::runtime::Handle,
) -> bool {
    if !matches!(startup_failure_reason(error.unwrap_or("playback_error")), "playback_error" | "http_error") {
        return false;
    }
    let seek = {
        let current = lock_session(session);
        let Some(seek) = current.last_user_seek.filter(|seek|
            stream_ranking::playback_policy::seek_grace_active(Instant::now(), Some(seek.at))
            && current.startup_trace.as_ref().is_some_and(|trace| trace.first_frame)
        ) else {
            return false;
        };
        seek
    };
    if stop_for_storage(ui, session, None, false) {
        return true;
    }
    matches!(schedule_automatic_recovery(&read_state(state), session, controller, ui, runtime_handle, Some(seek)),
        RecoveryDisposition::Scheduled | RecoveryDisposition::InFlight)
}

fn consume_end_sleep_timer(session: &Arc<Mutex<SessionState>>) -> bool {
    let mut current = lock_session(session);
    let should_stop = current
        .sleep_timer
        .as_mut()
        .is_some_and(crate::player_features::SleepTimerState::consume_episode_end);
    if should_stop {
        cancel_sleep_timer(&mut current);
    } else if current.sleep_timer.as_ref().is_some_and(|timer| {
        matches!(
            timer.mode,
            crate::player_features::SleepMode::EndOfCurrent
                | crate::player_features::SleepMode::EndOfNext
        )
    }) {
        current.preserve_end_timer_for_next_load = true;
    }
    should_stop
}

fn queue_player_status(ui: &slint::Weak<MainWindow>, message: impl Into<SharedString>) {
    let message = message.into();
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui.upgrade() {
            ui.set_player_status_message(message);
        }
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal event dispatcher wiring independent subsystem handles; grouping them into a struct would add indirection without reuse"
)]
fn handle_event(
    event: PlaybackEvent,
    state_slot: &SharedPlaybackState,
    session: &Arc<Mutex<SessionState>>,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    controller: &Arc<OnceLock<PlaybackController>>,
    ui: &slint::Weak<MainWindow>,
    ui_state_scheduler: &Arc<UiStateScheduler>,
    discord_rpc: &Arc<crate::discord::DiscordRpc>,
    media_session: &Arc<crate::media_session::MediaSession>,
    autohide_task: &Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    runtime_handle: &tokio::runtime::Handle,
    shader_coordinator: &SharedShaderCoordinator,
    thumbnails: &crate::thumbnail_preview::ThumbnailPreview,
) {
    match event {
        PlaybackEvent::State(state) => {
            {
                let mut current = lock_session(session);
                if current.url.is_some() && current.subtitle_epoch != state.load_token { return; }
                if current.rejected_episode_load == Some(state.load_token) { return; }
                let search = &mut current.polish_subtitle_search;
                if search.pending_subdl_url.as_deref().is_some_and(|url| {
                    state.subtitle_tracks.iter().any(|track| track.external
                        && (track.source_url.as_deref() == Some(url) || track.title.as_deref() == Some(SUBDL_VERIFIED_LABEL)))
                }) {
                    search.pending_subdl_url = None;
                    search.subdl_attached = true;
                    search.intact_found = true;
                    search.fallback = None;
                }
            }
            let previous = read_state(state_slot).clone();
            if previous.loading != state.loading
                || previous.loaded != state.loaded
                || previous.paused != state.paused
                || previous.buffering != state.buffering
                || previous.seeking != state.seeking
            {
                tracing::info!(
                    loading = state.loading,
                    loaded = state.loaded,
                    paused = state.paused,
                    buffering = state.buffering,
                    seeking = state.seeking,
                    duration_seconds = state.duration,
                    "MPV playback state changed"
                );
            }
            match state_slot.write() {
                Ok(mut current) => *current = state.clone(),
                Err(poisoned) => *poisoned.into_inner() = state.clone(),
            }
            if apply_children_audio(&state, session, controller, ui) {
                return;
            }
            apply_automatic_subtitles(&state, session, core, controller);
            if let Some(controller) = controller.get() {
                apply_subtitle_speed(&state, session, controller, ui);
            }
            {
                let mut current = lock_session(session);
                let user_paused = current.startup_user_paused;
                if let Some(trace) = current.startup_trace.as_mut() {
                    trace.observe_first_minute(state.loaded && !user_paused && !state.paused && !state.seeking, state.buffering);
                    let polish_text = state.subtitle_tracks.iter().any(|track| track.selected &&
                        (trace.version != "Napisy" || track.external) &&
                        crate::subtitle_policy::language_key(track.language.as_deref().unwrap_or("")) == "pol");
                    let polish_audio = state.audio_tracks.iter().any(|track| track.selected &&
                        crate::subtitle_policy::language_key(track.language.as_deref().unwrap_or("")) == "pol");
                    let polish_ready = if trace.version == "Napisy" { polish_text } else { polish_audio };
                    trace.observe(state.time, state.loaded && !state.paused && !state.buffering && !state.seeking, polish_ready);
                }
            }
            lock_session(session).recovery.observe_playback(
                state.loaded,
                state.paused,
                state.buffering,
                Instant::now(),
            );
            dispatch_state_to_core(
                &state,
                session,
                core,
                discord_rpc,
                media_session,
                ui,
                runtime_handle,
            );
            schedule_ui_state(
                ui,
                state_slot,
                ui_state_scheduler,
                autohide_task,
                runtime_handle,
            );
        }
        PlaybackEvent::FileLoaded { load_token, duration_seconds } => {
            let (load_elapsed_ms, thumbnail_source, pause_restore, subtitle_generation, pending_subtitles) = {
                let mut current = lock_session(session);
                if current.url.is_none() || current.subtitle_epoch != load_token { return; }
                if let Some(trace) = current.startup_trace.as_ref() {
                    trace.event("player_file_loaded", current.startup_http_details());
                }
                if let Some(duration) = duration_seconds
                    && let Some(runtime) = current.source_episode_runtime.as_deref()
                    && stream_ranking::torrent_selection::is_short_clip_for_episode(runtime, duration)
                {
                    if let Some(trace) = current.startup_trace.as_ref() {
                        trace.event("invalid_episode_duration", serde_json::json!({
                            "duration_seconds":duration, "expected_runtime":runtime,
                        }));
                    }
                    current.rejected_episode_load = Some(load_token);
                    current.media_loaded = false;
                    drop(current);
                    if let Some(controller) = controller.get() {
                        log_command(controller.send(PlaybackCommand::Stop));
                    }
                    if !try_stream_failover(ui, session, core, Some(EPISODE_CLIP_REJECTED)) {
                        show_player_error(ui, EPISODE_CLIP_REJECTED.to_owned());
                    }
                    return;
                }
                let mut session = current;
                (
                    session
                        .load_requested_at
                        .map(|started_at| started_at.elapsed().as_millis()),
                    session.url.as_ref().map(|url| ThumbnailSource {
                        generation: session.playback_generation,
                        url: url.clone(),
                        initial_position: session.last_time as f64,
                    }),
                    session.pending_pause_restore.take(),
                    session.subtitle_load_key(),
                    session.on_file_loaded(),
                )
            };
            tracing::info!(?load_elapsed_ms, "MPV file loaded");
            prepare_current_season(core, session, state_slot, runtime_handle);
            let (cache_file, testing_startup) = {
                let current = lock_session(session);
                let filename = current.source_file_hash.as_deref().and_then(|hash| {
                    stream_server::resolved_playback_filename(
                        hash, current.source_file_index, current.source_episode_id.as_deref(),
                    )
                });
                if let Some(trace) = current.startup_trace.as_ref() {
                    trace.event("media_ready", serde_json::json!({"duration_seconds":duration_seconds}));
                    if let (Some(hash), Some(episode)) = (current.source_file_hash.as_deref(), current.source_episode_id.as_deref())
                        && let Some(filename) = filename.as_deref()
                    {
                        let actual_index = stream_server::resolved_episode_file(hash, episode, current.source_file_index)
                            .or(current.source_file_index);
                        trace.event("verified_episode_file", serde_json::json!({
                            "episode":episode, "requested_index":current.source_file_index,
                            "actual_index":actual_index, "actual_file":filename,
                        }));
                    }
                }
                (
                    current.source_file_hash.clone().map(|hash| (hash, filename)),
                    current.startup_trace.as_ref().is_some_and(|trace| trace.is_test_run()),
                )
            };
            if let Some((hash, filename)) = cache_file {
                let filename = filename.or_else(|| read_state(state_slot).filename.clone());
                crate::watched_cache::note_played(&hash, filename.as_deref());
                lock_session(session).watched_play_noted = true;
            }
            if let Some(source) = thumbnail_source {
                thumbnails.prewarm(source);
            }
            restore_stream_state(core, controller, ui, testing_startup);
            // loadfile can leave mute/volume sticky in mpv; re-assert the UI/session values.
            if let Some(controller) = controller.get() {
                let playback = read_state(state_slot);
                log_command(controller.send(PlaybackCommand::SetVolume(playback.volume)));
                log_command(controller.send(PlaybackCommand::SetMuted(playback.muted)));
            }
            if let Some(controller) = controller.get() {
                send_external_subtitles(controller, pending_subtitles, ui, session, subtitle_generation);
            }
            if let (Some(controller), Some(paused)) = (controller.get(), pause_restore) {
                log_command(controller.send(PlaybackCommand::SetPaused(paused)));
            }
            // Binge/autoplay advances episodes with no user interaction, so the
            // UI-side activity hooks never fire to reclaim keyboard focus. Anchor
            // it here: every started file routes through FileLoaded.
            {
                let ui = ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        ui.invoke_focus_app_shortcuts();
                    }
                });
            }
        }
        PlaybackEvent::Ended { load_token, reason, error } => {
            {
                let current = lock_session(session);
                if current.url.is_none() || current.subtitle_epoch != load_token
                    || current.rejected_episode_load == Some(load_token)
                {
                    return;
                }
                if reason == EndReason::Error {
                    current.trace_player_load_failure("mpv_end", error.as_deref());
                }
            }
            tracing::info!(?reason, error = error.as_deref(), "MPV playback ended");
            // Stop is emitted when exiting or replacing a file, not a source failure.
            if matches!(reason, EndReason::Stopped | EndReason::Quit | EndReason::Redirect)
                || lock_session(session).url.is_none()
            {
                return;
            }
            if reason != EndReason::Eof && show_source_file_review(ui, core, session) {
                return;
            }
            if reason == EndReason::Eof {
                let ui = ui.clone();
                let core = core.clone();
                let session = session.clone();
                let controller = controller.get().cloned();
                let runtime = runtime_handle.clone();
                let filename = read_state(state_slot).filename.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui.upgrade().filter(|ui| ui.get_show_player()) else { return; };
                    let Ok(model) = core.model() else { return; };
                    let video_id = selected_player_video_id(&model.player);
                    let binge = model.ctx.profile.settings.binge_watching;
                    drop(model);
                    let hash = {
                        let mut current = lock_session(&session);
                        if current.url.is_none() || current.loaded_video_id != video_id
                            || !current.playback_end.claim(load_token)
                        {
                            return;
                        }
                        if let Some(trace) = current.startup_trace.as_ref().filter(|trace| trace.comparison_id.is_some()) {
                            trace.event("session_end", serde_json::json!({"reason":"eof"}));
                            return;
                        }
                        current.source_file_hash.clone()
                    };
                    let _runtime = runtime.enter();
                    dispatch_player(&core, ActionPlayer::Ended);
                    if let Some(hash) = hash.as_deref() {
                        crate::watched_cache::note_completed(hash, filename.as_deref());
                    }
                    let sleep = consume_end_sleep_timer(&session);
                    if !sleep && binge && play_next(&core, &session, Some(&video_id)) {
                        apply_player_selection_chrome(&ui, &core);
                        return;
                    }
                    if (sleep || hash.is_some()) && let Some(controller) = controller {
                        log_command(controller.send(PlaybackCommand::SetPaused(true)));
                    }
                    if sleep {
                        ui.set_player_status_message("Sleep timer finished at the episode boundary".into());
                        ui.set_player_sleep_timer_label("".into());
                    }
                    if ui.get_player_pip_active() {
                        ui.invoke_player_toggle_pip();
                    }
                    if !sleep && hash.is_some() {
                        ui.set_player_end_prompt_episode(ui.get_player_is_series());
                        ui.set_player_end_prompt_step(1);
                    }
                });
            } else {
                let end_error = error.as_deref();
                if retry_current_source_after_seek(end_error, state_slot, session, controller, ui, runtime_handle) {
                    return;
                }
                if try_stream_failover(ui, session, core, end_error) {
                    return;
                }
                match schedule_automatic_recovery(
                    &read_state(state_slot),
                    session,
                    controller,
                    ui,
                    runtime_handle,
                    None,
                ) {
                    RecoveryDisposition::Scheduled | RecoveryDisposition::InFlight => {}
                    RecoveryDisposition::Exhausted | RecoveryDisposition::Unavailable => {
                        show_player_error(
                            ui,
                            error.unwrap_or_else(|| {
                                "Playback failed after retrying this source".to_owned()
                            }),
                        );
                    }
                }
            }
        }
        PlaybackEvent::FrameCaptured { request_id, path } => {
            tracing::info!(request_id, path = %path.display(), "frame captured");
            lock_session(session).last_capture_path = Some(path.clone());
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_player_last_capture_path(path.to_string_lossy().into_owned().into());
                    ui.set_player_status_message("Frame captured".into());
                }
            });
        }
        PlaybackEvent::FrameCaptureFailed {
            request_id,
            path,
            message,
        } => {
            tracing::error!(request_id, path = %path.display(), %message, "frame capture failed");
            queue_player_status(ui, format!("Frame capture failed: {message}"));
        }
        PlaybackEvent::ChaptersUpdated(chapters) => {
            tracing::debug!(chapter_count = chapters.len(), "embedded chapters updated");
        }
        PlaybackEvent::HdrStateChanged {
            requested,
            applied,
            content_hdr,
            passthrough_available,
        } => {
            tracing::info!(
                ?requested,
                ?applied,
                content_hdr,
                passthrough_available,
                "HDR state changed"
            );
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_player_hdr_mode(hdr_mode_index(applied));
                    ui.set_player_hdr_content(content_hdr);
                    ui.set_player_hdr_passthrough_available(passthrough_available);
                    if requested == HdrMode::Passthrough && applied != requested {
                        ui.set_player_status_message(
                            "HDR passthrough is unavailable; tone mapping is active".into(),
                        );
                    }
                }
            });
        }
        PlaybackEvent::SpatialAudioChanged {
            requested,
            applied,
            message,
        } => {
            tracing::info!(?requested, ?applied, %message, "spatial audio state changed");
            let fallback = requested != applied;
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.set_settings_spatial_audio_status(message.clone().into());
                    if fallback {
                        ui.set_player_status_message(message.into());
                    }
                }
            });
        }
        PlaybackEvent::ClientMessage(args) => {
            tracing::debug!(argument_count = args.len(), "MPV client message received");
        }
        PlaybackEvent::VideoShadersConfigured { request_id } => {
            let update = {
                let mut coordinator = lock_shader_coordinator(shader_coordinator);
                coordinator.configured(request_id)
            };
            if let (Some(controller), Some(update)) = (controller.get(), update) {
                tracing::info!(
                    request_id,
                    effective_preset = ?update.projection.active_preset,
                    "MPV video shaders configured"
                );
                dispatch_shader_update(controller, ui, update);
            } else {
                tracing::debug!(request_id, "ignored stale video shader acknowledgement");
            }
        }
        PlaybackEvent::VideoShadersRejected {
            request_id,
            message,
        } => {
            let update = {
                let mut coordinator = lock_shader_coordinator(shader_coordinator);
                coordinator.rejected(request_id, message.clone())
            };
            if let (Some(controller), Some(update)) = (controller.get(), update) {
                tracing::warn!(request_id, %message, "MPV rejected video shader configuration");
                dispatch_shader_update(controller, ui, update);
            } else {
                tracing::debug!(request_id, "ignored stale video shader rejection");
            }
        }
        PlaybackEvent::Warning(error) => tracing::warn!(%error, "MPV command failed"),
        PlaybackEvent::Error { load_token, message: error } => {
            {
                let current = lock_session(session);
                if current.url.is_none() || current.subtitle_epoch != load_token { return; }
                current.trace_player_load_failure("mpv_error", Some(&error));
            }
            tracing::error!(%error, "MPV playback error");
            let episode_rejected = {
                let current = lock_session(session);
                if current.url.is_none() {
                    return;
                }
                current.source_file_hash.as_deref().zip(current.source_episode_id.as_deref())
                    .is_some_and(|(hash, episode)| stream_server::episode_file_rejected(
                        hash, episode, current.source_file_index
                    ))
            };
            if show_source_file_review(ui, core, session) {
                return;
            }
            let message = if episode_rejected { UNVERIFIED_EPISODE } else { &error };
            if !episode_rejected && retry_current_source_after_seek(Some(message), state_slot, session, controller, ui, runtime_handle) {
                return;
            }
            if try_stream_failover(ui, session, core, Some(message)) {
                return;
            }
            if episode_rejected {
                cancel_stall_watch(&mut lock_session(session));
                show_player_error(ui, message.to_owned());
                return;
            }
            match schedule_automatic_recovery(
                &read_state(state_slot),
                session,
                controller,
                ui,
                runtime_handle,
                None,
            ) {
                RecoveryDisposition::Scheduled | RecoveryDisposition::InFlight => {}
                RecoveryDisposition::Exhausted | RecoveryDisposition::Unavailable => {
                    show_player_error(ui, error);
                }
            }
        }
        PlaybackEvent::Shutdown => tracing::info!("MPV playback shutdown event received"),
    }
}

fn hdr_mode_index(mode: HdrMode) -> i32 {
    match mode {
        HdrMode::Auto => 0,
        HdrMode::Passthrough => 1,
        HdrMode::ToneMap => 2,
        HdrMode::Disabled => 3,
    }
}

fn format_discord_time(seconds: i64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds / 60) % 60;
    let remaining_seconds = seconds % 60;
    if hours > 0 {
        format!("{:02}:{:02}:{:02}", hours, minutes, remaining_seconds)
    } else {
        format!("{:02}:{:02}", minutes, remaining_seconds)
    }
}

struct TidbRequest {
    video_key: String,
    media_id: String,
    season: Option<u32>,
    episode: Option<u32>,
    duration_secs: i64,
}

struct DiscordMedia {
    title: String,
    presence_title: Option<String>,
    image: Option<String>,
    /// Next-best cover candidate (e.g. the background) used only by the OS media
    /// session, so a broken poster URL still yields a thumbnail. Discord fetches
    /// `image` remotely itself and does not use this.
    image_fallback: Option<String>,
}

struct CorePlaybackProjection {
    media: Option<DiscordMedia>,
    tidb_request: Option<TidbRequest>,
    resolved_video_hash: Option<Option<String>>,
}

#[cfg_attr(feature = "profiling", hotpath::measure)]
fn project_core_playback_state(
    model: &AppModel,
    duration_secs: i64,
    needs_media_meta: bool,
    needs_discord_media: bool,
    needs_tidb_request: bool,
    needs_video_hash: bool,
) -> CorePlaybackProjection {
    let discord_enabled = model.ctx.profile.settings.discord_rpc_enabled;
    let meta_item = model
        .player
        .meta_item
        .as_ref()
        .and_then(|meta_item| meta_item.content.as_ref().and_then(Loadable::ready));

    let tidb_request = if needs_tidb_request {
        meta_item.map(|meta_item| {
            let season = model
                .player
                .series_info
                .as_ref()
                .map(|series| series.season);
            let episode = model
                .player
                .series_info
                .as_ref()
                .map(|series| series.episode);
            let source_id = meta_item.preview.id.as_str();
            TidbRequest {
                video_key: format!(
                    "{}:{}:{}:{duration_secs}",
                    source_id,
                    season.unwrap_or_default(),
                    episode.unwrap_or_default()
                ),
                media_id: source_id.to_owned(),
                season,
                episode,
                duration_secs,
            }
        })
    } else {
        None
    };

    // Built for the OS media session whenever its metadata is stale, and for
    // Discord on its own cadence. Gating the Discord case on `discord_enabled`
    // here keeps this off the hot path when Discord is disabled.
    let media = (needs_media_meta || (needs_discord_media && discord_enabled)).then(|| {
        let title = model
            .player
            .selected
            .as_ref()
            .and_then(|selected| {
                meta_item
                    .zip(selected.stream_request.as_ref())
                    .map(|(meta_item, stream_request)| {
                        match meta_item
                            .videos
                            .iter()
                            .find(|video| video.id == stream_request.path.id)
                        {
                            Some(video)
                                if meta_item.preview.behavior_hints.default_video_id.is_none() =>
                            {
                                match &video.series_info {
                                    Some(series_info) => format!(
                                        "{} - {} ({}x{})",
                                        meta_item.preview.name,
                                        video.title,
                                        series_info.season,
                                        series_info.episode
                                    ),
                                    None => format!("{} - {}", meta_item.preview.name, video.title),
                                }
                            }
                            _ => meta_item.preview.name.to_owned(),
                        }
                    })
                    .or_else(|| selected.stream.name.to_owned())
            })
            .unwrap_or_else(|| "Unknown".to_owned());
        // Ordered cover candidates: poster first, then background, then the
        // library poster. `image` is the primary; the OS media session falls
        // through to the next when an earlier URL cannot be fetched or decoded.
        let library_item = model.player.selected.as_ref()
            .and_then(|selected| selected.meta_request.as_ref())
            .and_then(|req| model.ctx.library.items.get(&req.path.id));
        let library_poster = library_item
            .and_then(|lib_item| lib_item.poster.as_ref().map(ToString::to_string));
        let presence_title = (needs_discord_media && discord_enabled).then(|| {
            let series_title = meta_item
                .map(|item| item.preview.name.as_str())
                .or_else(|| library_item.map(|item| item.name.as_str()))
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&title);
            match &model.player.series_info {
                Some(episode) => format!(
                    "{} (S{:02}E{:02})",
                    series_title, episode.season, episode.episode,
                ),
                None => series_title.to_owned(),
            }
        });
        let mut candidates: Vec<String> = Vec::new();
        for candidate in [
            meta_item
                .and_then(|meta_item| meta_item.preview.poster.as_ref().map(ToString::to_string)),
            meta_item.and_then(|meta_item| {
                meta_item
                    .preview
                    .background
                    .as_ref()
                    .map(ToString::to_string)
            }),
            library_poster,
        ]
        .into_iter()
        .flatten()
        {
            if !candidate.is_empty() && !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        DiscordMedia {
            title,
            presence_title,
            image: candidates.first().cloned(),
            image_fallback: candidates.get(1).cloned(),
        }
    });

    let resolved_video_hash = needs_video_hash
        .then(|| {
            model
                .player
                .stream
                .as_ref()
                .and_then(Loadable::ready)
                .map(|(_, stream)| stream.behavior_hints.video_hash.clone())
        })
        .flatten();

    CorePlaybackProjection {
        media,
        tidb_request,
        resolved_video_hash,
    }
}

fn publish_discord_playback(
    state: &PlaybackState,
    session: &Arc<Mutex<SessionState>>,
    discord_rpc: &crate::discord::DiscordRpc,
    media: &DiscordMedia,
    force: bool,
) {
    let Some(title) = media.presence_title.as_ref() else { return; };
    let position = state.time.round().max(0.0) as i64;
    let duration = state.duration.round().max(0.0) as i64;
    let now = chrono::Utc::now().timestamp();
    let activity = DiscordActivity {
        state: if !state.paused {
            "Watching".to_owned()
        } else if duration > 0 {
            format!("Paused at {} / {}", format_discord_time(position), format_discord_time(duration))
        } else {
            "Paused".to_owned()
        },
        details: title.clone(),
        image: media.image.clone(),
        start_timestamp: (!state.paused).then_some(now - position),
        end_timestamp: (!state.paused && duration > position).then_some(now + (duration - position)),
    };
    let mut current = lock_session(session);
    current.last_discord_projection_at = Some(Instant::now());
    current.last_discord_paused = Some(state.paused);
    if force || current.last_discord_activity.as_ref() != Some(&activity) {
        let _ = discord_rpc.set_activity(
            &activity.state,
            &activity.details,
            activity.image.as_deref(),
            activity.start_timestamp,
            activity.end_timestamp,
        );
        current.last_discord_activity = Some(activity);
    }
}

fn dispatch_state_to_core(
    state: &PlaybackState,
    session: &Arc<Mutex<SessionState>>,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    discord_rpc: &Arc<crate::discord::DiscordRpc>,
    media_session: &Arc<crate::media_session::MediaSession>,
    ui: &slint::Weak<MainWindow>,
    runtime_handle: &tokio::runtime::Handle,
) {
    let now = Instant::now();
    let current_time_secs = state.time.round().max(0.0) as i64;
    let duration_secs = state.duration.round().max(0.0) as i64;
    let (needs_tidb_request, needs_discord_media, needs_media_meta, needs_video_hash) = {
        let current = lock_session(session);
        (
            state.loaded && duration_secs > 0 && current.tidb_fetched_id.is_none(),
            state.loaded
                && (current
                    .last_discord_projection_at
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(5))
                    || current.last_discord_paused != Some(state.paused)),
            state.loaded,
            !current.video_hash_resolved,
        )
    };

    let core_projection = core.model().ok().map(|model| {
        project_core_playback_state(
            &model,
            duration_secs,
            needs_media_meta,
            needs_discord_media,
            needs_tidb_request,
            needs_video_hash,
        )
    });

    if let Some(request) = core_projection
        .as_ref()
        .and_then(|projection| projection.tidb_request.as_ref())
    {
        let fetch_generation = {
            let mut current = lock_session(session);
            if current.tidb_fetched_id.is_some() {
                None
            } else {
                if let Some(task) = current.tidb_task.take() {
                    task.abort();
                }
                current.tidb_fetched_id = Some(request.video_key.clone());
                current.tidb_segments.clear();
                Some(current.playback_generation)
            }
        };
        if let Some(fetch_generation) = fetch_generation {
            let expected_id = request.video_key.clone();
            let session_clone = session.clone();
            let fetch_task = crate::theintrodb::fetch_segments(
                runtime_handle,
                crate::secure_settings::tidb_api_key(),
                request.media_id.clone(),
                request.season,
                request.episode,
                request.duration_secs,
                move |segments| {
                    let mut current = lock_session(&session_clone);
                    if current.playback_generation != fetch_generation
                        || current.tidb_fetched_id.as_deref() != Some(expected_id.as_str())
                    {
                        tracing::debug!("ignored stale TheIntroDB response");
                        return;
                    }
                    current.tidb_segments = segments;
                    current.tidb_task = None;
                },
            );
            let mut current = lock_session(session);
            if current.playback_generation == fetch_generation
                && current.tidb_fetched_id.as_deref() == Some(request.video_key.as_str())
            {
                current.tidb_task = Some(fetch_task);
            } else {
                fetch_task.abort();
            }
        }
    }

    if needs_discord_media {
        if let Some(media) = core_projection
            .as_ref()
            .and_then(|projection| projection.media.as_ref())
        {
            publish_discord_playback(state, session, discord_rpc, media, false);
        }
    } else if !state.loaded {
        let should_clear = {
            let mut current = lock_session(session);
            let changed = current.last_discord_activity.take().is_some();
            current.last_discord_projection_at = None;
            current.last_discord_paused = None;
            changed
        };
        if should_clear {
            let _ = discord_rpc.clear_activity();
        }
    }

    // OS media session (system controls + wake lock). Independent of Discord:
    // reflects playback whether or not Discord presence is enabled.
    if state.loaded {
        if let Some(media) = core_projection
            .as_ref()
            .and_then(|projection| projection.media.as_ref())
        {
            let should_update = {
                let mut current = lock_session(session);
                let key = (
                    current.playback_generation,
                    duration_secs,
                    media.title.clone(),
                    media.image.clone(),
                );
                if current.last_media_meta_key.as_ref() != Some(&key) {
                    current.last_media_meta_key = Some(key);
                    true
                } else {
                    false
                }
            };
            if should_update {
                media_session.set_metadata(
                    &media.title,
                    media.image.as_deref(),
                    media.image_fallback.as_deref(),
                    duration_secs,
                );
            }
        }

        let playing = !state.paused;
        let push_playback = {
            let mut current = lock_session(session);
            let changed = current.last_media_playing != Some(playing)
                || current
                    .last_media_push_at
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1));
            if changed {
                current.last_media_playing = Some(playing);
                current.last_media_push_at = Some(now);
            }
            changed
        };
        if push_playback {
            media_session.set_playback(playing, current_time_secs);
            crate::taskbar_media::set_state(if playing {
                crate::taskbar_media::ButtonState::Playing
            } else {
                crate::taskbar_media::ButtonState::Paused
            });
            crate::taskbar_media::set_progress(current_time_secs, duration_secs);
        }
    } else {
        let should_clear = {
            let mut current = lock_session(session);
            let changed = current.last_media_meta_key.take().is_some()
                || current.last_media_playing.take().is_some();
            current.last_media_push_at = None;
            changed
        };
        if should_clear {
            media_session.clear();
            crate::taskbar_media::set_state(crate::taskbar_media::ButtonState::Hidden);
        }
    }

    let mut paused_action = None;
    let mut time_action = None;
    let mut video_params_action = None;
    let skip_button_state;
    {
        let mut current = lock_session(session);
        if let Some(resolved_hash) = core_projection
            .as_ref()
            .and_then(|projection| projection.resolved_video_hash.as_ref())
        {
            current.video_hash_resolved = true;
            current.cached_video_hash = resolved_hash.clone();
        }

        if current.last_paused != Some(state.paused) {
            current.last_paused = Some(state.paused);
            paused_action = Some(ActionPlayer::PausedChanged {
                paused: state.paused,
            });
        }

        let time = current_time_secs.max(0) as u64;
        if state.loaded
            && current.startup_trace.as_ref().is_none_or(|trace| trace.comparison_id.is_none() && !trace.source_rejected)
            && current.startup_position.is_none_or(|position| state.startup_seek_finished(position))
            && !state.seeking
            && time >= current.last_time
            && current
                .last_time_dispatch
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
        {
            current.last_time = time;
            current.last_time_dispatch = Some(now);
            time_action = Some(ActionPlayer::TimeChanged {
                time,
                duration: duration_secs.max(0) as u64,
                device: PLAYER_DEVICE.to_owned(),
            });
            if let Some(hash) = current.source_file_hash.clone() {
                if !current.watched_play_noted {
                    crate::watched_cache::note_played(&hash, state.filename.as_deref());
                    current.watched_play_noted = true;
                }
                if duration_secs >= 60
                    && (current_time_secs as f64) / (duration_secs as f64) >= 0.95
                {
                    crate::watched_cache::note_completed(&hash, state.filename.as_deref());
                }
            }
        }

        let params_changed = current.last_video_params.as_ref().is_none_or(|previous| {
            previous.hash.as_deref() != current.cached_video_hash.as_deref()
                || previous.size != state.file_size
                || previous.filename.as_deref() != state.filename.as_deref()
        });
        if params_changed
            && (current.cached_video_hash.is_some()
                || state.file_size.is_some()
                || state.filename.is_some())
        {
            let params = VideoParams {
                hash: current.cached_video_hash.clone(),
                size: state.file_size,
                filename: state.filename.clone(),
            };
            current.last_video_params = Some(params.clone());
            video_params_action = Some(ActionPlayer::VideoParamsChanged {
                video_params: Some(params),
            });
        }

        let next_skip_button_state = if state.loaded {
            crate::theintrodb::check_active_segment(state.time, &current.tidb_segments)
                .map(|segment| {
                    crate::config::with_config(|config| match segment.segment_type.as_str() {
                        "intro" if config.tidb_show_intro => SkipButtonState::Intro,
                        "recap" if config.tidb_show_recap => SkipButtonState::Recap,
                        "credits" if config.tidb_show_credits => SkipButtonState::Credits,
                        "preview" if config.tidb_show_preview => SkipButtonState::Preview,
                        _ => SkipButtonState::Hidden,
                    })
                })
                .unwrap_or_else(|| {
                    embedded_chapter_skip(state)
                        .map(|(kind, _)| kind)
                        .unwrap_or(SkipButtonState::Hidden)
                })
        } else {
            SkipButtonState::Hidden
        };
        skip_button_state = (current.last_skip_button_state != Some(next_skip_button_state))
            .then_some(next_skip_button_state);
        if skip_button_state.is_some() {
            current.last_skip_button_state = Some(next_skip_button_state);
        }
    }

    if let Some(action) = paused_action {
        dispatch_player(core, action);
    }
    if let Some(action) = time_action {
        dispatch_player(core, action);
    }
    if let Some(action) = video_params_action {
        dispatch_player(core, action);
    }
    if let Some(skip_button_state) = skip_button_state {
        let ui = ui.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui.upgrade() {
                ui.set_player_show_skip_button(skip_button_state.is_visible());
                ui.set_player_skip_button_label(skip_button_state.label().into());
            }
        });
    }
}

fn expand_language_code(code: &str) -> String {
    let code_lower = code.to_lowercase();
    match code_lower.as_str() {
        "eng" | "en" | "english" => "eng,en,english".to_string(),
        "pol" | "pl" | "polish" | "polski" => "pol,pl,polish,polski".to_string(),
        "fre" | "fra" | "fr" | "french" => "fre,fra,fr,french".to_string(),
        "ger" | "deu" | "de" | "german" => "ger,deu,de,german".to_string(),
        "spa" | "es" | "spanish" => "spa,es,spanish".to_string(),
        "ita" | "it" | "italian" => "ita,it,italian".to_string(),
        "por" | "pt" | "portuguese" => "por,pt,portuguese".to_string(),
        "rus" | "ru" | "russian" => "rus,ru,russian".to_string(),
        "zho" | "chi" | "zh" | "chinese" => "zho,chi,zh,chinese".to_string(),
        "hin" | "hi" | "hindi" => "hin,hi,hindi".to_string(),
        "mal" | "ml" | "malayalam" => "mal,ml,malayalam".to_string(),
        "tam" | "ta" | "tamil" => "tam,ta,tamil".to_string(),
        "tel" | "te" | "telugu" => "tel,te,telugu".to_string(),
        "jpn" | "ja" | "japanese" => "jpn,ja,japanese".to_string(),
        "kor" | "ko" | "korean" => "kor,ko,korean".to_string(),
        other => {
            if other.len() == 3 {
                format!("{other},{}", &other[..2])
            } else {
                other.to_string()
            }
        }
    }
}

fn apply_children_audio(
    state: &PlaybackState,
    session: &Arc<Mutex<SessionState>>,
    controller: &Arc<OnceLock<PlaybackController>>,
    ui: &slint::Weak<MainWindow>,
) -> bool {
    use stream_ranking::polish_versions::Version;
    let version = crate::playback::PlaybackSelections::global().and_then(|s| s.current_version())
        .or_else(|| crate::config::with_config(|c| c.children_recommendations).then_some(Version::Dubbing));
    let Some(version) = version else { return false; };
    if !state.loaded || state.audio_tracks.is_empty() { return false; }
    let Some(controller) = controller.get() else { return false; };
    let tracks = state.audio_tracks.iter().enumerate()
        .map(|(index, track)| (index, track.language.as_deref(), track.title.as_deref(), track.selected));
    let index = if version == Version::Subtitles {
        let original_language = lock_session(session).original_audio_language.clone();
        crate::children_audio::preferred_original_audio(tracks, original_language.as_deref())
    } else {
        crate::children_audio::preferred_polish_audio(tracks, Some(version == Version::Dubbing))
    };
    let choice = index.map(|index| state.audio_tracks[index].id.clone());
    {
        let mut current = lock_session(session);
        if !current.media_loaded || current.manual_audio_selection { return false; }
        if current.last_children_audio_choice.as_ref() == Some(&choice)
            && (choice.is_none() || choice == state.active_audio_track) { return false; }
        current.last_children_audio_choice = Some(choice.clone());
    }
    if let Some(choice) = choice {
        if state.active_audio_track.as_deref() != Some(choice.as_str()) {
            log_command(controller.send(PlaybackCommand::SetAudioTrack(Some(choice.clone()))));
        }
        let language = index.and_then(|index| state.audio_tracks[index].language.as_deref());
        tracing::info!(track = %choice, ?language, version = version.label(), "polish_version_audio_selected");
    } else if version != Version::Subtitles {
        // Prefer original/first track over leaving aid stuck on a missing PL
        // preference (which can present as silent playback with video).
        let fallback = crate::children_audio::preferred_original_audio(
            state.audio_tracks.iter().enumerate().map(|(index, track)| {
                (
                    index,
                    track.language.as_deref(),
                    track.title.as_deref(),
                    track.selected,
                )
            }),
            None,
        )
        .or(Some(0))
        .map(|index| state.audio_tracks[index].id.clone());
        if let Some(fallback) = fallback {
            if state.active_audio_track.as_deref() != Some(fallback.as_str()) {
                log_command(controller.send(PlaybackCommand::SetAudioTrack(Some(fallback.clone()))));
            }
            tracing::info!(
                track = %fallback,
                version = version.label(),
                "polish_version_audio_fallback"
            );
        }
        queue_player_status(ui, "Nie można potwierdzić wybranej wersji dźwięku w tym pliku. Sprawdź ścieżki audio lub wybierz inne źródło.");
        tracing::info!(version = version.label(), "polish_version_audio_unavailable");
    }
    false
}

const ORIGINAL_AUDIO_UNAVAILABLE: &str = "Dostępne wydania nie udostępniły oryginalnej ścieżki dźwiękowej.";

fn apply_automatic_subtitles(
    state: &PlaybackState,
    session: &Mutex<SessionState>,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    controller: &Arc<OnceLock<PlaybackController>>,
) {
    if !state.loaded {
        return;
    }
    let Some(controller) = controller.get() else { return };
    let Some(settings) = core.model().ok().map(|model| model.ctx.profile.settings.clone()) else {
        return;
    };
    let children = crate::config::with_config(|config| config.children_recommendations);
    let version = crate::playback::PlaybackSelections::global().and_then(|s| s.current_version());
    let enforce_polish = children || version.is_some();
    if !enforce_polish && (!settings.subtitles_auto_select || settings.subtitles_language.as_deref() == Some("none")) {
        return;
    }
    let preferred = if enforce_polish { "pol" } else { settings.subtitles_language.as_deref().unwrap_or("pol") };
    let napisy = version == Some(stream_ranking::polish_versions::Version::Subtitles);
    let eligible = || state.subtitle_tracks.iter().enumerate().filter(|(_, track)| {
        (!napisy || track.external) && track.title.as_deref() != Some(SUBDL_MANUAL_LABEL)
    });
    // Encoding damage first, then whether the cue times fit this file: a track
    // that ends inside the video beats one that needs a speed fix, which beats
    // one that overruns it (made for another cut or frame rate).
    let polish_quality = |track: &playback_mpv::SubtitleTrack| {
        let encoding = match track.title.as_deref() {
            Some(DAMAGED_SUBTITLE_LABEL) => 0,
            Some(REPAIRED_SUBTITLE_LABEL) => 1,
            _ => 2,
        };
        (encoding, subtitle_fit(track, state.duration).rank())
    };
    let is_polish = |track: &playback_mpv::SubtitleTrack| {
        crate::subtitle_policy::language_key(track.language.as_deref().unwrap_or("")) == "pol"
    };
    let best_polish = eligible().filter(|(_, track)| is_polish(track))
        .map(|(_, track)| polish_quality(track)).max().unwrap_or_default();
    let tracks = eligible().filter(|(_, track)| !is_polish(track)
        || polish_quality(track) == best_polish).map(|(index, track)| {
        (index, track.language.as_deref(), state.active_subtitle_track.as_ref() == Some(&track.id))
    });
    let index = if enforce_polish {
        let polish_audio = crate::children_audio::preferred_audio(state.audio_tracks.iter().enumerate()
            .map(|(index, track)| (index, track.language.as_deref(), track.title.as_deref(), track.selected))).is_some();
        if state.audio_tracks.is_empty() { None }
        else { crate::children_audio::preferred_subtitle(
            version != Some(stream_ranking::polish_versions::Version::Subtitles) && polish_audio, tracks) }
    } else { crate::subtitle_policy::preferred_track(
        tracks,
        preferred,
    ) };
    let choice = index.map(|index| state.subtitle_tracks[index].id.clone());
    {
        let mut session = lock_session(session);
        if !session.media_loaded || session.manual_subtitle_selection {
            return;
        }
        if choice == state.active_subtitle_track {
            session.last_auto_subtitle_choice = None;
            return;
        }
        let change = (state.active_subtitle_track.clone(), choice.clone());
        if session.last_auto_subtitle_choice.as_ref() == Some(&change) {
            return;
        }
        if let Err(error) = controller.send(PlaybackCommand::SetSubtitleTrack(choice.clone())) {
            tracing::warn!(%error, "could not apply automatic subtitle preference");
            return;
        }
        session.last_auto_subtitle_choice = Some(change);
    }
    tracing::info!(preferred_language = preferred, track = ?choice, "applying automatic subtitle preference");
}

/// How an mpv subtitle track's cue times relate to the playing file.
fn subtitle_fit(track: &playback_mpv::SubtitleTrack, duration: f64) -> crate::subtitle_sync::Fit {
    use crate::subtitle_sync::Fit;
    if !track.external {
        return Fit::Unknown;
    }
    track
        .source_url
        .as_deref()
        .and_then(crate::subtitle_sync::timing_for_url)
        .map_or(Fit::Unknown, |timing| crate::subtitle_sync::fit(&timing, duration))
}

/// Sets mpv `sub-speed` for the active subtitle: the menu choice, or the
/// frame-rate correction `subtitle_sync` finds for a track that overruns the
/// video. Runs on every state event; sends only when the speed changes.
fn apply_subtitle_speed(
    state: &PlaybackState,
    session: &Mutex<SessionState>,
    controller: &PlaybackController,
    ui: &slint::Weak<MainWindow>,
) {
    use crate::subtitle_sync::Fit;
    if !state.loaded || state.duration <= 0.0 {
        return;
    }
    let active = state
        .active_subtitle_track
        .as_ref()
        .and_then(|id| state.subtitle_tracks.iter().find(|track| &track.id == id));
    let fit = active.map_or(Fit::Unknown, |track| subtitle_fit(track, state.duration));
    let (speed, mode, announce, label) = {
        let mut session = lock_session(session);
        if !session.media_loaded {
            return;
        }
        let mode = session.subtitle_speed_mode;
        let speed = match mode {
            SubtitleSpeedMode::Manual(speed) => speed,
            SubtitleSpeedMode::Auto => fit.speed(),
        };
        let label = mode.label(fit);
        let label_changed = session.subtitle_speed_label.as_deref() != Some(label.as_str());
        if label_changed {
            session.subtitle_speed_label = Some(label.clone());
        }
        let speed_changed = session
            .subtitle_speed_applied
            .is_none_or(|applied| (applied - speed).abs() > 1e-6);
        if speed_changed {
            if let Err(error) = controller.send(PlaybackCommand::SetSubtitleSpeed(speed)) {
                tracing::warn!(%error, "could not apply subtitle speed");
                return;
            }
            session.subtitle_speed_applied = Some(speed);
        }
        let announce = speed_changed
            && mode == SubtitleSpeedMode::Auto
            && matches!(fit, Fit::Speed(_))
            && session.subtitle_speed_announced.as_ref() != state.active_subtitle_track.as_ref();
        if announce {
            session.subtitle_speed_announced = state.active_subtitle_track.clone();
        }
        if !speed_changed && !label_changed {
            return;
        }
        (speed, mode, announce, label_changed.then_some(label))
    };
    let timing = active
        .and_then(|track| track.source_url.as_deref())
        .and_then(crate::subtitle_sync::timing_for_url);
    tracing::info!(
        track = ?state.active_subtitle_track,
        fit = fit.log_name(),
        mode = ?mode,
        speed,
        duration_seconds = state.duration,
        cue_first_seconds = timing.map(|t| t.first),
        cue_end_seconds = timing.map(|t| t.end),
        cues = timing.map(|t| t.cues),
        "subtitle_sync_speed_applied"
    );
    let weak = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(label) = label {
            ui.set_player_subtitle_speed_label(label.into());
        }
        if announce {
            ui.set_player_status_message(
                format!(
                    "Napisy były do innej wersji filmu: dopasowano {}. Zmienisz to w menu napisów.",
                    crate::subtitle_sync::speed_description(speed)
                )
                .into(),
            );
        }
    });
}

fn restore_stream_state(
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    controller: &Arc<OnceLock<PlaybackController>>,
    ui: &slint::Weak<MainWindow>,
    testing_startup: bool,
) {
    let Some(controller) = controller.get() else {
        return;
    };
    let model = core.model().ok();
    let settings = model.as_ref().map(|m| m.ctx.profile.settings.clone());
    let stream_state = model.and_then(|m| m.player.stream_state.clone());
    let selected_version = crate::playback::PlaybackSelections::global().and_then(|s| s.current_version());
    let enforce_polish = selected_version.is_some()
        || crate::config::with_config(|config| config.children_recommendations);
    let subtitle_language = settings.as_ref()
        .and_then(|settings| settings.subtitles_language.as_deref())
        .unwrap_or("pol");
    let auto_subtitles = settings.as_ref().is_none_or(|settings| settings.subtitles_auto_select)
        && subtitle_language != "none";
    let wait_for_polish = enforce_polish
        || (auto_subtitles && crate::subtitle_policy::language_key(subtitle_language) == "pol");

    if let Some(ref settings) = settings {
        if let Some(ref audio_lang) = settings.audio_language {
            let alang_expanded = expand_language_code(audio_lang);
            log_command(controller.send(PlaybackCommand::SetAudioLanguage(alang_expanded)));
        }
    }
    let slang = if wait_for_polish { "pol,pl,polish,polski".to_owned() }
        else if auto_subtitles { expand_language_code(subtitle_language) }
        else { String::new() };
    log_command(controller.send(PlaybackCommand::SetSubtitleLanguage(slang)));

    // Both benchmark arms confirm the same amount of playback at normal speed.
    let restored_speed = stream_state.as_ref().and_then(|state| state.playback_speed);
    if let Some(speed) = if testing_startup { Some(1.0) } else { restored_speed } {
        log_command(controller.send(PlaybackCommand::SetSpeed(f64::from(speed))));
    }

    if let Some(ref stream_state) = stream_state {
        if let Some(ref audio) = stream_state.audio_track {
            log_command(controller.send(PlaybackCommand::SetAudioTrack(Some(audio.id.clone()))));
        } else {
            log_command(controller.send(PlaybackCommand::SetAudioTrack(Some("auto".to_string()))));
        }
        // Always push delays into mpv: loadfile keeps the previous sub-delay /
        // audio-delay, so skipping the command leaves UI at 0s while cues stay shifted.
        log_command(controller.send(PlaybackCommand::SetSubtitleDelay(
            stream_state.subtitle_delay.unwrap_or(0),
        )));
        if let Some(scale) = stream_state.subtitle_size {
            log_command(
                controller.send(PlaybackCommand::SetSubtitleScale(f64::from(scale) / 100.0)),
            );
        }
        if let Some(offset) = stream_state.subtitle_offset {
            log_command(
                controller.send(PlaybackCommand::SetSubtitlePosition(f64::from(
                    100.0 - offset.clamp(0.0, 100.0),
                ))),
            );
        }
        log_command(controller.send(PlaybackCommand::SetAudioDelay(
            stream_state.audio_delay.unwrap_or(0),
        )));
    } else {
        // No previous stream state exists: apply core default language preferences directly
        log_command(controller.send(PlaybackCommand::SetAudioTrack(Some("auto".to_string()))));
        log_command(controller.send(PlaybackCommand::SetSubtitleDelay(0)));
        log_command(controller.send(PlaybackCommand::SetAudioDelay(0)));
    }

    if enforce_polish {
        let language = if selected_version == Some(stream_ranking::polish_versions::Version::Subtitles) { "" } else { "pol,pl,polish,polski" };
        log_command(controller.send(PlaybackCommand::SetAudioLanguage(language.into())));
        log_command(controller.send(PlaybackCommand::SetAudioTrack(Some("auto".into()))));
    }
    let subtitle_track = if wait_for_polish {
        None
    } else {
        stream_state.as_ref()
            .and_then(|state| state.subtitle_track.as_ref())
            .map(|track| track.id.clone())
            .or_else(|| auto_subtitles.then(|| "auto".to_owned()))
    };
    log_command(controller.send(PlaybackCommand::SetSubtitleTrack(subtitle_track)));
    let weak = ui.clone();
    let subtitle_delay = stream_state
        .as_ref()
        .and_then(|s| s.subtitle_delay)
        .unwrap_or_default() as f32
        / 1_000.0;
    let audio_delay = stream_state
        .as_ref()
        .and_then(|s| s.audio_delay)
        .unwrap_or_default() as f32
        / 1_000.0;
    let subtitle_size = stream_state
        .as_ref()
        .and_then(|s| s.subtitle_size)
        .unwrap_or(100.0);
    let subtitle_offset = stream_state
        .as_ref()
        .and_then(|s| s.subtitle_offset)
        .unwrap_or(100.0);
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_player_subtitle_delay_seconds(subtitle_delay);
            ui.set_player_audio_delay_seconds(audio_delay);
            ui.set_player_subtitle_size_percent(subtitle_size);
            ui.set_player_subtitle_offset_percent(subtitle_offset);
        }
    });
}

fn schedule_ui_state(
    ui: &slint::Weak<MainWindow>,
    state: &SharedPlaybackState,
    scheduler: &Arc<UiStateScheduler>,
    autohide_task: &Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    runtime_handle: &tokio::runtime::Handle,
) {
    scheduler.generation.fetch_add(1, Ordering::AcqRel);
    enqueue_ui_state(ui, state, scheduler, autohide_task, runtime_handle);
}

fn enqueue_ui_state(
    ui: &slint::Weak<MainWindow>,
    state: &SharedPlaybackState,
    scheduler: &Arc<UiStateScheduler>,
    autohide_task: &Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    runtime_handle: &tokio::runtime::Handle,
) {
    if scheduler.pending.swap(true, Ordering::AcqRel) {
        return;
    }
    let ui = ui.clone();
    let state = state.clone();
    let scheduler = scheduler.clone();
    let failed_scheduler = scheduler.clone();
    let autohide_task = autohide_task.clone();
    let runtime_handle = runtime_handle.clone();
    let result = slint::invoke_from_event_loop(move || {
        let applied_generation = scheduler.generation.load(Ordering::Acquire);
        let snapshot = read_state(&state).clone();
        if let Some(ui) = ui.upgrade() {
            let mut projection = scheduler
                .projection
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            apply_state_to_ui(
                &ui,
                snapshot,
                &mut projection,
                &autohide_task,
                &runtime_handle,
            );
        }
        scheduler.pending.store(false, Ordering::Release);
        if scheduler.generation.load(Ordering::Acquire) != applied_generation {
            enqueue_ui_state(&ui, &state, &scheduler, &autohide_task, &runtime_handle);
        }
    });
    if let Err(error) = result {
        failed_scheduler.pending.store(false, Ordering::Release);
        tracing::error!(%error, "could not enqueue MPV state projection on the Slint event loop");
    }
}

fn apply_state_to_ui(
    ui: &MainWindow,
    state: Arc<PlaybackState>,
    projection: &mut PlayerUiProjectionCache,
    autohide_task: &Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    runtime_handle: &tokio::runtime::Handle,
) {
    let previous = projection.previous.as_deref();
    let was_paused = previous
        .map(|previous| previous.paused)
        .unwrap_or_else(|| ui.get_player_paused());
    let is_paused = state.paused;

    if previous.is_none_or(|previous| previous.loading != state.loading) {
        ui.set_player_loading(state.loading);
    }
    if previous.is_none_or(|previous| previous.buffering != state.buffering) {
        ui.set_player_buffering(state.buffering);
    }
    if previous
        .is_none_or(|previous| previous.cache_buffering_percent != state.cache_buffering_percent)
    {
        ui.set_player_buffering_percent(state.cache_buffering_percent as f32);
    }
    if previous.is_none_or(|previous| previous.paused != is_paused) {
        ui.set_player_paused(is_paused);
    }
    if previous.is_none_or(|previous| previous.volume != state.volume) {
        ui.set_player_volume(state.volume as f32);
    }
    if previous.is_none_or(|previous| previous.muted != state.muted) {
        ui.set_player_muted(state.muted);
    }
    if previous.is_none_or(|previous| previous.speed != state.speed) {
        ui.set_player_playback_speed(state.speed as f32);
    }

    let progress = if state.duration > 0.0 {
        (state.time / state.duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let previous_progress = previous.map(|previous| {
        if previous.duration > 0.0 {
            (previous.time / previous.duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    });
    if previous_progress != Some(progress) {
        ui.set_player_progress(progress);
    }

    let elapsed_second = state.time.round().max(0.0) as u64;
    if previous.is_none_or(|previous| previous.time.round().max(0.0) as u64 != elapsed_second) {
        ui.set_player_elapsed_time_str(format_time(state.time).into());
    }
    let duration_second = state.duration.round().max(0.0) as u64;
    if previous.is_none_or(|previous| previous.load_token != state.load_token
        || previous.duration.round().max(0.0) as u64 != duration_second)
    {
        ui.set_player_total_time_str(format_time(state.duration).into());
        ui.set_player_duration_seconds(state.duration.max(0.0) as f32);
    }

    let audio_tracks_changed =
        previous.is_none_or(|previous| previous.audio_tracks != state.audio_tracks);
    if audio_tracks_changed {
        let audio_labels = state
            .audio_tracks
            .iter()
            .map(|track| track_label(&track.title, &track.language, &track.codec))
            .map(SharedString::from)
            .collect::<Vec<_>>();
        ui.set_player_audio_tracks(ModelRc::new(VecModel::from(audio_labels)));
        let audio_language_labels = state
            .audio_tracks
            .iter()
            .map(|track| language_label(track.language.as_deref()))
            .map(SharedString::from)
            .collect::<Vec<_>>();
        ui.set_player_audio_track_languages(ModelRc::new(VecModel::from(audio_language_labels)));
        let audio_detail_labels = state
            .audio_tracks
            .iter()
            .map(|track| {
                track
                    .title
                    .as_deref()
                    .or(track.codec.as_deref())
                    .unwrap_or("Audio track")
            })
            .map(SharedString::from)
            .collect::<Vec<_>>();
        ui.set_player_audio_track_labels(ModelRc::new(VecModel::from(audio_detail_labels)));
    }
    if audio_tracks_changed
        || previous.is_none_or(|previous| previous.active_audio_track != state.active_audio_track)
    {
        ui.set_player_active_audio_idx(
            state
                .active_audio_track
                .as_ref()
                .and_then(|active| {
                    state
                        .audio_tracks
                        .iter()
                        .position(|track| &track.id == active)
                })
                .and_then(|index| i32::try_from(index).ok())
                .unwrap_or(-1),
        );
    }

    let subtitle_tracks_changed =
        previous.is_none_or(|previous| previous.subtitle_tracks != state.subtitle_tracks);
    // Menu notes ("pasuje do filmu", …) depend on the duration as well.
    let subtitle_fit_changed = previous
        .is_none_or(|previous| (previous.duration - state.duration).abs() > 0.5);
    if subtitle_tracks_changed || subtitle_fit_changed {
        let subtitle_labels = state
            .subtitle_tracks
            .iter()
            .map(subtitle_track_label)
            .map(SharedString::from)
            .collect::<Vec<_>>();
        ui.set_player_subtitles_tracks(ModelRc::new(VecModel::from(subtitle_labels)));
        let subtitle_track_languages = state
            .subtitle_tracks
            .iter()
            .map(|track| language_label(track.language.as_deref()))
            .collect::<Vec<_>>();
        ui.set_player_subtitle_track_languages(ModelRc::new(VecModel::from(
            subtitle_track_languages
                .iter()
                .map(|label| SharedString::from(label.as_str()))
                .collect::<Vec<_>>(),
        )));
        let subtitle_track_origins = state
            .subtitle_tracks
            .iter()
            .map(|track| {
                if !track.external {
                    return "Embedded".to_owned();
                }
                let origin = subtitle_origin(track.source_url.as_deref())
                    .unwrap_or_else(|| "External".to_owned());
                match subtitle_fit(track, state.duration).menu_note() {
                    Some(note) => format!("{origin} · {note}"),
                    None => origin,
                }
            })
            .map(SharedString::from)
            .collect::<Vec<_>>();
        ui.set_player_subtitle_track_origins(ModelRc::new(VecModel::from(subtitle_track_origins)));
        let mut subtitle_languages = Vec::<SharedString>::new();
        let mut subtitle_language_track_indices = Vec::<i32>::new();
        for (index, language) in subtitle_track_languages.iter().enumerate() {
            if subtitle_languages
                .iter()
                .any(|existing| existing.as_str() == language)
            {
                continue;
            }
            subtitle_languages.push(language.as_str().into());
            if let Ok(index) = i32::try_from(index) {
                subtitle_language_track_indices.push(index);
            }
        }
        ui.set_player_subtitle_languages(ModelRc::new(VecModel::from(subtitle_languages)));
        ui.set_player_subtitle_language_track_indices(ModelRc::new(VecModel::from(
            subtitle_language_track_indices,
        )));
    }
    if subtitle_tracks_changed
        || previous
            .is_none_or(|previous| previous.active_subtitle_track != state.active_subtitle_track)
    {
        ui.set_player_active_subtitle_idx(
            state
                .active_subtitle_track
                .as_ref()
                .and_then(|active| {
                    state
                        .subtitle_tracks
                        .iter()
                        .position(|track| &track.id == active)
                })
                .and_then(|index| i32::try_from(index).ok())
                .unwrap_or(-1),
        );
    }
    if subtitle_tracks_changed
        || previous.is_none_or(|previous| {
            previous.active_secondary_subtitle_track != state.active_secondary_subtitle_track
        })
    {
        ui.set_player_active_secondary_subtitle_idx(
            state
                .active_secondary_subtitle_track
                .as_ref()
                .and_then(|active| {
                    state
                        .subtitle_tracks
                        .iter()
                        .position(|track| &track.id == active)
                })
                .and_then(|index| i32::try_from(index).ok())
                .unwrap_or(-1),
        );
    }

    if previous.is_none_or(|previous| previous.ab_loop_a != state.ab_loop_a) {
        ui.set_player_ab_loop_a(state.ab_loop_a.unwrap_or(-1.0) as f32);
    }
    if previous.is_none_or(|previous| previous.ab_loop_b != state.ab_loop_b) {
        ui.set_player_ab_loop_b(state.ab_loop_b.unwrap_or(-1.0) as f32);
    }
    if previous.is_none_or(|previous| previous.hdr_mode != state.hdr_mode) {
        ui.set_player_hdr_mode(hdr_mode_index(state.hdr_mode));
    }
    if previous.is_none_or(|previous| previous.hdr_content != state.hdr_content) {
        ui.set_player_hdr_content(state.hdr_content);
    }
    if previous.is_none_or(|previous| {
        previous.hdr_passthrough_available != state.hdr_passthrough_available
    }) {
        ui.set_player_hdr_passthrough_available(state.hdr_passthrough_available);
    }

    if previous.is_none_or(|previous| previous.video_format != state.video_format) {
        ui.set_player_video_format(state.video_format.as_deref().unwrap_or_default().into());
    }
    if previous.is_none_or(|previous| previous.video_height != state.video_height) {
        let quality = state.video_height.map(|height| format!("{height}p"));
        ui.set_player_video_quality(quality.unwrap_or_default().into());
    }
    if previous.is_none_or(|previous| previous.audio_format != state.audio_format) {
        ui.set_player_audio_format(state.audio_format.as_deref().unwrap_or_default().into());
    }
    if previous.is_none_or(|previous| previous.file_format != state.file_format) {
        ui.set_player_file_format(state.file_format.as_deref().unwrap_or_default().into());
    }
    if previous.is_none_or(|previous| previous.hardware_decoder != state.hardware_decoder) {
        ui.set_player_hwdec(state.hardware_decoder.as_deref().unwrap_or_default().into());
    }

    let buffered_percent = if state.duration > 0.0 {
        ((state.buffered_until / state.duration) * 100.0).clamp(0.0, 100.0) as f32
    } else {
        0.0
    };
    let previous_buffered_percent = previous.map(|previous| {
        if previous.duration > 0.0 {
            ((previous.buffered_until / previous.duration) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        }
    });
    if previous_buffered_percent != Some(buffered_percent) {
        ui.set_player_buffered_percent(buffered_percent);
    }

    if was_paused && !is_paused {
        reset_autohide_timer(ui, autohide_task, runtime_handle);
    }
    projection.previous = Some(state);
}

fn install_renderer(
    ui: &MainWindow,
    source: RenderSource,
    playback_state: SharedPlaybackState,
    session: Arc<Mutex<SessionState>>,
    controller: PlaybackController,
    shader_coordinator: SharedShaderCoordinator,
) -> anyhow::Result<()> {
    tracing::info!(
        backend = "winit",
        renderer = "skia-opengl",
        "installing MPV renderer"
    );
    let window_weak = ui.as_weak();
    let mut context: Option<RenderContext> = None;
    let mut prewarm_spawned = false;
    let mut render_target_ready = false;
    let mut initial_surface_logged = false;
    let mut last_reported_load = None;
    let mut last_player_visible = None;
    let mut context_initialization_attempted = false;
    let mut missing_context_logged = false;
    let mut allocated_size: Option<(i32, i32)> = None;
    let mut pending_size: Option<(i32, i32)> = None;
    let mut pending_size_since = Instant::now();
    let resize_redraw = slint::Timer::default();
    const RESIZE_SETTLE: Duration = Duration::from_millis(100);
    ui.window()
        .set_rendering_notifier(move |state, graphics_api| {
            let _work = crate::ui_watchdog::Work::begin(crate::ui_watchdog::Phase::MpvRendering);
            let is_rendering_setup = matches!(&state, slint::RenderingState::RenderingSetup);
            let is_after_rendering = matches!(&state, slint::RenderingState::AfterRendering);

            if is_rendering_setup {
                tracing::info!(?graphics_api, "Slint rendering setup started");
                context_initialization_attempted = false;
            }

            // Slint's GL context is live once the notifier runs, so this is the
            // safe point to warm the driver on a background thread without
            // blocking the UI thread's own context creation. Creating the MPV
            // context below waits on `gpu_prewarm::is_ready()`.
            if !prewarm_spawned {
                prewarm_spawned = true;
                let redraw_weak = window_weak.clone();
                crate::gpu_prewarm::spawn(move || {
                    let redraw_weak = redraw_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = redraw_weak.upgrade() {
                            ui.window().request_redraw();
                        }
                    });
                });
            }

            // Fast startup deliberately installs MPV after the first window is
            // visible. In that case Slint's one-shot RenderingSetup notification
            // has already occurred, but its OpenGL context is equally current in
            // AfterRendering. Initialize there once, then request a new frame so
            // MPV draws in BeforeRendering and Slint composites the texture in
            // that same frame.
            if context.is_none()
                && !context_initialization_attempted
                && (is_rendering_setup || is_after_rendering)
                && crate::gpu_prewarm::is_ready()
            {
                context_initialization_attempted = true;
                if !is_rendering_setup {
                    tracing::info!(
                        ?graphics_api,
                        "initializing deferred MPV render context after Slint rendering"
                    );
                }
                if let Some(ui) = window_weak.upgrade() {
                    match create_render_context(&source, &window_weak, graphics_api) {
                        Ok(mut render_context) => {
                            let diagnostics = render_context.open_gl_diagnostics();
                            let capability = match diagnostics.video_shader_support() {
                                playback_mpv::VideoShaderSupport::Supported => {
                                    crate::shaders::ShaderContextCapability::Supported
                                }
                                playback_mpv::VideoShaderSupport::Unsupported(reason) => {
                                    crate::shaders::ShaderContextCapability::Unsupported(reason)
                                }
                            };
                            let shader_update = {
                                let mut coordinator = lock_shader_coordinator(&shader_coordinator);
                                coordinator.set_context_capability(capability)
                            };
                            tracing::info!(
                                backend = "winit",
                                renderer = "skia-opengl",
                                profile = ?diagnostics.profile,
                                context_profile = ?diagnostics.context_profile,
                                gl_major = diagnostics.major,
                                gl_minor = diagnostics.minor,
                                shader_support = ?diagnostics.video_shader_support(),
                                desired_preset = ?lock_shader_coordinator(&shader_coordinator)
                                    .desired_preset(),
                                effective_preset = ?shader_update.projection.active_preset,
                                "validated shared OpenGL shader capability"
                            );
                            dispatch_shader_update(&controller, &window_weak, shader_update);
                            match ensure_render_target(&ui, &mut render_context) {
                                Ok(ready) => render_target_ready = ready,
                                Err(error) => tracing::error!(
                                    %error,
                                    "MPV video render target creation failed"
                                ),
                            }
                            let size = ui.window().size();
                            allocated_size = Some((
                                i32::try_from(size.width).unwrap_or(i32::MAX),
                                i32::try_from(size.height).unwrap_or(i32::MAX),
                            ));
                            pending_size = allocated_size;
                            pending_size_since = Instant::now();
                            context = Some(render_context);
                            missing_context_logged = false;
                            tracing::info!("MPV OpenGL render context created");
                            if !is_rendering_setup {
                                ui.window().request_redraw();
                            }
                        }
                        Err(error) => {
                            tracing::error!(%error, "could not create MPV render context")
                        }
                    }
                } else {
                    context_initialization_attempted = false;
                }
            }

            match state {
                slint::RenderingState::RenderingSetup => {}
                slint::RenderingState::BeforeRendering => {
                    let Some(ui) = window_weak.upgrade() else {
                        return;
                    };
                    let player_visible = ui.get_show_player();
                    if last_player_visible != Some(player_visible) {
                        last_player_visible = Some(player_visible);
                        tracing::info!(player_visible, "player render visibility changed");
                    }
                    if context.is_none() && player_visible && !missing_context_logged {
                        missing_context_logged = true;
                        tracing::warn!(
                            "player is visible but the MPV render context is unavailable"
                        );
                    }
                    if !player_visible {
                        if let Some(context) = context.as_mut()
                            && let Err(error) = context.process_updates(false)
                        {
                            tracing::error!(%error, "MPV hidden-frame update processing failed");
                        }
                        return;
                    }

                    if let Some(context) = context.as_mut() {
                        let size = ui.window().size();
                        let requested_size = (
                            i32::try_from(size.width).unwrap_or(i32::MAX),
                            i32::try_from(size.height).unwrap_or(i32::MAX),
                        );
                        if requested_size.0 == 0 || requested_size.1 == 0 {
                            return;
                        }
                        if pending_size != Some(requested_size) {
                            pending_size = Some(requested_size);
                            pending_size_since = Instant::now();
                            if allocated_size != Some(requested_size) {
                                // A paused video may never schedule the frame that settles the resize.
                                let weak = window_weak.clone();
                                resize_redraw.start(slint::TimerMode::SingleShot, RESIZE_SETTLE, move || {
                                    if let Some(ui) = weak.upgrade() {
                                        ui.window().request_redraw();
                                    }
                                });
                            }
                        }
                        let resize_settled = pending_size_since.elapsed() >= RESIZE_SETTLE;
                        if !context.has_video_textures()
                            || (allocated_size != Some(requested_size) && resize_settled)
                        {
                            match ensure_render_target_size(&ui, context, requested_size) {
                                Ok(ready) => {
                                    render_target_ready = ready;
                                    allocated_size = Some(requested_size);
                                }
                                Err(error) => tracing::error!(
                                    %error,
                                    "MPV video render target creation failed"
                                ),
                            }
                        }
                    } else {
                        render_target_ready = false;
                    }
                    if !render_target_ready {
                        return;
                    }
                    let size = ui.window().size();
                    if let Some(context) = context.as_mut() {
                        let render_result = context.render();
                        if let Some(code) = context.take_gl_error() {
                            tracing::error!(
                                code = format_args!("{code:#x}"),
                                "OpenGL error after MPV render"
                            );
                        }
                        match render_result {
                            Ok(RenderOutcome::Rendered {
                                texture,
                                frame_ready,
                            }) => {
                                let image = unsafe {
                                    BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(
                                        texture.texture_id(),
                                        (texture.width(), texture.height()).into(),
                                    )
                                }
                                .origin(BorrowedOpenGLTextureOrigin::TopLeft)
                                .build();
                                let current_media_loaded = {
                                    let current = lock_session(&session);
                                    let state = read_state(&playback_state);
                                    current.media_loaded && state.loaded && state.load_token == current.subtitle_epoch
                                        && current.startup_position.is_none_or(|position| state.startup_seek_finished(position))
                                };
                                if current_media_loaded {
                                    ui.set_player_video_frame(image);
                                    crate::performance::counters().record_mpv_frame_published();
                                    if frame_ready {
                                        ui.set_player_has_video_frame(true);
                                    }
                                } else {
                                    ui.set_player_has_video_frame(false);
                                    ui.set_player_video_frame(slint::Image::default());
                                }

                                let playable_frame = frame_ready && current_media_loaded;

                                if !initial_surface_logged {
                                    initial_surface_logged = true;
                                    tracing::info!(
                                        width = size.width,
                                        height = size.height,
                                        texture_id = texture.texture_id().get(),
                                        "initial MPV video surface submitted to Slint"
                                    );
                                }
                                let load_started_at = playable_frame
                                    .then(|| lock_session(&session).load_requested_at)
                                    .flatten();
                                if load_started_at.is_some()
                                    && load_started_at != last_reported_load
                                {
                                    last_reported_load = load_started_at;
                                    let mut current = lock_session(&session);
                                    if current.startup_position.take().is_some() {
                                        let position = read_state(&playback_state).time;
                                        current.last_time = position.round().max(0.0) as u64;
                                        if let Some(trace) = current.startup_trace.as_mut() {
                                            trace.resume_seconds = position;
                                        }
                                    }
                                    if std::mem::take(&mut current.startup_timeout_reported) {
                                        ui.set_player_error("".into());
                                        if let Some(trace) = current.startup_trace.as_ref() {
                                            trace.event("late_first_frame", serde_json::json!({}));
                                        }
                                    }
                                    if let Some(task) = current.source_preview_task.take() {
                                        task.abort();
                                    }
                                    if let Some(task) = current.source_handoff_task.take() {
                                        task.abort();
                                    }
                                    let details = current.startup_http_details();
                                    current.startup_http_capture = None;
                                    if let Some(trace) = current.startup_trace.as_mut() {
                                        let remember = !trace.first_frame && !trace.is_test_run() && !trace.source_rejected;
                                        trace.record_first_frame(details);
                                        if remember
                                            && let (Some(key), Some(identity)) =
                                                (trace.configuration.as_deref(), trace.source_id.as_deref())
                                        {
                                            let saved = crate::preferred_source::remember_identity(key, identity);
                                            trace.event("history_confirmed", serde_json::json!({
                                                "saved": saved, "trigger": "first_frame"
                                            }));
                                        }
                                    }
                                    let ready = std::mem::take(&mut current.startup_ready_pending);
                                    let pause_when_ready = ready && !ui.get_player_play_when_ready();
                                    ui.set_player_play_when_ready(false);
                                    if pause_when_ready {
                                        let result = controller.send(PlaybackCommand::SetPaused(true));
                                        if result.is_ok() {
                                            current.startup_user_paused = true;
                                            if let Some(restore) = current.pending_pause_restore.as_mut() {
                                                *restore = true;
                                            }
                                            ui.set_player_status_message("Film gotowy. Naciśnij Play, aby oglądać.".into());
                                            play_startup_ready_sound();
                                        }
                                        log_command(result);
                                    }
                                    tracing::info!(
                                        width = size.width,
                                        height = size.height,
                                        texture_id = texture.texture_id().get(),
                                        load_to_first_frame_ms = load_started_at
                                            .map(|started_at| started_at.elapsed().as_millis()),
                                        "first post-load MPV video frame submitted to Slint"
                                    );
                                }
                            }
                            Ok(RenderOutcome::NoFrame) => {
                                tracing::trace!("MPV has no new frame to render");
                            }
                            Err(error) => {
                                tracing::error!(
                                    %error,
                                    width = size.width,
                                    height = size.height,
                                    "MPV frame rendering failed"
                                );
                            }
                        }
                    }
                }
                slint::RenderingState::AfterRendering => {}
                slint::RenderingState::RenderingTeardown => {
                    resize_redraw.stop();
                    tracing::info!("Slint rendering teardown started");
                    let teardown_window = window_weak.clone();
                    if let Err(error) = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = teardown_window.upgrade() {
                            ui.set_player_video_frame(slint::Image::default());
                            ui.set_player_has_video_frame(false);
                        }
                    }) {
                        tracing::debug!(%error, "could not queue MPV surface teardown update");
                    }
                    context = None;
                    let shader_update = {
                        let mut coordinator = lock_shader_coordinator(&shader_coordinator);
                        coordinator.context_torn_down()
                    };
                    dispatch_shader_update(&controller, &window_weak, shader_update);
                    render_target_ready = false;
                    initial_surface_logged = false;
                    last_reported_load = None;
                    last_player_visible = None;
                    context_initialization_attempted = false;
                    missing_context_logged = false;
                    allocated_size = None;
                    pending_size = None;
                }
                _ => {}
            }
        })
        .map_err(|error| anyhow!("Slint renderer cannot host MPV: {error}"))?;
    // Installing the notifier after first paint must still produce a callback,
    // even when the loading page is otherwise static.
    ui.window().request_redraw();
    Ok(())
}

fn play_startup_ready_sound() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Media::Audio::{PlaySoundA, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
        static SOUND: &[u8] = include_bytes!("../assets/playback-ready.wav");
        // The asynchronous WinMM player borrows this buffer for the duration of the sound.
        unsafe { PlaySoundA(SOUND.as_ptr(), std::ptr::null_mut(), SND_ASYNC | SND_MEMORY | SND_NODEFAULT); }
    }
}

fn create_render_context(
    source: &RenderSource,
    window_weak: &slint::Weak<MainWindow>,
    graphics_api: &slint::GraphicsAPI<'_>,
) -> anyhow::Result<RenderContext> {
    let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = graphics_api else {
        return Err(anyhow!(
            "MPV requires Slint's NativeOpenGL renderer, got {graphics_api:?}"
        ));
    };
    let redraw_weak = window_weak.clone();
    let render_context = source.create_context(get_proc_address, move || {
        crate::performance::counters().record_mpv_redraw_post();
        let redraw_weak = redraw_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = redraw_weak.upgrade()
                && ui.get_show_player()
            {
                ui.window().request_redraw();
            }
        });
    })?;
    let diagnostics = render_context.open_gl_diagnostics();
    tracing::info!(
        vendor = %diagnostics.vendor,
        renderer = %diagnostics.renderer,
        version = %diagnostics.version,
        gl_major = diagnostics.major,
        gl_minor = diagnostics.minor,
        profile = ?diagnostics.profile,
        context_profile = ?diagnostics.context_profile,
        glsl_version = %diagnostics.shading_language_version,
        shader_support = ?diagnostics.video_shader_support(),
        "MPV is sharing Slint's OpenGL context"
    );
    Ok(render_context)
}

fn ensure_render_target(ui: &MainWindow, context: &mut RenderContext) -> anyhow::Result<bool> {
    let size = ui.window().size();
    let width = i32::try_from(size.width)?;
    let height = i32::try_from(size.height)?;
    ensure_render_target_size(ui, context, (width, height))
}

fn ensure_render_target_size(
    ui: &MainWindow,
    context: &mut RenderContext,
    (width, height): (i32, i32),
) -> anyhow::Result<bool> {
    let start = std::time::Instant::now();
    if context.ensure_video_textures(width, height)? {
        // A previous borrowed image must not outlive targets discarded by a
        // resize. The next completed frame installs the new texture.
        ui.set_player_video_frame(slint::Image::default());
        tracing::info!(
            width,
            height,
            elapsed_ms = start.elapsed().as_millis(),
            "double-buffered MPV video targets created"
        );
    }
    Ok(context.has_video_textures())
}

fn resume_time(player: &Player) -> Option<f64> {
    let selected_video = player
        .selected
        .as_ref()?
        .stream_request
        .as_ref()?
        .path
        .id
        .as_str();
    let item = player.library_item.as_ref()?;
    (item.state.video_id.as_deref() == Some(selected_video))
        .then_some(item.state.time_offset as f64)
}

fn prepare_current_season(
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    session: &Arc<Mutex<SessionState>>,
    state: &SharedPlaybackState,
    runtime: &tokio::runtime::Handle,
) {
    let Ok(model) = core.model() else { return; };
    let id = selected_player_video_id(&model.player);
    let weak = Arc::downgrade(session);
    let state = state.clone();
    let mut current = lock_session(session);
    if current.season_preparation_disabled || !current.media_loaded || current.loaded_video_id != id
        || current.startup_trace.as_ref().is_some_and(|trace| trace.is_test_run())
    {
        return;
    }
    crate::next_episode::SeasonPreparation::start_if_needed(
        &mut current.season_preparation, &model.player, &id, &model.ctx.profile.addons, runtime, move || {
            let Some(session) = weak.upgrade() else { return false; };
            let current = lock_session(&session);
            let state = read_state(&state);
            current.media_loaded && !current.next_episode_preparation.as_ref().is_some_and(|job| job.is_running())
                && current.subtitle_epoch == state.load_token && state.loaded && !state.loading
                && !state.paused && !state.buffering && !state.seeking
                && crate::next_episode::buffer_allows_probe(state.time, state.duration, state.buffered_until)
        },
    );
}

fn prepared_season_episode(
    session: &Mutex<SessionState>, video_id: &str,
) -> Option<crate::next_episode::Prepared> {
    let prepared = lock_session(session).season_preparation.as_ref()?.get(video_id)?;
    prepared.allowed_quality(stream_within_quality_range).then_some(prepared)
}

fn play_season_episode(
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    session: &Mutex<SessionState>,
    video_id: &str,
) -> bool {
    let Some(prepared) = prepared_season_episode(session, video_id) else { return false; };
    load_episode_selection(core, prepared.activate());
    true
}

fn play_next(
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    session: &Mutex<SessionState>,
    expected_video: Option<&str>,
) -> bool {
    let Some((current_video_id, next_video_id, existing)) = core.model().ok().and_then(|model| {
        let current_video_id = selected_player_video_id(&model.player);
        if expected_video.is_some_and(|expected| expected != current_video_id) {
            return None;
        }
        let current = model.player.selected.as_ref()?;
        let next_video = model.player.next_video.as_ref()?;
        let existing = model.player.next_stream.as_ref()
            .filter(|next_stream| {
                crate::next_episode::is_new_episode_source(&current.stream, next_stream)
                    && stream_within_quality_range(next_stream)
            })
            .map(|next_stream| {
                // Always retarget stream_request to the next episode id — otherwise
                // chrome/title stay on the binge starter while MPV plays the new file.
                let stream_request = current
                    .stream_request
                    .clone()
                    .or_else(|| {
                        current.meta_request.as_ref().map(|meta| ResourceRequest {
                            base: meta.base.clone(),
                            path: ResourcePath::without_extra(
                                "stream",
                                meta.path.r#type.as_str(),
                                &next_video.id,
                            ),
                        })
                    })
                    .map(|mut request| {
                        request.path.id = next_video.id.clone();
                        request
                    });
                Selected {
                    stream: next_stream.clone(),
                    stream_request,
                    meta_request: current.meta_request.clone(),
                    subtitles_path: Some(ResourcePath::without_extra(
                        "subtitles",
                        "series",
                        &next_video.id,
                    )),
                }
            }).filter(|selection| !crate::preferred_source::release_rejected(selection));
        Some((
            current_video_id,
            next_video.id.clone(),
            existing,
        ))
    }) else {
        return false;
    };
    let pending = lock_session(session).next_episode_preparation.take();
    let prepared = pending
        .filter(|pending| pending.belongs_to(&current_video_id))
        .and_then(|pending| pending.take_ready(&next_video_id));
    let prepared = if prepared.as_ref().is_some_and(|candidate| candidate.verified) {
        prepared
    } else {
        let season = prepared_season_episode(session, &next_video_id);
        if season.as_ref().is_some_and(|candidate| candidate.verified) { season } else { prepared.or(season) }
    };
    let selected = prepared.map(crate::next_episode::Prepared::activate).or(existing);
    let Some(selected) = selected else {
        return false;
    };
    dispatch_player(core, ActionPlayer::NextVideo);
    load_episode_selection(core, selected);
    true
}

fn load_episode_selection(core: &Arc<Runtime<DesktopEnv, AppModel>>, selected: Selected) {
    crate::vpn::stop_previous(core, Some(&selected));
    crate::vpn::register_selection(&selected);
    core.dispatch(RuntimeAction {
        field: None,
        action: Action::Load(ActionLoad::Player(Box::new(selected))),
    });
}

fn update_stream_state(
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    update: impl FnOnce(&mut StreamItemState),
) {
    let mut state = core
        .model()
        .ok()
        .and_then(|model| model.player.stream_state.clone())
        .unwrap_or_default();
    update(&mut state);
    dispatch_player(core, ActionPlayer::StreamStateChanged { state });
}

fn dispatch_player(core: &Arc<Runtime<DesktopEnv, AppModel>>, action: ActionPlayer) {
    core.dispatch(RuntimeAction {
        field: None,
        action: Action::Player(action),
    });
}

fn resolve_config_dir() -> PathBuf {
    crate::paths::get().mpv().to_path_buf()
}

/// Rewrites a YouTube selection back to its watch URL so MPV's `ytdl_hook`
/// resolves it instead of the streaming server.
///
/// The server can only redirect to a single progressive rendition, and YouTube
/// caps those at 360p; the hook merges the separate adaptive video and audio
/// tracks and so reaches the source quality.
fn youtube_watch_url(
    stream: &stremio_core::types::resource::Stream<
        stremio_core::types::streams::ConvertedStreamSource,
    >,
) -> Option<String> {
    match &stream.source {
        stremio_core::types::streams::ConvertedStreamSource::YouTube { yt_id, .. } => {
            Some(format!("https://www.youtube.com/watch?v={yt_id}"))
        }
        _ => None,
    }
}

/// Where MPV's `ytdl_hook` should look for `yt-dlp`.
///
/// The streaming server owns the binary — it downloads and refreshes it — so the
/// path is taken from there rather than guessed, and [`None`] simply means the
/// hook can find `yt-dlp` on `PATH` without help.
fn resolve_ytdl_path() -> Option<PathBuf> {
    stream_server::ytdlp::player_path(crate::paths::get().streaming_server())
}

fn resolve_spatial_audio_sofa_path(config_dir: &std::path::Path) -> Option<PathBuf> {
    std::env::var_os("STREMIO_SOFA_PATH")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(config_dir.join("hrtf").join("default.sofa")))
}

fn set_startup_position(
    ui: &MainWindow,
    session: &Mutex<SessionState>,
    controller: &PlaybackController,
    seconds: f64,
) {
    if !ui.get_show_player() || ui.get_player_has_video_frame() || !seconds.is_finite() {
        return;
    }
    let mut current = lock_session(session);
    if current.startup_trace.as_ref().is_some_and(|trace| trace.is_test_run()) {
        return;
    }
    let seconds = seconds.round().max(0.0);
    let video_id = ui.get_player_active_video_id();
    if current.url.is_none() || current.reload_requested ||
        (!video_id.is_empty() && video_id.as_str() != current.loaded_video_id)
    {
        if !video_id.is_empty() {
            current.pending_startup_position = Some((video_id.to_string(), seconds));
            drop(current);
            ui.set_player_startup_position_seconds(seconds as f32);
        }
        return;
    }
    if current.startup_position != Some(seconds) {
        let load_token = current.subtitle_epoch;
        if let Err(error) = controller.send(PlaybackCommand::SeekWhenLoaded { seconds, load_token }) {
            log_command(Err(error));
            return;
        }
        current.startup_position = Some(seconds);
        current.last_time = seconds as u64;
        if let Some(trace) = current.startup_trace.as_mut() {
            trace.resume_seconds = seconds;
            trace.event("startup_position_requested", serde_json::json!({"position_seconds":seconds}));
        }
    }
    drop(current);
    ui.set_player_startup_position_seconds(seconds as f32);
}

fn format_time(seconds: f64) -> String {
    let total = seconds.round().max(0.0) as u64;
    let hours = total / 3_600;
    let minutes = (total % 3_600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

fn track_label<'a>(
    title: &'a Option<String>,
    language: &'a Option<String>,
    codec: &'a Option<String>,
) -> &'a str {
    title
        .as_deref()
        .or(language.as_deref())
        .or(codec.as_deref())
        .unwrap_or("Unknown track")
}

/// stremio-web treats a subtitle label as usable only when it is non-empty and
/// is not a URL (`hasValidLabel`), otherwise it shows the language name. Add-on
/// subtitles carry their URL as the label, and that is what MPV reports back as
/// the track title, so without this the menu lists raw links.
fn subtitle_track_label(track: &playback_mpv::SubtitleTrack) -> String {
    track
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty() && !title.starts_with("http"))
        .map_or_else(
            || language_label(track.language.as_deref()),
            ToOwned::to_owned,
        )
}

fn language_label(language: Option<&str>) -> String {
    let raw = language.map(str::trim).filter(|value| !value.is_empty());
    let Some(raw) = raw else {
        return "Unknown".to_owned();
    };
    let normalized = raw
        .split(['-', '_'])
        .next()
        .unwrap_or(raw)
        .to_ascii_lowercase();
    match normalized.as_str() {
        "ar" | "ara" => "Arabic",
        "bg" | "bul" => "Bulgarian",
        "cs" | "ces" | "cze" => "Czech",
        "da" | "dan" => "Danish",
        "de" | "deu" | "ger" => "German",
        "el" | "ell" | "gre" => "Greek",
        "en" | "eng" => "English",
        "es" | "spa" => "Spanish",
        "et" | "est" => "Estonian",
        "fa" | "fas" | "per" => "Persian",
        "fi" | "fin" => "Finnish",
        "fr" | "fra" | "fre" => "French",
        "he" | "heb" => "Hebrew",
        "hi" | "hin" => "Hindi",
        "hr" | "hrv" => "Croatian",
        "hu" | "hun" => "Hungarian",
        "id" | "ind" => "Indonesian",
        "it" | "ita" => "Italian",
        "ja" | "jpn" => "Japanese",
        "ko" | "kor" => "Korean",
        "lt" | "lit" => "Lithuanian",
        "lv" | "lav" => "Latvian",
        "nl" | "nld" | "dut" => "Dutch",
        "no" | "nor" => "Norwegian",
        "pl" | "pol" => "Polish",
        "pt" | "por" => "Portuguese",
        "ro" | "ron" | "rum" => "Romanian",
        "ru" | "rus" => "Russian",
        "sk" | "slk" | "slo" => "Slovak",
        "sl" | "slv" => "Slovenian",
        "sr" | "srp" => "Serbian",
        "sv" | "swe" => "Swedish",
        "th" | "tha" => "Thai",
        "tr" | "tur" => "Turkish",
        "uk" | "ukr" => "Ukrainian",
        "vi" | "vie" => "Vietnamese",
        "zh" | "zho" | "chi" => "Chinese",
        "und" | "unknown" => "Unknown",
        _ if raw.chars().count() > 3 => raw,
        _ => return raw.to_ascii_uppercase(),
    }
    .to_owned()
}

fn send_or_show(
    controller: &PlaybackController,
    command: PlaybackCommand,
    ui: &slint::Weak<MainWindow>,
) -> bool {
    if let Err(error) = controller.send(command) {
        show_player_error(ui, error.to_string());
        return false;
    }
    true
}

fn log_command(result: Result<(), playback_mpv::MpvError>) {
    if let Err(error) = result {
        tracing::error!(%error, "MPV command failed");
    }
}

fn explain_playback_error(message: String) -> String {
    let lower = message.to_ascii_lowercase();
    if looks_like_disk_full_error(&lower) && !lower.contains("potrzeba") {
        return DISK_FULL_USER_MESSAGE.to_owned();
    }
    if lower.contains("no playable video") {
        return "W tym źródle nie znaleziono pliku wideo do odtworzenia. Wybierz inne źródło.".to_owned();
    }
    // A generic MPV loading/HTTP failure says nothing about torrent contents.
    // File-policy failures are reported with their exact reason by the server.
    message
}

const DISK_FULL_USER_MESSAGE: &str =
    "Za mało miejsca na dysku na cache pobierania. Zwolnij miejsce i spróbuj ponownie — to nie jest problem źródła.";

/// Skip a dead swarm before MPV's ~90s HTTP timeout. Matches "0 KB for a long time".
const STALL_POLL_SECS: u64 = 1;

fn looks_like_disk_full_error(lower: &str) -> bool {
    lower == "storage_full"
        || lower.contains("insufficient download cache")
        || lower.contains("za mało miejsca")
        || lower.contains("os error 112")
        || lower.contains("error 112")
        || lower.contains("no space left")
        || lower.contains("not enough space")
        || lower.contains("disk full")
        || lower.contains("insufficient storage")
}

fn stop_for_storage(
    ui: &slint::Weak<MainWindow>,
    session: &Mutex<SessionState>,
    generation: Option<u64>,
    explicit_disk_error: bool,
) -> bool {
    let mut current = lock_session(session);
    if generation.is_some_and(|generation| generation != current.playback_generation) {
        return false;
    }
    if current.startup_trace.as_ref().is_some_and(|trace| trace.storage_failure_logged) {
        return true;
    }
    let shortage = current.source_file_hash.as_deref().and_then(stream_server::disk_pressure::recent);
    if shortage.is_none() && !explicit_disk_error {
        return false;
    }
    if let Some(trace) = current.startup_trace.as_mut() {
        trace.storage_failure_logged = true;
        let fields = serde_json::json!({
            "reason": "storage_full",
            "available_bytes": shortage.map(|pressure| pressure.available_bytes),
            "required_bytes": shortage.map(|pressure| pressure.required_bytes),
            "watchable": trace.watchable,
        });
        trace.event("attempt_end", fields.clone());
        trace.event("session_failed", fields);
    }
    current.failover_in_flight = false;
    cancel_stall_watch(&mut current);
    drop(current);
    show_player_error(ui, shortage.map(|pressure| pressure.message())
        .unwrap_or_else(|| DISK_FULL_USER_MESSAGE.to_owned()));
    true
}

fn torrent_episode_id(player: &Player) -> Option<&str> {
    let selected = player.selected.as_ref()?;
    let request = selected.stream_request.as_ref()?;
    (request.path.r#type == "series" && matches!(selected.stream.source, StreamSource::Torrent { .. }))
        .then_some(request.path.id.as_str())
}

fn source_file_identity(player: &Player) -> Option<(String, String)> {
    let StreamSource::Torrent { info_hash, file_idx, .. } = &player.selected.as_ref()?.stream.source else {
        return None;
    };
    let hash = hex::encode(info_hash);
    let selection = format!("{hash}:{file_idx:?}:{}", selected_player_video_id(player));
    Some((hash, selection))
}

fn current_source_file_review(
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    session: &Mutex<SessionState>,
) -> Option<(String, String)> {
    let (hash, selection) = core.model().ok().and_then(|model| source_file_identity(&model.player))?;
    if lock_session(session).source_file_selection.as_deref() != Some(selection.as_str()) {
        return None;
    }
    let reason = stream_server::source_file_review::pending_reason(&hash)?;
    Some((hash, reason))
}

/// MPV only sees an HTTP failure. Recover the typed, source-specific policy reason
/// directly from the in-process server instead of guessing from that HTTP error.
fn show_source_file_review(
    ui: &slint::Weak<MainWindow>,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    session: &Arc<Mutex<SessionState>>,
) -> bool {
    let Some((hash, reason)) = current_source_file_review(core, session) else {
        return false;
    };
    if let Some(task) = lock_session(session).recovery_task.take() {
        task.abort();
    }
    let ui = ui.clone();
    let core = core.clone();
    let session = session.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if current_source_file_review(&core, &session).as_ref().map(|r| &r.0) != Some(&hash) {
            return;
        }
        if let Some(ui) = ui.upgrade() {
            ui.set_player_loading(false);
            ui.set_player_buffering(false);
            ui.set_player_has_video_frame(false);
            ui.set_player_unsafe_source_hash(hash.into());
            ui.set_player_unsafe_next_available(has_ranked_failover());
            ui.set_player_error(reason.into());
        }
    });
    true
}

fn has_ranked_failover() -> bool {
    crate::playback::PlaybackSelections::global()
        .and_then(|selections| selections.next_failover())
        .is_some()
}

fn cancel_stall_watch(session: &mut SessionState) {
    if let Some(task) = session.stall_watch_task.take() {
        task.abort();
    }
    if let Some(task) = session.source_preview_task.take() {
        task.abort();
    }
    if let Some(task) = session.source_handoff_task.take() {
        task.abort();
    }
}

fn startup_source_rows(
    trace: Option<&crate::startup_diagnostics::StartupTrace>,
) -> (Vec<crate::StartupSourceRow>, SharedString) {
    let Some(trace) = trace else { return (Vec::new(), SharedString::default()); };
    let scale = trace.source_metrics.iter()
        .flat_map(|source| [source.file_bytes, source.http_bytes])
        .flatten()
        .max()
        .unwrap_or_default();
    let value_label = |bytes: Option<u64>| -> SharedString {
        bytes.map(crate::app_model::format_bytes).unwrap_or_else(|| "—".into()).into()
    };
    let fraction = |bytes: Option<u64>| bytes.unwrap_or_default() as f32 / scale.max(1) as f32;
    let rows = trace.source_metrics.iter().rev().map(|source| {
        let transport = match source.transport {
            "torrent" => "Torrent",
            "http" => "Bezpośrednie HTTP",
            _ => "Inne połączenie",
        };
        let mut connection = transport.to_owned();
        if let Some(host) = &source.host {
            connection.push_str(&format!(" · {host}"));
        }
        if !source.provider.is_empty() {
            connection.push_str(&format!(" · Dodatek {}", source.provider));
        }
        if let Some(peers) = source.peers {
            connection.push_str(&format!(" · Połączenia P2P {peers}"));
        }
        crate::StartupSourceRow {
            release: if source.release.is_empty() {
                format!("Źródło {}", source.attempt).into()
            } else {
                source.release.as_str().into()
            },
            connection: connection.into(),
            current: source.attempt == trace.attempt,
            file_label: value_label(source.file_bytes),
            file_fraction: fraction(source.file_bytes),
            http_label: value_label(source.http_bytes),
            http_fraction: fraction(source.http_bytes),
        }
    }).collect();
    let scale_label = if scale > 0 { crate::app_model::format_bytes(scale).into() }
        else { SharedString::default() };
    (rows, scale_label)
}

fn arm_stall_failover_watch(
    ui: slint::Weak<MainWindow>,
    session: Arc<Mutex<SessionState>>,
    state: SharedPlaybackState,
    controller: PlaybackController,
    core: Arc<Runtime<DesktopEnv, AppModel>>,
    generation: u64,
) {
    use stream_ranking::torrent_selection::{DownloadPerformanceMonitor, Observation, TorrentHealth};

    let watch_session = session.clone();
    let watch_ui = ui.clone();
    let (limits, fast) = lock_session(&session).startup_trace.as_ref()
        .map(|trace| (trace.limits, stream_ranking::startup::fast_startup(if trace.uses_shared_fast_policy() { &trace.quality } else { "" })))
        .unwrap_or_else(|| (crate::startup_diagnostics::StartupMode::default().limits(), stream_ranking::startup::fast_startup("")));
    let selections = crate::playback::PlaybackSelections::global();
    let selection_id = selections.map(|selections| selections.current_selection_id()).unwrap_or_default();
    let task = tokio::spawn(async move {
        let mut progress = crate::startup_progress::SourceProgress::new(limits.engine_missing_ms,
            if fast.progress_limit_ms.is_some() { fast.stall_ms } else { limits.stalled_ms });
        let mut monitor = DownloadPerformanceMonitor::default();
        let mut observed_file = None;
        let mut last_metrics = String::new();
        let mut last_startup_download = crate::StartupDownload::default();
        let mut handoff_rounds = 0;
        let mut stall_watch = stream_ranking::playback_policy::StallWatch::default();
        let mut observed_seek = None;
        loop {
            tokio::time::sleep(Duration::from_secs(STALL_POLL_SECS)).await;
            let (playback_gen, media_loaded, hash, file_index, episode, user_paused) = {
                let current = lock_session(&watch_session);
                (
                    current.playback_generation,
                    current.media_loaded,
                    current.source_file_hash.clone(),
                    current.source_file_index,
                    current.source_episode_id.clone(),
                    current.startup_user_paused,
                )
            };
            if playback_gen != generation {
                return;
            }
            let verified_file = hash.as_deref().and_then(|hash|
                stream_server::resolved_playback_filename(hash, file_index, episode.as_deref()));
            let file_index = hash.as_deref().zip(episode.as_deref())
                .and_then(|(hash, episode)| stream_server::resolved_episode_file(hash, episode, file_index))
                .or(file_index);
            if stop_for_storage(&watch_ui, &watch_session, Some(generation), false) {
                log_command(controller.send(PlaybackCommand::SetPaused(true)));
                return;
            }
            let playback = read_state(&state).clone();
            let probe = if user_paused || (media_loaded && playback.paused) { TorrentStartupProbe::Paused } else {
                tokio::time::timeout(Duration::from_millis(500),
                    torrent_startup_sample(hash.as_deref(), file_index, verified_file.as_deref()))
                    .await.unwrap_or(TorrentStartupProbe::TimedOut)
            };
            let range = hash.as_deref().map(|hash| stream_server::startup_ranges::sample_in_window(hash, file_index, fast.stall_ms))
                .unwrap_or_default();
            let range_flags = range.flags(fast.stall_ms);
            let (recovering, seek_at) = {
                let current = lock_session(&watch_session);
                (current.playback_generation == generation
                    && current.media_loaded
                    && !current.failover_in_flight
                    && current.startup_trace.as_ref().is_some_and(|trace| trace.first_frame && trace.allows_auto_failover()),
                    current.last_user_seek.map(|seek| seek.at))
            };
            if observed_seek != seek_at {
                observed_seek = seek_at;
                stall_watch = Default::default();
            }
            let recovering = recovering && !stream_ranking::playback_policy::seek_grace_active(Instant::now(), seek_at);
            if recovering && !user_paused
                && let (Some(hash), Some(selections)) = (hash.as_deref(), selections)
                && stall_watch.observe(Instant::now(), stall_sample(&playback, range.last_data_age_ms))
            {
                let candidates = selections.recovery_preview_batch(hash);
                for candidate in candidates.into_iter()
                    .filter(|candidate| candidate.expected_episode.as_deref() == episode.as_deref())
                    .take(2)
                {
                    {
                        let current = lock_session(&watch_session);
                        if current.playback_generation != generation || !recovery_switch_allowed(&current, &state, playback.time, seek_at) {
                            break;
                        }
                    }
                    let Some(url) = recovery_probe_url(&core, selections, &candidate) else { continue; };
                    let position = playback.time;
                    let verified = tokio::task::spawn_blocking(move || crate::recovery_probe::confirm(url, position))
                        .await.unwrap_or(false);
                    tracing::info!(generation, episode = ?episode, position, verified, candidate = %candidate.id,
                        "midplay stall: alternate seek completed");
                    if verified {
                        try_stream_failover_with_transfer(&watch_ui, &watch_session, Some("midplay_stall"),
                            None, Some((generation, candidate.id)), Some((state.clone(), position, seek_at)), None);
                        break;
                    }
                }
                continue;
            } else if !recovering || user_paused {
                stall_watch = Default::default();
            }
            let verified_alternative = range_flags & 2 != 0
                && selections.is_some_and(|s| s.next_failover_has_fresh_payload());
            let (timeout, accelerated_failover, metrics, finished, handoff) = {
                let mut current = lock_session(&watch_session);
                if current.playback_generation != generation { return; }
                let paused = current.startup_user_paused || (media_loaded && playback.paused);
                let timeout_reported = current.startup_timeout_reported;
                let startup_http = current.startup_http_capture.as_ref().map(|capture| capture.snapshot());
                let Some(trace) = current.startup_trace.as_mut() else { return; };
                if !paused && (episode.is_none() || verified_file.is_some())
                    && let Some(http) = startup_http
                {
                    trace.observe_player_payload(http.body_bytes);
                }
                if (trace.watchable || trace.subtitles_pending) && hash.is_none() { return; }
                let buffered_ms = ((playback.buffered_until - playback.time.max(trace.resume_seconds)).max(0.0) * 1000.0) as u64;
                let (probe_state, sample) = probe.diagnostics();
                let now = std::time::Instant::now();
                let selected_bytes = sample.filter(|s| verified_file.is_some() && s.initialization_checked_bytes.is_none())
                    .and_then(|s| s.selected_downloaded_bytes);
                trace.observe_source_metrics(
                    selected_bytes,
                    startup_http.map(|http| http.body_bytes),
                    sample.filter(|s| s.initialization_checked_bytes.is_none()).map(|s| s.connected_peers),
                );
                trace.observe_video_data(range.first_video_data, range.last_video_data,
                    selected_bytes.or_else(|| (range.reading && range.first_video_data.is_none()).then_some(0)),
                    range.last_data_age_ms.is_some() || buffered_ms >= stream_ranking::startup::BUFFER_PROGRESS_MS
                        || selected_bytes.is_some_and(|bytes| bytes >= stream_ranking::startup::PAYLOAD_PROGRESS_BYTES));
                if paused || sample.is_some_and(|s| s.selected_file_index != observed_file) {
                    monitor.reset();
                    observed_file = sample.and_then(|s| s.selected_file_index);
                }
                let live_sample = sample.filter(|s| !paused && s.metadata_ready && s.initialization_checked_bytes.is_none());
                let measured = live_sample.and_then(|s| monitor.observe(now, s.selected_downloaded_bytes?, s.selected_length_bytes?));
                let observation = live_sample.map(|s| Observation {
                    health: TorrentHealth {
                        connected_peers: Some(s.connected_peers),
                        metadata_ready: Some(true),
                        ..TorrentHealth::default()
                    },
                    transfer: measured.filter(|transfer| transfer.bytes_per_second > 0.0),
                });
                if let (Some(observation), Some(selections), Some(hash)) = (observation, selections, hash.as_deref()) {
                    selections.record_torrent_observation(&selection_id, hash, observed_file, observation);
                }
                let metrics = live_sample.map(|s| {
                    let rate = measured.map(|t| format!("{:.2} MB/s", t.bytes_per_second / 1_000_000.0))
                        .unwrap_or_else(|| "nieznany".to_owned());
                    let eta = if s.complete { Some(0.0) } else { measured.and_then(|t| t.eta(true)) };
                    let eta = eta.map(|seconds| format!("{:.0} min {:02.0} s", (seconds / 60.0).floor(), seconds.floor() % 60.0))
                        .unwrap_or_else(|| "nieznane".to_owned());
                    format!("Połączenia: {} · Pełne źródła: nieznane · Transfer: {rate} · ETA: {eta}", s.connected_peers)
                });
                let can_consider_switch = !paused && !trace.first_frame && !trace.watchable && trace.allows_auto_failover()
                    && buffered_ms < 2_000
                    && selections.is_some_and(|s| s.source_preference() == stream_ranking::SourcePreference::Automatic);
                let shared_fast = trace.uses_shared_fast_policy();
                let advantage = !shared_fast && can_consider_switch
                    && crate::config::with_config(|config| config.download_bandwidth_limit_bps == 0)
                    && measured.is_some_and(|transfer|
                        selections.is_some_and(|s| s.next_failover_for(Some(transfer)).is_some()));
                let strikes = monitor.confirm_slow(now, advantage);
                let accelerated_failover = measured.filter(|_| advantage && strikes >= 3);
                if trace.watchable || trace.subtitles_pending {
                    (None, None, metrics, live_sample.is_some_and(|s| s.complete), None)
                } else {
                    let progress_state = if paused {
                        crate::startup_progress::ProgressState::Unknown
                    } else {
                        progress.observe(trace.attempt_active_ms, sample, buffered_ms)
                    };
                    let stalled_range_confirmation = (episode.is_none() || verified_file.is_some())
                        && stream_ranking::startup::stalled_range_allows_handoff(range_flags, buffered_ms);
                    // A swarm can take ~30 s to ramp up before the player reads anything.
                    // A fast, growing selected file earns the with-progress limit too;
                    // a trickle does not.
                    let fast_file_progress = !paused && progress.has_recent_fast_file_progress(
                        trace.attempt_active_ms, live_sample.map(|s| s.download_bps));
                    trace.recent_payload_progress = !paused && (range_flags & 1 != 0
                        || progress.has_recent_buffer_progress(trace.attempt_active_ms)
                        || fast_file_progress);
                    trace.stalled_playback_range = !paused && range_flags & 2 != 0 && buffered_ms < 2_000;
                    let confirm_alternative = source_handoff_enabled()
                        && (stalled_range_confirmation || (!trace.has_seen_video_data() && buffered_ms == 0));
                    trace.verified_alternative = trace.allows_auto_failover() && verified_alternative && !confirm_alternative;
                    if hash.is_some() {
                        trace.observe_metadata(sample.is_some_and(|s| s.metadata_ready));
                        trace.observe_local_verification(!paused
                            && sample.is_some_and(|s| s.initialization_checked_bytes.is_some()));
                    }
                    let mut reason = trace.tick(!paused && !timeout_reported, trace.first_frame);
                    // A stuck attempt can be replaced without a comparative ETA
                    // only while little of the selected file has been acquired.
                    let negligible_progress = sample.and_then(|s| {
                        Some((s.selected_downloaded_bytes?, s.selected_length_bytes?))
                    }).is_none_or(|(bytes, length)| bytes < 8 * 1024 * 1024 && bytes < length.div_ceil(4));
                    // Shared fast startup used to give a torrent without a file
                    // list its full 35 s. When another source already proved the
                    // network works, it now moves to the end of the queue after
                    // 10 s; on that second try it keeps the full time.
                    if shared_fast && hash.is_some() && !paused && trace.allows_auto_failover()
                        && trace.no_metadata_expired()
                        && selections.is_some_and(|s| s.allows_early_cut(&selection_id))
                    {
                        if reason.is_none() {
                            trace.event("no_metadata_early_cut", serde_json::json!({
                                "limit_ms": stream_ranking::startup::FAST_NO_METADATA_MS,
                                "local_verify_ms": trace.local_verify_ms()
                            }));
                            if let Some(selections) = selections {
                                selections.defer_after_early_cut(&selection_id);
                            }
                        }
                        reason.get_or_insert("torrent_engine_timeout");
                    }
                    if !shared_fast && !paused && !trace.first_frame && trace.allows_auto_failover() {
                        let missing_engine = matches!(probe, TorrentStartupProbe::EngineMissing)
                            && !progress_state.has_useful_data();
                        if progress.engine_start_timed_out(trace.attempt_active_ms, missing_engine) {
                            reason.get_or_insert("torrent_engine_timeout");
                        } else if negligible_progress && progress_state == crate::startup_progress::ProgressState::Stalled {
                            reason.get_or_insert("no_download_progress");
                        }
                    }
                    trace.event("startup_sample", serde_json::json!({"position_ms":playback.time * 1000.0,
                        "buffered_ms":buffered_ms, "recent_payload_progress":trace.recent_payload_progress,
                        "video_reader_open":range.reading,
                        "range_progress_flags":range_flags,"range_blocked_ms":range.blocked_ms,
                        "stalled_range_empty_buffer":stalled_range_confirmation,
                        "range_last_data_age_ms":range.last_data_age_ms,"verified_alternative":trace.verified_alternative,
                        "requested_range":range.requested_range,
                        "startup_http":startup_http,
                        "loaded":media_loaded,"paused":paused,"user_paused":user_paused,"mpv_paused":playback.paused,
                        "active_preparation_ms":trace.total_active_ms}));
                    trace.event("torrent_sample", serde_json::json!({"stats_available":sample.is_some(),
                        "engine_probe":probe_state, "sample":sample, "progress_state":format!("{progress_state:?}"),
                        "recent_selected_file_progress":progress.has_recent_payload_progress(trace.attempt_active_ms),
                        "window_bytes_per_second":measured.map(|t| t.bytes_per_second),
                        "remaining_seconds":measured.and_then(|t| t.eta(true)), "slow_strikes":strikes}));
                    let primary_has_payload = trace.has_seen_video_data() || buffered_ms > 0
                        || range.first_video_data.is_some() || sample.is_some_and(|s| {
                            s.initialization_checked_bytes.is_none() && s.selected_downloaded_bytes.is_some_and(|bytes| bytes > 0)
                        });
                    let handoff_ms = (reason.is_none() && shared_fast && can_consider_switch
                        && (!trace.recent_payload_progress || stalled_range_confirmation)
                        && (stalled_range_confirmation
                            || matches!(probe, TorrentStartupProbe::EngineMissing | TorrentStartupProbe::Sample(_)))
                        && stream_ranking::startup::should_switch_before_metadata(
                            trace.attempt_active_ms, stream_ranking::startup::CONFIRMED_HANDOFF_EARLIEST_MS,
                            primary_has_payload && !stalled_range_confirmation, true,
                        ))
                        .then(|| {
                            let limit = if stalled_range_confirmation {
                                fast.progress_limit_ms.unwrap_or(fast.no_progress_ms)
                            } else {
                                fast.no_progress_ms
                            };
                            limit.saturating_sub(trace.attempt_active_ms)
                        })
                        .filter(|remaining| *remaining > 0)
                        .map(|remaining| (remaining, !trace.is_test_run()
                            && !primary_has_payload
                            && trace.attempt_active_ms >= stream_ranking::startup::RESCUE_PREVIEW_AFTER_MS));
                    (reason, accelerated_failover, metrics, false, handoff_ms)
                }
            };
            // Keep the last measurement through a temporary stats outage or pause.
            let download_percent = probe.diagnostics().1
                .filter(|sample| verified_file.is_some() && sample.metadata_ready && sample.initialization_checked_bytes.is_none())
                .and_then(|sample| sample.selected_downloaded_bytes.zip(sample.selected_length_bytes))
                .filter(|&(_, length)| length > 0)
                .map(|(bytes, length)| (bytes.min(length) as f64 / length as f64 * 100.0) as f32);
            let mut startup_download = last_startup_download.clone();
            startup_download.checking |= range.reading || (media_loaded && download_percent.is_some());
            startup_download.receiving = range.last_data_age_ms.is_some_and(|age| age < 3_000);
            if startup_download.checking && let Some(percent) = download_percent {
                startup_download.percent_known = true;
                startup_download.percent = percent;
            }
            if startup_download != last_startup_download {
                last_startup_download = startup_download.clone();
                let ui = watch_ui.clone();
                let session = watch_session.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if lock_session(&session).playback_generation == generation && let Some(ui) = ui.upgrade() {
                        ui.set_player_startup_download(startup_download);
                    }
                });
            }
            if handoff_rounds < stream_ranking::startup::CONFIRMED_HANDOFF_ROUNDS
                && let (Some((remaining, allow_quality_change)), Some(hash), Some(selections)) = (handoff, hash.as_deref(), selections)
                && start_confirmed_handoff(&watch_ui, &watch_session, generation, hash, selections, remaining, allow_quality_change)
            {
                handoff_rounds += 1;
            }
            if let Some(metrics) = metrics.filter(|metrics| metrics != &last_metrics) {
                last_metrics.clone_from(&metrics);
                let ui = watch_ui.clone();
                let session = watch_session.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if lock_session(&session).playback_generation == generation
                        && let Some(ui) = ui.upgrade()
                    {
                        ui.set_player_torrent_metrics(metrics.into());
                    }
                });
            }
            if finished { return; }
            if let Some(transfer) = accelerated_failover {
                if try_stream_failover_with_transfer(&watch_ui, &watch_session, Some("faster_measured_source"), Some(transfer), None, None, None) {
                    continue;
                }
            }
            if timeout == Some("subtitles_pending") {
                let current = lock_session(&watch_session);
                if current.playback_generation != generation { return; }
                let load_key = current.subtitle_load_key();
                if let Some(trace) = current.startup_trace.as_ref().filter(|trace| !trace.watchable) {
                    trace.event("subtitles_pending", serde_json::json!({}));
                    let ui = watch_ui.clone();
                    let session = watch_session.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let current = lock_session(&session);
                        if current.playback_generation == generation
                            && current.startup_trace.as_ref().is_some_and(|trace| !trace.watchable)
                            && let Some(ui) = ui.upgrade()
                        {
                            ui.set_player_status_message("Nie udało się jeszcze pobrać polskich napisów. Możesz oglądać dalej.".into());
                        }
                    });
                }
                drop(current);
                maybe_lookup_subdl(&controller, &watch_ui, &watch_session, load_key, true, false);
                continue;
            }
            if matches!(timeout, Some("no_download_progress" | "torrent_engine_timeout")) {
                try_stream_failover(&watch_ui, &watch_session, &core, timeout);
                continue;
            }
            if let Some(reason) = timeout {
                if stop_for_storage(&watch_ui, &watch_session, Some(generation), false) {
                    return;
                }
                let (allows_auto_failover, allow_late_frame) = {
                    let current = lock_session(&watch_session);
                    current.startup_trace.as_ref().map(|trace| {
                        (trace.allows_auto_failover(), trace.comparison_id.is_none())
                    }).unwrap_or_default()
                };
                if reason == "video_start_timeout" && allows_auto_failover
                    && try_stream_failover(&watch_ui, &watch_session, &core, Some(reason)) { continue; }
                if reason == "video_start_timeout" && allow_late_frame {
                    let ui = watch_ui.clone();
                    let session = watch_session.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let mut current = lock_session(&session);
                        if current.startup_timeout_reported
                            || !startup_switch_allowed(&current, generation)
                        {
                            return;
                        }
                        let Some(ui) = ui.upgrade() else { return; };
                        current.startup_timeout_reported = true;
                        if let Some(trace) = current.startup_trace.as_ref() {
                            trace.event("startup_timeout_waiting_for_late_frame", serde_json::json!({}));
                            record_startup_failure(trace, "video_start_timeout");
                        }
                        ui.set_player_loading(false);
                        ui.set_player_buffering(false);
                        ui.set_player_error("Uruchamianie trwa zbyt długo. Możesz spróbować ponownie.".into());
                    });
                    continue;
                }
                if let Some(trace) = lock_session(&watch_session).startup_trace.as_ref() {
                    trace.event("attempt_end", serde_json::json!({"reason":reason,"watchable":trace.watchable}));
                    trace.event("session_failed", serde_json::json!({"reason":reason}));
                }
                log_command(controller.send(PlaybackCommand::SetPaused(true)));
                let message = if reason == "polish_audio_timeout" {
                    "Nie udało się przygotować wybranej polskiej ścieżki dźwiękowej w wyznaczonym czasie."
                } else {
                    "Nie udało się uruchomić żadnego źródła w wyznaczonym czasie. Spróbuj ponownie."
                };
                show_player_error(&watch_ui, message.to_owned());
                return;
            }
        }
    });
    let mut current = lock_session(&session);
    cancel_stall_watch(&mut current);
    current.stall_watch_task = Some(task);
    if source_previews_enabled()
        && let Some(selections) = selections
        && selections.source_preference() == stream_ranking::SourcePreference::Automatic
        && let Some(hash) = current.source_file_hash.clone()
        && current.startup_trace.as_ref().is_some_and(|trace| trace.allows_auto_failover() && !trace.first_frame)
    {
        let primary_file = current.source_file_index;
        let primary_episode = current.source_episode_id.clone();
        let schedule = current.startup_trace.as_ref().map(|trace| trace.preview_schedule).unwrap_or_default();
        let test_candidates = current.startup_trace.as_ref()
            .filter(|_| schedule.test_label().is_some())
            .map(|trace| {
                let candidates = selections.alternate_preview_wave(&hash);
                let mut hashes = std::collections::HashSet::new();
                let selection_ids: Vec<_> = candidates.iter()
                    .filter(|item| item.eligible && hashes.insert(item.candidate.hash.to_ascii_lowercase()))
                    .map(|item| &item.candidate.id).collect();
                trace.event("test_preview_queue", serde_json::json!({
                    "primary_hash":hash,
                    "selection_ids":selection_ids,
                    "candidates":candidates.iter().filter(|item| item.eligible)
                        .map(|item| (&item.candidate.hash, item.candidate.file_index)).collect::<Vec<_>>(),
                }));
                candidates
            });
        let preview_session = session.clone();
        current.source_preview_task = Some(tokio::spawn(async move {
            let state = stream_server::GLOBAL_STATE.read().ok().and_then(|state| state.clone());
            let Some(state) = state else { return; };
            let candidates = test_candidates.unwrap_or_else(|| selections.alternate_preview_wave(&hash));
            let wave_started = tokio::time::Instant::now();
            let rescue_at = wave_started
                + Duration::from_millis(stream_ranking::startup::RESCUE_PREVIEW_AFTER_MS);
            let mut attempted = std::collections::HashSet::new();
            let fresh_for_ms = selections.handoff_candidates(&hash, false, false).iter()
                .map(|candidate| candidate.valid_for_ms).max().unwrap_or(0);
            let primary = stream_server::source_preview::PreviewPrimary {
                hash, file_index: primary_file, episode: primary_episode,
                startup_stall_ms: None,
            };
            let publish = |outcome: stream_server::source_preview::Outcome, supplemental| {
                let mut current = lock_session(&preview_session);
                if current.playback_generation != generation || current.failover_in_flight { return false; }
                let Some(trace) = current.startup_trace.as_mut().filter(|trace| !trace.first_frame) else {
                    return false;
                };
                trace.observe_preview_metadata(outcome.ready);
                trace.event("source_previews", serde_json::json!({
                    "count": 1,
                    "ready": usize::from(outcome.ready),
                    "preview_source_id": outcome.id,
                    "ready_selection_ids": outcome.ready.then_some(&outcome.id).into_iter().collect::<Vec<_>>(),
                    "payload_ready_selection_ids": outcome.payload_ready.then_some(&outcome.id).into_iter().collect::<Vec<_>>(),
                    "supplemental": supplemental
                }));
                selections.record_source_preview(outcome);
                true
            };
            if !candidates.is_empty() {
                stream_server::source_preview::preview_wave(&state, candidates, fresh_for_ms,
                    source_refill_deferral_enabled().then_some(primary.clone()), schedule, |outcome, supplemental| {
                    if !outcome.ready || outcome.payload_ready {
                        attempted.insert(outcome.hash.clone());
                    }
                    publish(outcome, supplemental)
                }).await;
            }
            if schedule.test_label().is_some() { return; }
            tokio::time::sleep_until(rescue_at).await;
            let probe = tokio::time::timeout(Duration::from_secs(1),
                torrent_startup_sample(Some(&primary.hash), primary.file_index, None)).await;
            let (metadata, payload) = match &probe {
                Ok(TorrentStartupProbe::EngineMissing) => (false, false),
                Ok(TorrentStartupProbe::Sample(sample)) => (
                    sample.metadata_ready,
                    sample.selected_downloaded_bytes.is_some_and(|bytes| bytes > 0),
                ),
                _ => return,
            };
            {
                let current = lock_session(&preview_session);
                if current.playback_generation != generation || current.failover_in_flight
                    || current.startup_user_paused { return; }
                let Some(trace) = current.startup_trace.as_ref()
                    .filter(|trace| !trace.is_test_run() && !trace.first_frame && trace.allows_auto_failover()) else { return; };
                let has_http_data = current.startup_http_capture.as_ref()
                    .is_some_and(|capture| capture.snapshot().body_bytes > 0);
                if !stream_ranking::startup::should_rescue_startup(
                    wave_started.elapsed().as_millis() as u64, metadata,
                    payload || has_http_data || trace.has_seen_video_data(),
                ) { return; }
            }
            if !selections.handoff_candidates(&primary.hash, false, true).is_empty() { return; }
            let candidates = selections.rescue_preview_wave(&primary.hash, &attempted);
            if candidates.is_empty() { return; }
            if let Some(trace) = lock_session(&preview_session).startup_trace.as_ref() {
                trace.event("source_preview_rescue", serde_json::json!({
                    "primary_hash": primary.hash, "candidates": candidates.len(),
                    "reason": "no_metadata_or_payload",
                }));
            }
            stream_server::source_preview::preview_wave(&state, candidates, 0, Some(primary),
                stream_ranking::startup::PreviewSchedule::Rescue,
                |outcome, _| publish(outcome, true)).await;
        }));
    }
}

fn recovery_probe_url(
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    selections: &crate::playback::PlaybackSelections,
    candidate: &stream_server::source_preview::Candidate,
) -> Option<String> {
    use stremio_core::types::streams::ConvertedStreamSource;
    let model = core.model().ok()?;
    let server = model.streaming_server.base_url.as_ref()
        .unwrap_or(&model.ctx.profile.settings.streaming_server_url);
    let (selected, _) = selections.resolve(&candidate.id)?;
    let ConvertedStreamSource::Torrent { mut url, .. } = selected.stream.convert(Some(server)).ok()?.source else {
        return None;
    };
    if url.scheme() != "http" || !url.host().is_some_and(|host| match host {
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
        url::Host::Domain(name) => name == "localhost",
    }) {
        return None;
    }
    if let Some(episode) = candidate.expected_episode.as_deref() {
        url.query_pairs_mut().append_pair(stream_ranking::torrent_selection::PLAYBACK_EPISODE_QUERY, episode);
        for name in &candidate.expected_series_names {
            url.query_pairs_mut().append_pair(stream_ranking::torrent_selection::PLAYBACK_SERIES_NAME_QUERY, name);
        }
        if let Some(date) = candidate.episode_air_date {
            url.query_pairs_mut().append_pair(stream_ranking::torrent_selection::PLAYBACK_EPISODE_DATE_QUERY, &date.to_string());
        }
    }
    stream_server::security::authorize_local_media_url(url.as_str()).ok()
}

fn source_previews_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("PAJDFLIX_SOURCE_PREVIEWS").as_deref() != Ok("off"))
}

fn source_handoff_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    source_previews_enabled()
        && *ENABLED.get_or_init(|| std::env::var("PAJDFLIX_SOURCE_HANDOFF").as_deref() != Ok("off"))
}

fn source_tuning_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("PAJDFLIX_SOURCE_TUNING").as_deref() != Ok("off"))
}

fn source_refresh_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    source_tuning_enabled() && *ENABLED.get_or_init(|| std::env::var("PAJDFLIX_SOURCE_REFRESH").as_deref() != Ok("off"))
}

fn source_refill_deferral_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    source_tuning_enabled() && *ENABLED.get_or_init(|| std::env::var("PAJDFLIX_SOURCE_REFILL_DEFERRAL").as_deref() != Ok("off"))
}

fn start_confirmed_handoff(
    ui: &slint::Weak<MainWindow>, session: &Arc<Mutex<SessionState>>, generation: u64,
    hash: &str, selections: &'static crate::playback::PlaybackSelections, remaining: u64,
    allow_quality_change: bool,
) -> bool {
    if !source_handoff_enabled() {
        return false;
    }
    let candidates = selections.handoff_candidates(hash, source_refresh_enabled(), allow_quality_change);
    if candidates.is_empty() {
        return false;
    }
    let mut current = lock_session(session);
    if current.playback_generation != generation || current.failover_in_flight
        || current.startup_user_paused
        || current.source_handoff_task.as_ref().is_some_and(|task| !task.is_finished())
        || current.startup_trace.as_ref().is_none_or(|trace| trace.first_frame || !trace.allows_auto_failover())
    {
        return false;
    }
    let zero_payload_primary = stream_server::source_preview::PreviewPrimary {
        hash: hash.to_owned(), file_index: current.source_file_index, episode: current.source_episode_id.clone(),
        startup_stall_ms: current.startup_trace.as_ref()
            .map(|trace| stream_ranking::startup::fast_startup(&trace.quality).stall_ms),
    };
    let schedule = current.startup_trace.as_ref().map(|trace| trace.preview_schedule).unwrap_or_default();
    if let Some(trace) = current.startup_trace.as_ref() {
        trace.event("source_handoff_started", serde_json::json!({"candidates":candidates.len(),
            "confirm_at_zero_payload":true, "primary_stalled_range":zero_payload_primary.startup_range_stalled(),
            "live_handoff_confirmation_ms":schedule.live_handoff_confirmation_ms()}));
    }
    let session = session.clone();
    let ui = ui.clone();
    let hash = hash.to_owned();
    current.source_handoff_task = Some(tokio::spawn(async move {
        let state = stream_server::GLOBAL_STATE.read().ok().and_then(|state| state.clone());
        let Some(state) = state else { return; };
        let result = stream_server::source_preview::confirm_handoffs(&state, &hash, candidates, remaining,
            Some(&zero_payload_primary), schedule).await;
        {
            let current = lock_session(&session);
            if current.playback_generation != generation || current.startup_user_paused || current.failover_in_flight
                || current.startup_trace.as_ref().is_none_or(|trace| trace.first_frame || !trace.allows_auto_failover())
            {
                return;
            }
            if let Some(trace) = current.startup_trace.as_ref() {
                trace.event("source_handoff_finished", serde_json::json!({
                    "winner":result.winner,"checks":result.attempts,"primary_resumed":result.primary_resumed
                }));
            }
            for attempt in &result.attempts {
                if attempt.failed() {
                    selections.discard_handoff_preview(&attempt.id);
                }
            }
        }
        if let Some(winner) = result.winner {
            try_stream_failover_with_transfer(
                &ui, &session, Some("confirmed_source_handoff"), None, Some((generation, winner)), None, None,
            );
        }
    }));
    true
}

enum TorrentStartupProbe {
    NotTorrent,
    Paused,
    ServerUnavailable,
    TimedOut,
    EngineMissing,
    Sample(crate::startup_progress::SourceProgressSample),
}

impl TorrentStartupProbe {
    fn diagnostics(&self) -> (&'static str, Option<&crate::startup_progress::SourceProgressSample>) {
        match self {
            Self::NotTorrent => ("not_torrent", None),
            Self::Paused => ("paused", None),
            Self::ServerUnavailable => ("server_unavailable", None),
            Self::TimedOut => ("probe_timeout", None),
            Self::EngineMissing => ("engine_missing", None),
            Self::Sample(sample) => ("available", Some(sample)),
        }
    }
}

async fn torrent_startup_sample(info_hash: Option<&str>, file_index: Option<usize>, verified_file: Option<&str>) -> TorrentStartupProbe {
    let Some(hash) = info_hash else {
        return TorrentStartupProbe::NotTorrent;
    };
    let Some(state) = stream_server::GLOBAL_STATE
        .read()
        .ok()
        .and_then(|guard| guard.clone())
    else {
        return TorrentStartupProbe::ServerUnavailable;
    };
    for engine_fs in [&state.engine, &state.download_engine] {
        if let Some(engine) = engine_fs.get_engine(hash).await {
            let stats = engine.get_statistics().await;
            let selected_file_index = if let Some(filename) = verified_file {
                stats.files.iter().position(|file| file.name == filename)
            } else {
                engine_fs.active_read_file_index(hash).await.or(file_index)
                    .filter(|&index| index < stats.files.len())
                    .or_else(|| (stats.files.len() == 1).then_some(0))
            };
            let file = selected_file_index.and_then(|index| stats.files.get(index));
            let complete = file.map(|file| file.length > 0 && file.downloaded >= file.length).unwrap_or_else(||
                stats.has_metadata && !stats.files.is_empty() && stats.files.iter().all(|file| file.downloaded >= file.length));
            return TorrentStartupProbe::Sample(crate::startup_progress::SourceProgressSample {
                selected_downloaded_bytes: file.map(|file| file.downloaded),
                selected_file_index,
                torrent_downloaded_bytes: stats.downloaded,
                initialization_checked_bytes: stats.initialization_checked_bytes,
                selected_length_bytes: file.map(|file| file.length),
                metadata_ready: stats.has_metadata,
                complete,
                connected_peers: stats.peers,
                download_bps: stats.download_speed,
            });
        }
    }
    TorrentStartupProbe::EngineMissing
}

fn record_startup_failure(trace: &crate::startup_diagnostics::StartupTrace, reason: &'static str) {
    let assessment = trace.assess_attempt(reason);
    if trace.is_test_run() || assessment.cooldown_ms == 0 { return; }
    let (Some(configuration), Some(identity)) = (trace.configuration.clone(), trace.source_id.clone()) else { return; };
    core_env::spawn_on_runtime(async move {
        let _ = tokio::task::spawn_blocking(move ||
            crate::preferred_source::failure(&configuration, &identity, reason, assessment)).await;
    });
}

fn record_ranked_failover(session: &Mutex<SessionState>, reason: &'static str, next: &str, faster: bool) {
    let selections = crate::playback::PlaybackSelections::global();
    let from = selections.map(|choices| choices.current_selection_id()).filter(|id| !id.is_empty());
    if !matches!(reason, crate::preferred_source::USER_REJECTED | "user_skip") {
        let mut current = lock_session(session);
        if let Some(trace) = current.startup_trace.as_ref() {
            trace.event("attempt_end", serde_json::json!({"reason":reason,"watchable":trace.watchable}));
            record_startup_failure(trace, reason);
            if !trace.first_frame && trace.assess_attempt(reason).category == "payload_observed"
                && current.startup_retry_candidate.is_none()
            {
                current.startup_retry_candidate = from.clone();
            }
        }
    }
    if let Some(selections) = selections {
        if let Some(from) = from {
            selections.log_ranked_play(&from, "failover_from", Some(reason));
        }
        selections.mark_failover_reason(next, faster);
        selections.log_ranked_play(next, "failover_to", Some(reason));
    }
}

fn reject_playing_source(
    ui: &MainWindow,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    session: &Arc<Mutex<SessionState>>,
    controller: &PlaybackController,
    statistics_poll: &Mutex<Option<StatisticsPoll>>,
    permanent: bool,
) {
    use crate::preferred_source::USER_REJECTED;

    if !ui.get_show_player() { return; }
    let Ok(model) = core.model() else { return; };
    let Some(active) = model.player.selected.as_ref() else { return; };
    let reason = if permanent { USER_REJECTED } else { "user_skip" };
    let selections = crate::playback::PlaybackSelections::global();
    let original = selections.and_then(|choices| choices.resolve(&choices.current_selection_id()))
        .map(|(selected, _)| selected)
        .filter(|source| source.stream_request.is_some() && source.stream_request == active.stream_request
            && source.meta_request == active.meta_request
            && (source.stream.is_source_match(&active.stream)
                || (matches!((&source.stream.source, &active.stream.source), (StreamSource::Torrent { .. }, StreamSource::Url { .. }))
                    && source.stream.name == active.stream.name && source.stream.description == active.stream.description)));
    let skipped_releases = lock_session(session).skipped_releases.iter().filter(|item| same_playback_target(item, active))
        .map(|item| item.stream.clone()).collect::<Vec<_>>();
    let next = if let (Some(choices), Some(original)) = (selections, original.as_ref()) {
        choices.next_episode_alternatives().into_iter().find(|id| choices.resolve(id).is_some_and(|(selected, _)| {
            active.stream_request.as_ref().zip(selected.stream_request.as_ref())
                .is_some_and(|(current, next)| current.path.eq_no_extra(&next.path))
                && !crate::next_episode::matches_rejected_source(&original.stream, &selected.stream)
                && !crate::next_episode::matches_rejected_source(&active.stream, &selected.stream)
                && !skipped_releases.iter().any(|skipped| crate::next_episode::matches_rejected_source(skipped, &selected.stream))
        }))
    } else {
        None
    };
    let request = if next.is_none() {
        crate::next_episode::Request::replacement(
            &model.player,
            model.ctx.profile.addons.clone(),
            selections.filter(|_| original.is_some()).map(|choices| choices.current_source_policy()),
            skipped_releases.into_iter().chain(original.iter().map(|item| item.stream.clone())).collect(),
        )
    } else {
        None
    };
    let rejected_releases = original.iter().cloned().chain(std::iter::once(active.clone())).collect::<Vec<_>>();
    drop(model);

    let (generation, rejected_hash) = {
        let mut current = lock_session(session);
        if current.failover_in_flight || current.url.is_none() { return; }
        let Some(trace) = current.startup_trace.as_mut() else { return; };
        if trace.comparison_id.is_some() { return; }
        let first_rejection = !trace.source_rejected;
        if first_rejection {
            trace.source_rejected = true;
            trace.source_skipped = !permanent;
            trace.event("attempt_end", serde_json::json!({"reason":reason,"watchable":trace.watchable}));
            if !permanent {
                current.skipped_releases.extend(rejected_releases.iter().cloned());
            }
        }
        current.failover_in_flight = true;
        current.playback_end.invalidate();
        cancel_stall_watch(&mut current);
        if let Some(task) = current.recovery_task.take() { task.abort(); }
        (current.playback_generation, current.source_file_hash.clone().filter(|_| first_rejection))
    };
    if permanent && crate::preferred_source::reject_releases(&rejected_releases) {
        let weak = ui.as_weak();
        core_env::spawn_on_runtime(async move {
            if !tokio::task::spawn_blocking(crate::preferred_source::persist_rejected_releases).await.unwrap_or(false) {
                queue_player_status(&weak, "Nie udało się zapisać odrzucenia na stałe.");
            }
        });
    }
    if let (Some(choices), Some(original)) = (selections, original.as_ref()) {
        choices.reject_release_in_queue(original);
    }
    cancel_statistics_poll(statistics_poll);
    log_command(controller.send(PlaybackCommand::Stop));
    if let Some(hash) = rejected_hash.as_deref() {
        stream_server::playback_cache::mark_abandoned(hash);
    }
    ui.set_player_has_video_frame(false);
    ui.set_player_error("".into());
    ui.set_player_loading(true);
    ui.set_player_status_message("Szukam kolejnego źródła…".into());
    let weak = ui.as_weak();
    let session = session.clone();
    core_env::spawn_on_runtime(async move {
        let cleanup = async move {
            if let Some(hash) = rejected_hash {
                let mut task = tokio::spawn(async move {
                    stream_server::cache_cleaner::discard_rejected_source(&hash).await;
                });
                // Give the old source time to release disk space before the next preflight.
                // After this wait, the cleanup can proceed alongside the new source.
                let _ = tokio::time::timeout(Duration::from_millis(500), &mut task).await;
            }
        };
        let prepare = async move {
            match request {
                Some(request) => request.prepare().await,
                None => None,
            }
        };
        let ((), prepared) = tokio::join!(cleanup, prepare);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade().filter(|ui| ui.get_show_player()) else { return; };
            let current = lock_session(&session);
            if current.playback_generation != generation || !current.failover_in_flight { return; }
            drop(current);
            if let Some(next) = next {
                record_ranked_failover(&session, reason, &next, false);
                start_ranked_failover(&ui, &session, next);
            } else if let Some(prepared) = prepared {
                let next = prepared.selection_id().to_owned();
                prepared.activate();
                if let Some(selections) = crate::playback::PlaybackSelections::global() {
                    selections.log_ranked_play(&next, "failover_to", Some(reason));
                }
                start_ranked_failover(&ui, &session, next);
            } else {
                show_rejection_exhausted(&ui, &session, permanent);
            }
        });
    });
}

fn same_playback_target(left: &Selected, right: &Selected) -> bool {
    match (&left.stream_request, &right.stream_request) {
        (Some(left), Some(right)) => left.path.eq_no_extra(&right.path),
        (None, None) => left.meta_request == right.meta_request,
        _ => false,
    }
}

fn show_rejection_exhausted(ui: &MainWindow, session: &Mutex<SessionState>, permanent: bool) {
    lock_session(session).failover_in_flight = false;
    ui.set_player_loading(false);
    ui.set_player_buffering(false);
    let message = if permanent { "Źródło odrzucone. Brak innych dostępnych źródeł dla tego tytułu lub odcinka." }
        else { "Źródło pominięte. Brak innych dostępnych źródeł w tej próbie." };
    ui.set_player_error(message.into());
}

fn start_ranked_failover(ui: &MainWindow, session: &Mutex<SessionState>, next: String) {
    if !ui.get_show_player() {
        return;
    }
    let guarded = {
        let mut current = lock_session(session);
        current.failover_in_flight = true;
        current.stream_switch_position = Some(current.last_time as f64);
        current.pending_pause_restore = Some(current.startup_user_paused);
        current.guarded_failover.is_some()
    };
    tracing::info!(next, "trying the next ranked source");
    clear_unsafe_source_prompt(ui);
    if !guarded {
        ui.set_player_error("".into());
        ui.set_player_loading(true);
        ui.set_player_status_message("Próbuję następne źródło…".into());
    }
    ui.invoke_play_stream(next.into());
}

fn skip_to_next_ranked_source(ui: &MainWindow, session: &Mutex<SessionState>) -> bool {
    if stop_for_storage(&ui.as_weak(), session, None, false) {
        return true;
    }
    if lock_session(session).startup_trace.as_ref().is_some_and(|trace| trace.comparison_id.is_some()) {
        return false;
    }
    let Some(next) = crate::playback::PlaybackSelections::global().and_then(|selections| selections.next_failover()) else {
        return false;
    };
    record_ranked_failover(session, "user_skip", &next, false);
    start_ranked_failover(ui, session, next);
    true
}

fn try_stream_failover(
    ui: &slint::Weak<MainWindow>,
    session: &Arc<Mutex<SessionState>>,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    error: Option<&str>,
) -> bool {
    if try_stream_failover_with_transfer(ui, session, error, None, None, None, Some(core.clone())) {
        return true;
    }
    let reason = startup_failure_reason(error.unwrap_or("playback_error"));
    if matches!(reason, "no_download_progress" | "torrent_engine_timeout" | "storage_full" | "offline" | "polish_audio_timeout") {
        return false;
    }
    continue_startup_source_search(ui, session, core, reason)
}

fn can_refresh_startup_sources(trace: &crate::startup_diagnostics::StartupTrace) -> bool {
    trace.allows_auto_failover() && !trace.is_test_run() && !trace.first_frame && !trace.source_rejected
}

fn continue_startup_source_search(
    ui: &slint::Weak<MainWindow>,
    session: &Arc<Mutex<SessionState>>,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    reason: &'static str,
) -> bool {
    let Some(choices) = crate::playback::PlaybackSelections::global() else { return false; };
    let Ok(model) = core.model() else { return false; };
    let Some(active) = model.player.selected.as_ref() else { return false; };
    let mut current = lock_session(session);
    if current.failover_in_flight {
        return true;
    }
    let Some(trace) = current.startup_trace.as_ref().filter(|trace| can_refresh_startup_sources(trace))
    else { return false; };
    if current.startup_user_paused { return false; }
    let skipped = current.skipped_releases.iter().filter(|source| same_playback_target(source, active))
        .map(|source| source.stream.clone()).collect();
    let Some(request) = crate::next_episode::Request::replacement(
        &model.player, model.ctx.profile.addons.clone(), Some(choices.current_source_policy()), skipped,
    ) else { return false; };
    let request = request.for_startup_retry();
    drop(model);
    let generation = current.playback_generation;
    trace.event("source_queue_exhausted", serde_json::json!({"reason":reason}));
    record_startup_failure(trace, reason);
    current.failover_in_flight = true;
    drop(current);

    let weak = ui.clone();
    let session = session.clone();
    let status_ui = weak.clone();
    let status_session = session.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = status_ui.upgrade().filter(|ui| ui.get_show_player())
            && startup_switch_allowed(&lock_session(&status_session), generation)
        {
            ui.set_player_error("".into());
            ui.set_player_loading(true);
            ui.set_player_searching_sources(true);
        }
    });
    core_env::spawn_on_runtime(async move {
        let prepared = loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            {
                let mut current = lock_session(&session);
                if current.playback_generation != generation || !current.failover_in_flight { return; }
                if current.startup_trace.as_ref().is_none_or(|trace| trace.first_frame) {
                    current.failover_in_flight = false;
                    return;
                }
                if current.startup_user_paused { continue; }
            }
            if let Some(prepared) = request.clone().prepare().await { break prepared; }
        };
        let _ = slint::invoke_from_event_loop(move || {
            let mut current = lock_session(&session);
            if current.playback_generation != generation || !current.failover_in_flight { return; }
            let Some(ui) = weak.upgrade().filter(|ui| ui.get_show_player()) else {
                current.failover_in_flight = false;
                return;
            };
            if current.startup_trace.as_ref().is_none_or(|trace| trace.first_frame) {
                current.failover_in_flight = false;
                return;
            }
            drop(current);
            let next = prepared.selection_id().to_owned();
            prepared.activate();
            start_ranked_failover(&ui, &session, next);
        });
    });
    true
}

fn stall_sample(state: &PlaybackState, last_data_age_ms: Option<u64>) -> stream_ranking::playback_policy::PlaybackSample {
    stream_ranking::playback_policy::PlaybackSample {
        position: state.time,
        buffered_until: state.buffered_until,
        buffering: state.buffering,
        paused: state.paused,
        seeking: state.seeking,
        recent_payload: last_data_age_ms.is_some_and(|age| age < 2_000),
    }
}

fn startup_switch_allowed(current: &SessionState, generation: u64) -> bool {
    stream_ranking::playback_policy::startup_switch_allowed(
        current.playback_generation, generation,
        current.startup_trace.as_ref().is_none_or(|trace| trace.first_frame),
        current.startup_user_paused,
    )
}

fn recovery_switch_allowed(current: &SessionState, state: &SharedPlaybackState, position: f64, seek_at: Option<Instant>) -> bool {
    if current.last_user_seek.map(|seek| seek.at) != seek_at || stream_ranking::playback_policy::seek_grace_active(Instant::now(), seek_at) {
        return false;
    }
    let (Some(hash), Some(trace)) = (current.source_file_hash.as_deref(), current.startup_trace.as_ref()) else {
        return false;
    };
    let file = current.source_episode_id.as_deref()
        .and_then(|episode| stream_server::resolved_episode_file(hash, episode, current.source_file_index))
        .or(current.source_file_index);
    let range = stream_server::startup_ranges::sample(hash, file);
    let state = read_state(state);
    trace.first_frame && trace.allows_auto_failover() && current.media_loaded && !current.startup_user_paused
        && state.load_token == current.subtitle_epoch && (state.time - position).abs() < 0.5
        && stall_sample(&state, range.last_data_age_ms).stalled()
}

fn try_stream_failover_with_transfer(
    ui: &slint::Weak<MainWindow>,
    session: &Arc<Mutex<SessionState>>,
    error: Option<&str>,
    transfer: Option<stream_ranking::torrent_selection::Transfer>,
    confirmed_next: Option<(u64, String)>,
    recovery_state: Option<(SharedPlaybackState, f64, Option<Instant>)>,
    core: Option<Arc<Runtime<DesktopEnv, AppModel>>>,
) -> bool {
    let decision_at = Instant::now();
    let reason = startup_failure_reason(error.unwrap_or("playback_error"));
    let optional_switch = confirmed_next.is_some() || transfer.is_some()
        || matches!(reason, "no_download_progress" | "torrent_engine_timeout" | "video_start_timeout");
    if stop_for_storage(ui, session, confirmed_next.as_ref().map(|(generation, _)| *generation), reason == "storage_full") {
        return true;
    }
    if reason == "offline" {
        if let Some(trace) = lock_session(session).startup_trace.as_ref() {
            trace.event("session_failed", serde_json::json!({"reason":reason}));
        }
        show_player_error(ui, "Brak połączenia z internetem. Spróbuj ponownie po odzyskaniu sieci.".to_owned());
        return true;
    }
    let (generation, load_token, requires_payload_preview) = {
        let mut current = lock_session(session);
        if current.failover_in_flight { return true; }
        if optional_switch && !match recovery_state.as_ref() {
            Some((state, position, seek_at)) => recovery_switch_allowed(&current, state, *position, *seek_at),
            None => startup_switch_allowed(&current, current.playback_generation),
        } { return false; }
        if confirmed_next.as_ref().is_some_and(|(generation, _)| {
            current.playback_generation != *generation
                || current.startup_trace.as_ref().is_none_or(|trace| !trace.allows_auto_failover())
        }) { return false; }
        if let Some(trace) = current.startup_trace.as_ref()
            && !trace.allows_auto_failover() && (!trace.watchable || trace.comparison_id.is_some() || trace.wait_without_limit)
        {
            trace.event("attempt_end", serde_json::json!({"reason":reason}));
            trace.event("session_failed", serde_json::json!({"reason":reason}));
            cancel_stall_watch(&mut current);
            drop(current);
            show_player_error(ui, if reason == "original_audio_unavailable" { ORIGINAL_AUDIO_UNAVAILABLE }
                else { error.unwrap_or("Nie udało się odtworzyć wybranego źródła.") }.to_owned());
            return true;
        }
        (current.playback_generation, current.subtitle_epoch, reason == "no_download_progress"
            && current.startup_trace.as_ref().is_some_and(|trace| trace.uses_shared_fast_policy()))
    };
    let checking_at = Instant::now();
    let has_alternative = crate::playback::PlaybackSelections::global().is_some_and(|s| {
        if let Some((_, id)) = confirmed_next.as_ref() {
            s.can_failover_to(id)
        } else {
            s.next_failover_for(transfer).is_some()
        }
    });
    let payload_retry = (!has_alternative && reason == "video_start_timeout").then(|| {
        let choices = crate::playback::PlaybackSelections::global()?;
        let current_id = choices.current_selection_id();
        let current_selection = choices.resolve(&current_id)?.0;
        let current = lock_session(session);
        let trace = current.startup_trace.as_ref()?;
        if current.startup_retry_used || trace.first_frame || !trace.uses_shared_fast_policy() {
            return None;
        }
        let eligible = |id: &str| choices.resolve(id).is_some_and(|(candidate, _)| {
            same_playback_target(&current_selection, &candidate)
                && !crate::preferred_source::release_rejected(&candidate)
                && !current.has_skipped_release(&candidate)
        });
        current.startup_retry_candidate.clone().filter(|id| eligible(id)).or_else(|| {
            (trace.assess_attempt(reason).category == "payload_observed" && eligible(&current_id)).then_some(current_id)
        })
    }).flatten();
    let eligibility_ms = checking_at.elapsed().as_millis() as u64;
    {
        let mut current = lock_session(session);
        if current.playback_generation != generation || current.subtitle_epoch != load_token
            || current.failover_in_flight { return true; }
        if !has_alternative && payload_retry.is_none() {
            if optional_switch || reason == "video_start_timeout" { return false; }
            if let Some(trace) = current.startup_trace.as_ref().filter(|trace| !can_refresh_startup_sources(trace)) {
                trace.event("attempt_end", serde_json::json!({"reason":reason}));
                record_startup_failure(trace, reason);
                trace.event("session_failed", serde_json::json!({"reason":reason}));
            }
            return false;
        }
        current.failover_in_flight = true;
        if let Some(trace) = current.startup_trace.as_ref() {
            trace.event("failover_requested", serde_json::json!({"reason":reason}));
        }
    }
    let ui = ui.clone();
    let session = session.clone();
    let queued_at = Instant::now();
    let source = crate::playback::PlaybackSelections::global().map(|s| s.current_selection_id());
    core_env::spawn_on_runtime(async move {
        let retrying_payload = payload_retry.is_some();
        let next = if let Some(id) = payload_retry { Some((id, false)) } else { tokio::task::spawn_blocking(move || {
            crate::playback::PlaybackSelections::global().and_then(|s| {
                if let Some((_, id)) = confirmed_next {
                    return s.can_failover_to(&id).then_some((id, true));
                }
                s.next_failover_decision(transfer)
                    .filter(|(id, _)| !requires_payload_preview || s.source_has_fresh_payload(id))
            })
        }).await.ok().flatten() };
        let ranked_at = Instant::now();
        let session_for_dispatch = session.clone();
        let dispatched = slint::invoke_from_event_loop(move || {
            if stop_for_storage(&ui, &session, Some(generation), false) {
                return;
            }
            {
                let mut current = lock_session(&session);
                if current.playback_generation != generation || current.subtitle_epoch != load_token
                    || !current.failover_in_flight { return; }
                if crate::playback::PlaybackSelections::global().map(|s| s.current_selection_id()) != source
                    || optional_switch && !match recovery_state.as_ref() {
                        Some((state, position, seek_at)) => recovery_switch_allowed(&current, state, *position, *seek_at),
                        None => startup_switch_allowed(&current, generation)
                            && current.startup_trace.as_ref().is_some_and(|trace| !trace.watchable && trace.allows_auto_failover()),
                    }
                {
                    current.failover_in_flight = false;
                    return;
                }
            }
            let Some(ui) = ui.upgrade() else {
                lock_session(&session).failover_in_flight = false;
                return;
            };
            let Some((next, promoted_by_preview)) = next else {
                let mut current = lock_session(&session);
                current.failover_in_flight = false;
                if optional_switch { return; }
                drop(current);
                if let Some(core) = &core
                    && continue_startup_source_search(&ui.as_weak(), &session, core, reason)
                {
                    return;
                }
                let mut current = lock_session(&session);
                if let Some(trace) = current.startup_trace.as_ref() {
                    trace.event("attempt_end", serde_json::json!({"reason":reason}));
                    record_startup_failure(trace, reason);
                    trace.event("session_failed", serde_json::json!({"reason":"no_eligible_sources", "last_source_reason":reason}));
                }
                cancel_stall_watch(&mut current);
                drop(current);
                ui.set_player_loading(false);
                ui.set_player_buffering(false);
                ui.set_player_error(if reason == "original_audio_unavailable" { ORIGINAL_AUDIO_UNAVAILABLE }
                    else { "Wyczerpano dostępne próby przygotowania filmu." }.into());
                return;
            };
            if let Some(trace) = lock_session(&session).startup_trace.as_ref() {
                trace.event("failover_timing", serde_json::json!({
                    "reason":reason, "eligibility_ms":eligibility_ms,
                    "ranking_ms":ranked_at.duration_since(queued_at).as_millis() as u64,
                    "ui_queue_ms":ranked_at.elapsed().as_millis() as u64,
                    "decision_to_next_ms":decision_at.elapsed().as_millis() as u64,
                    "next_selection_id":next, "promoted_by_preview":promoted_by_preview
                }));
            }
            if optional_switch {
                lock_session(&session).guarded_failover = Some(GuardedFailover {
                    selection_id: next.clone(), generation, load_token,
                    recovery_position: recovery_state.as_ref().map(|(_, position, _)| *position),
                    recovery_seek_at: recovery_state.as_ref().and_then(|(_, _, seek_at)| *seek_at),
                    reason, measured: transfer.is_some(),
                    payload_retry: retrying_payload,
                });
            } else {
                record_ranked_failover(&session, reason, &next, transfer.is_some());
            }
            start_ranked_failover(&ui, &session, next);
        });
        if dispatched.is_err() {
            let mut current = lock_session(&session_for_dispatch);
            if current.playback_generation == generation && current.subtitle_epoch == load_token {
                current.failover_in_flight = false;
            }
        }
    });
    true
}

const UNVERIFIED_EPISODE: &str = "Nie znaleziono potwierdzonego źródła tego odcinka.";
const EPISODE_CLIP_REJECTED: &str = "Źródło zawiera klip dużo krótszy niż odcinek.";

fn startup_failure_reason(reason: &str) -> &'static str {
    if reason == UNVERIFIED_EPISODE {
        return "unverified_episode_file";
    }
    if reason == EPISODE_CLIP_REJECTED {
        return "invalid_episode_duration";
    }
    let lower = reason.to_ascii_lowercase();
    if looks_like_disk_full_error(&lower) { return "storage_full"; }
    if lower.contains("network unreachable") || lower.contains("network is unreachable") || lower.contains("no internet") {
        return "offline";
    }
    match lower.as_str() {
        "video_start_timeout" => "video_start_timeout",
        "faster_measured_source" => "faster_measured_source",
        "confirmed_source_handoff" => "confirmed_source_handoff",
        "midplay_stall" => "midplay_stall",
        "startup_budget_exhausted" => "startup_budget_exhausted",
        "polish_audio_timeout" => "polish_audio_timeout",
        "original_audio_unavailable" => "original_audio_unavailable",
        "engine_prepare_error" => "engine_prepare_error",
        "no_download_progress" => "no_download_progress",
        "torrent_engine_timeout" => "torrent_engine_timeout",
        "user_skip" => "user_skip",
        _ if lower.contains("subtitle") => "subtitle_error",
        _ if lower.contains("decoder") || lower.contains("codec") => "decoder_error",
        _ if lower.contains("http") => "http_error",
        _ => "playback_error",
    }
}

fn take_startup_comparison(
    session: &mut SessionState,
    selected: Option<&stremio_core::models::player::Selected>,
) -> Option<StartupComparison> {
    if session.pending_startup_comparison.as_ref().is_some_and(|(expected, _)| Some(expected) == selected) {
        session.pending_startup_comparison.take().map(|(_, test)| test)
    } else {
        None
    }
}

fn finish_unresolved_comparison(
    session: &Mutex<SessionState>,
    selected: Option<&stremio_core::models::player::Selected>,
    ui: &slint::Weak<MainWindow>,
    message: &str,
) -> bool {
    let mut current = lock_session(session);
    let Some(comparison) = take_startup_comparison(&mut current, selected) else { return false; };
    let trace = comparison.into_trace();
    trace.event("session_start", serde_json::json!({"clock_origin":"watch_clicked"}));
    trace.event("session_failed", serde_json::json!({"reason":"source_resolution_error"}));
    cancel_stall_watch(&mut current);
    current.startup_trace = Some(trace);
    drop(current);
    show_player_error(ui, message.to_owned());
    true
}

fn fail_over_or_show_error(
    ui: &slint::Weak<MainWindow>,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    session: &Arc<Mutex<SessionState>>,
    message: String,
) {
    if show_source_file_review(ui, core, session) {
        return;
    }
    let waiting_for_named_source = core.model().ok().is_some_and(|model| {
        lock_session(session).pending_startup_wait.as_ref()
            .is_some_and(|selection| Some(selection) == model.player.selected.as_ref())
    });
    if waiting_for_named_source {
        show_player_error(ui, message);
        return;
    }
    if try_stream_failover(ui, session, core, Some(&message)) {
        return;
    }
    show_player_error(ui, message);
}

fn clear_unsafe_source_prompt(ui: &MainWindow) {
    ui.set_player_unsafe_source_hash("".into());
    ui.set_player_unsafe_next_available(false);
}

fn show_player_error(ui: &slint::Weak<MainWindow>, message: String) {
    let message = explain_playback_error(message);
    tracing::error!(error = %message, "player error shown in UI");
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui.upgrade() {
            ui.set_player_searching_sources(false);
            ui.set_player_loading(false);
            ui.set_player_buffering(false);
            ui.set_player_has_video_frame(false);
            ui.set_player_error(message.into());
        }
    });
}

fn lock_session(session: &Mutex<SessionState>) -> std::sync::MutexGuard<'_, SessionState> {
    session
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cancel_sleep_timer(session: &mut SessionState) {
    if let Some(timer) = session.sleep_timer.take() {
        timer.cancellation.cancel();
    }
    if let Some(task) = session.sleep_task.take() {
        task.abort();
    }
    session.preserve_end_timer_for_next_load = false;
}

fn read_state(
    state: &RwLock<Arc<PlaybackState>>,
) -> std::sync::RwLockReadGuard<'_, Arc<PlaybackState>> {
    state
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_statistics_poll(
    poll: &Mutex<Option<StatisticsPoll>>,
) -> std::sync::MutexGuard<'_, Option<StatisticsPoll>> {
    poll.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cancel_statistics_poll(poll: &Mutex<Option<StatisticsPoll>>) {
    if let Some(poll) = lock_statistics_poll(poll).take() {
        poll.cancellation.cancel();
    }
}

fn unload_player(
    controller: &PlaybackController,
    core: &Arc<Runtime<DesktopEnv, AppModel>>,
    statistics_poll: &Mutex<Option<StatisticsPoll>>,
    session: &Mutex<SessionState>,
    discord_rpc: &Arc<crate::discord::DiscordRpc>,
    thumbnails: &crate::thumbnail_preview::ThumbnailPreview,
) {
    crate::vpn::stop_previous(core, None);
    cancel_statistics_poll(statistics_poll);
    let mut current = lock_session(session);
    if let Some(hash) = current.source_file_hash.as_deref() {
        // All real unload paths (close, next/previous episode, local-file switch)
        // pass here. Focus/minimize/pause do not unload the player.
        if current.watched_play_noted {
            let filename = stream_server::resolved_playback_filename(
                hash, current.source_file_index, current.source_episode_id.as_deref(),
            );
            crate::watched_cache::note_closed(hash, filename.as_deref());
        } else {
            stream_server::cache_cleaner::abandon_source(hash);
        }
    }
    if let Some(task) = current.tidb_task.take() {
        task.abort();
    }
    if let Some(task) = current.recovery_task.take() {
        task.abort();
    }
    cancel_sleep_timer(&mut current);
    cancel_stall_watch(&mut current);
    if let Some(trace) = current.startup_trace.take() {
        trace.event("session_end", serde_json::json!({"reason":"closed", "outcome":trace.outcome()}));
    }
    current.clear_playback();
    let next_generation = current.playback_generation;
    drop(current);
    thumbnails.unload(next_generation);
    let _ = discord_rpc.clear_activity();
    log_command(controller.send(PlaybackCommand::Stop));
    core.dispatch(RuntimeAction {
        field: Some(AppModelField::Player),
        action: Action::Unload,
    });
}

fn lock_autohide_task(
    task: &Mutex<Option<tokio::task::JoinHandle<()>>>,
) -> std::sync::MutexGuard<'_, Option<tokio::task::JoinHandle<()>>> {
    task.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether we have hidden the OS pointer for the player's idle state.
///
/// The cursor is global window state — one main window, one pointer — so a
/// single flag lets both the activity and the autohide-timer paths flip it
/// without threading extra state through the event plumbing. It also coalesces
/// calls: `set_player_cursor_hidden` only touches winit on an actual
/// transition, never on every mouse-move activity tick.
static PLAYER_CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Show or hide the OS pointer over the video surface.
///
/// Slint's declarative `mouse-cursor` (see `player.slint`) is only pushed to
/// the OS while a pointer event is being dispatched — the core recomputes the
/// cursor exclusively inside `process_mouse_input`. The inactivity timer fires
/// with no pointer event, so the `mouse-cursor: none` binding never reaches the
/// window on its own; we have to drive it here instead.
///
/// winit's `set_cursor_visible` is not free — on Windows it hops to the window
/// thread and blocks on the reply — so skip it whenever the state already
/// matches, and only remember the new state once the window actually applied it.
fn set_player_cursor_hidden(ui: &MainWindow, hidden: bool) {
    if PLAYER_CURSOR_HIDDEN.load(Ordering::Relaxed) == hidden {
        return;
    }
    let applied = ui
        .window()
        .with_winit_window(|window| window.set_cursor_visible(!hidden))
        .is_some();
    if applied {
        PLAYER_CURSOR_HIDDEN.store(hidden, Ordering::Relaxed);
    }
}

fn reset_autohide_timer(
    ui: &MainWindow,
    autohide_task: &Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    runtime_handle: &tokio::runtime::Handle,
) {
    let is_paused = ui.get_player_paused();

    // 1. Ensure controls and the pointer are visible when activity is triggered
    ui.set_player_controls_visible(true);
    set_player_cursor_hidden(ui, false);

    // 2. Abort the previous timer task if any
    if let Some(handle) = lock_autohide_task(autohide_task).take() {
        handle.abort();
    }

    // 3. If playing, spawn a new timer to auto-hide controls after 3 seconds
    if !is_paused {
        let weak_ui = ui.as_weak();
        *lock_autohide_task(autohide_task) = Some(runtime_handle.spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_secs(3)).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_ui.upgrade()
                    && !ui.get_player_paused()
                    && (ui.get_player_has_video_frame() || !ui.get_player_loading())
                    && !ui.get_player_show_subtitles_menu()
                    && !ui.get_player_show_audio_menu()
                    && !ui.get_player_show_speed_menu()
                    && !ui.get_player_show_stats_menu()
                    && !ui.get_player_show_options_menu()
                    && !ui.get_player_show_playlist_drawer()
                    && !ui.get_player_show_context_menu()
                {
                    ui.set_player_controls_visible(false);
                    ui.invoke_player_seek_leave();
                    set_player_cursor_hidden(&ui, true);
                }
            });
        }));
    }
}

#[cfg(test)]
mod player_title_tests {
    use super::format_player_title;
    use stremio_core::{
        models::{
            common::{Loadable, ResourceLoadable},
            player::{Player, Selected},
        },
        types::{
            addon::{ResourcePath, ResourceRequest},
            library::{LibraryBucket, LibraryItem, LibraryItemState},
            resource::{
                MetaItem, MetaItemBehaviorHints, MetaItemPreview, SeriesInfo, Stream, StreamSource,
                Video,
            },
        },
    };
    use url::Url;

    fn mock_stream() -> Stream {
        Stream {
            source: StreamSource::Url {
                url: Url::parse("https://example.com/video.mp4").expect("valid stream URL"),
            },
            name: None,
            description: None,
            thumbnail: None,
            subtitles: vec![],
            behavior_hints: Default::default(),
        }
    }

    fn mock_request(resource: &str, r#type: &str, id: &str) -> ResourceRequest {
        ResourceRequest::new(
            Url::parse("https://example.com/manifest.json").expect("valid manifest URL"),
            ResourcePath::without_extra(resource, r#type, id),
        )
    }

    fn mock_player_with_meta(
        meta_name: &str,
        is_movie: bool,
        videos: Vec<Video>,
        video_id: &str,
    ) -> Player {
        let default_video_id = if is_movie {
            Some(video_id.to_string())
        } else {
            None
        };

        let meta_item = MetaItem {
            preview: MetaItemPreview {
                id: "tt12345".to_string(),
                r#type: if is_movie { "movie" } else { "series" }.to_string(),
                name: meta_name.to_string(),
                poster: None,
                background: None,
                logo: None,
                description: None,
                release_info: None,
                runtime: None,
                released: None,
                poster_shape: Default::default(),
                links: vec![],
                trailer_streams: vec![],
                behavior_hints: MetaItemBehaviorHints {
                    default_video_id,
                    ..Default::default()
                },
            },
            videos,
        };

        let media_type = if is_movie { "movie" } else { "series" };
        let stream_request = mock_request("stream", media_type, video_id);
        let meta_request = mock_request("meta", media_type, "tt12345");

        let selected = Selected {
            stream: mock_stream(),
            stream_request: Some(stream_request),
            meta_request: Some(meta_request.clone()),
            subtitles_path: None,
        };

        Player {
            selected: Some(selected),
            meta_item: Some(ResourceLoadable {
                request: meta_request,
                content: Some(Loadable::Ready(meta_item)),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn movie_title_returns_meta_name() {
        let player = mock_player_with_meta("Tenet", true, vec![], "tt6723592");
        let title = format_player_title(&player, None);
        assert_eq!(title, Some("Tenet".to_string()));
    }

    #[test]
    fn series_episode_formats_with_title_and_season_episode() {
        let video = Video {
            id: "tt12345:1:1".to_string(),
            title: "Pilot".to_string(),
            released: None,
            overview: None,
            thumbnail: None,
            streams: vec![],
            series_info: Some(SeriesInfo {
                season: 1,
                episode: 1,
            }),
            trailer_streams: vec![],
        };
        let player = mock_player_with_meta("Breaking Bad", false, vec![video], "tt12345:1:1");
        let title = format_player_title(&player, None);
        assert_eq!(title, Some("Breaking Bad - Pilot (1x1)".to_string()));
    }

    #[test]
    fn series_episode_without_unique_title_formats_season_episode() {
        let video = Video {
            id: "tt12345:1:2".to_string(),
            title: "Breaking Bad".to_string(),
            released: None,
            overview: None,
            thumbnail: None,
            streams: vec![],
            series_info: Some(SeriesInfo {
                season: 1,
                episode: 2,
            }),
            trailer_streams: vec![],
        };
        let player = mock_player_with_meta("Breaking Bad", false, vec![video], "tt12345:1:2");
        let title = format_player_title(&player, None);
        assert_eq!(title, Some("Breaking Bad (1x2)".to_string()));
    }

    #[test]
    fn fallback_to_library_item_name_when_meta_not_ready() {
        let stream_request = mock_request("stream", "series", "tt999:1:1");
        let selected = Selected {
            stream: mock_stream(),
            stream_request: Some(stream_request),
            meta_request: None,
            subtitles_path: None,
        };
        let player = Player {
            selected: Some(selected),
            ..Default::default()
        };
        let mut library = LibraryBucket::new(None, vec![]);
        library.items.insert(
            "tt999".to_string(),
            LibraryItem {
                id: "tt999".to_string(),
                r#type: "series".to_string(),
                name: "The Mandalorian".to_string(),
                poster: None,
                poster_shape: Default::default(),
                removed: false,
                temp: false,
                ctime: None,
                mtime: chrono::Utc::now(),
                state: LibraryItemState::default(),
                behavior_hints: Default::default(),
            },
        );

        let title = format_player_title(&player, Some(&library));
        assert_eq!(title, Some("The Mandalorian".to_string()));
    }
}
