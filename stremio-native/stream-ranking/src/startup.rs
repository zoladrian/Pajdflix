use std::{collections::VecDeque, time::{Duration, Instant}};

pub const POLICY_VERSION: u32 = 30;
pub const ADAPTIVE_PREVIEW_LIMIT: usize = 20;
pub const ADAPTIVE_PREVIEW_WINDOW_MS: u64 = 6_500;
pub const ADAPTIVE_PREVIEW_PROBE_MS: u64 = 4_000;
pub const ADAPTIVE_PREVIEW_READ_MS: u64 = 2_500;
pub const RESERVE_PREVIEW_READ_MS: u64 = 6_000;
pub const RESERVE_PREVIEW_METADATA_MS: u64 = 8_000;
pub const LIVE_HANDOFF_CONFIRMATION_MS: u64 = 2_500;
pub const CONFIRMED_HANDOFF_EARLIEST_MS: u64 = 1_500;
pub const CONFIRMED_HANDOFF_ROUNDS: u32 = 2;
pub const RESCUE_PREVIEW_AFTER_MS: u64 = 8_000;
pub const RESCUE_PREVIEW_LIMIT: usize = 12;

pub fn should_rescue_startup(elapsed_ms: u64, metadata_ready: bool, payload_seen: bool) -> bool {
    elapsed_ms >= RESCUE_PREVIEW_AFTER_MS && !metadata_ready && !payload_seen
}

