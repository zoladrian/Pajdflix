use crate::AppState;
use std::{collections::HashSet, time::Duration};

pub use enginefs::source_preview::{Candidate, Outcome, PARALLEL_LIMIT, WaveCandidate};
use enginefs::source_preview::{Confirmation, HANDOFF_LIMIT, HANDOFF_TIMEOUT_MS};
use stream_ranking::startup::{PREVIEW_PROGRESS_WINDOW_MS, PreviewSchedule, preview_needs_refresh, primary_blocks_handoff};
pub use stream_ranking::startup::ADAPTIVE_PREVIEW_LIMIT;

pub async fn batch(state: &AppState, candidates: Vec<Candidate>) -> Vec<Outcome> {
    let engine = state.stream_engine();
    if !has_preview_space(state, &engine.download_dir) {
        return Vec::new();
    }
    enginefs::source_preview::batch(&engine.backend, candidates).await
}

pub async fn preview_wave(
    state: &AppState, candidates: Vec<WaveCandidate>, fresh_payload_for_ms: u64,
    primary: Option<PreviewPrimary>,
    schedule: PreviewSchedule,
    publish: impl FnMut(Outcome, bool) -> bool,
) {
    let engine = state.stream_engine();
    if !has_preview_space(state, &engine.download_dir) {
        return;
    }
    enginefs::source_preview::adaptive_wave(&engine.backend, candidates, fresh_payload_for_ms, schedule,
        || primary.as_ref().is_some_and(PreviewPrimary::progressing), publish).await;
}

#[derive(Clone, serde::Deserialize)]
pub struct PreviewPrimary {
    pub hash: String,
    pub file_index: Option<usize>,
    pub episode: Option<String>,
    #[serde(default)]
    pub startup_stall_ms: Option<u64>,
}

impl PreviewPrimary {
    fn resolved_file(&self) -> Option<usize> {
        if let Some(episode) = self.episode.as_deref() {
            crate::resolved_episode_file(&self.hash, episode, self.file_index)
        } else {
            self.file_index
        }
    }

    fn progressing(&self) -> bool {
        let file = self.resolved_file();
        if self.episode.is_some() && file.is_none() { return false; }
        crate::startup_ranges::sample_in_window(&self.hash, file, PREVIEW_PROGRESS_WINDOW_MS).sustained_payload
    }

    pub fn startup_range_stalled(&self) -> bool {
        let Some(window_ms) = self.startup_stall_ms.filter(|&window| window > 0) else { return false; };
        let file = self.resolved_file();
        if self.episode.is_some() && file.is_none() { return false; }
        let progress = crate::startup_ranges::sample_in_window(&self.hash, file, window_ms);
        stream_ranking::startup::stalled_range_allows_handoff(progress.flags(window_ms), 0)
    }
}

fn has_preview_space(state: &AppState, download_dir: &std::path::Path) -> bool {
    !state.download_engine_disk_backed || enginefs::cache_space::available(download_dir)
        .is_ok_and(|free| free >= enginefs::cache_space::SYSTEM_RESERVE)
}

#[derive(Default, serde::Serialize)]
pub struct Handoff {
    pub winner: Option<String>,
    pub attempts: Vec<ConfirmationAttempt>,
    pub primary_resumed: bool,
}

#[derive(serde::Serialize)]
pub struct ConfirmationAttempt {
    pub id: String,
    pub outcome: Confirmation,
    pub refresh: bool,
    pub budget_ms: u64,
    pub elapsed_ms: u64,
}

impl ConfirmationAttempt {
    pub fn failed(&self) -> bool {
        matches!(self.outcome, Confirmation::Unavailable | Confirmation::TimedOut)
    }
}

#[derive(serde::Deserialize)]
pub struct HandoffCandidate {
    #[serde(flatten)]
    pub candidate: Candidate,
    pub valid_for_ms: u64,
    #[serde(default)]
    pub age_ms: Option<u64>,
}

impl HandoffCandidate {
    fn needs_refresh(&self, elapsed_ms: u64) -> Option<bool> {
        if let Some(age_ms) = self.age_ms {
            preview_needs_refresh(age_ms.saturating_add(elapsed_ms))
        } else {
            (elapsed_ms < self.valid_for_ms).then_some(false)
        }
    }
}

