use crate::backend::librqbit::{LibrqbitBackend, SourcePreview};
use futures::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}};
use tokio::{sync::oneshot, time::Instant as TokioInstant};
use stream_ranking::startup::{
    ADAPTIVE_PREVIEW_LIMIT, ADAPTIVE_PREVIEW_PROBE_MS, ADAPTIVE_PREVIEW_READ_MS,
    ADAPTIVE_PREVIEW_WINDOW_MS, PreviewSchedule, RESERVE_PREVIEW_METADATA_MS, RESERVE_PREVIEW_READ_MS,
};

pub const PARALLEL_LIMIT: usize = 3;
pub const WAVE_LIMIT: usize = PARALLEL_LIMIT + 1;
pub const HANDOFF_LIMIT: usize = 2;
pub const HANDOFF_TIMEOUT_MS: u64 = 4_000;
const TIMEOUT: Duration = Duration::from_secs(11);
const REFILL_POLL: Duration = Duration::from_millis(250);
const BACKUP_DELAY: Duration = Duration::from_secs(3);
const BACKUP_BUDGET: Duration = Duration::from_secs(18);
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(PARALLEL_LIMIT);
static ADAPTIVE_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(ADAPTIVE_PREVIEW_LIMIT);

#[derive(Clone, Debug, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub hash: String,
    pub file_index: Option<usize>,
    pub trackers: Vec<String>,
    #[serde(default)]
    pub expected_episode: Option<String>,
    #[serde(default)]
    pub expected_series_names: Vec<String>,
    #[serde(default)]
    pub episode_air_date: Option<u32>,
    #[serde(default)]
    pub absolute_episode: Option<u16>,
}

#[derive(Deserialize)]
pub struct WaveCandidate {
    #[serde(flatten)]
    pub candidate: Candidate,
    pub eligible: bool,
}

#[derive(Default)]
pub struct AdaptiveWaveStats {
    pub launched: usize,
    pub peak_pending: usize,
}

pub(crate) struct ReserveRead {
    wave_read_deadline: Arc<OnceLock<TokioInstant>>,
    ordinary_deadline: TokioInstant,
    started: oneshot::Sender<()>,
}

impl ReserveRead {
    pub(crate) fn claim(self, now: TokioInstant) -> Option<Duration> {
        let duration = Duration::from_millis(RESERVE_PREVIEW_READ_MS);
        if now >= self.ordinary_deadline || self.wave_read_deadline.set(now + duration).is_err() {
            return None;
        }
        let _ = self.started.send(());
        Some(duration)
    }
}

pub(crate) struct MetadataProbe {
    pub(crate) deadline: TokioInstant,
    pub(crate) in_flight: AtomicBool,
    pub(crate) extended: AtomicBool,
}

enum ProbeExtension {
    Read(Arc<OnceLock<TokioInstant>>),
    Metadata(Arc<OnceLock<TokioInstant>>),
}

