mod catalog;
mod first_source;

use anyhow::{Context, Result, bail, ensure};
use catalog::{Case, RankedCandidate, Suite};
use enginefs::{
    backend::librqbit::{LibrqbitBackend, SourceProbeEvent},
    cache_space::{self, SYSTEM_RESERVE, Shortage},
    source_preview::{self, Outcome},
};
use futures::{StreamExt, stream::FuturesUnordered};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    env,
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use stream_ranking::startup::{self, FAST_STALL_MS, PREVIEW_MAX_AGE_MS};

mod playback_checks;

const HELP: &str = "pajdflix-source-lab --suite zestaw.json --csv wynik.csv [--rank-only [--save-suite lista.json]] [--ranking smart|seeders|smallest] [--preview-count N | --without-previews] [--diverse-previews] [--stream-preview-results] [--refill-preview-slots [--defer-preview-refill]] [--all] [--max-attempts N] [--retry-payload] [--metadata-switch-ms N [--handoff-timeout-ms N [--handoff-candidates N] [--refresh-expired-previews]]] [--stall-ms N] [--observe-source-ms N]\npajdflix-source-lab --verify-playback-policy --csv wynik.csv";

#[derive(Clone, Copy, Default)]
struct Experiment {
    adaptive_probes: Option<first_source::Ramp>,
    handoff_delay_ms: u64,
    metadata_switch_ms: Option<u64>,
    handoff_timeout_ms: Option<u64>,
    handoff_candidates: Option<usize>,
    observe_source_ms: Option<u64>,
    fixture_observation: bool,
    stall_ms: Option<u64>,
    diverse_previews: bool,
    stream_preview_results: bool,
    refill_preview_slots: bool,
    defer_preview_refill: bool,
    refresh_expired_previews: bool,
    confirm_at_zero_payload: bool,
    confirm_stalled_range: bool,
    advance_empty_ms: Option<u64>,
}

struct Options {
    suite: PathBuf,
    csv: PathBuf,
    save_suite: Option<PathBuf>,
    rank_only: bool,
    preview_count: usize,
    all: bool,
    retry_payload: bool,
    max_attempts: usize,
    ranking: stream_ranking::RankingMode,
    experiment: Experiment,
    first_source: Option<first_source::Config>,
}

impl Options {
    fn parse() -> Result<Option<Self>> {
        let mut args = env::args().skip(1);
        let (mut suite, mut csv) = (None, None);
        let mut save_suite = None;
        let (mut rank_only, mut all) = (false, false);
        let mut retry_payload = false;
        let mut preview_count = source_preview::PARALLEL_LIMIT;
        let mut max_attempts = usize::MAX;
        let mut experiment = Experiment::default();
        let mut first_source = None;
        let mut ranking = stream_ranking::RankingMode::Smart;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => return Ok(None),
                "--first-source-probes" => {
                    first_source = Some(args.next().context("Expected PARALLEL,RESERVE,WINDOW_MS")?.parse()?);
                }
                "--adaptive-probes" => {
                    experiment.adaptive_probes = Some(args.next().context("Expected adaptive schedule")?.parse()?);
                }
                "--handoff-delay-ms" => {
                    experiment.handoff_delay_ms = args.next().context("Expected handoff delay in ms")?.parse()?;
                    ensure!(experiment.handoff_delay_ms <= 4000, "Handoff delay must be 0–4000 ms");
                }
                "--suite" => {
                    suite = Some(PathBuf::from(args.next().context("Brak pliku po --suite")?))
                }
                "--csv" => csv = Some(PathBuf::from(args.next().context("Brak pliku po --csv")?)),
                "--save-suite" => {
                    save_suite = Some(PathBuf::from(
                        args.next().context("Brak pliku po --save-suite")?,
                    ));
                }
                "--rank-only" => rank_only = true,
                "--ranking" => {
                    use stream_ranking::RankingMode;
                    ranking = match args.next().as_deref() {
                        Some("smart") => RankingMode::Smart,
                        Some("seeders") => RankingMode::Seeders,
                        Some("smallest") => RankingMode::Smallest,
                        _ => bail!("--ranking wymaga smart, seeders albo smallest"),
                    };
                }
                "--diverse-previews" => experiment.diverse_previews = true,
                "--stream-preview-results" => experiment.stream_preview_results = true,
                "--refill-preview-slots" => {
                    experiment.stream_preview_results = true;
                    experiment.refill_preview_slots = true;
                }
                "--without-previews" => preview_count = 0,
                "--preview-count" => {
                    preview_count = args
                        .next()
                        .context("Brak liczby po --preview-count")?
                        .parse()?;
                    ensure!(
                        preview_count <= source_preview::PARALLEL_LIMIT,
                        "Obsługiwane są od 0 do 3 sond"
                    );
                }
                "--all" => all = true,
                "--refresh-expired-previews" => experiment.refresh_expired_previews = true,
                "--confirm-at-zero-payload" => experiment.confirm_at_zero_payload = true,
                "--confirm-stalled-range" => experiment.confirm_stalled_range = true,
                "--advance-empty-ms" => {
                    let ms = args.next().context("Brak wartości po --advance-empty-ms")?.parse::<u64>()?;
                    ensure!(ms > 0, "--advance-empty-ms musi być dodatni");
                    experiment.advance_empty_ms = Some(ms);
                }
                "--defer-preview-refill" => experiment.defer_preview_refill = true,
                "--retry-payload" => retry_payload = true,
                "--stall-ms" => {
                    let ms = args.next().context("Brak liczby po --stall-ms")?.parse()?;
                    ensure!(
                        (1..startup::FAST_ATTEMPT_MS).contains(&ms),
                        "Czas zastoju musi być mniejszy od podstawowego limitu próby"
                    );
                    experiment.stall_ms = Some(ms);
                }
                "--metadata-switch-ms" => {
                    let ms = args
                        .next()
                        .context("Brak liczby po --metadata-switch-ms")?
                        .parse()?;
                    ensure!(
                        (1..startup::fast_startup("4K").no_progress_ms).contains(&ms),
                        "Próg musi być mniejszy od limitu braku danych dla 4K"
                    );
                    experiment.metadata_switch_ms = Some(ms);
                }
                "--handoff-timeout-ms" => {
                    let ms = args
                        .next()
                        .context("Brak liczby po --handoff-timeout-ms")?
                        .parse()?;
                    ensure!(
                        (1..=startup::FAST_ATTEMPT_MS).contains(&ms),
                        "Budżet potwierdzenia musi wynosić 1–25000 ms"
                    );
                    experiment.handoff_timeout_ms = Some(ms);
                }
                "--handoff-candidates" => {
                    let count = args
                        .next()
                        .context("Brak liczby po --handoff-candidates")?
                        .parse()?;
                    ensure!(
                        (1..=source_preview::PARALLEL_LIMIT).contains(&count),
                        "Obsługiwane są od 1 do 3 potwierdzeń"
                    );
                    experiment.handoff_candidates = Some(count);
                }
                "--observe-source-ms" => {
                    let ms = args
                        .next()
                        .context("Brak liczby po --observe-source-ms")?
                        .parse()?;
                    ensure!(
                        (startup::FAST_PROGRESS_LIMIT_MS..=120_000).contains(&ms),
                        "Czas obserwacji musi wynosić 45000–120000 ms"
                    );
                    experiment.observe_source_ms = Some(ms);
                }
                "--fixture-observe-ms" => {
                    let ms = args.next().context("Brak wartości po --fixture-observe-ms")?.parse()?;
                    ensure!((1_000..=45_000).contains(&ms), "Okno próby lokalnej musi wynosić 1000–45000 ms");
                    experiment.observe_source_ms = Some(ms);
                    experiment.fixture_observation = true;
                }
                "--max-attempts" => {
                    max_attempts = args
                        .next()
                        .context("Brak liczby po --max-attempts")?
                        .parse()?;
                    ensure!(max_attempts > 0, "--max-attempts musi być dodatnie");
                }
                _ => bail!("Nieznana opcja {arg}\n{HELP}"),
            }
        }
        ensure!(
            experiment.observe_source_ms.is_none()
                || (preview_count == 0 && max_attempts == 1 && !rank_only),
            "--observe-source-ms wymaga --without-previews i --max-attempts 1"
        );
        ensure!(
            experiment.metadata_switch_ms.is_none() || (preview_count > 0 && !rank_only),
            "--metadata-switch-ms wymaga aktywnych sond i pomiaru źródeł"
        );
        ensure!(
            !experiment.stream_preview_results || (preview_count > 0 && !rank_only),
            "Wczesne wyniki i uzupełnianie wymagają aktywnych sond"
        );
        ensure!(
            experiment.handoff_timeout_ms.is_none() || experiment.metadata_switch_ms.is_some(),
            "--handoff-timeout-ms wymaga --metadata-switch-ms"
        );
        ensure!(
            experiment.handoff_candidates.is_none() || experiment.handoff_timeout_ms.is_some(),
            "--handoff-candidates wymaga --handoff-timeout-ms"
        );
        ensure!(!experiment.refresh_expired_previews || experiment.handoff_timeout_ms.is_some(),
            "--refresh-expired-previews wymaga --handoff-timeout-ms");
        ensure!(!experiment.confirm_at_zero_payload || experiment.handoff_timeout_ms.is_some(),
            "--confirm-at-zero-payload wymaga --handoff-timeout-ms");
        ensure!(!experiment.confirm_stalled_range || experiment.handoff_timeout_ms.is_some(),
            "--confirm-stalled-range wymaga --handoff-timeout-ms");
        ensure!(!experiment.defer_preview_refill || experiment.refill_preview_slots,
            "--defer-preview-refill wymaga --refill-preview-slots");
        ensure!(
            save_suite.is_none() || rank_only,
            "--save-suite wymaga --rank-only"
        );
        ensure!(first_source.is_none() || !rank_only, "First-source probes require a playback trial");
        ensure!(experiment.adaptive_probes.is_none() || (!rank_only && first_source.is_none()),
            "Adaptive probes require a playback trial and run alongside the primary");
        Ok(Some(Self {
            suite: suite.context("Wskaż --suite")?,
            csv: csv.context("Wskaż --csv")?,
            save_suite,
            rank_only,
            preview_count,
            all,
            retry_payload,
            max_attempts,
            ranking,
            experiment,
            first_source,
        }))
    }
}

