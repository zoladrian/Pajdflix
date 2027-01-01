use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

enum Message {
    Record(String),
    Flush(SyncSender<()>),
}
static WRITER: OnceLock<Option<SyncSender<Message>>> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);

fn enqueue(mut record: Value) {
    let sender = WRITER.get_or_init(|| {
        let (sender, receiver) = sync_channel::<Message>(512);
        let directory = crate::paths::get().logs().to_path_buf();
        let worker = std::thread::Builder::new()
            .name("startup-diagnostics".into())
            .spawn(move || {
                for message in receiver {
                    let line = match message {
                        Message::Record(line) => line,
                        Message::Flush(acknowledge) => {
                            let _ = acknowledge.try_send(());
                            continue;
                        }
                    };
                    let result = (|| -> std::io::Result<()> {
                        fs::create_dir_all(&directory)?;
                        let path = directory.join("playback.jsonl");
                        if fs::metadata(&path)
                            .is_ok_and(|m| m.len() + line.len() as u64 > 5 * 1024 * 1024)
                        {
                            let _ = fs::remove_file(directory.join("playback.2.jsonl"));
                            if directory.join("playback.1.jsonl").exists() {
                                fs::rename(
                                    directory.join("playback.1.jsonl"),
                                    directory.join("playback.2.jsonl"),
                                )?;
                            }
                            fs::rename(&path, directory.join("playback.1.jsonl"))?;
                        }
                        writeln!(
                            fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(path)?,
                            "{line}"
                        )
                    })();
                    if result.is_err() {
                        tracing::warn!("startup_diagnostic_write_failed");
                    }
                }
            });
        if worker.is_err() {
            tracing::warn!("startup_diagnostic_worker_failed");
            return None;
        }
        Some(sender)
    });
    let Some(sender) = sender else {
        return;
    };
    let dropped = DROPPED.swap(0, Ordering::Relaxed);
    if dropped > 0 {
        record["dropped_events"] = json!(dropped);
    }
    if sender
        .try_send(Message::Record(record.to_string()))
        .is_err()
    {
        DROPPED.fetch_add(dropped + 1, Ordering::Relaxed);
    }
}