pub async fn adaptive_wave(
    backend: &LibrqbitBackend,
    candidates: Vec<WaveCandidate>,
    fresh_payload_for_ms: u64,
    schedule: PreviewSchedule,
    primary_progressing: impl Fn() -> bool,
    mut publish: impl FnMut(Outcome, bool) -> bool,
) -> AdaptiveWaveStats {
    let start = TokioInstant::now();
    let deadline = start + Duration::from_millis(ADAPTIVE_PREVIEW_WINDOW_MS);
    if fresh_payload_for_ms >= ADAPTIVE_PREVIEW_WINDOW_MS {
        return AdaptiveWaveStats::default();
    }
    let inherited_payload_until = start + Duration::from_millis(fresh_payload_for_ms);
    if matches!(schedule, PreviewSchedule::SingleReadBackup | PreviewSchedule::SingleReadBackupHandoffFiveSeconds) {
        let Some(item) = candidates.into_iter().find(|item| item.eligible) else {
            return AdaptiveWaveStats::default();
        };
        if primary_progressing() {
            return AdaptiveWaveStats::default();
        }
        tokio::time::sleep_until(inherited_payload_until).await;
        let read = async {
            tracing::info!(event = "single_backup_started", info_hash = %item.candidate.hash);
            backend.preview_backup_ranges(&item.candidate, BACKUP_BUDGET).await
        };
        let result = single_backup_read(primary_progressing, read).await;
        match result {
            BackupRead::Skipped => return AdaptiveWaveStats::default(),
            BackupRead::Finished(result) => {
                let result = result.unwrap_or_default();
                tracing::info!(event = "single_backup_finished", payload_ready = result.payload_ready);
                publish(outcome(item.candidate, result), false);
            }
            BackupRead::TimedOut => {
                tracing::info!(event = "single_backup_finished", payload_ready = false, reason = "timeout");
                publish(outcome(item.candidate, SourcePreview::default()), false);
            }
            BackupRead::Cancelled => {
                tracing::info!(event = "single_backup_cancelled", reason = "primary_progressing");
            }
        }
        return AdaptiveWaveStats { launched: 1, peak_pending: 1 };
    }
    let extended_wave_deadline = matches!(schedule,
        PreviewSchedule::Rescue | PreviewSchedule::CapTwelveReserveRead | PreviewSchedule::CapTwelveMetadataEightSeconds)
        .then(|| Arc::new(OnceLock::<TokioInstant>::new()));
    let initial_width = schedule.width(0);
    let mut hashes = HashSet::new();
    let mut candidates = candidates.into_iter()
        .filter(|item| item.eligible && hashes.insert(item.candidate.hash.to_ascii_lowercase()))
        .take(schedule.width(ADAPTIVE_PREVIEW_WINDOW_MS)).enumerate().peekable();
    let mut pending = FuturesUnordered::new();
    let mut stats = AdaptiveWaveStats::default();
    let mut ready_alternative = false;
    let test_schedule = schedule.test_label();
    loop {
        let now = TokioInstant::now();
        let finish = extended_wave_deadline.as_deref().and_then(OnceLock::get)
            .map_or(deadline, |&extra| deadline.max(extra));
        if now >= finish || primary_progressing() { break; }
        if !ready_alternative && now >= inherited_payload_until && now < deadline {
            let width = schedule.width(start.elapsed().as_millis() as u64);
            let previously_launched = stats.launched;
            for (index, item) in candidates.by_ref().take(width.saturating_sub(pending.len())) {
                let extension = match (schedule, extended_wave_deadline.as_ref()) {
                    (PreviewSchedule::Rescue | PreviewSchedule::CapTwelveReserveRead, Some(deadline)) => {
                        Some(ProbeExtension::Read(deadline.clone()))
                    }
                    (PreviewSchedule::CapTwelveMetadataEightSeconds, Some(deadline)) if index == 0 => {
                        Some(ProbeExtension::Metadata(deadline.clone()))
                    }
                    _ => None,
                };
                pending.push(async move {
                    let outcome = adaptive_probe(backend, item.candidate, extension, deadline).await;
                    (outcome, index >= initial_width)
                });
                stats.launched += 1;
            }
            if stats.launched != previously_launched && let Some(schedule) = test_schedule {
                tracing::info!(event = "test_preview_wave_fill", schedule,
                    launched_probes = stats.launched, active_probes = pending.len());
            }
            if pending.len() > stats.peak_pending {
                stats.peak_pending = pending.len();
                if let Some(schedule) = test_schedule {
                    tracing::info!(event = "preview_wave_peak", schedule,
                        active_probes = stats.peak_pending, wave_elapsed_ms = start.elapsed().as_millis() as u64);
                }
            }
        }
        if pending.is_empty() && (now >= deadline || ready_alternative || candidates.peek().is_none()) { break; }
        let next_poll = (now + Duration::from_millis(25)).min(finish);
        let next_poll = if now < inherited_payload_until {
            next_poll.min(inherited_payload_until)
        } else {
            next_poll
        };
        tokio::select! {
            Some((outcome, supplemental)) = pending.next(), if !pending.is_empty() => {
                ready_alternative |= outcome.payload_ready;
                if !publish(outcome, supplemental) { break; }
            }
            _ = tokio::time::sleep_until(next_poll) => {}
        }
    }
    stats
}