#[derive(Default)]
struct Progress {
    metadata_ms: Option<u128>,
    requested_ms: Option<u128>,
    head_ms: Option<u128>,
    tail_ms: Option<u128>,
    head_bytes: usize,
    tail_bytes: usize,
    first_data_ms: Option<u128>,
    first_payload_ms: Option<u64>,
    last_data_ms: Option<u128>,
    payload: startup::PayloadProgress,
    received_bytes: usize,
    size: Option<u64>,
    file_index: Option<usize>,
    filename: Option<String>,
}

impl Progress {
    fn observe(&mut self, signal: SourceProbeEvent, start: Instant, now: Instant) {
        let ms = now.saturating_duration_since(start).as_millis();
        match signal {
            SourceProbeEvent::MetadataReady { file_index, filename } => {
                self.metadata_ms = Some(ms);
                self.file_index = file_index;
                self.filename = filename;
            }
            SourceProbeEvent::RangesRequested { size } => {
                self.requested_ms = Some(ms);
                self.size = Some(size);
            }
            SourceProbeEvent::VideoData { bytes } => {
                self.first_data_ms.get_or_insert(ms);
                self.received_bytes = self.received_bytes.saturating_add(bytes);
                if self.received_bytes as u64 >= startup::PAYLOAD_PROGRESS_BYTES {
                    self.first_payload_ms.get_or_insert(ms as u64);
                }
                self.last_data_ms = Some(ms);
                self.payload.record(now, bytes as u64);
            }
            SourceProbeEvent::RangeRead { tail: true, bytes } => {
                self.tail_ms = Some(ms);
                self.tail_bytes = bytes;
            }
            SourceProbeEvent::RangeRead { tail: false, bytes } => {
                self.head_ms = Some(ms);
                self.head_bytes = bytes;
            }
        }
    }

    fn stalled(&self, now: u128, stall_ms: u128) -> bool {
        (self.head_ms.is_none() || self.tail_ms.is_none())
            && self
                .requested_ms
                .is_some_and(|requested| now.saturating_sub(requested) >= stall_ms)
    }

    fn recent(&self, now: u128, stall_ms: u128) -> bool {
        self.head_ms
            .into_iter()
            .chain(self.tail_ms)
            .max()
            .is_some_and(|last| now.saturating_sub(last) < stall_ms)
    }

    fn assessment(&self, reason: &str) -> startup::AttemptAssessment {
        use startup::TransferEvidence;
        let evidence = if self.received_bytes as u64 >= startup::PAYLOAD_PROGRESS_BYTES || self.head_bytes > 0 || self.tail_bytes > 0 { TransferEvidence::Payload }
            else if self.requested_ms.is_some() && self.received_bytes == 0 { TransferEvidence::Empty }
            else { TransferEvidence::Unknown };
        startup::assess_attempt(reason, evidence)
    }
}

struct Trial {
    reason: &'static str,
    elapsed_ms: u128,
    progress: Progress,
    previews: Vec<Outcome>,
    planned_previews: Vec<String>,
    refill_preview: Option<String>,
    peak_preview_slots: usize,
    refill_deferred: bool,
    storage: Option<Shortage>,
    started_at: Instant,
    decided_at: Instant,
    verified_at: Option<Instant>,
    handoffs: Vec<Handoff>,
    payload_retry: bool,
    preparation: Option<AttemptPreparation>,
}