pub fn flush() {
    let Some(Some(sender)) = WRITER.get() else {
        return;
    };
    let (acknowledge, received) = sync_channel(1);
    if sender.try_send(Message::Flush(acknowledge)).is_ok() {
        let _ = received.recv_timeout(std::time::Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn confirms_only_stable_polish_playback_after_resume() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(780.0, None, None, "720p".into(), "Napisy".into());
        trace.first_frame = true;
        assert!(!trace.observe(780.0, true, false));
        assert!(!trace.watchable);
        trace.last_sample = Instant::now() - Duration::from_secs(1);
        assert!(!trace.observe(781.0, true, true));
        assert!(trace.watchable);
        for second in 2..15 {
            trace.last_sample = Instant::now() - Duration::from_secs(1);
            assert!(!trace.observe(780.0 + second as f64, true, true));
        }
        trace.observe(795.0, false, true);
        assert_eq!(trace.stable_ms, 0);
        for second in 16..46 {
            trace.last_sample = Instant::now() - Duration::from_secs(1);
            let confirmed = trace.observe(780.0 + second as f64, true, true);
            assert_eq!(confirmed, second == 45);
        }
        assert!(trace.confirmed);
    }

    #[test]
    fn gives_the_second_source_a_full_window_and_freezes_paused_time() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Lektor".into());
        for _ in 0..34 {
            trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
            assert_eq!(trace.tick(true, false), None);
        }
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), Some("video_start_timeout"));
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Lektor".into());
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(false, false), None);
        assert_eq!(trace.total_active_ms, 35_000);
        for _ in 0..34 {
            trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
            assert_eq!(trace.tick(true, false), None);
        }
        assert_eq!(trace.total_active_ms, 69_000);
        for _ in 0..2 {
            trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
            assert_eq!(trace.tick(true, true), None);
        }
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, true), Some("polish_audio_timeout"));
        assert_eq!(trace.total_active_ms, 69_000);
    }

    #[test]
    fn late_subtitles_leave_the_picture_running_and_can_still_become_ready() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        trace.total_active_ms = 44_000;
        trace.first_frame = true;
        trace.polish_active_ms = 2_000;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, true), Some("subtitles_pending"));
        assert_eq!(trace.tick(true, true), None);
        assert_eq!(trace.outcome(), "video_only");
        assert_eq!(trace.total_active_ms, 44_000);
        trace.observe(21.0, true, true);
        assert_eq!(trace.outcome(), "success");
    }

    #[test]
    fn episode_regression_late_first_frame_recovers_the_same_attempt() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(0.0, None, Some("episode-three-source".into()), "1080p".into(), "Napisy".into());
        trace.attempt_active_ms = 34_000;
        trace.total_active_ms = 34_000;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), Some("video_start_timeout"));

        trace.attempt_active_ms = 40_000;
        trace.first_frame = true;
        trace.observe(0.2, true, true);
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, true), None);
        assert_eq!(trace.outcome(), "success");
        assert_eq!(trace.attempt, 1);
        assert_eq!(trace.source_id.as_deref(), Some("episode-three-source"));
    }

    #[test]
    fn fast_1080p_source_with_progress_survives_until_the_60_second_limit() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(780.0, None, None, "1080p".into(), "Napisy".into());
        trace.recent_payload_progress = true;
        for _ in 0..59 {
            trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
            assert_eq!(trace.tick(true, false), None);
        }
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), Some("video_start_timeout"));
    }

    #[test]
    fn fast_source_expires_when_progress_stops_after_25_seconds() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.attempt_active_ms = 29_000;
        trace.recent_payload_progress = true;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), None);
        trace.recent_payload_progress = false;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), Some("video_start_timeout"));
    }

    #[test]
    fn manually_opened_unclassified_video_can_play_without_a_history_confirmation() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(0.0, None, None, "1080p".into(), String::new());
        trace.first_frame = true;
        assert!(!trace.observe(1.0, true, false));
        assert!(trace.watchable);
        assert!(!trace.confirmed);
        assert_eq!(trace.tick(true, true), None);
    }

    #[test]
    fn slower_modes_use_their_respective_source_limits() {
        for (mode, attempt) in [
            (StartupMode::Balanced, 45_000),
            (StartupMode::Patient, 120_000),
        ] {
            let mut trace = StartupTrace::new(None, mode);
            trace.attempt_active_ms = attempt - 1_000;
            trace.total_active_ms = attempt - 1_000;
            trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
            assert_eq!(trace.tick(true, false), Some("video_start_timeout"));
        }
    }

    #[test]
    fn single_source_skips_early_failover_but_keeps_its_limit() {
        let mode = StartupMode::SingleSource;
        let mut trace = StartupTrace::new(None, mode);
        assert!(!mode.auto_failover());
        trace.attempt_active_ms = 45_000;
        trace.total_active_ms = 45_000;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), None);
        trace.attempt_active_ms = 299_000;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), Some("video_start_timeout"));
    }

    #[test]
    fn manually_pinned_source_survives_any_startup_budget() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.wait_without_limit = true;
        trace.attempt_active_ms = 3_600_000;
        trace.stalled_playback_range = true;
        trace.verified_alternative = true;
        assert!(!trace.allows_auto_failover());
        assert_eq!(trace.tick(true, false), None);
        trace.wait_without_limit = false;
        assert!(trace.allows_auto_failover());
        assert_eq!(trace.tick(true, false), Some("video_start_timeout"));
    }

    #[test]
    fn manually_pinned_source_still_reports_missing_polish_audio() {
        for version in ["Lektor", "Dubbing"] {
            let mut trace = StartupTrace::new(None, StartupMode::Fast);
            trace.wait_without_limit = true;
            trace.begin_attempt(0.0, None, None, "1080p".into(), version.into());
            trace.polish_active_ms = StartupTrace::POLISH_PATH_WAIT_MS - 1_000;
            trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
            assert_eq!(trace.tick(true, true), Some("polish_audio_timeout"));
            assert!(!trace.allows_auto_failover());
        }
    }

    #[test]
    fn short_comparison_retains_its_45_second_source_limit() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.select_comparison("same-release".into());
        trace.attempt_active_ms = 30_000;
        trace.total_active_ms = 30_000;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert!(!trace.allows_auto_failover());
        assert_eq!(trace.tick(true, false), None);
        trace.attempt_active_ms = 44_000;
        trace.last_watch_tick = Instant::now() - Duration::from_secs(1);
        assert_eq!(trace.tick(true, false), Some("video_start_timeout"));
    }

    #[test]
    fn a_dead_source_is_blamed_only_when_another_source_had_metadata() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        // Not a watched torrent (HTTP, debrid): never blamed for metadata.
        trace.observe_preview_metadata(true);
        assert_eq!(trace.assess_attempt("video_start_timeout").category, "unmeasured");
        // Nothing worked anywhere: offline or blocked, not this source's fault.
        let mut offline = StartupTrace::new(None, StartupMode::Fast);
        offline.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        offline.observe_metadata(false);
        assert_eq!(offline.assess_attempt("video_start_timeout").category, "unmeasured");
        trace.observe_metadata(false);
        assert_eq!(trace.assess_attempt("video_start_timeout").category, "no_metadata");
        assert_eq!(trace.assess_attempt("torrent_engine_timeout").category, "no_metadata");
        // The flag survives into the next attempt; metadata of that attempt clears the blame.
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        trace.observe_metadata(false);
        assert_eq!(trace.assess_attempt("video_start_timeout").category, "no_metadata");
        trace.observe_metadata(true);
        assert_eq!(trace.assess_attempt("video_start_timeout").category, "unmeasured");
        // User actions stay neutral.
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        assert_eq!(trace.assess_attempt("user_skip").cooldown_ms, 0);
    }

    #[test]
    fn a_source_without_metadata_is_replaced_after_ten_seconds_only_if_others_work() {
        let limit = stream_ranking::startup::FAST_NO_METADATA_MS;
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        trace.attempt_active_ms = limit;
        trace.observe_metadata(false);
        assert!(!trace.no_metadata_expired(), "no evidence the network works");
        trace.observe_preview_metadata(true);
        trace.attempt_active_ms = limit - 1;
        assert!(!trace.no_metadata_expired());
        trace.attempt_active_ms = limit;
        assert!(trace.no_metadata_expired());
        // A live source keeps its full time.
        trace.observe_metadata(true);
        assert!(!trace.no_metadata_expired());
        // Hashing local data does not advance the clock towards the limit.
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        trace.observe_local_verification(true);
        for _ in 0..10 {
            trace.last_watch_tick = Instant::now() - Duration::from_secs(2);
            trace.tick(true, false);
        }
        assert!(!trace.no_metadata_expired());
    }

    #[test]
    fn hashing_local_data_does_not_use_up_the_startup_limit() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        trace.observe_local_verification(true);
        for _ in 0..8 {
            trace.last_watch_tick = Instant::now() - Duration::from_secs(2);
            assert_eq!(trace.tick(true, false), None);
        }
        assert_eq!(trace.attempt_active_ms, 0);
        assert!(trace.local_verify_ms() >= 15_000);
        // Once the grace is used up, the clock runs again.
        while trace.local_verify_ms() < stream_ranking::startup::LOCAL_VERIFY_GRACE_MS {
            trace.last_watch_tick = Instant::now() - Duration::from_secs(2);
            trace.tick(true, false);
        }
        trace.observe_local_verification(true);
        trace.last_watch_tick = Instant::now() - Duration::from_secs(2);
        trace.tick(true, false);
        assert!(trace.attempt_active_ms > 0);
        // A new attempt gets its own grace.
        trace.begin_attempt(0.0, None, None, "1080p".into(), "Napisy".into());
        trace.observe_local_verification(true);
        trace.last_watch_tick = Instant::now() - Duration::from_secs(2);
        trace.tick(true, false);
        assert_eq!(trace.attempt_active_ms, 0);
    }

    #[test]
    fn legacy_test_settings_supply_a_source_limit() {
        let mut options = StartupTestSettings {
            run_label: "short-probe".into(), autoplay_movie: None, autoplay_episode: None, discovery_timeout_ms: None, session_ms: Some(8_000), attempt_ms: None,
            engine_missing_ms: Some(4_000), stalled_ms: None, probe_schedule: None,
        };
        let limits = options.limits(StartupMode::Fast.limits()).unwrap();
        assert_eq!(limits.attempt_ms, 8_000);
        assert_eq!(limits.engine_missing_ms, 4_000);
        options.stalled_ms = Some(9_000);
        assert!(options.limits(StartupMode::Fast.limits()).is_none());
    }

    #[test]
    fn app_budget_preserves_the_shared_policy_and_explicit_test_limits_override_it() {
        let mut trace = StartupTrace::new(None, StartupMode::Fast);
        let settings = serde_json::from_str(r#"{"run_label":"app-budget","probe_schedule":"cap-12"}"#).unwrap();
        trace.configure_test_run(settings);
        assert!(trace.is_test_run());
        assert!(trace.uses_shared_fast_policy());
        let settings = serde_json::from_str(r#"{"run_label":"custom-budget","attempt_ms":8000}"#).unwrap();
        trace.configure_test_run(settings);
        assert!(!trace.uses_shared_fast_policy());
        assert_eq!(trace.limits.attempt_ms, 8_000);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupMode {
    #[default]
    Fast,
    Balanced,
    Patient,
    SingleSource,
}

#[derive(Debug, Clone, Copy)]
pub struct StartupLimits {
    pub attempt_ms: u64,
    pub engine_missing_ms: u64,
    pub stalled_ms: u64,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct StartupTestSettings {
    run_label: String,
    autoplay_movie: Option<String>,
    autoplay_episode: Option<String>,
    discovery_timeout_ms: Option<u64>,
    probe_schedule: Option<String>,
    session_ms: Option<u64>,
    attempt_ms: Option<u64>,
    engine_missing_ms: Option<u64>,
    stalled_ms: Option<u64>,
}

impl StartupTestSettings {
    // Unit tests must never read the environment of the developer's shell.
    #[cfg(test)]
    fn load() -> Option<Self> {
        None
    }

    #[cfg(not(test))]
    fn load() -> Option<Self> {
        use std::io::Read;
        let path = std::env::var_os("PAJDFLIX_PLAYBACK_TEST_FILE")?;
        let result = (|| -> anyhow::Result<Self> {
            let mut bytes = Vec::new();
            fs::File::open(path)?.take(4097).read_to_end(&mut bytes)?;
            anyhow::ensure!(bytes.len() <= 4096, "test configuration exceeds 4096 bytes");
            Ok(serde_json::from_slice(&bytes)?)
        })();
        match result {
            Ok(settings) => Some(settings),
            Err(_) => {
                tracing::warn!("invalid PAJDFLIX_PLAYBACK_TEST_FILE; using the selected startup profile");
                None
            }
        }
    }

    fn limits(&self, defaults: StartupLimits) -> Option<StartupLimits> {
        // Older test files can still use session_ms as the source timeout fallback.
        let attempt_ms = self.attempt_ms.or(self.session_ms).unwrap_or(defaults.attempt_ms);
        if !(1_000..=600_000).contains(&attempt_ms) || self.run_label.trim().is_empty()
            || self.run_label.len() > 80 || self.run_label.chars().any(char::is_control)
        {
            return None;
        }
        let resolve = |value: Option<u64>, default: u64| {
            let value = value.unwrap_or(default.min(attempt_ms));
            (1_000..=attempt_ms).contains(&value).then_some(value)
        };
        Some(StartupLimits {
            attempt_ms,
            engine_missing_ms: resolve(self.engine_missing_ms, defaults.engine_missing_ms)?,
            stalled_ms: resolve(self.stalled_ms, defaults.stalled_ms)?,
        })
    }
}

pub fn autoplay_probe_settings(media_id: &str, episode_id: Option<&str>) -> Option<(String, u64)> {
    let digits = media_id.strip_prefix("tt")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let settings = StartupTestSettings::load()?;
    match episode_id {
        Some(episode) => {
            let (season, number) = episode.strip_prefix(media_id)?.strip_prefix(':')?.split_once(':')?;
            if season.parse::<u32>().is_err() || number.parse::<u32>().is_err()
                || settings.autoplay_episode.as_deref() != Some(episode)
            {
                return None;
            }
        }
        None if settings.autoplay_movie.as_deref() == Some(media_id) => {}
        None => return None,
    }
    settings.limits(StartupMode::Fast.limits())?;
    let discovery_timeout_ms = settings.discovery_timeout_ms.unwrap_or(20_000);
    (1_000..=1_800_000).contains(&discovery_timeout_ms)
        .then_some((settings.run_label, discovery_timeout_ms))
}

pub fn test_stream_snapshot_mode(media_id: &str, episode_id: Option<&str>) -> Option<(bool, std::path::PathBuf)> {
    #[cfg(not(test))]
    {
        if std::env::var_os("PAJDFLIX_PLAYBACK_TEST_ROOT").is_some() {
            let path = std::env::var_os("PAJDFLIX_TEST_STREAM_SNAPSHOT")?;
            autoplay_probe_settings(media_id, episode_id)?;
            let capture = std::env::var_os("PAJDFLIX_TEST_CAPTURE_STREAM_SNAPSHOT").is_some();
            return Some((capture, path.into()));
        }
    }
    let _ = (media_id, episode_id);
    None
}

impl StartupMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Szybki (25 s bez postępu)",
            Self::Balanced => "Zrównoważony (45 s)",
            Self::Patient => "Cierpliwy (2 min)",
            Self::SingleSource => "Jedno źródło (5 min)",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        if label == "Szybki (25–45 s)" { return Some(Self::Fast); }
        [Self::Fast, Self::Balanced, Self::Patient, Self::SingleSource]
            .into_iter()
            .find(|mode| mode.label() == label)
    }

    pub fn auto_failover(self) -> bool {
        self != Self::SingleSource
    }

    pub fn limits(self) -> StartupLimits {
        let (attempt_ms, engine_missing_ms, stalled_ms) = match self {
            Self::Fast => (stream_ranking::startup::FAST_ATTEMPT_MS, 13_000, stream_ranking::startup::FAST_STALL_MS),
            Self::Balanced => (45_000, 25_000, 25_000),
            Self::Patient => (120_000, 60_000, 60_000),
            Self::SingleSource => (300_000, 300_000, 300_000),
        };
        StartupLimits { attempt_ms, engine_missing_ms, stalled_ms }
    }
}

#[derive(Debug)]
pub(crate) struct StartupSourceMetrics {
    pub attempt: u32,
    pub release: String,
    pub provider: String,
    pub transport: &'static str,
    pub host: Option<String>,
    pub file_bytes: Option<u64>,
    pub http_bytes: Option<u64>,
    pub peers: Option<u64>,
}

#[derive(Debug)]
pub struct StartupTrace {
    pub session_id: String,
    pub mode: StartupMode,
    pub source_preference: &'static str,
    pub comparison_id: Option<String>,
    pub limits: StartupLimits,
    test_run_label: Option<String>,
    test_limits_overridden: bool,
    pub preview_schedule: stream_ranking::startup::PreviewSchedule,
    started: Instant,
    attempt_started: Instant,
    pub attempt: u32,
    pub(crate) source_metrics: VecDeque<StartupSourceMetrics>,
    pub first_frame: bool,
    first_frame_at: Option<Instant>,
    first_minute_state: Option<&'static str>,
    first_minute_complete: bool,
    video_progress: stream_ranking::playback_policy::StartupVideoProgress,
    polish_path_logged: bool,
    pub watchable: bool,
    pub confirmed: bool,
    pub stable_ms: u64,
    pub resume_seconds: f64,
    pub configuration: Option<String>,
    pub source_id: Option<String>,
    pub quality: String,
    pub version: String,
    last_sample: Instant,
    last_position: f64,
    pub total_active_ms: u64,
    pub attempt_active_ms: u64,
    pub recent_payload_progress: bool,
    first_video_data_ms: Option<u64>,
    first_player_payload_active_ms: Option<u64>,
    last_video_data_ms: Option<u64>,
    observed_zero_bytes: bool,
    observed_video_bytes: bool,
    useful_payload: bool,
    /// The current attempt is a local torrent whose metadata state is watched.
    /// HTTP and debrid attempts never have torrent metadata and are not blamed.
    metadata_watched: bool,
    /// The current attempt's torrent delivered its file list (metadata).
    metadata_seen: bool,
    /// Some source in this session delivered metadata (a probe or an
    /// attempt), so the network was working. Kept across attempts.
    network_metadata_seen: bool,
    /// Active time spent hashing data already on disk, not counted against the
    /// startup limit (up to `LOCAL_VERIFY_GRACE_MS` per attempt).
    local_verify_ms: u64,
    verifying_local_data: bool,
    pub stalled_playback_range: bool,
    pub storage_failure_logged: bool,
    pub source_rejected: bool,
    pub source_skipped: bool,
    pub wait_without_limit: bool,
    pub verified_alternative: bool,
    polish_active_ms: u64,
    pub subtitles_pending: bool,
    last_watch_tick: Instant,
}

impl StartupTrace {
    pub fn new(clicked_at: Option<Instant>, mode: StartupMode) -> Self {
        let now = Instant::now();
        Self {
            session_id: uuid::Uuid::new_v4().to_string(),
            mode,
            source_preference: "automatic",
            comparison_id: None,
            limits: mode.limits(),
            test_run_label: None,
            test_limits_overridden: false,
            preview_schedule: Default::default(),
            started: clicked_at.unwrap_or(now),
            attempt_started: now,
            attempt: 0,
            source_metrics: VecDeque::new(),
            first_frame: false,
            first_frame_at: None,
            first_minute_state: None,
            first_minute_complete: false,
            video_progress: Default::default(),
            polish_path_logged: false,
            watchable: false,
            confirmed: false,
            stable_ms: 0,
            resume_seconds: 0.0,
            configuration: None,
            source_id: None,
            quality: String::new(),
            version: String::new(),
            last_sample: now,
            last_position: 0.0,
            total_active_ms: 0,
            attempt_active_ms: 0,
            recent_payload_progress: false,
            first_video_data_ms: None,
            first_player_payload_active_ms: None,
            last_video_data_ms: None,
            observed_zero_bytes: false,
            observed_video_bytes: false,
            useful_payload: false,
            metadata_watched: false,
            metadata_seen: false,
            network_metadata_seen: false,
            local_verify_ms: 0,
            verifying_local_data: false,
            stalled_playback_range: false,
            storage_failure_logged: false,
            source_rejected: false,
            source_skipped: false,
            wait_without_limit: false,
            verified_alternative: false,
            polish_active_ms: 0,
            subtitles_pending: false,
            last_watch_tick: now,
        }
    }

    pub fn apply_test_settings(&mut self) {
        if let Some(settings) = StartupTestSettings::load() {
            self.configure_test_run(settings);
        }
    }

    fn configure_test_run(&mut self, settings: StartupTestSettings) {
        if let Some(limits) = settings.limits(self.limits) {
            self.limits = limits;
            self.test_limits_overridden = settings.session_ms.is_some() || settings.attempt_ms.is_some()
                || settings.engine_missing_ms.is_some() || settings.stalled_ms.is_some();
            self.test_run_label = Some(settings.run_label);
            self.preview_schedule = settings.probe_schedule.as_deref()
                .and_then(stream_ranking::startup::PreviewSchedule::from_test_label)
                .unwrap_or_default();
        } else {
            tracing::warn!("test startup limits or run label are invalid; using the selected profile");
        }
    }

    pub(crate) fn add_source_metrics(
        &mut self,
        release: &str,
        provider: &str,
        transport: &'static str,
        host: Option<&str>,
    ) {
        const HISTORY_LIMIT: usize = 12;
        if self.source_metrics.len() == HISTORY_LIMIT {
            self.source_metrics.pop_front();
        }
        self.source_metrics.push_back(StartupSourceMetrics {
            attempt: self.attempt,
            release: release.trim().to_owned(),
            provider: provider.trim().to_owned(),
            transport,
            host: host.map(str::to_owned),
            file_bytes: None,
            http_bytes: None,
            peers: None,
        });
    }

    pub(crate) fn observe_source_metrics(
        &mut self,
        file_bytes: Option<u64>,
        http_bytes: Option<u64>,
        peers: Option<u64>,
    ) {
        if self.first_frame {
            return;
        }
        if let Some(source) = self.source_metrics.back_mut() {
            source.file_bytes = file_bytes.or(source.file_bytes);
            source.http_bytes = http_bytes.or(source.http_bytes);
            source.peers = peers.or(source.peers);
        }
    }

    pub fn begin_attempt(
        &mut self,
        resume: f64,
        configuration: Option<String>,
        source_id: Option<String>,
        quality: String,
        version: String,
    ) {
        self.attempt += 1;
        self.attempt_started = Instant::now();
        self.first_frame = false;
        self.first_frame_at = None;
        self.first_minute_state = None;
        self.first_minute_complete = false;
        self.video_progress = Default::default();
        self.polish_path_logged = false;
        self.watchable = false;
        self.confirmed = false;
        self.stable_ms = 0;
        self.resume_seconds = resume;
        self.configuration = configuration;
        self.source_id = source_id;
        self.quality = quality;
        self.version = version;
        self.last_sample = Instant::now();
        self.last_position = resume;
        self.attempt_active_ms = 0;
        self.recent_payload_progress = false;
        self.first_video_data_ms = None;
        self.first_player_payload_active_ms = None;
        self.last_video_data_ms = None;
        self.observed_zero_bytes = false;
        self.observed_video_bytes = false;
        self.useful_payload = false;
        self.metadata_watched = false;
        self.metadata_seen = false;
        self.local_verify_ms = 0;
        self.verifying_local_data = false;
        self.stalled_playback_range = false;
        self.storage_failure_logged = false;
        self.source_rejected = false;
        self.source_skipped = false;
        self.verified_alternative = false;
        self.polish_active_ms = 0;
        self.subtitles_pending = false;
        self.last_watch_tick = Instant::now();
        self.event("attempt_start", json!({"resume_ms":resume * 1000.0}));
    }

    pub fn select_comparison(&mut self, id: String) {
        self.comparison_id = Some(id);
        if self.mode == StartupMode::Fast {
            self.limits.attempt_ms = 45_000;
        }
    }

    pub fn outcome(&self) -> &'static str {
        if self.source_rejected {
            "source_rejected"
        } else if self.watchable {
            "success"
        } else if self.subtitles_pending {
            "video_only"
        } else {
            "cancelled"
        }
    }

    const POLISH_PATH_WAIT_MS: u64 = stream_ranking::startup::POLISH_PATH_WAIT_MS;

    pub fn allows_auto_failover(&self) -> bool {
        !self.wait_without_limit && self.comparison_id.is_none() && self.mode.auto_failover()
    }

    pub fn is_test_run(&self) -> bool {
        self.comparison_id.is_some() || self.test_run_label.is_some()
    }

    pub fn observe_video_data(&mut self, first: Option<Instant>, last: Option<Instant>, bytes: Option<u64>, useful: bool) {
        let elapsed = |at: Instant| at.duration_since(self.attempt_started).as_millis() as u64;
        if let Some(first) = first.filter(|at| *at >= self.attempt_started) {
            self.first_video_data_ms = self.first_video_data_ms.into_iter().chain(Some(elapsed(first))).min();
        }
        if let Some(last) = last.filter(|at| *at >= self.attempt_started) {
            self.last_video_data_ms = self.last_video_data_ms.into_iter().chain(Some(elapsed(last))).max();
        }
        self.observed_zero_bytes |= bytes == Some(0);
        self.observed_video_bytes |= bytes.is_some_and(|bytes| bytes > 0);
        self.useful_payload |= useful;
    }

    /// Records whether the current attempt's torrent has its file list yet.
    pub fn observe_metadata(&mut self, ready: bool) {
        self.metadata_watched = true;
        self.metadata_seen |= ready;
        self.network_metadata_seen |= ready;
    }

    /// A source preview in this session found metadata for some torrent.
    pub fn observe_preview_metadata(&mut self, ready: bool) {
        self.network_metadata_seen |= ready;
    }

    /// While the engine hashes data already on disk, active time is not
    /// charged to the attempt, up to `LOCAL_VERIFY_GRACE_MS`.
    pub fn observe_local_verification(&mut self, verifying: bool) {
        self.verifying_local_data = verifying
            && self.local_verify_ms < stream_ranking::startup::LOCAL_VERIFY_GRACE_MS;
    }

    pub fn local_verify_ms(&self) -> u64 {
        self.local_verify_ms
    }

    /// Shared fast startup: this torrent still has no file list after
    /// `FAST_NO_METADATA_MS` of active time, while another source in this
    /// session proved that metadata lookups work.
    pub fn no_metadata_expired(&self) -> bool {
        self.network_metadata_seen
            && self.metadata_watched
            && !self.metadata_seen
            && !self.first_frame
            && !self.has_seen_video_data()
            && self.attempt_active_ms >= stream_ranking::startup::FAST_NO_METADATA_MS
    }

    pub fn has_seen_video_data(&self) -> bool {
        self.observed_video_bytes || self.first_video_data_ms.is_some() || self.useful_payload
    }

    pub fn observe_player_payload(&mut self, body_bytes: u64) {
        if body_bytes >= stream_ranking::startup::PAYLOAD_PROGRESS_BYTES {
            let since_tick = self.last_watch_tick.elapsed().as_millis().min(2_000) as u64;
            self.first_player_payload_active_ms.get_or_insert(self.attempt_active_ms + since_tick);
        }
    }

    pub fn assess_attempt(&self, reason: &str) -> stream_ranking::startup::AttemptAssessment {
        use stream_ranking::startup::TransferEvidence;
        let evidence = if self.first_frame || self.useful_payload || self.first_player_payload_active_ms.is_some() { TransferEvidence::Payload }
            // No file list means no video data could exist; this is the more
            // specific finding. Only blame the source when another one proved the
            // network works: offline or a blocked tracker must not put every
            // source on cooldown.
            else if self.metadata_watched && !self.metadata_seen && self.network_metadata_seen && !self.has_seen_video_data() { TransferEvidence::NoMetadata }
            else if self.observed_zero_bytes && !self.observed_video_bytes && self.first_video_data_ms.is_none() { TransferEvidence::Empty }
            else { TransferEvidence::Unknown };
        stream_ranking::startup::assess_attempt(reason, evidence)
    }

    pub fn event(&self, name: &str, fields: Value) {
        let fast = self.uses_shared_fast_policy().then(|| stream_ranking::startup::fast_startup(&self.quality));
        let mut record = json!({"schema_version":1, "platform":"windows", "startup_policy_version":stream_ranking::startup::POLICY_VERSION, "app_version":env!("CARGO_PKG_VERSION"),
            "startup_mode":self.mode, "source_preference":self.source_preference,
            "wait_without_limit":self.wait_without_limit,
            "comparison_id":self.comparison_id,
            "test_run_label":self.test_run_label,
            "test_probe_schedule":self.preview_schedule.test_label(),
            "startup_policy_path":if fast.is_some() { "shared_fast" } else { "profile_limits" },
            "startup_limits_ms":{"attempt":(!self.wait_without_limit).then(|| fast.map_or(self.limits.attempt_ms, |profile| profile.no_progress_ms)),
                "with_progress":fast.and_then(|profile| profile.progress_limit_ms),
                "engine_missing":self.limits.engine_missing_ms,"stalled":fast.map_or(self.limits.stalled_ms, |profile| profile.stall_ms),
                "polish_path":Self::POLISH_PATH_WAIT_MS},
            "polish_active_ms":self.polish_active_ms,
            "event":name, "session_id":self.session_id, "attempt":self.attempt,
            "elapsed_ms":self.started.elapsed().as_millis() as u64,
            "attempt_elapsed_ms":self.attempt_started.elapsed().as_millis() as u64,
            "attempt_active_ms":self.attempt_active_ms,
            "first_player_payload_active_ms":self.first_player_payload_active_ms,
            "total_active_ms":self.total_active_ms,
            "utc_ms":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
            "configuration_key":self.configuration, "source_id":self.source_id, "quality":self.quality, "version":self.version});
        if let Some(fields) = fields.as_object() {
            for (key, value) in fields {
                record[key] = value.clone();
            }
        }
        if matches!(name, "attempt_end" | "startup_timeout_waiting_for_late_frame" | "watchable") {
            let reason = fields["reason"].as_str().unwrap_or(if name == "watchable" { "watchable" } else { "video_start_timeout" });
            record["attempt_category"] = json!(self.assess_attempt(reason).category);
            record["first_video_data_ms"] = json!(self.first_video_data_ms);
            record["last_video_data_age_ms"] = json!(self.last_video_data_ms.map(|last| (self.attempt_started.elapsed().as_millis() as u64).saturating_sub(last)));
        }
        enqueue(record);
    }

    pub fn record_first_frame(&mut self, fields: Value) {
        self.first_frame = true;
        self.first_frame_at = Some(Instant::now());
        self.event("first_frame", fields);
    }

    pub fn observe_first_minute(&mut self, active: bool, buffering: bool) {
        let Some(start) = self.first_frame_at else { return; };
        if self.first_minute_complete { return; }
        let elapsed = start.elapsed().as_millis() as u64;
        let state = if !active { "interrupted" } else if buffering { "buffering" } else { "playing" };
        self.first_minute_complete = elapsed >= 60_000;
        if self.first_minute_state != Some(state) || self.first_minute_complete {
            self.first_minute_state = Some(state);
            self.event("first_minute_state", json!({"state":state,"since_frame_ms":elapsed}));
        }
    }

    pub fn observe(&mut self, position: f64, progressing: bool, polish_ready: bool) -> bool {
        if self.source_rejected {
            return false;
        }
        let now = Instant::now();
        let delta = now.duration_since(self.last_sample).as_millis().min(2000) as u64;
        let advanced = position - self.last_position;
        self.last_sample = now;
        self.last_position = position;
        if self.is_test_run() && self.first_frame
            && self.video_progress.observe(progressing, advanced)
        {
            self.event("video_progress_confirmed", json!({
                "played_ms": self.video_progress.played_ms(),
                "position_ms": position * 1000.0,
            }));
        }
        if polish_ready && !self.polish_path_logged {
            self.polish_path_logged = true;
            self.event("polish_path_ready", json!({}));
        }
        if !self.watchable
            && self.first_frame
            && progressing
            && (polish_ready || self.version.is_empty())
            && position >= self.resume_seconds - 2.5
        {
            self.watchable = true;
            self.event("watchable", json!({"position_ms":position * 1000.0, "polish_ready":polish_ready,
                "polish_required":!self.version.is_empty(), "active_preparation_ms":self.total_active_ms}));
        }
        if self.watchable && progressing && polish_ready && advanced > 0.0 && advanced <= 4.0 {
            self.stable_ms += delta;
        } else if !self.confirmed {
            self.stable_ms = 0;
        }
        if !self.confirmed && self.stable_ms >= 30_000 {
            self.confirmed = true;
            self.event("stable_playback", json!({"stable_ms":self.stable_ms}));
            return true;
        }
        false
    }

    pub fn tick(&mut self, active: bool, video_ready: bool) -> Option<&'static str> {
        let now = Instant::now();
        let delta = now
            .duration_since(self.last_watch_tick)
            .as_millis()
            .min(2000) as u64;
        self.last_watch_tick = now;
        if !active || self.watchable || self.subtitles_pending {
            return None;
        }
        if self.verifying_local_data && !video_ready {
            self.local_verify_ms += delta;
            self.total_active_ms += delta;
            return None;
        }
        if video_ready {
            self.polish_active_ms += delta;
            if !self.polish_path_logged && self.polish_active_ms >= Self::POLISH_PATH_WAIT_MS {
                match self.version.as_str() {
                    "Napisy" => {
                        self.subtitles_pending = true;
                        return Some("subtitles_pending");
                    }
                    "Lektor" | "Dubbing" => return Some("polish_audio_timeout"),
                    _ => {}
                }
            }
            return None;
        }
        self.total_active_ms += delta;
        self.attempt_active_ms += delta;
        if self.wait_without_limit {
            return None;
        }
        if self.uses_shared_fast_policy() {
            return stream_ranking::startup::fast_startup(&self.quality).decision_with_payload(
                self.attempt_active_ms, self.recent_payload_progress, self.stalled_playback_range,
                self.verified_alternative, self.first_player_payload_active_ms,
            );
        }
        if stream_ranking::startup::video_start_expired(
            self.attempt_active_ms,
            self.limits.attempt_ms,
            false,
            self.recent_payload_progress,
        ) {
            return Some("video_start_timeout");
        }
        None
    }

    pub fn uses_shared_fast_policy(&self) -> bool {
        !self.wait_without_limit && self.mode == StartupMode::Fast
            && self.comparison_id.is_none() && !self.test_limits_overridden
    }
}