enum BackupRead<T> {
    Skipped,
    Cancelled,
    TimedOut,
    Finished(T),
}

async fn single_backup_read<T>(
    primary_progressing: impl Fn() -> bool,
    read: impl Future<Output = T>,
) -> BackupRead<T> {
    if primary_progressing() {
        return BackupRead::Skipped;
    }
    tokio::time::sleep(BACKUP_DELAY).await;
    if primary_progressing() {
        return BackupRead::Skipped;
    }
    let response = tokio::time::timeout(BACKUP_BUDGET, read);
    tokio::pin!(response);
    loop {
        tokio::select! {
            result = &mut response => {
                if primary_progressing() { return BackupRead::Cancelled; }
                return result.map_or(BackupRead::TimedOut, BackupRead::Finished);
            }
            _ = tokio::time::sleep(REFILL_POLL) => {
                if primary_progressing() { return BackupRead::Cancelled; }
            }
        }
    }
}

/// A ranked wave can reuse the first slot released by an unsuccessful probe once.
/// Dropping the wave cancels its pending probes.
pub struct Wave<'a> {
    backend: &'a LibrqbitBackend,
    pending: FuturesUnordered<BoxFuture<'a, (Outcome, bool)>>,
    reserve: Option<Candidate>,
    refill_id: Option<String>,
    fresh_payload_until: Instant,
    refill_requested: bool,
    refill_deferred: bool,
    refill_deadline: tokio::time::Instant,
}

impl<'a> Wave<'a> {
    pub fn new(
        backend: &'a LibrqbitBackend, candidates: Vec<WaveCandidate>, parallel: usize,
        refill: bool, fresh_payload_for_ms: u64,
    ) -> Self {
        let max_age = stream_ranking::startup::PREVIEW_MAX_AGE_MS;
        let mut wave = Self {
            backend,
            pending: FuturesUnordered::new(),
            reserve: None,
            refill_id: None,
            fresh_payload_until: Instant::now() + Duration::from_millis(fresh_payload_for_ms.min(max_age)),
            refill_requested: false,
            refill_deferred: false,
            // Leave one normal probe budget after the last allowed refill.
            refill_deadline: tokio::time::Instant::now() + TIMEOUT,
        };
        let parallel = parallel.min(PARALLEL_LIMIT);
        let mut hashes = HashSet::new();
        let mut candidates = candidates.into_iter()
            .filter(|item| hashes.insert(item.candidate.hash.to_ascii_lowercase()));
        for item in candidates.by_ref().take(parallel) {
            wave.push(item.candidate, item.eligible);
        }
        if refill && parallel > 0 {
            wave.reserve = candidates.next().filter(|item| item.eligible).map(|item| item.candidate);
        }
        wave
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    pub fn refill_id(&self) -> Option<&str> {
        self.refill_id.as_deref()
    }

    pub fn has_work(&self) -> bool {
        !self.pending.is_empty() || self.refill_requested
    }

    pub fn refill_deferred(&self) -> bool {
        self.refill_deferred
    }

    pub async fn next(&mut self, primary_progressing: impl Fn() -> bool) -> Option<Outcome> {
        let (outcome, eligible) = loop {
            self.refill_if_allowed(&primary_progressing);
            if !self.has_work() {
                return None;
            }
            tokio::select! {
                result = self.pending.next(), if !self.pending.is_empty() => break result?,
                _ = tokio::time::sleep(REFILL_POLL), if self.refill_requested => {}
            }
        };
        if outcome.payload_ready {
            if eligible {
                let valid_until = outcome.checked_at
                    + Duration::from_millis(stream_ranking::startup::PREVIEW_MAX_AGE_MS);
                self.fresh_payload_until = self.fresh_payload_until.max(valid_until);
                self.refill_requested = false;
            }
        } else if Instant::now() >= self.fresh_payload_until && self.reserve.is_some() {
            self.refill_requested = true;
            self.refill_if_allowed(&primary_progressing);
        }
        Some(outcome)
    }

    fn refill_if_allowed(&mut self, primary_progressing: &impl Fn() -> bool) {
        if !self.refill_requested {
            return;
        }
        if self.refill_deferred && tokio::time::Instant::now() >= self.refill_deadline {
            self.refill_requested = false;
            self.reserve = None;
            return;
        }
        if primary_progressing() {
            self.refill_deferred = true;
            return;
        }
        self.refill_requested = false;
        if let Some(candidate) = self.reserve.take() {
            self.refill_id = Some(candidate.id.clone());
            self.push(candidate, true);
        }
    }

    fn push(&self, candidate: Candidate, eligible: bool) {
        let backend = self.backend;
        self.pending.push(Box::pin(async move { (probe(backend, candidate).await, eligible) }));
    }
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub id: String,
    pub hash: String,
    pub ready: bool,
    pub payload_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_sample: Option<crate::backend::librqbit::VideoSample>,
    #[serde(skip)]
    pub episode_rejected: bool,
    #[serde(skip)]
    pub checked_at: Instant,
}

impl Outcome {
    pub fn has_fresh_metadata(&self, now: Instant, max_age_ms: u64) -> bool {
        self.ready
            && now.saturating_duration_since(self.checked_at) < Duration::from_millis(max_age_ms)
    }