#[derive(Default)]
struct CacheTiming {
    space_ms: u128,
    stop_ms: Option<u128>,
    cleanup_ms: Option<u128>,
    backend_ms: Option<u128>,
}

struct AttemptPreparation {
    selection_ms: u128,
    cache: CacheTiming,
    previous_unwind_ms: Option<u128>,
    previous_write_ms: Option<u128>,
}

struct Handoff {
    source_id: String,
    budget_ms: u64,
    started_at: Instant,
    ended_at: Instant,
    outcome: HandoffOutcome,
    refresh: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandoffOutcome {
    Ready,
    Unavailable,
    TimedOut,
    Busy,
    PrimaryReady,
}

impl HandoffOutcome {
    fn label(self) -> &'static str {
        match self {
            Self::Ready => "dane_potwierdzone",
            Self::Unavailable => "brak_danych",
            Self::TimedOut => "limit_potwierdzenia",
            Self::Busy => "brak_wolnej_sondy",
            Self::PrimaryReady => "glowne_zrodlo_gotowe",
        }
    }

    fn failed(self) -> bool {
        matches!(self, Self::Unavailable | Self::TimedOut)
    }
}

async fn confirm_handoff(
    backend: &LibrqbitBackend,
    source: &source_preview::Candidate,
    budget_ms: u64,
    delay_ms: u64,
) -> HandoffOutcome {
    if delay_ms != 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    // Use the same foreground read path as the primary, including the selected file index.
    match source_preview::confirm_candidate(backend, source, Duration::from_millis(budget_ms)).await {
        source_preview::Confirmation::Ready => HandoffOutcome::Ready,
        source_preview::Confirmation::Unavailable => HandoffOutcome::Unavailable,
        source_preview::Confirmation::TimedOut => HandoffOutcome::TimedOut,
        source_preview::Confirmation::Busy => HandoffOutcome::Busy,
    }
}

