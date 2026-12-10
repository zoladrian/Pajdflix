use anyhow::{Context, Result, ensure};
use enginefs::{backend::librqbit::LibrqbitBackend, source_preview::{Candidate, WaveCandidate, adaptive_wave}};
use futures::{StreamExt, stream::FuturesUnordered};
use std::{cell::Cell, collections::HashSet, str::FromStr, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use stream_ranking::startup::{ADAPTIVE_PREVIEW_LIMIT, adaptive_preview_width};

use crate::catalog::RankedCandidate;

const SLOT_BUDGET: Duration = Duration::from_millis(1_250);

#[derive(Clone, Copy)]
pub enum Ramp {
    Current,
    Fixed,
    Jump,
    Fast,
    Six,
    Metadata,
    Wide,
    Gradual,
    Step { initial: usize, maximum: usize },
}

impl FromStr for Ramp {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "current" => Self::Current,
            "fixed" => Self::Fixed,
            "jump" => Self::Jump,
            "fast" => Self::Fast,
            "six" => Self::Six,
            "metadata" => Self::Metadata,
            "wide" => Self::Wide,
            "gradual" => Self::Gradual,
            "3-to-6" => Self::Step { initial: 3, maximum: 6 },
            "6-to-9" => Self::Step { initial: 6, maximum: 9 },
            "9-to-12" => Self::Step { initial: 9, maximum: 12 },
            _ => anyhow::bail!("Unknown adaptive probe schedule {value}"),
        })
    }
}

impl Ramp {
    fn maximum(self) -> usize {
        match self {
            Self::Current => ADAPTIVE_PREVIEW_LIMIT,
            Self::Step { maximum, .. } => maximum,
            _ => 9,
        }
    }

    fn width(self, elapsed_ms: u128, has_metadata: bool) -> usize {
        match self {
            Self::Current => adaptive_preview_width(elapsed_ms as u64),
            Self::Fixed => 3,
            Self::Wide => 9,
            Self::Jump => {
                if elapsed_ms >= 1250 {
                    9
                } else {
                    3
                }
            }
            Self::Fast => match elapsed_ms {
                0..=749 => 3,
                750..=1_499 => 5,
                _ => 9,
            },
            Self::Six => if elapsed_ms >= 1_500 { 9 } else { 6 },
            Self::Step { initial, maximum } => {
                if elapsed_ms >= 1_500 { maximum } else { initial }
            }
            Self::Metadata if elapsed_ms >= 1250 && !has_metadata => 9,
            Self::Metadata | Self::Gradual => {
                if elapsed_ms >= 2500 {
                    9
                } else if elapsed_ms >= 1250 {
                    5
                } else {
                    3
                }
            }
        }
    }
}

pub async fn race_backups<'a>(
    engine: &LibrqbitBackend,
    primary: &RankedCandidate,
    alternatives: &'a [RankedCandidate],
    ramp: Ramp,
    state: impl Fn() -> (bool, bool),
    counts: &Cell<(usize, usize)>,
) -> Option<&'a Candidate> {
    if matches!(ramp, Ramp::Current) {
        let candidates = alternatives.iter()
            .filter(|candidate| !candidate.source.hash.eq_ignore_ascii_case(&primary.source.hash))
            .map(|candidate| WaveCandidate {
                candidate: candidate.source.clone(),
                eligible: candidate.quality == primary.quality,
            }).collect();
        let mut winner = None;
        let stats = adaptive_wave(engine, candidates, 0, Default::default(), || state().1, |outcome, _| {
            if outcome.payload_ready {
                winner = Some(outcome.id);
                return false;
            }
            true
        }).await;
        counts.set((stats.launched, stats.peak_pending));
        return alternatives.iter()
            .find(|candidate| winner.as_deref() == Some(candidate.source.id.as_str()))
            .map(|candidate| &candidate.source);
    }
    let start = Instant::now();
    let deadline = start + Duration::from_secs(4);
    let mut hashes = HashSet::from([primary.source.hash.to_ascii_lowercase()]);
    let mut candidates = alternatives
        .iter()
        .filter(|candidate| candidate.quality == primary.quality)
        .filter(|candidate| hashes.insert(candidate.source.hash.to_ascii_lowercase()))
        .take(ramp.maximum())
        .enumerate()
        .peekable();
    let mut pending = FuturesUnordered::new();
    while Instant::now() < deadline {
        let (has_metadata, has_data) = state();
        if has_data {
            break;
        }
        let width = ramp.width(start.elapsed().as_millis(), has_metadata);
        for (rank, candidate) in candidates
            .by_ref()
            .take(width.saturating_sub(pending.len()))
        {
            pending
                .push(async move { (candidate, probe_candidate(engine, rank, candidate).await.1) });
            let (launched, peak) = counts.get();
            counts.set((launched + 1, peak.max(pending.len())));
        }
        if pending.is_empty() && candidates.peek().is_none() {
            break;
        }
        tokio::select! {
            Some((candidate, ready)) = pending.next(), if !pending.is_empty() => {
                if ready && !state().1 {
                    return Some(&candidate.source);
                }
            }
            _ = tokio::time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(25))) => {}
        }
    }
    None
}