    pub fn blocks_reprobe(&self, now: Instant) -> bool {
        self.episode_rejected
            || now.saturating_duration_since(self.checked_at)
                < Duration::from_millis(stream_ranking::startup::PREVIEW_RETRY_AFTER_MS)
    }

    pub fn has_fresh_payload(&self, now: Instant, max_age_ms: u64) -> bool {
        self.payload_ready
            && now.saturating_duration_since(self.checked_at) < Duration::from_millis(max_age_ms)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confirmation {
    Ready,
    Unavailable,
    TimedOut,
    Busy,
}

pub async fn confirm_candidate(
    backend: &LibrqbitBackend, candidate: &Candidate, budget: Duration,
) -> Confirmation {
    let deadline = tokio::time::Instant::now() + budget;
    let Ok(Ok(_slot)) = tokio::time::timeout_at(deadline, SLOTS.acquire()).await else {
        return Confirmation::Busy;
    };
    if tokio::time::Instant::now() >= deadline {
        return Confirmation::Busy;
    }
    let attempt = backend.measure_source(candidate, Arc::new(|_| {}), None);
    match tokio::time::timeout_at(deadline, attempt).await {
        Ok(Ok(result)) if result.payload_ready => Confirmation::Ready,
        Ok(_) => Confirmation::Unavailable,
        Err(_) => Confirmation::TimedOut,
    }
}

/// The caller owns this future. Dropping it cancels outstanding probes.
pub async fn batch(backend: &LibrqbitBackend, candidates: Vec<Candidate>) -> Vec<Outcome> {
    futures::future::join_all(window(candidates).map(|candidate| probe(backend, candidate))).await
}

pub async fn probe(backend: &LibrqbitBackend, candidate: Candidate) -> Outcome {
    let result = tokio::time::timeout(TIMEOUT, async {
        let _slot = SLOTS.acquire().await?;
        backend.preview_source(&candidate).await
    }).await;
    outcome(candidate, result.ok().and_then(Result::ok).unwrap_or_default())
}

async fn adaptive_probe(
    backend: &LibrqbitBackend, candidate: Candidate,
    extension: Option<ProbeExtension>, wave_deadline: TokioInstant,
) -> Outcome {
    let start = TokioInstant::now();
    let deadline = (start + Duration::from_millis(ADAPTIVE_PREVIEW_PROBE_MS)).min(wave_deadline);
    let result = match extension {
        Some(ProbeExtension::Metadata(wave_extension)) => {
            let metadata = MetadataProbe {
                deadline: start + Duration::from_millis(RESERVE_PREVIEW_METADATA_MS),
                in_flight: AtomicBool::new(false),
                extended: AtomicBool::new(false),
            };
            finish_metadata_probe(&candidate.hash, deadline, &metadata, &wave_extension, async {
                let _slot = ADAPTIVE_SLOTS.acquire().await?;
                backend.preview_source_with_queued_read(&candidate, None, Some(&metadata)).await
            }).await
        }
        extension => {
            let (reservation, claimed) = if let Some(ProbeExtension::Read(wave_read_deadline)) = extension {
                let (started, claimed) = oneshot::channel();
                (Some(ReserveRead { wave_read_deadline, ordinary_deadline: deadline, started }), Some(claimed))
            } else {
                (None, None)
            };
            finish_adaptive_probe(deadline, claimed, async {
                let _slot = ADAPTIVE_SLOTS.acquire().await?;
                backend.preview_source_with_queued_read(&candidate, reservation, None).await
            }).await
        }
    };
    outcome(candidate, result)
}

async fn finish_metadata_probe(
    hash: &str, deadline: TokioInstant, metadata: &MetadataProbe, wave_extension: &OnceLock<TokioInstant>,
    attempt: impl Future<Output = anyhow::Result<SourcePreview>>,
) -> SourcePreview {
    tokio::pin!(attempt);
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => {}
        result = &mut attempt => return result.unwrap_or_default(),
    }
    if !metadata.in_flight.load(Ordering::Relaxed) {
        return SourcePreview::default();
    }
    // Keep polling the same lookup. A late file still has to pass the normal
    // byte-range probe and compete for one of the existing read slots.
    let finish = metadata.deadline + Duration::from_millis(ADAPTIVE_PREVIEW_READ_MS);
    let _ = wave_extension.set(finish);
    metadata.extended.store(true, Ordering::Relaxed);
    tracing::info!(event = "preview_metadata_extended", info_hash = hash);
    let result = tokio::time::timeout_at(finish, attempt).await.ok().and_then(Result::ok).unwrap_or_default();
    tracing::info!(event = "preview_metadata_extension_finished", info_hash = hash,
        metadata_ready = result.metadata_ready, payload_ready = result.payload_ready,
        episode_rejected = result.episode_rejected);
    result
}

async fn finish_adaptive_probe(
    deadline: TokioInstant, claimed: Option<oneshot::Receiver<()>>,
    attempt: impl Future<Output = anyhow::Result<SourcePreview>>,
) -> SourcePreview {
    tokio::pin!(attempt);
    if let Some(claimed) = claimed {
        return tokio::select! {
            biased;
            Ok(()) = claimed => attempt.await.ok().unwrap_or_default(),
            _ = tokio::time::sleep_until(deadline) => Default::default(),
            result = &mut attempt => result.ok().unwrap_or_default(),
        };
    }
    tokio::time::timeout_at(deadline, attempt).await.ok().and_then(Result::ok).unwrap_or_default()
}

fn outcome(candidate: Candidate, result: SourcePreview) -> Outcome {
    Outcome {
        id: candidate.id,
        hash: candidate.hash,
        ready: result.metadata_ready && !result.episode_rejected,
        payload_ready: result.payload_ready,
        metadata_ms: result.metadata_ms,
        video_sample: result.video_sample,
        episode_rejected: result.episode_rejected,
        checked_at: Instant::now(),
    }
}

fn window(candidates: Vec<Candidate>) -> impl Iterator<Item = Candidate> {
    let mut hashes = HashSet::new();
    candidates
        .into_iter()
        .filter(move |candidate| hashes.insert(candidate.hash.to_ascii_lowercase()))
        .take(PARALLEL_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_video_rate_excludes_metadata_time() {
        let candidate = || Candidate {
            id: "episode".into(), hash: "hash".into(), file_index: Some(0), trackers: vec![],
            expected_episode: None, expected_series_names: vec![], episode_air_date: None,
            absolute_episode: None,
        };
        let sample = crate::backend::librqbit::VideoSample { bytes: 32_768, elapsed_ms: 500 };
        let measured = outcome(candidate(), SourcePreview {
            metadata_ready: true, payload_ready: true, metadata_ms: Some(4_000),
            video_sample: Some(sample), ..Default::default()
        });
        assert_eq!(measured.metadata_ms, Some(4_000));
        assert_eq!(measured.video_sample.unwrap().bytes_per_second(), 65_536);

        let metadata_only = outcome(candidate(), SourcePreview {
            metadata_ready: true, metadata_ms: Some(50), ..Default::default()
        });
        assert!(metadata_only.ready);
        assert!(!metadata_only.payload_ready);
        assert!(metadata_only.video_sample.is_none());
    }

    #[test]
    fn preview_evidence_expires_but_wrong_episode_stays_excluded() {
        let at = Instant::now();
        let mut outcome = Outcome {
            id: "candidate".into(), hash: "hash".into(), ready: true, payload_ready: false,
            checked_at: at, episode_rejected: false, metadata_ms: None, video_sample: None,
        };
        assert!(outcome.has_fresh_metadata(at + Duration::from_secs(19), 20_000));
        assert!(!outcome.has_fresh_metadata(at + Duration::from_secs(20), 20_000));
        outcome.ready = false;
        assert!(outcome.blocks_reprobe(at + Duration::from_secs(29)));
        assert!(!outcome.blocks_reprobe(at + Duration::from_secs(30)));
        outcome.episode_rejected = true;
        assert!(outcome.blocks_reprobe(at + Duration::from_secs(120)));
    }

    #[tokio::test(start_paused = true)]
    async fn single_backup_starts_after_delay_and_has_a_bounded_read() {
        let start = TokioInstant::now();
        let result = single_backup_read(|| false, async {
            assert_eq!(TokioInstant::now(), start + BACKUP_DELAY);
            std::future::pending::<()>().await;
        }).await;
        assert!(matches!(result, BackupRead::TimedOut));
        assert_eq!(TokioInstant::now(), start + BACKUP_DELAY + BACKUP_BUDGET);
    }

    #[tokio::test(start_paused = true)]
    async fn single_backup_does_not_open_when_main_source_progresses_before_delay() {
        let start = TokioInstant::now();
        let result = single_backup_read(
            || TokioInstant::now() >= start + Duration::from_secs(2),
            async { panic!("backup must not open while primary is progressing") },
        ).await;
        assert!(matches!(result, BackupRead::Skipped));
    }

    #[tokio::test(start_paused = true)]
    async fn single_backup_does_not_publish_when_main_source_resumes_between_polls() {
        let start = TokioInstant::now();
        let result = single_backup_read(
            || TokioInstant::now() >= start + BACKUP_DELAY + Duration::from_millis(100),
            async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                true
            },
        ).await;
        assert!(matches!(result, BackupRead::Cancelled));
    }

    fn candidate(id: &str) -> Candidate {
        Candidate {
            id: id.into(), hash: id.into(), file_index: None, trackers: Vec::new(),
            expected_episode: None, expected_series_names: Vec::new(), episode_air_date: None, absolute_episode: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn metadata_extension_continues_the_running_lookup_through_the_normal_read() {
        let start = TokioInstant::now();
        let ordinary = start + Duration::from_secs(4);
        let metadata = MetadataProbe {
            deadline: start + Duration::from_secs(8),
            in_flight: AtomicBool::new(false),
            extended: AtomicBool::new(false),
        };
        let wave_extension = OnceLock::new();
        let result = finish_metadata_probe("test", ordinary, &metadata, &wave_extension, async {
            metadata.in_flight.store(true, Ordering::Relaxed);
            tokio::time::timeout_at(metadata.deadline, tokio::time::sleep(Duration::from_secs(7))).await?;
            metadata.in_flight.store(false, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(SourcePreview { metadata_ready: true, payload_ready: true, ..Default::default() })
        }).await;
        assert!(result.payload_ready);
        assert!(metadata.extended.load(Ordering::Relaxed));
        assert_eq!(TokioInstant::now(), start + Duration::from_secs(9));
        assert_eq!(wave_extension.get(), Some(&(start + Duration::from_millis(10_500))));
    }

    #[tokio::test(start_paused = true)]
    async fn metadata_extension_does_not_extend_an_already_started_read() {
        let start = TokioInstant::now();
        let ordinary = start + Duration::from_secs(4);
        let metadata = MetadataProbe {
            deadline: start + Duration::from_secs(8),
            in_flight: AtomicBool::new(false),
            extended: AtomicBool::new(false),
        };
        let wave_extension = OnceLock::new();
        let result = finish_metadata_probe("test", ordinary, &metadata, &wave_extension, async {
            metadata.in_flight.store(true, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(3)).await;
            metadata.in_flight.store(false, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(SourcePreview { metadata_ready: true, payload_ready: true, ..Default::default() })
        }).await;
        assert!(!result.payload_ready);
        assert_eq!(TokioInstant::now(), ordinary);
        assert!(wave_extension.get().is_none());
        assert!(!metadata.extended.load(Ordering::Relaxed));
    }

    #[tokio::test(start_paused = true)]
    async fn reserve_time_starts_after_admission_and_rescues_one_slow_read() {
        let deadline = TokioInstant::now() + Duration::from_secs(4);
        let wave_read_deadline = Arc::new(OnceLock::new());
        let (started, claimed) = oneshot::channel();
        let (other_started, other_claimed) = oneshot::channel();
        let reserve = |started| ReserveRead {
            wave_read_deadline: wave_read_deadline.clone(), ordinary_deadline: deadline, started,
        };
        let read = |reservation: Option<ReserveRead>, wait_ms, data_ms| async move {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            let budget = reservation.and_then(|it| it.claim(TokioInstant::now()))
                .unwrap_or(Duration::from_millis(ADAPTIVE_PREVIEW_READ_MS));
            let payload_ready = tokio::time::timeout(budget, tokio::time::sleep(Duration::from_millis(data_ms))).await.is_ok();
            Ok(SourcePreview { metadata_ready: true, payload_ready, ..Default::default() })
        };
        let (baseline, extended, ordinary) = tokio::join!(
            finish_adaptive_probe(deadline, None, read(None, 2_000, 5_000)),
            finish_adaptive_probe(deadline, Some(claimed), read(Some(reserve(started)), 2_000, 5_000)),
            finish_adaptive_probe(deadline, Some(other_claimed), read(Some(reserve(other_started)), 2_100, 5_000)),
        );
        assert!(!baseline.payload_ready && extended.payload_ready && !ordinary.payload_ready);
        assert_eq!(*wave_read_deadline.get().unwrap(), deadline + Duration::from_secs(4));
    }

    #[tokio::test(start_paused = true)]
    async fn queued_or_expired_reserve_has_no_extended_budget() {
        let deadline = TokioInstant::now() + Duration::from_secs(4);
        let wave_read_deadline = Arc::new(OnceLock::new());
        let (started, claimed) = oneshot::channel();
        let state = ReserveRead { wave_read_deadline: wave_read_deadline.clone(), ordinary_deadline: deadline, started };
        let attempted = Arc::new(OnceLock::new());
        let attempted_read = attempted.clone();
        let outcome = finish_adaptive_probe(deadline, Some(claimed), async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let _ = attempted_read.set(state.claim(TokioInstant::now()).is_some());
            Ok(SourcePreview::default())
        }).await;
        assert!(!outcome.payload_ready);
        assert_ne!(attempted.get(), Some(&true));
        assert!(wave_read_deadline.get().is_none());
        assert_eq!(TokioInstant::now(), deadline);
    }

    #[tokio::test]
    async fn adaptive_wave_launches_probes_after_the_inherited_payload_expires() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let (backend, _) = LibrqbitBackend::new(directory.path().to_owned()).await?;
        let inputs = || vec![WaveCandidate { candidate: candidate("invalid-hash"), eligible: true }];

        let covered = adaptive_wave(&backend, inputs(), ADAPTIVE_PREVIEW_WINDOW_MS,
            PreviewSchedule::default(), || false, |_, _| true).await;
        assert_eq!(covered.launched, 0);

        let started = TokioInstant::now();
        let reopened = adaptive_wave(&backend, inputs(), 60,
            PreviewSchedule::default(), || false, |_, _| {
                assert!(started.elapsed() >= Duration::from_millis(60));
                true
            }).await;
        assert_eq!(reopened.launched, 1);
        assert_eq!(reopened.peak_pending, 1);
        backend.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn reserve_waits_for_stalled_primary_within_the_original_window() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let (backend, _) = LibrqbitBackend::new(directory.path().to_owned()).await?;
        let inputs = || ["first", "reserve"].into_iter()
            .map(|id| WaveCandidate { candidate: candidate(id), eligible: true }).collect();
        let started = Instant::now();
        let progressing_at = started + Duration::from_secs(1);
        let stalled_at = progressing_at + Duration::from_millis(1_500);
        let mut progress = stream_ranking::startup::PayloadProgress::default();
        progress.record(started, stream_ranking::startup::PAYLOAD_PROGRESS_BYTES);
        progress.record(progressing_at, stream_ranking::startup::PAYLOAD_PROGRESS_BYTES);

        let mut immediate = Wave::new(&backend, inputs(), 1, true, 0);
        assert_eq!(immediate.next(|| false).await.unwrap().id, "first");
        assert!(!immediate.refill_deferred());
        assert_eq!(immediate.refill_id(), Some("reserve"));
        assert_eq!(immediate.next(|| false).await.unwrap().id, "reserve");

        let mut wave = Wave::new(&backend, inputs(), 1, true, 0);
        assert_eq!(wave.next(|| progress.has_sustained_progress(progressing_at, None)).await.unwrap().id, "first");
        assert!(wave.refill_deferred());
        assert_eq!(wave.pending(), 0);
        assert_eq!(wave.next(|| progress.has_sustained_progress(stalled_at, None)).await.unwrap().id, "reserve");
        assert!(!wave.has_work());

        let mut expired = Wave::new(&backend, inputs(), 1, true, 0);
        expired.next(|| true).await.unwrap();
        expired.refill_deadline = tokio::time::Instant::now();
        assert!(expired.next(|| false).await.is_none());
        assert!(expired.refill_id().is_none());
        let slots = SLOTS.acquire_many(PARALLEL_LIMIT as u32).await?;
        assert!(matches!(confirm_candidate(&backend, &candidate("reserve"), Duration::from_millis(1)).await,
            Confirmation::Busy));
        drop(slots);
        backend.stop().await;
        Ok(())
    }

    #[test]
    fn window_takes_three_distinct_torrents_in_queue_order() {
        let inputs = ["a", "A", "c", "e", "b"]
            .into_iter()
            .enumerate()
            .map(|(index, hash)| Candidate {
                id: index.to_string(),
                hash: hash.into(),
                file_index: None,
                trackers: Vec::new(),
                expected_episode: None,
                expected_series_names: Vec::new(),
                episode_air_date: None,
                absolute_episode: None,
            })
            .collect();
        assert_eq!(
            window(inputs).map(|item| item.id).collect::<Vec<_>>(),
            ["0", "2", "3"]
        );
    }
}