async fn trial(
    backend: &LibrqbitBackend,
    active: &RankedCandidate,
    alternatives: &[RankedCandidate],
    seen: &HashSet<String>,
    previous_results: &HashMap<String, Outcome>,
    preview_count: usize,
    experiment: Experiment,
) -> Trial {
    let start = Instant::now();
    let progress = Arc::new(Mutex::new(Progress::default()));
    let shared = progress.clone();
    let observer = Arc::new(move |signal| {
        shared
            .lock()
            .unwrap()
            .observe(signal, start, Instant::now())
    });
    let source = &active.source;
    let profile = startup::fast_startup(active.quality);
    let stall_ms = experiment.stall_ms.unwrap_or(profile.stall_ms).into();
    let confirm_at_zero_payload = experiment.confirm_at_zero_payload && profile.confirm_at_zero_payload;
    let active_data = |state: &Progress| state.last_data_ms.is_some_and(|last|
        start.elapsed().as_millis().saturating_sub(last) < 1500);
    let primary_ready = |progress: &Progress| {
        let now = start.elapsed().as_millis();
        let range_flags = i32::from(progress.recent(now, stall_ms))
            | (i32::from(progress.stalled(now, stall_ms)) << 1);
        if experiment.confirm_stalled_range && startup::stalled_range_allows_handoff(range_flags, 0) {
            return false;
        }
        if experiment.adaptive_probes.is_some() {
            active_data(progress)
        } else {
            startup::primary_blocks_handoff(confirm_at_zero_payload,
                progress.metadata_ms.is_some(), confirm_at_zero_payload && progress.received_bytes > 0)
        }
    };
    let counts = Cell::new((0, 0));
    let mut adaptive_pending = experiment.adaptive_probes.is_some();
    let adaptive = async {
        let ramp = experiment.adaptive_probes?;
        first_source::race_backups(backend, active, alternatives, ramp, || {
            let state = progress.lock().unwrap();
            (state.metadata_ms.is_some(), active_data(&state))
        }, &counts).await
    };
    let mut batch = Vec::new();
    if preview_count > 0 {
        let mut distinct = HashSet::new();
        let mut shortlist: Vec<_> = alternatives.iter().collect();
        if profile.progress_limit_ms.is_some() {
            shortlist.sort_by_key(|candidate| candidate.quality != active.quality);
        }
        shortlist.retain(|candidate| {
            candidate.source.hash != source.hash && !seen.contains(&candidate.source.hash)
                && distinct.insert(candidate.source.hash.as_str())
        });
        if experiment.diverse_previews {
            reserve_preview_for_another_provider(&mut shortlist, active, preview_count, profile.progress_limit_ms.is_some());
        }
        batch.extend(shortlist.into_iter().take(preview_count + usize::from(experiment.refill_preview_slots))
            .map(|candidate| candidate.source.clone()));
    }
    let planned_previews = batch.iter().take(preview_count).map(|candidate| candidate.id.clone()).collect();
    let mut peak_preview_slots = batch.len().min(preview_count);
    let mut previews = Vec::new();
    let alternative_ids: HashSet<_> = alternatives
        .iter()
        .filter(|candidate| profile.progress_limit_ms.is_none() || candidate.quality == active.quality)
        .map(|candidate| candidate.source.id.as_str())
        .collect();
    let wave_candidates = if experiment.stream_preview_results {
        batch.drain(..).map(|candidate| source_preview::WaveCandidate {
            eligible: alternative_ids.contains(candidate.id.as_str()), candidate,
        }).collect()
    } else { Vec::new() };
    let now = Instant::now();
    let fresh_payload_for_ms = previous_results.values()
        .filter(|result| result.payload_ready && alternative_ids.contains(result.id.as_str()))
        .map(|result| PREVIEW_MAX_AGE_MS.saturating_sub(now.saturating_duration_since(result.checked_at).as_millis() as u64))
        .max().unwrap_or_default();
    let mut streamed_previews = source_preview::Wave::new(
        backend, wave_candidates, preview_count, experiment.refill_preview_slots, fresh_payload_for_ms,
    );
    let mut pending_previews = !batch.is_empty();
    let probe = source_preview::batch(backend, batch);
    let primary = backend.measure_source(
        source,
        observer,
        experiment.observe_source_ms.or(profile.progress_limit_ms)
            .map(|ms| Duration::from_millis(ms) + Duration::from_secs(1)),
    );
    tokio::pin!(probe, primary, adaptive);
    let mut ticks = tokio::time::interval(Duration::from_millis(100));
    let mut verified_at = None;
    let mut confirmation = FuturesUnordered::new();
    let mut handoffs: Vec<Handoff> = Vec::new();
    let mut primary_end = None;
    let reason = loop {
        let legacy_previews_allowed = !adaptive_pending && (experiment.adaptive_probes.is_none()
            || confirmation.is_empty() && !primary_ready(&progress.lock().unwrap()));
        tokio::select! {
            biased;
            result = &mut primary, if primary_end.is_none() => {
                let reason = match result {
                    Ok(result) if result.payload_ready => "probki_dostepne",
                    Ok(result) if result.episode_rejected => "niepotwierdzony_odcinek",
                    Ok(result) if result.metadata_ready && progress.lock().unwrap().file_index.is_none() => "niejednoznaczny_plik",
                    Ok(result) if result.metadata_ready => "brak_danych_z_zakresu",
                    Ok(_) => "niepasujacy_plik",
                    Err(_) => "blad_metadanych_lub_sieci",
                };
                if reason == "probki_dostepne" || confirmation.is_empty() {
                    break reason;
                }
                primary_end = Some(reason);
            }
            Some(outcome) = confirmation.next(), if !confirmation.is_empty() => {
                let handoff = handoffs.last_mut().expect("confirmation has a source");
                handoff.ended_at = Instant::now();
                handoff.outcome = outcome;
                if outcome == HandoffOutcome::Ready {
                    if !primary_ready(&progress.lock().unwrap()) {
                        break "probki_dostepne";
                    }
                    handoff.outcome = HandoffOutcome::PrimaryReady;
                }
                if let Some(reason) = primary_end {
                    break reason;
                }
            }
            backup = &mut adaptive, if adaptive_pending => {
                adaptive_pending = false;
                if let Some(backup) = backup.filter(|_| !primary_ready(&progress.lock().unwrap())) {
                    let now = Instant::now();
                    let budget = experiment.handoff_timeout_ms.unwrap_or(source_preview::HANDOFF_TIMEOUT_MS);
                    verified_at = Some(now);
                    handoffs.push(Handoff { source_id: backup.id.clone(), budget_ms: budget,
                        started_at: now, ended_at: now, outcome: HandoffOutcome::PrimaryReady, refresh: false });
                    confirmation.push(confirm_handoff(backend, backup, budget, experiment.handoff_delay_ms));
                }
            }
            result = &mut probe, if pending_previews && legacy_previews_allowed => {
                pending_previews = false;
                previews = result;
            }
            Some(outcome) = streamed_previews.next(|| {
                if !experiment.defer_preview_refill { return false; }
                let progress = progress.lock().unwrap();
                progress.payload.has_sustained_progress(Instant::now(), None)
            }), if streamed_previews.has_work() && legacy_previews_allowed => {
                peak_preview_slots = peak_preview_slots.max(streamed_previews.pending());
                previews.push(outcome);
            }
            _ = ticks.tick(), if primary_end.is_none() => {
                let now = start.elapsed().as_millis();
                let state = progress.lock().unwrap();
                let checked_now = Instant::now();
                if !confirmation.is_empty() && primary_ready(&state) {
                    confirmation.clear();
                    handoffs.last_mut().expect("confirmation has a source").ended_at = checked_now;
                }
                let fresh = previews.iter().chain(previous_results.values())
                    .filter(|outcome| {
                        alternative_ids.contains(outcome.id.as_str())
                            && !handoffs.iter().any(|handoff| {
                                handoff.outcome.failed() && handoff.source_id == outcome.id
                            })
                            && outcome.has_fresh_payload(checked_now, PREVIEW_MAX_AGE_MS)
                    })
                    .map(|outcome| outcome.checked_at)
                    .min();
                verified_at = verified_at.or(fresh);
                let verified = fresh.is_some();
                let early = experiment.metadata_switch_ms.is_some_and(|threshold| {
                    startup::should_switch_before_metadata(now as u64, threshold, primary_ready(&state),
                        verified || experiment.refresh_expired_previews)
                });
                let budget = experiment.handoff_timeout_ms.map(|limit| {
                    if handoffs.is_empty() {
                        limit
                    } else {
                        limit.min(profile.no_progress_ms.saturating_sub(now as u64))
                    }
                });
                let free_preview_slot = if experiment.stream_preview_results {
                    streamed_previews.pending() < preview_count
                } else { !pending_previews };
                if early && free_preview_slot && confirmation.is_empty()
                    && handoffs.len() < experiment.handoff_candidates.unwrap_or(1)
                    && let Some(budget) = budget.filter(|&budget| budget > 0)
                {
                    let backup = alternatives.iter().filter(|candidate| {
                        candidate.source.hash != source.hash && alternative_ids.contains(candidate.source.id.as_str())
                            && !handoffs.iter().any(|handoff| handoff.source_id == candidate.source.id)
                    }).filter_map(|candidate| {
                        let refresh = previews.iter()
                            .chain(previous_results.get(&candidate.source.id))
                            .filter(|outcome| outcome.payload_ready && outcome.id == candidate.source.id)
                            .filter_map(|outcome| startup::preview_needs_refresh(checked_now.saturating_duration_since(outcome.checked_at).as_millis() as u64))
                            .min()?;
                        (!refresh || (experiment.refresh_expired_previews && !handoffs.iter().any(|handoff| handoff.refresh)))
                            .then_some((candidate, refresh))
                    }).min_by_key(|&(_, refresh)| refresh);
                    if let Some((backup, refresh)) = backup {
                        handoffs.push(Handoff {
                            source_id: backup.source.id.clone(),
                            budget_ms: budget,
                            started_at: checked_now,
                            ended_at: checked_now,
                            outcome: HandoffOutcome::PrimaryReady,
                            refresh,
                        });
                        confirmation.push(confirm_handoff(backend, &backup.source, budget, experiment.handoff_delay_ms));
                    }
                }
                let reason = if let Some(limit) = experiment.observe_source_ms {
                    (now >= u128::from(limit)).then_some("koniec_obserwacji")
                } else if experiment.advance_empty_ms.is_some_and(|threshold| now >= u128::from(threshold))
                    && state.received_bytes == 0
                    && alternatives.iter().any(|candidate| candidate.source.hash != source.hash)
                {
                    Some("no_download_progress")
                } else if early && experiment.handoff_timeout_ms.is_none() {
                    Some("brak_metadanych_gotowa_alternatywa")
                } else {
                    profile.decision_with_payload(now as u64, state.recent(now, stall_ms), state.stalled(now, stall_ms),
                        verified && !(confirm_at_zero_payload && state.received_bytes == 0)
                            && !experiment.confirm_stalled_range, state.first_payload_ms)
                };
                if let Some(reason) = reason {
                    if confirmation.is_empty() {
                        break reason;
                    }
                    primary_end = Some(reason);
                }
            }
        }
    };
    let decided_at = Instant::now();
    if experiment.adaptive_probes.is_some() {
        let (launched, peak) = counts.get();
        println!("adaptive_probes {launched} {peak}");
    }
    if !confirmation.is_empty() {
        handoffs
            .last_mut()
            .expect("confirmation has a source")
            .ended_at = decided_at;
    }
    let state = std::mem::take(&mut *progress.lock().unwrap());
    Trial {
        reason,
        elapsed_ms: decided_at.duration_since(start).as_millis(),
        progress: state,
        previews,
        planned_previews,
        refill_preview: streamed_previews.refill_id().map(str::to_owned),
        peak_preview_slots,
        refill_deferred: streamed_previews.refill_deferred(),
        storage: None,
        started_at: start,
        decided_at,
        verified_at,
        handoffs,
        payload_retry: false,
        preparation: None,
    }
}