#[derive(Clone, Copy)]
pub struct Config {
    parallel: usize,
    reserve: usize,
    window: Duration,
}

impl FromStr for Config {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let fields: Vec<_> = value.split(',').collect();
        let [parallel, reserve, window_ms] = fields.as_slice() else {
            anyhow::bail!("Expected PARALLEL,RESERVE,WINDOW_MS");
        };
        let (parallel, reserve, window_ms) =
            (parallel.parse()?, reserve.parse()?, window_ms.parse()?);
        ensure!(
            (1..=10).contains(&parallel) && reserve <= 5 && (1..=4000).contains(&window_ms),
            "Expected 1–10 parallel, 0–5 reserve and a window of 1–4000 ms"
        );
        Ok(Self {
            parallel,
            reserve,
            window: Duration::from_millis(window_ms),
        })
    }
}

pub struct Selection {
    pub rank: usize,
    pub launched: usize,
    pub confirmed: bool,
    pub elapsed_ms: u128,
}

pub fn validate_loopback(queue: &[RankedCandidate]) -> Result<()> {
    for candidate in queue {
        ensure!(
            !candidate.source.trackers.is_empty(),
            "A local tracker is required"
        );
        for tracker in &candidate.source.trackers {
            let url = reqwest::Url::parse(tracker).context("Invalid fixture tracker")?;
            ensure!(
                url.scheme() == "http" && url.host_str() == Some("127.0.0.1"),
                "First-source fixtures require HTTP trackers on 127.0.0.1"
            );
        }
    }
    Ok(())
}

pub async fn select(
    engine: &LibrqbitBackend,
    queue: &[RankedCandidate],
    config: Config,
) -> Selection {
    let start = Instant::now();
    let deadline = start + config.window;
    let mut hashes = HashSet::new();
    let mut candidates = queue
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.quality == queue[0].quality)
        .filter(|(_, candidate)| hashes.insert(candidate.source.hash.to_ascii_lowercase()))
        .take(config.parallel + config.reserve);
    let probe = |(rank, candidate)| probe_candidate(engine, rank, candidate);
    let mut pending: FuturesUnordered<_> = candidates
        .by_ref()
        .take(config.parallel)
        .map(probe)
        .collect();
    let mut launched = pending.len();
    let mut winner = None;
    while let Ok(Some((rank, ready))) = timeout_at(deadline, pending.next()).await {
        if ready {
            winner = Some(rank);
            break;
        }
        if Instant::now() < deadline
            && let Some(candidate) = candidates.next()
        {
            pending.push(probe(candidate));
            launched += 1;
        }
    }
    Selection {
        rank: winner.unwrap_or(0),
        launched,
        confirmed: winner.is_some(),
        elapsed_ms: start.elapsed().as_millis(),
    }
}

async fn probe_candidate(
    engine: &LibrqbitBackend,
    rank: usize,
    candidate: &RankedCandidate,
) -> (usize, bool) {
    let ready = timeout(SLOT_BUDGET, engine.preview_source(&candidate.source))
        .await
        .is_ok_and(|result| {
            result.is_ok_and(|sample| sample.payload_ready && !sample.episode_rejected)
        });
    (rank, ready)
}