pub async fn confirm_handoffs(
    state: &AppState, primary_hash: &str, mut candidates: Vec<HandoffCandidate>, remaining_ms: u64,
    zero_payload_primary: Option<&PreviewPrimary>,
    schedule: PreviewSchedule,
) -> Handoff {
    let engine = state.stream_engine();
    let mut result = Handoff::default();
    if !has_preview_space(state, &engine.download_dir) {
        return result;
    }
    let start = tokio::time::Instant::now();
    let deadline = start + Duration::from_millis(
        remaining_ms.min(HANDOFF_TIMEOUT_MS * HANDOFF_LIMIT as u64),
    );
    let mut hashes = HashSet::new();
    let mut refresh_attempted = false;
    let zero_payload_primary = zero_payload_primary.filter(|primary| primary.hash.eq_ignore_ascii_case(primary_hash));
    let primary_ready = || primary_has_handoff_evidence(state, primary_hash, zero_payload_primary);
    candidates.retain(|backup| !backup.candidate.hash.eq_ignore_ascii_case(primary_hash));
    while !candidates.is_empty() && result.attempts.len() < HANDOFF_LIMIT {
        if !matches!(tokio::time::timeout_at(deadline, primary_ready()).await, Ok(false)) {
            break;
        }
        let elapsed = start.elapsed().as_millis() as u64;
        let choice = candidates.iter().enumerate().filter_map(|(index, backup)| {
            let refresh = backup.needs_refresh(elapsed)?;
            (!refresh || !refresh_attempted).then_some((index, refresh))
        }).min_by_key(|&(_, refresh)| refresh);
        let Some((index, refresh)) = choice else { break; };
        let candidate = candidates.remove(index).candidate;
        if !hashes.insert(candidate.hash.to_ascii_lowercase()) { continue; }
        let budget_ms = if zero_payload_primary.is_some() && !refresh {
            schedule.live_handoff_confirmation_ms()
        } else { HANDOFF_TIMEOUT_MS };
        let budget = deadline.saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_millis(budget_ms));
        if budget.is_zero() {
            break;
        }
        refresh_attempted |= refresh;
        let check_started = tokio::time::Instant::now();
        let outcome = tokio::select! {
            biased;
            _ = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if primary_ready().await { break; }
                }
            } => {
                result.primary_resumed = true;
                break;
            },
            outcome = enginefs::source_preview::confirm_candidate(&engine.backend, &candidate, budget) => outcome,
        };
        result.attempts.push(ConfirmationAttempt {
            id: candidate.id.clone(), outcome, refresh,
            budget_ms: budget.as_millis() as u64,
            elapsed_ms: check_started.elapsed().as_millis() as u64,
        });
        if outcome == Confirmation::Ready {
            if matches!(tokio::time::timeout_at(deadline, primary_ready()).await, Ok(false)) {
                result.winner = Some(candidate.id.clone());
            }
            break;
        }
    }
    result
}

async fn primary_has_handoff_evidence(state: &AppState, primary_hash: &str, zero_payload_primary: Option<&PreviewPrimary>) -> bool {
    if zero_payload_primary.is_some_and(PreviewPrimary::startup_range_stalled) {
        return false;
    }
    let file = zero_payload_primary.and_then(PreviewPrimary::resolved_file);
    if file.is_none() && zero_payload_primary.is_some_and(|primary| primary.episode.is_some()) {
        return false;
    }
    if zero_payload_primary.is_some() && crate::startup_ranges::sample(primary_hash, file).first_video_data.is_some() {
        return true;
    }
    for engine in [&state.engine, &state.download_engine] {
        let Some(active) = engine.get_engine(primary_hash).await else { continue; };
        let stats = active.get_statistics().await;
        let payload_seen = zero_payload_primary.is_some() && stats.initialization_checked_bytes.is_none()
            && file.and_then(|index| stats.files.get(index)).map_or_else(
                || stats.files.iter().any(|file| file.downloaded > 0),
                |file| file.downloaded > 0,
            );
        if primary_blocks_handoff(zero_payload_primary.is_some(), stats.has_metadata, payload_seen) {
            return true;
        }
    }
    false
}