fn reserve_preview_for_another_provider(shortlist: &mut [&RankedCandidate], active: &RankedCandidate, slots: usize, favor_same_quality: bool) {
    if slots < 2 || slots >= shortlist.len() || active.provider.is_empty() { return; }
    let (selected, rest) = shortlist.split_at_mut(slots);
    let other_provider = |candidate: &RankedCandidate| {
        !candidate.provider.is_empty() && !candidate.provider.eq_ignore_ascii_case(&active.provider)
    };
    if selected.iter().any(|candidate| other_provider(candidate)) { return; }
    let last = &mut selected[slots - 1];
    let quality = last.quality;
    if let Some(replacement) = rest.iter_mut().find(|candidate| {
        other_provider(candidate) && (!favor_same_quality || candidate.quality == quality)
    }) {
        std::mem::swap(last, replacement);
    }
}

async fn prepare_cache(
    workspace: &std::path::Path,
    backend: &mut Option<LibrqbitBackend>,
    reserve: u64,
) -> Result<(Option<Shortage>, CacheTiming)> {
    let payload = workspace.join("payload");
    let mut timing = CacheTiming::default();
    let checking = Instant::now();
    let shortage = cache_space::check(workspace, reserve, async {
        if let Some(previous) = backend.take() {
            let stopping = Instant::now();
            previous.stop().await;
            drop(previous);
            timing.stop_ms = Some(stopping.elapsed().as_millis());
        }
        let cleaning = Instant::now();
        // This path belongs to this runner's TempDir and never points into Pajdflix's cache.
        if let Err(error) = tokio::fs::remove_dir_all(&payload).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("Nie udało się posprzątać cache testera: {error}");
        }
        timing.cleanup_ms = Some(cleaning.elapsed().as_millis());
    })
    .await?;
    timing.space_ms = checking.elapsed().as_millis()
        .saturating_sub(timing.stop_ms.unwrap_or(0) + timing.cleanup_ms.unwrap_or(0));
    if shortage.is_none() && backend.is_none() {
        let starting = Instant::now();
        *backend = Some(LibrqbitBackend::new(payload).await?.0);
        timing.backend_ms = Some(starting.elapsed().as_millis());
    }
    Ok((shortage, timing))
}

fn next_candidate(
    queue: &[RankedCandidate],
    results: &HashMap<String, Outcome>,
    previous_provider: &str,
) -> usize {
    let now = Instant::now();
    let evidence = |candidate: &RankedCandidate| results.get(&candidate.source.id);
    queue
        .iter()
        .position(|candidate| {
            evidence(candidate)
                .is_some_and(|outcome| outcome.has_fresh_payload(now, PREVIEW_MAX_AGE_MS))
        })
        .or_else(|| {
            queue
                .iter()
                .position(|candidate| evidence(candidate).is_some_and(|outcome| outcome.ready))
        })
        .or_else(|| {
            stream_ranking::torrent_selection::cold_fallback_index(
                previous_provider,
                queue
                    .iter()
                    .map(|candidate| (candidate.provider.as_str(), candidate.seeders)),
            )
        })
        .unwrap_or(0)
}

const HEADER: &str = "seria;polityka;tytul;id;proba;zmiany_zrodla;proby_w_kolejce;zgloszone_zrodla;bledy_dodatkow;szukanie_ms;sondy_wlaczone;dostawca;id_torrenta;indeks_pliku;jakosc;seedery;ranking;rozmiar_zrodla_B;rozmiar_pliku_B;wynik;start_proby_od_poczatku_ms;czas_proby_ms;metadane_ms;zadania_zakresow_ms;pierwsza_probka_ms;poczatek_pliku_ms;koniec_pliku_ms;poczatek_pliku_B;koniec_pliku_B;sondy_zakonczone;sondy_metadane_OK;sondy_dane_OK;sondy_wyniki;wolne_miejsce_B;wymagane_miejsce_B";