pub fn adaptive_preview_width(elapsed_ms: u64) -> usize {
    match elapsed_ms {
        0..=749 => 9,
        750..=1_499 => 12,
        _ => ADAPTIVE_PREVIEW_LIMIT,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewSchedule {
    #[default]
    Current,
    Rescue,
    FixedThree,
    ThreeToSix,
    SixToNine,
    NineToTwelve,
    CapNine,
    CapTwelve,
    CapTwelveReserveRead,
    CapTwelveHandoffFiveSeconds,
    CapTwelveMetadataEightSeconds,
    SingleReadBackup,
    SingleReadBackupHandoffFiveSeconds,
    CapTwenty,
}

impl PreviewSchedule {
    pub fn from_test_label(label: &str) -> Option<Self> {
        Some(match label {
            "1+3" => Self::FixedThree,
            "3+6" => Self::ThreeToSix,
            "6+9" => Self::SixToNine,
            "9+12" => Self::NineToTwelve,
            "cap-9" => Self::CapNine,
            "cap-12" => Self::CapTwelve,
            "cap-12-reserve-read" => Self::CapTwelveReserveRead,
            "cap-12-handoff-5s" => Self::CapTwelveHandoffFiveSeconds,
            "cap-12-metadata-8s" => Self::CapTwelveMetadataEightSeconds,
            "single-read-backup" => Self::SingleReadBackup,
            "single-read-backup-handoff-5s" => Self::SingleReadBackupHandoffFiveSeconds,
            "cap-20" => Self::CapTwenty,
            _ => return None,
        })
    }

    pub fn test_label(self) -> Option<&'static str> {
        match self {
            Self::Current | Self::Rescue => None,
            Self::FixedThree => Some("1+3"),
            Self::ThreeToSix => Some("3+6"),
            Self::SixToNine => Some("6+9"),
            Self::NineToTwelve => Some("9+12"),
            Self::CapNine => Some("cap-9"),
            Self::CapTwelve => Some("cap-12"),
            Self::CapTwelveReserveRead => Some("cap-12-reserve-read"),
            Self::CapTwelveHandoffFiveSeconds => Some("cap-12-handoff-5s"),
            Self::CapTwelveMetadataEightSeconds => Some("cap-12-metadata-8s"),
            Self::SingleReadBackup => Some("single-read-backup"),
            Self::SingleReadBackupHandoffFiveSeconds => Some("single-read-backup-handoff-5s"),
            Self::CapTwenty => Some("cap-20"),
        }
    }

    pub fn width(self, elapsed_ms: u64) -> usize {
        let (initial, maximum) = match self {
            Self::Current => return adaptive_preview_width(elapsed_ms),
            Self::Rescue => (6, RESCUE_PREVIEW_LIMIT),
            Self::FixedThree => (3, 3),
            Self::SingleReadBackup | Self::SingleReadBackupHandoffFiveSeconds => (1, 1),
            Self::ThreeToSix => (3, 6),
            Self::SixToNine => (6, 9),
            Self::NineToTwelve => (9, 12),
            Self::CapNine => return adaptive_preview_width(elapsed_ms).min(9),
            Self::CapTwelve | Self::CapTwelveReserveRead | Self::CapTwelveHandoffFiveSeconds
                | Self::CapTwelveMetadataEightSeconds => {
                return adaptive_preview_width(elapsed_ms).min(12);
            }
            Self::CapTwenty => return adaptive_preview_width(elapsed_ms).min(20),
        };
        if elapsed_ms >= 1_500 { maximum } else { initial }
    }

    pub fn live_handoff_confirmation_ms(self) -> u64 {
        match self {
            Self::CapTwelveHandoffFiveSeconds | Self::SingleReadBackupHandoffFiveSeconds => 5_000,
            _ => LIVE_HANDOFF_CONFIRMATION_MS,
        }
    }
}
pub const FAST_ATTEMPT_MS: u64 = 25_000;
pub const FAST_PROGRESS_LIMIT_MS: u64 = 45_000;
pub const FAST_STALL_MS: u64 = 12_000;
pub const FAST_EARLY_SWITCH_MS: u64 = 15_000;
pub const PREVIEW_MAX_AGE_MS: u64 = 20_000;
pub const HANDOFF_PREVIEW_MAX_AGE_MS: u64 = 40_000;
pub const PREVIEW_PROGRESS_WINDOW_MS: u64 = 1_500;
/// Napisy/Lektor gate after first frame: keep picture running, finish polish in background.
pub const POLISH_PATH_WAIT_MS: u64 = 3_000;
pub const PAYLOAD_PROGRESS_BYTES: u64 = 64 * 1024;
/// Torrent transfer rate at which recent growth of the selected file counts as
/// startup progress even before the player reads it (about 2 Mbit/s).
pub const FAST_FILE_PROGRESS_BPS: f64 = 256.0 * 1024.0;
pub const FIRST_FRAME_AFTER_PAYLOAD_MS: u64 = 8_000;
pub const PREVIEW_RETRY_AFTER_MS: u64 = 30_000;
pub const BUFFER_PROGRESS_MS: u64 = 500;
/// Shared fast startup: a torrent that has not delivered its file list
/// (metadata) after this much active time is replaced. In the logged history
/// 98% of metadata lookups that ever succeeded did so within 8 s.
pub const FAST_NO_METADATA_MS: u64 = 10_000;
/// Hashing data already on disk (`initialization_checked_bytes`) is local work,
/// not a slow swarm. Up to this much of it per attempt is not counted against
/// the startup limit. Hashing a 2 GB file takes seconds on an SSD and about
/// 20 s on a hard disk. On 2027-01-01 a torrent reported "initializing" for
/// 70 s without hashing anything and froze the clock for the full 60 s it
/// used to get, until the player itself gave up.
pub const LOCAL_VERIFY_GRACE_MS: u64 = 20_000;
/// A preview that found metadata stays a useful ordering hint this long, after
/// its 20 s freshness for promotion guarantees has passed.
pub const PREVIEW_METADATA_HINT_MS: u64 = 300_000;
/// How long a source that never delivered metadata, while other sources did,
/// is ranked behind the rest for the same title and settings.
pub const NO_METADATA_COOLDOWN_MINUTES: u64 = 360;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TransferEvidence {
    #[default]
    Unknown,
    Empty,
    Payload,
    /// The torrent never delivered its file list during the attempt, while
    /// other sources in the same session did (so the network was working).
    NoMetadata,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttemptAssessment {
    pub category: &'static str,
    pub penalty: u8,
    pub cooldown_ms: u64,
}

/// Sources replaced early because their file list did not arrive get one more,
/// full-length try once every other candidate has been attempted: dropped to
/// the end of the queue, never removed.
#[derive(Debug, Default)]
pub struct EarlyCuts {
    pending: Vec<String>,
    requeued: std::collections::HashSet<String>,
}

impl EarlyCuts {
    /// A source already given its second, full try is not cut early again.
    pub fn allows_cut(&self, key: &str) -> bool {
        !self.requeued.contains(key)
    }

    pub fn record(&mut self, key: String) {
        if self.allows_cut(&key) && !self.pending.contains(&key) {
            self.pending.push(key);
        }
    }

    /// Called when no untried candidate is left; returns the keys to try again.
    pub fn requeue(&mut self) -> Vec<String> {
        let keys = std::mem::take(&mut self.pending);
        self.requeued.extend(keys.iter().cloned());
        keys
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Ordering hint from a recent source preview: sources whose file list was
/// found go first, unprobed ones next, and probed ones without it last. A
/// short probe is not proof that a source is dead, so it is only moved back.
pub fn preview_hint_tier(found_metadata: Option<bool>) -> u8 {
    match found_metadata {
        Some(true) => 0,
        None => 1,
        Some(false) => 2,
    }
}

/// Stable-sorts only the items selected by `member`, keeping every other item
/// (other quality, cooling bucket or the chosen first source) in its place.
pub fn reorder_members<T: Clone>(items: &mut [T], member: impl Fn(&T) -> bool, key: impl Fn(&T) -> u8) {
    let slots: Vec<usize> = (0..items.len()).filter(|&index| member(&items[index])).collect();
    let mut chosen: Vec<T> = slots.iter().map(|&index| items[index].clone()).collect();
    chosen.sort_by_key(|item| key(item));
    for (slot, item) in slots.into_iter().zip(chosen) {
        items[slot] = item;
    }
}

pub fn assess_attempt(reason: &str, evidence: TransferEvidence) -> AttemptAssessment {
    let (category, penalty, minutes) = match reason {
        "user_rejected_source" => ("user_rejected", 0, 0),
        "user_skip" => ("user_skipped", 0, 0),
        "storage_full" | "offline" | "engine_prepare_error" | "blad_metadanych_lub_sieci" => ("environment", 0, 0),
        "cancelled" | "closed" | "startup_budget_exhausted" | "subtitles_timeout" | "subtitle_error"
        | "polish_path_timeout" | "polish_audio_timeout" | "replaced" | "ranking" | "koniec_obserwacji" => ("neutral", 0, 0),
        "probki_dostepne" | "success" | "watchable" => ("ready", 0, 0),
        "video_start_timeout" | "no_download_progress" | "torrent_engine_timeout"
        | "faster_measured_source" | "confirmed_source_handoff" | "midplay_stall"
        | "brak_metadanych_gotowa_alternatywa" | "brak_danych_z_zakresu" => match evidence {
            TransferEvidence::Payload => ("payload_observed", 1, 5),
            TransferEvidence::Empty => ("no_video_data", 2, 30),
            TransferEvidence::Unknown => ("unmeasured", 0, 0),
            TransferEvidence::NoMetadata => ("no_metadata", 2, NO_METADATA_COOLDOWN_MINUTES),
        },
        _ => ("source_error", 2, 30),
    };
    AttemptAssessment { category, penalty, cooldown_ms: minutes * 60_000 }
}

#[derive(Clone, Copy)]
pub struct FastStartup {
    pub no_progress_ms: u64,
    pub stall_ms: u64,
    pub early_switch_ms: u64,
    pub progress_limit_ms: Option<u64>,
    pub confirm_at_zero_payload: bool,
}

pub fn fast_startup(quality: &str) -> FastStartup {
    let (no_progress_ms, stall_ms, early_switch_ms, progress_limit_ms) = match quality {
        "4K" | "2160p" | "8K" | "4320p" => (45_000, 24_000, 30_000, Some(90_000)),
        "1080p" | "1440p" => (35_000, 18_000, 22_000, Some(60_000)),
        _ => (FAST_ATTEMPT_MS, FAST_STALL_MS, FAST_EARLY_SWITCH_MS, None),
    };
    FastStartup { no_progress_ms, stall_ms, early_switch_ms, progress_limit_ms,
        confirm_at_zero_payload: quality == "1080p" }
}

/// Keep only the newest reads needed to prove useful progress within a rolling window.
#[derive(Default)]
pub struct PayloadProgress {
    chunks: VecDeque<(Instant, u64)>,
    bytes: u64,
    continuous_since: Option<Instant>,
}

impl PayloadProgress {
    pub fn record(&mut self, now: Instant, bytes: u64) {
        let bytes = bytes.min(PAYLOAD_PROGRESS_BYTES);
        if bytes == 0 {
            return;
        }
        if self.chunks.back().is_none_or(|&(last, _)| {
            now.saturating_duration_since(last) >= Duration::from_millis(PREVIEW_PROGRESS_WINDOW_MS)
        }) {
            self.continuous_since = Some(now);
        }
        self.chunks.push_back((now, bytes));
        self.bytes += bytes;
        while let Some(&(_, oldest)) = self.chunks.front() {
            if self.bytes - oldest < PAYLOAD_PROGRESS_BYTES {
                break;
            }
            self.chunks.pop_front();
            self.bytes -= oldest;
        }
    }

    pub fn age_of_progress_ms(&self, now: Instant, window_ms: u64) -> Option<u64> {
        let window = Duration::from_millis(window_ms);
        let mut bytes = 0;
        for &(time, chunk) in self.chunks.iter().rev() {
            if now.saturating_duration_since(time) >= window {
                break;
            }
            bytes += chunk;
            if bytes >= PAYLOAD_PROGRESS_BYTES {
                return self.chunks.back().map(|(last, _)|
                    now.saturating_duration_since(*last).as_millis() as u64
                );
            }
        }
        None
    }

    pub fn has_sustained_progress(&self, now: Instant, blocked_ms: Option<u64>) -> bool {
        let window = PREVIEW_PROGRESS_WINDOW_MS;
        self.continuous_since.zip(self.age_of_progress_ms(now, window)).is_some_and(|(since, last_age)| {
            let run_age = now.saturating_duration_since(since).as_millis() as u64;
            run_age.saturating_sub(last_age) >= 1_000 && blocked_ms.is_none_or(|blocked| blocked < window)
        })
    }
}

pub fn should_switch_before_metadata(
    elapsed_ms: u64,
    threshold_ms: u64,
    metadata_ready: bool,
    verified_alternative: bool,
) -> bool {
    elapsed_ms >= threshold_ms && !metadata_ready && verified_alternative
}

pub fn primary_blocks_handoff(confirm_at_zero_payload: bool, metadata_ready: bool, payload_seen: bool) -> bool {
    payload_seen || (metadata_ready && !confirm_at_zero_payload)
}

pub fn stalled_range_allows_handoff(range_flags: i32, buffered_ms: u64) -> bool {
    // An overlapping request can deliver data while the player is still blocked on another range.
    range_flags & 2 != 0 && buffered_ms == 0
}

#[test]
fn stalled_startup_can_confirm_a_backup_even_if_another_range_is_active() {
    assert!(stalled_range_allows_handoff(2, 0));
    assert!(stalled_range_allows_handoff(3, 0));
    assert!(!stalled_range_allows_handoff(2, 1));
    assert!(!stalled_range_allows_handoff(3, 1));
    assert!(!stalled_range_allows_handoff(1, 0));
    assert!(!stalled_range_allows_handoff(0, 0));
}

/// Fresh evidence is preferred. A recently expired probe can only trigger a live confirmation.
pub fn preview_needs_refresh(age_ms: u64) -> Option<bool> {
    (age_ms < HANDOFF_PREVIEW_MAX_AGE_MS).then_some(age_ms >= PREVIEW_MAX_AGE_MS)
}

pub fn fast_start_reason(
    elapsed_ms: u64,
    recent_playback_progress: bool,
    stalled_range: bool,
    verified_alternative: bool,
) -> Option<&'static str> {
    fast_startup("").decision(elapsed_ms, recent_playback_progress, stalled_range, verified_alternative)
}

impl FastStartup {
    pub fn decision(
        self, elapsed_ms: u64, recent_playback_progress: bool, stalled_range: bool,
        verified_alternative: bool,
    ) -> Option<&'static str> {
        self.decision_with_payload(elapsed_ms, recent_playback_progress, stalled_range, verified_alternative, None)
    }

    pub fn decision_with_payload(
        self, elapsed_ms: u64, recent_playback_progress: bool, stalled_range: bool,
        verified_alternative: bool, first_payload_ms: Option<u64>,
    ) -> Option<&'static str> {
        let hard_limit = self.progress_limit_ms.unwrap_or(self.no_progress_ms + FIRST_FRAME_AFTER_PAYLOAD_MS);
        let payload_deadline = first_payload_ms.filter(|&first| first <= elapsed_ms)
            .map(|first| first.saturating_add(FIRST_FRAME_AFTER_PAYLOAD_MS).min(hard_limit));
        let limit = if recent_playback_progress { self.progress_limit_ms } else {
            Some(self.no_progress_ms.max(payload_deadline.unwrap_or(0)))
        };
        if limit.is_some_and(|limit| elapsed_ms >= limit) {
            Some("video_start_timeout")
        } else if elapsed_ms >= self.early_switch_ms && stalled_range && verified_alternative
            && (!recent_playback_progress || (self.progress_limit_ms.is_none() && elapsed_ms >= self.no_progress_ms))
        {
            Some("no_download_progress")
        } else {
            None
        }
    }
}

#[test]
fn late_player_payload_gets_one_bounded_first_frame_window() {
    let hd = fast_startup("1080p");
    // Sherlock pilot: the player got its first payload at 33.214 s active.
    let first = Some(33_214);
    assert_eq!(hd.decision_with_payload(35_217, false, false, false, first), None);
    assert_eq!(hd.decision_with_payload(41_213, false, false, false, first), None);
    assert_eq!(hd.decision_with_payload(41_214, false, false, false, first), Some("video_start_timeout"));
    assert_eq!(hd.decision_with_payload(35_000, false, false, false, None), Some("video_start_timeout"));
    assert_eq!(hd.decision_with_payload(35_000, false, false, false, Some(1_000)), Some("video_start_timeout"));
    assert_eq!(hd.decision_with_payload(60_000, true, false, false, Some(59_000)), Some("video_start_timeout"));
    assert_eq!(hd.decision_with_payload(60_000, false, false, false, Some(59_000)), Some("video_start_timeout"));
    assert_eq!(hd.decision_with_payload(35_217, false, true, true, first), Some("no_download_progress"));
}

pub fn video_start_expired(
    elapsed_ms: u64,
    attempt_limit_ms: u64,
    extend_fast_attempt: bool,
    recent_payload_progress: bool,
) -> bool {
    let limit_ms = if extend_fast_attempt && recent_payload_progress {
        FAST_PROGRESS_LIMIT_MS
    } else {
        attempt_limit_ms
    };
    elapsed_ms >= limit_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_wave_expands_at_the_tested_boundaries() {
        assert_eq!([0, 749, 750, 1499, 1500, 4000].map(adaptive_preview_width), [9, 9, 12, 12, 20, 20]);
    }

    #[test]
    fn rescue_opens_only_for_a_cold_start_and_has_a_bounded_wave() {
        assert!(!should_rescue_startup(7_999, false, false));
        assert!(should_rescue_startup(8_000, false, false));
        assert!(!should_rescue_startup(8_000, true, false));
        assert!(!should_rescue_startup(8_000, false, true));
        assert_eq!([0, 1499, 1500].map(|ms| PreviewSchedule::Rescue.width(ms)), [6, 6, 12]);
    }

    #[test]
    fn playback_experiment_uses_the_same_expansion_point_for_each_arm() {
        for (label, initial, maximum) in [("1+3", 3, 3), ("3+6", 3, 6), ("6+9", 6, 9), ("9+12", 9, 12)] {
            let schedule = PreviewSchedule::from_test_label(label).unwrap();
            assert_eq!(schedule.test_label(), Some(label));
            assert_eq!([0, 1499, 1500].map(|ms| schedule.width(ms)), [initial, initial, maximum]);
        }
        assert_eq!(PreviewSchedule::from_test_label("invalid"), None);
        assert_eq!(PreviewSchedule::Current.width(1500), ADAPTIVE_PREVIEW_LIMIT);
    }

    #[test]
    fn probe_caps_only_limit_the_current_schedule() {
        for (label, cap) in [("cap-9", 9), ("cap-12", 12), ("cap-12-metadata-8s", 12), ("cap-20", 20)] {
            let schedule = PreviewSchedule::from_test_label(label).unwrap();
            assert_eq!(schedule.test_label(), Some(label));
            for ms in [0, 749, 750, 1499, 1500, 6500] {
                assert_eq!(schedule.width(ms), adaptive_preview_width(ms).min(cap));
            }
        }
    }

    #[test]
    fn single_backup_handoff_experiment_only_changes_the_confirmation_budget() {
        let baseline = PreviewSchedule::from_test_label("single-read-backup").unwrap();
        let candidate = PreviewSchedule::from_test_label("single-read-backup-handoff-5s").unwrap();
        assert_eq!(candidate.test_label(), Some("single-read-backup-handoff-5s"));
        for elapsed in [0, 750, 1_500, ADAPTIVE_PREVIEW_WINDOW_MS] {
            assert_eq!(baseline.width(elapsed), 1);
            assert_eq!(candidate.width(elapsed), baseline.width(elapsed));
        }
        assert_eq!(baseline.live_handoff_confirmation_ms(), 2_500);
        assert_eq!(candidate.live_handoff_confirmation_ms(), 5_000);
    }

    #[test]
    fn longer_handoff_changes_the_confirmation_budget_without_changing_probe_width() {
        let candidate = PreviewSchedule::from_test_label("cap-12-handoff-5s").unwrap();
        assert_eq!(candidate.test_label(), Some("cap-12-handoff-5s"));
        for ms in [0, 749, 750, 1499, 1500, 6500] {
            assert_eq!(candidate.width(ms), PreviewSchedule::CapTwelve.width(ms));
        }
        assert_eq!(candidate.live_handoff_confirmation_ms(), 5_000);
        assert_eq!(PreviewSchedule::CapTwelve.live_handoff_confirmation_ms(), 2_500);
        assert_eq!(PreviewSchedule::Current.live_handoff_confirmation_ms(), 2_500);
    }

    #[test]
    fn handoff_uses_expired_evidence_only_inside_the_refresh_window() {
        assert_eq!(preview_needs_refresh(19_999), Some(false));
        assert_eq!(preview_needs_refresh(20_000), Some(true));
        assert_eq!(preview_needs_refresh(30_000), Some(true));
        assert_eq!(preview_needs_refresh(40_000), None);
    }

    #[test]
    fn only_1080p_can_confirm_with_metadata_at_zero_bytes() {
        let profile = fast_startup("1080p");
        assert_eq!((profile.early_switch_ms, profile.no_progress_ms), (22_000, 35_000));
        assert!(!primary_blocks_handoff(profile.confirm_at_zero_payload, true, false));
        assert!(primary_blocks_handoff(profile.confirm_at_zero_payload, true, true));
        assert!(primary_blocks_handoff(fast_startup("4K").confirm_at_zero_payload, true, false));
        assert!(primary_blocks_handoff(fast_startup("1440p").confirm_at_zero_payload, true, false));
    }

    #[test]
    fn sustained_payload_requires_time_and_recovers_from_a_blocked_range() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut progress = PayloadProgress::default();
        progress.record(at(0), PAYLOAD_PROGRESS_BYTES);
        assert!(!progress.has_sustained_progress(at(0), None));
        progress.record(at(1_000), PAYLOAD_PROGRESS_BYTES);
        assert!(progress.has_sustained_progress(at(1_000), None));
        assert!(!progress.has_sustained_progress(at(1_000), Some(1_500)));
        assert!(!progress.has_sustained_progress(at(2_500), None));
        progress.record(at(2_500), PAYLOAD_PROGRESS_BYTES);
        assert!(!progress.has_sustained_progress(at(2_500), None));
    }

    #[test]
    fn an_unmeasured_failure_does_not_compete_with_a_measured_empty_trial() {
        let unknown = assess_attempt("video_start_timeout", TransferEvidence::Unknown);
        let empty = assess_attempt("video_start_timeout", TransferEvidence::Empty);
        let payload = assess_attempt("video_start_timeout", TransferEvidence::Payload);
        assert_eq!((unknown.category, empty.category, payload.category), ("unmeasured", "no_video_data", "payload_observed"));
        assert_eq!((unknown.penalty, payload.penalty, empty.penalty), (0, 1, 2));
        assert_eq!((unknown.cooldown_ms, payload.cooldown_ms, empty.cooldown_ms), (0, 300_000, 1_800_000));
        for reason in ["user_skip", "user_rejected_source", "storage_full", "offline"] {
            assert_eq!(assess_attempt(reason, TransferEvidence::Empty).penalty, 0, "{reason}");
        }
    }

    #[test]
    fn a_source_without_metadata_is_ranked_behind_for_hours() {
        for reason in ["video_start_timeout", "torrent_engine_timeout", "no_download_progress"] {
            let dead = assess_attempt(reason, TransferEvidence::NoMetadata);
            assert_eq!(dead.category, "no_metadata", "{reason}");
            assert_eq!(dead.penalty, 2, "{reason}");
            assert_eq!(dead.cooldown_ms, NO_METADATA_COOLDOWN_MINUTES * 60_000, "{reason}");
            assert!(dead.cooldown_ms > assess_attempt(reason, TransferEvidence::Empty).cooldown_ms);
        }
        // User actions and environment problems never count against a source.
        for reason in ["user_skip", "user_rejected_source", "storage_full", "offline", "closed"] {
            assert_eq!(assess_attempt(reason, TransferEvidence::NoMetadata).cooldown_ms, 0, "{reason}");
        }
    }

    #[test]
    fn preview_hints_reorder_only_peer_sources() {
        // a = head (chosen), b/d/e = peers, c = other bucket.
        let mut ids = vec!["a", "b", "c", "d", "e"];
        let found = |id: &&str| match *id { "b" => Some(false), "e" => Some(true), _ => None };
        reorder_members(&mut ids, |id| matches!(*id, "b" | "d" | "e"), |id| preview_hint_tier(found(id)));
        assert_eq!(ids, ["a", "e", "c", "d", "b"]);
        // Equal tiers keep their ranked order.
        let mut same = vec![1, 2, 3, 4];
        reorder_members(&mut same, |_| true, |_| 1);
        assert_eq!(same, [1, 2, 3, 4]);
        let mut empty: Vec<u8> = Vec::new();
        reorder_members(&mut empty, |_| true, |_| 0);
        assert!(empty.is_empty());
    }

    #[test]
    fn early_cut_sources_return_once_at_the_end() {
        let mut cuts = EarlyCuts::default();
        assert!(cuts.allows_cut("a"));
        cuts.record("a".into());
        cuts.record("b".into());
        cuts.record("a".into());
        assert_eq!(cuts.requeue(), ["a", "b"]);
        // Second try runs the full time and is not requeued again.
        assert!(!cuts.allows_cut("a"));
        cuts.record("a".into());
        assert!(cuts.requeue().is_empty());
        // A new playback starts fresh.
        cuts.clear();
        assert!(cuts.allows_cut("a"));
    }

    #[test]
    fn no_metadata_limit_matches_logged_metadata_latency() {
        // 98% of successful lookups finished within 8 s; keep a margin above that,
        // and stay well below the 35 s 1080p attempt limit it replaces.
        assert!(FAST_NO_METADATA_MS >= 8_000);
        assert!(FAST_NO_METADATA_MS < fast_startup("1080p").no_progress_ms);
        assert!(PREVIEW_METADATA_HINT_MS > PREVIEW_MAX_AGE_MS);
    }

    #[test]
    fn high_resolution_waits_for_late_useful_reads_with_a_per_source_limit() {
        for (quality, idle, limit) in [("1080p", 35_000, 60_000), ("4K", 45_000, 90_000)] {
            let profile = fast_startup(quality);
            assert_eq!(profile.decision(idle - 1, false, true, false), None);
            assert_eq!(profile.decision(idle, false, false, false), Some("video_start_timeout"));
            assert_eq!(profile.decision(idle, true, true, true), None);
            assert_eq!(profile.decision(limit - 1, true, true, true), None);
            assert_eq!(profile.decision(limit, true, true, true), Some("video_start_timeout"));
            assert_eq!(profile.decision(profile.early_switch_ms, false, true, true), Some("no_download_progress"));
        }
    }

    #[test]
    fn startup_distinguishes_trickle_from_a_recent_useful_transfer() {
        let start = Instant::now();
        let mut progress = PayloadProgress::default();
        for seconds in (0..=99).step_by(11) {
            let now = start + Duration::from_secs(seconds);
            progress.record(now, 1);
            let recent = progress.age_of_progress_ms(now, FAST_STALL_MS).is_some();
            assert_eq!(
                fast_start_reason(seconds * 1_000, recent, false, false),
                (seconds >= 25).then_some("video_start_timeout"),
            );
        }

        let mut progress = PayloadProgress::default();
        for seconds in (35..=60).step_by(5) {
            let now = start + Duration::from_secs(seconds);
            progress.record(now, PAYLOAD_PROGRESS_BYTES / 2);
            if seconds >= 40 {
                assert!(progress.age_of_progress_ms(now, FAST_STALL_MS).is_some());
                assert_eq!(fast_start_reason(seconds * 1_000, true, false, false), None);
            }
        }
        assert_eq!(progress.age_of_progress_ms(start + Duration::from_secs(67), FAST_STALL_MS), None);
    }

    #[test]
    fn metadata_timeout_requires_a_verified_alternative() {
        assert!(!should_switch_before_metadata(14_999, 15_000, false, true));
        assert!(!should_switch_before_metadata(15_000, 15_000, true, true));
        assert!(!should_switch_before_metadata(15_000, 15_000, false, false));
        assert!(should_switch_before_metadata(15_000, 15_000, false, true));
    }

    #[test]
    fn early_switch_needs_both_a_stall_and_a_payload_verified_alternative() {
        assert_eq!(fast_start_reason(14_999, false, true, true), None);
        assert_eq!(fast_start_reason(15_000, false, true, true), Some("no_download_progress"));
        assert_eq!(fast_start_reason(15_000, false, true, false), None);
        assert_eq!(fast_start_reason(15_000, false, false, true), None);
        assert_eq!(fast_start_reason(15_000, true, true, true), None);
        assert_eq!(fast_start_reason(25_000, true, true, false), None);
        assert_eq!(fast_start_reason(25_000, true, true, true), Some("no_download_progress"));
        assert_eq!(fast_start_reason(44_999, true, false, false), None);
        assert_eq!(fast_start_reason(45_000, true, false, false), None);
        assert_eq!(fast_start_reason(90_000, true, false, true), None);
        assert_eq!(fast_start_reason(90_000, false, false, false), Some("video_start_timeout"));
    }

    #[test]
    fn fast_attempt_uses_recent_progress_and_respects_the_hard_limit() {
        assert!(video_start_expired(25_000, FAST_ATTEMPT_MS, true, false));
        assert!(!video_start_expired(30_000, FAST_ATTEMPT_MS, true, true));
        assert!(video_start_expired(45_000, FAST_ATTEMPT_MS, true, true));
        assert!(video_start_expired(8_000, 8_000, false, true));
    }
}