fn csv_cell(value: String) -> String {
    let value = if value.trim_start().starts_with(['=', '+', '-', '@']) {
        format!("'{value}")
    } else {
        value
    };
    if value.contains([';', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

struct CaseStats {
    queue: usize,
    discovered: usize,
    failed_addons: usize,
    discover_ms: u128,
    start: Instant,
    experiment: Experiment,
}

#[allow(clippy::too_many_arguments)]
fn record(
    out: &mut BufWriter<File>,
    run: u128,
    case: &Case,
    stats: &CaseStats,
    candidate: Option<&RankedCandidate>,
    number: usize,
    previous_handoffs: usize,
    previous_decision: Option<Instant>,
    preview_count: usize,
    reason: &str,
    result: Option<&Trial>,
) -> Result<()> {
    let opt = |n: Option<u128>| n.map_or_else(String::new, |n| n.to_string());
    let progress = result.map(|trial| &trial.progress);
    let first_data = progress.and_then(|p| p.head_ms.into_iter().chain(p.tail_ms).min());
    let last_data = progress.and_then(|p| p.last_data_ms);
    let category = progress.map(|progress| progress.assessment(reason).category);
    let previews = result
        .map(|trial| trial.previews.as_slice())
        .unwrap_or_default();
    let source = candidate.map(|candidate| &candidate.source);
    let handoffs = result
        .map(|trial| trial.handoffs.as_slice())
        .unwrap_or_default();
    let handoff = handoffs.last();
    let preparation = result.and_then(|trial| trial.preparation.as_ref());
    let confirmed = handoff.filter(|handoff| handoff.outcome == HandoffOutcome::Ready);
    let winner_id = if reason == "probki_dostepne" {
        confirmed
            .map(|handoff| handoff.source_id.clone())
            .or_else(|| source.map(|source| source.id.clone()))
    } else {
        None
    };
    let from_start = |at: Instant| at.saturating_duration_since(stats.start).as_millis();
    let fields = [
        run.to_string(),
        startup::POLICY_VERSION.to_string(),
        case.name.clone(),
        case.id.clone(),
        number.to_string(),
        opt(result.map(|_| {
            (number.saturating_sub(1) + previous_handoffs + usize::from(confirmed.is_some()))
                as u128
        })),
        stats.queue.to_string(),
        stats.discovered.to_string(),
        stats.failed_addons.to_string(),
        stats.discover_ms.to_string(),
        u8::from(preview_count > 0).to_string(),
        candidate.map(|c| c.provider.clone()).unwrap_or_default(),
        source.map(|s| s.hash.clone()).unwrap_or_default(),
        opt(progress
            .and_then(|p| p.file_index)
            .or_else(|| source.and_then(|s| s.file_index))
            .map(|i| i as u128)),
        candidate.map(|c| c.quality.to_owned()).unwrap_or_default(),
        opt(candidate.and_then(|c| c.seeders).map(u128::from)),
        candidate.map(|c| c.score.to_string()).unwrap_or_default(),
        opt(candidate.and_then(|c| c.size).map(u128::from)),
        opt(progress.and_then(|p| p.size).map(u128::from)),
        reason.to_owned(),
        opt(result
            .filter(|r| r.storage.is_none())
            .map(|r| from_start(r.started_at))),
        opt(result.map(|r| r.elapsed_ms)),
        opt(progress.and_then(|p| p.metadata_ms)),
        opt(progress.and_then(|p| p.requested_ms)),
        opt(first_data),
        opt(progress.and_then(|p| p.head_ms)),
        opt(progress.and_then(|p| p.tail_ms)),
        opt(progress.and_then(|p| p.requested_ms.map(|_| p.head_bytes as u128))),
        opt(progress.and_then(|p| p.requested_ms.map(|_| p.tail_bytes as u128))),
        opt(result.map(|_| previews.len() as u128)),
        opt(result.map(|_| previews.iter().filter(|p| p.ready).count() as u128)),
        opt(result.map(|_| previews.iter().filter(|p| p.payload_ready).count() as u128)),
        previews
            .iter()
            .map(|p| {
                format!(
                    "{}={}",
                    p.id,
                    if p.payload_ready {
                        "dane"
                    } else if p.ready {
                        "metadane"
                    } else {
                        "brak"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(" | "),
        opt(result
            .and_then(|r| r.storage)
            .map(|space| space.available_bytes.into())),
        opt(result
            .and_then(|r| r.storage)
            .map(|space| space.required_bytes.into())),
        opt(stats.experiment.metadata_switch_ms.map(u128::from)),
        opt(stats.experiment.observe_source_ms.map(u128::from)),
        stats
            .experiment
            .stall_ms
            .unwrap_or_else(|| candidate.map_or(FAST_STALL_MS, |candidate| startup::fast_startup(candidate.quality).stall_ms))
            .to_string(),
        preview_count.to_string(),
        opt(result.and_then(|r| r.verified_at).map(from_start)),
        opt(result.map(|r| from_start(r.decided_at))),
        opt(result.filter(|r| r.storage.is_none()).and_then(|r| {
            previous_decision.map(|previous| r.started_at.duration_since(previous).as_millis())
        })),
        previews
            .iter()
            .map(|p| format!("{}={}", p.id, from_start(p.checked_at)))
            .collect::<Vec<_>>()
            .join(" | "),
        opt(stats.experiment.handoff_timeout_ms.map(u128::from)),
        handoff.map(|h| h.source_id.clone()).unwrap_or_default(),
        handoff
            .map(|h| h.outcome.label().to_owned())
            .unwrap_or_default(),
        opt(handoff.map(|h| from_start(h.started_at))),
        opt(handoff.map(|h| from_start(h.ended_at))),
        winner_id.unwrap_or_default(),
        opt(stats
            .experiment
            .handoff_timeout_ms
            .map(|_| stats.experiment.handoff_candidates.unwrap_or(1) as u128)),
        opt(result.map(|_| handoffs.len() as u128)),
        if handoffs.is_empty() {
            String::new()
        } else {
            serde_json::Value::Array(
                handoffs
                    .iter()
                    .map(|h| {
                        serde_json::json!({
                            "zrodlo": h.source_id,
                            "wynik": h.outcome.label(),
                            "budzet_ms": h.budget_ms,
                            "start_ms": from_start(h.started_at),
                            "koniec_ms": from_start(h.ended_at),
                        })
                    })
                    .collect(),
            )
            .to_string()
        },
        progress.and_then(|p| p.filename.clone()).unwrap_or_default(),
        category.unwrap_or_default().to_owned(),
        opt(result.and_then(|trial| last_data.map(|ms| trial.elapsed_ms.saturating_sub(ms)))),
        opt(result.map(|trial| u128::from(trial.payload_retry))),
        opt(progress.and_then(|p| p.first_data_ms)),
        opt(progress.and_then(|p| p.requested_ms.map(|_| p.received_bytes as u128))),
        result.map(|trial| trial.planned_previews.join(" | ")).unwrap_or_default(),
        u8::from(stats.experiment.diverse_previews).to_string(),
        u8::from(stats.experiment.stream_preview_results).to_string(),
        result.and_then(|trial| trial.refill_preview.clone()).unwrap_or_default(),
        opt(result.map(|trial| trial.peak_preview_slots as u128)),
        opt(result.map(|trial| u128::from(trial.refill_deferred))),
        opt(result.map(|_| handoffs.iter().filter(|handoff| handoff.refresh).count() as u128)),
        opt(preparation.and_then(|timing| timing.previous_unwind_ms)),
        opt(preparation.and_then(|timing| timing.previous_write_ms)),
        opt(preparation.map(|timing| timing.selection_ms)),
        opt(preparation.map(|timing| timing.cache.space_ms)),
        opt(preparation.and_then(|timing| timing.cache.stop_ms)),
        opt(preparation.and_then(|timing| timing.cache.cleanup_ms)),
        opt(preparation.and_then(|timing| timing.cache.backend_ms)),
    ];
    // The rank is a signed integer generated by the shared policy.
    let row = fields
        .into_iter()
        .enumerate()
        .map(
            |(index, value)| {
                if index == 16 { value } else { csv_cell(value) }
            },
        )
        .collect::<Vec<_>>()
        .join(";");
    writeln!(out, "{row}")?;
    out.flush()?;
    if let Some(result) = result {
        eprintln!(
            "{} | próba {number} | {reason} | {} ms",
            case.id, result.elapsed_ms
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "--verify-playback-policy") {
        ensure!(args.next().is_some_and(|arg| arg == "--csv"), "Podaj --csv wynik.csv");
        let path = args.next().context("Podaj ścieżkę CSV")?;
        ensure!(args.next().is_none(), "Nieoczekiwane dodatkowe argumenty");
        return playback_checks::verify(std::path::Path::new(&path));
    }
    let Some(options) = Options::parse()? else {
        println!("{HELP}");
        println!("Local fixtures: --first-source-probes PARALLEL,RESERVE,WINDOW_MS");
        println!("Local fixtures: --fixture-observe-ms MS, --adaptive-probes current|fixed|jump|fast|six|metadata|wide|gradual|3-to-6|6-to-9|9-to-12 [--handoff-delay-ms MS]");
        return Ok(());
    };
    let mut suite: Suite =
        serde_json::from_slice(&fs::read(&options.suite).context("Nie można odczytać zestawu")?)
            .context("Niepoprawny JSON zestawu")?;
    ensure!(
        !suite.cases.is_empty(),
        "Zestaw nie zawiera filmów ani odcinków"
    );
    for case in &suite.cases {
        case.validate()?;
    }
    let local_experiment = options.experiment.fixture_observation
        || options.first_source.is_some() || options.experiment.adaptive_probes.is_some()
        || options.experiment.handoff_delay_ms != 0;
    ensure!(!local_experiment || suite.addons.is_empty(),
        "The first-source experiment requires a local fixture without addons");
    if !options.rank_only {
        // The console is a separate, opt-in process. The desktop VPN policy is not imported.
        enginefs::torrent_admission::install_preview(Arc::new(|_| Box::pin(async { Ok(()) })))?;
    }
    let run = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let mut out = BufWriter::new(
        File::options()
            .write(true)
            .create_new(true)
            .open(&options.csv)
            .context("Nie można utworzyć CSV. Wskaż nową nazwę pliku i istniejący katalog.")?,
    );
    writeln!(
        out,
        "\u{feff}{HEADER};prog_braku_metadanych_ms;limit_obserwacji_ms;prog_zastoju_ms;limit_sond;pierwsza_gotowa_alternatywa_od_poczatku_ms;decyzja_od_poczatku_ms;przerwa_od_poprzedniej_decyzji_ms;sondy_zakonczone_od_poczatku_ms;limit_potwierdzenia_ms;zrodlo_potwierdzane;wynik_potwierdzenia;start_potwierdzenia_od_poczatku_ms;koniec_potwierdzenia_od_poczatku_ms;zrodlo_wygrywajace;maks_potwierdzen;liczba_potwierdzen;potwierdzenia_json;rzeczywisty_plik;klasa_proby;od_ostatnich_danych_ms;ponowienie_po_danych;pierwsze_dane_wideo_ms;odebrane_dane_wideo_B;planowane_sondy;rozni_dostawcy_sond;sondy_wczesne_wyniki;sonda_uzupelniajaca;maks_rownoczesnych_sond;odroczona_sonda;potwierdzenia_wygaslych_sond;domkniecie_poprzedniej_proby_ms;zapis_poprzedniej_proby_ms;wybor_zrodla_ms;sprawdzenie_miejsca_ms;zatrzymanie_silnika_ms;sprzatanie_ms;uruchomienie_silnika_ms"
    )?;
    let mut snapshot = Vec::new();
    for case in &mut suite.cases {
        let case_start = Instant::now();
        let client = catalog::client()?;
        let found = catalog::discover(&client, &suite.addons, case).await;
        let all_addons_failed =
            found.failed_addons > 0 && found.failed_addons == suite.addons.len();
        if options.save_suite.is_some() && !all_addons_failed {
            snapshot.push(serde_json::json!({
                "id": &case.id,
                "name": &case.name,
                "kind": &case.kind,
                "quality": &case.quality,
                "version": &case.version,
                "episode_air_date": case.episode_air_date,
                "absolute_episode": case.absolute_episode,
                "streams": &found.streams,
            }));
        }
        let discovered = found.streams.len();
        let mut queue = catalog::rank(found.streams, case, options.ranking);
        if local_experiment {
            first_source::validate_loopback(&queue)?;
        }
        let stats = CaseStats {
            queue: queue.len(),
            discovered,
            failed_addons: found.failed_addons,
            discover_ms: case_start.elapsed().as_millis(),
            start: case_start,
            experiment: options.experiment,
        };
        if queue.is_empty() {
            let reason = if discovered == 0 && all_addons_failed {
                "dodatki_nie_odpowiedzialy"
            } else {
                "brak_zgodnych_zrodel"
            };
            record(
                &mut out,
                run,
                case,
                &stats,
                None,
                0,
                0,
                None,
                if options.rank_only {
                    0
                } else {
                    options.preview_count
                },
                reason,
                None,
            )?;
        }
        if !options.rank_only {
            let directory = tempfile::tempdir()?;
            let mut backend = None;
            let (mut seen, mut results) = (HashSet::new(), HashMap::new());
            let mut provider = String::new();
            let mut previous_decision = None;
            let mut previous_unwind_ms = None;
            let mut previous_write_ms = None;
            let mut confirmed_handoffs = 0;
            let mut retry = None;
            let mut any_ready = false;
            for number in 1..=options.max_attempts {
                if queue.is_empty() && retry.is_none() { break; }
                let checking = Instant::now();
                let (storage, cache) =
                    prepare_cache(directory.path(), &mut backend, SYSTEM_RESERVE).await?;
                let selection_start = Instant::now();
                if number == 1 && storage.is_none()
                    && let (Some(config), Some(engine)) = (options.first_source, backend.as_ref())
                {
                    let selection = first_source::select(engine, &queue, config).await;
                    println!("first_source_probe {} {} {} {}", selection.rank + 1,
                        selection.launched, u8::from(selection.confirmed), selection.elapsed_ms);
                    queue[..=selection.rank].rotate_right(1);
                }
                let retrying = queue.is_empty();
                let active = if retrying {
                    let Some(candidate) = retry.take() else { break; };
                    candidate
                } else {
                    queue.remove(next_candidate(&queue, &results, &provider))
                };
                let selection_ms = selection_start.elapsed().as_millis();
                let mut result = if storage.is_some() {
                    Trial {
                        reason: "storage_full",
                        elapsed_ms: checking.elapsed().as_millis(),
                        progress: Progress::default(),
                        previews: Vec::new(),
                        planned_previews: Vec::new(),
                        refill_preview: None,
                        peak_preview_slots: 0,
                        refill_deferred: false,
                        storage,
                        started_at: checking,
                        decided_at: Instant::now(),
                        verified_at: None,
                        handoffs: Vec::new(),
                        payload_retry: false,
                        preparation: None,
                    }
                } else {
                    trial(
                        backend
                            .as_ref()
                            .context("Nie uruchomiono silnika testera")?,
                        &active,
                        &queue,
                        &seen,
                        &results,
                        options.preview_count,
                        if number == 1 { options.experiment } else { Experiment {
                            adaptive_probes: None, ..options.experiment
                        } },
                    )
                    .await
                };
                let returned = Instant::now();
                result.preparation = Some(AttemptPreparation {
                    selection_ms,
                    cache, previous_unwind_ms, previous_write_ms,
                });
                result.payload_retry = retrying;
                previous_unwind_ms = Some(returned.duration_since(result.decided_at).as_millis());
                let writing = Instant::now();
                record(
                    &mut out,
                    run,
                    case,
                    &stats,
                    Some(&active),
                    number,
                    confirmed_handoffs,
                    previous_decision,
                    options.preview_count,
                    result.reason,
                    Some(&result),
                )?;
                previous_write_ms = Some(writing.elapsed().as_millis());
                if let Some(storage) = storage {
                    if let Some(backend) = backend.take() {
                        backend.stop().await;
                    }
                    println!("{}", options.csv.display());
                    bail!("{}", storage.message());
                }
                if result.reason == "probki_dostepne" {
                    if !options.all { break; }
                    any_ready = true;
                    retry = None;
                } else if options.retry_payload && !retrying && !any_ready && retry.is_none()
                    && result.progress.assessment(result.reason).category == "payload_observed"
                {
                    retry = Some(active.clone());
                }
                seen.insert(active.source.hash);
                previous_decision = Some(result.decided_at);
                for outcome in result.previews {
                    seen.insert(outcome.hash.clone());
                    results.insert(outcome.id.clone(), outcome);
                }
                provider = active.provider;
                for handoff in result.handoffs {
                    if handoff.outcome.failed() || handoff.outcome == HandoffOutcome::Ready {
                        results.remove(&handoff.source_id);
                    }
                    if handoff.outcome == HandoffOutcome::Ready
                        && let Some(index) = queue
                            .iter()
                            .position(|candidate| candidate.source.id == handoff.source_id)
                    {
                        let confirmed = queue.remove(index);
                        seen.insert(confirmed.source.hash);
                        provider = confirmed.provider;
                        confirmed_handoffs += 1;
                    }
                }
            }
            if let Some(backend) = backend {
                backend.stop().await;
            }
        } else {
            for (index, candidate) in queue.iter().take(options.max_attempts).enumerate() {
                record(
                    &mut out,
                    run,
                    case,
                    &stats,
                    Some(candidate),
                    index + 1,
                    0,
                    None,
                    0,
                    "ranking",
                    None,
                )?;
            }
        }
    }
    out.flush()?;
    println!("{}", options.csv.display());
    if let Some(path) = options.save_suite {
        ensure!(
            !snapshot.is_empty(),
            "Żaden przypadek nie otrzymał odpowiedzi dodatku. Zapisano CSV bez zestawu do porównania."
        );
        if snapshot.len() < suite.cases.len() {
            eprintln!(
                "Przypadki w zapisanym zestawie: {} z {}",
                snapshot.len(),
                suite.cases.len()
            );
        }
        let file = File::options().write(true).create_new(true).open(&path)?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, &serde_json::json!({ "cases": snapshot }))?;
        writer.flush()?;
        println!("{}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_payload_keeps_the_attempt_until_the_first_frame_deadline() {
        let start = Instant::now();
        let mut progress = Progress::default();
        let threshold = startup::PAYLOAD_PROGRESS_BYTES as usize;
        progress.observe(SourceProbeEvent::VideoData { bytes: threshold - 1 }, start, start + Duration::from_secs(1));
        assert_eq!(progress.first_payload_ms, None);
        progress.observe(SourceProbeEvent::VideoData { bytes: 1 }, start, start + Duration::from_millis(33_214));
        progress.observe(SourceProbeEvent::VideoData { bytes: threshold }, start, start + Duration::from_secs(36));

        assert_eq!(progress.first_payload_ms, Some(33_214));
        let profile = startup::fast_startup("1080p");
        assert_eq!(profile.decision_with_payload(35_217, false, false, false, progress.first_payload_ms), None);
        assert_eq!(
            profile.decision_with_payload(41_214, false, false, false, progress.first_payload_ms),
            Some("video_start_timeout"),
        );
    }

    #[test]
    fn diverse_previews_replace_only_the_last_slot_in_the_quality_group() {
        let case: Case = serde_json::from_value(serde_json::json!({"id":"tt1234567","kind":"movie","name":"Test"})).unwrap();
        let streams = ["A", "A", "A", "A", "B", "B"].into_iter().enumerate().map(|(index, provider)| {
            serde_json::from_value(serde_json::json!({
                "infoHash": format!("{index:040x}"), "fileIdx": 0, "provider": provider,
                "name": if index == 4 { "720p WEB-DL" } else { "1080p WEB-DL" }
            })).unwrap()
        }).collect();
        let ranked = catalog::rank(streams, &case, stream_ranking::RankingMode::Original);
        let mut shortlist: Vec<_> = ranked.iter().skip(1).collect();
        reserve_preview_for_another_provider(&mut shortlist, &ranked[0], 3, true);
        assert_eq!(shortlist[..3].iter().map(|candidate| &candidate.source.id).collect::<Vec<_>>(),
            vec![&ranked[1].source.id, &ranked[2].source.id, &ranked[5].source.id]);
    }

    #[test]
    fn csv_marks_retried_sources_that_produced_data_before_timing_out() {
        let case: Case = serde_json::from_value(serde_json::json!({"id":"tt1234567","kind":"movie","name":"Test"})).unwrap();
        let now = Instant::now();
        let stats = CaseStats { queue: 1, discovered: 1, failed_addons: 0, discover_ms: 0, start: now, experiment: Experiment::default() };
        let result = Trial {
            reason: "video_start_timeout", elapsed_ms: 25_000,
            progress: Progress { requested_ms: Some(200), first_data_ms: Some(900), last_data_ms: Some(1_000), received_bytes: 131_072, ..Default::default() },
            previews: Vec::new(), planned_previews: Vec::new(), refill_preview: None, peak_preview_slots: 0,
            refill_deferred: false,
            storage: None, started_at: now, decided_at: now,
            verified_at: None, handoffs: Vec::new(), payload_retry: true, preparation: None,
        };
        let mut out = BufWriter::new(tempfile::tempfile().unwrap());
        record(&mut out, 1, &case, &stats, None, 2, 0, None, 0, result.reason, Some(&result)).unwrap();
        let mut file = out.into_inner().unwrap();
        std::io::Seek::rewind(&mut file).unwrap();
        let mut row = String::new();
        std::io::Read::read_to_string(&mut file, &mut row).unwrap();
        assert!(row.contains(";payload_observed;24000;1;900;131072;;0;0;;0;0;0;"), "{row}");
    }

    #[tokio::test]
    async fn storage_refusal_does_not_start_torrent_backend() {
        let directory = tempfile::tempdir().unwrap();
        let payload = directory.path().join("payload");
        fs::create_dir(&payload).unwrap();
        fs::write(payload.join("stale"), b"test payload").unwrap();
        let mut backend = None;
        let (shortage, timing) = prepare_cache(directory.path(), &mut backend, u64::MAX)
            .await
            .unwrap();
        let shortage = shortage.unwrap();
        assert!(timing.cleanup_ms.is_some() && timing.backend_ms.is_none());
        assert_eq!(shortage.required_bytes, u64::MAX);
        assert!(shortage.available_bytes < shortage.required_bytes);
        assert!(backend.is_none());
        assert!(!payload.exists());
    }
}
