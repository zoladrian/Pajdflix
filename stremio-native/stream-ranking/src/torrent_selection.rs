use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const HEALTH_TTL: Duration = Duration::from_secs(90);
const WINDOW: Duration = Duration::from_secs(12);
const SAMPLE_INTERVAL: Duration = Duration::from_secs(3);
const PREPARATION_SECONDS: f64 = 15.0;
const MAX_OBSERVATIONS: usize = 128;

#[derive(Clone, Copy, Debug, Default)]
pub struct TorrentHealth {
    pub verified_seeds: Option<u32>,
    pub dht_peers: Option<u32>,
    pub tracker_seeds_average: Option<f64>,
    pub connected_peers: Option<u64>,
    pub metadata_ready: Option<bool>,
}

impl TorrentHealth {
    pub fn availability(self) -> u8 {
        if self.verified_seeds.is_some_and(|seeds| seeds > 0) {
            3
        } else if self.connected_peers.is_some_and(|peers| peers > 0) {
            2
        } else if self.dht_peers.is_some_and(|peers| peers > 0)
            || self.tracker_seeds_average.is_some_and(|seeds| seeds > 0.0)
        {
            1
        } else if self.connected_peers == Some(0) && self.metadata_ready == Some(true) {
            0
        } else {
            1
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Transfer {
    pub downloaded: u64,
    pub length: u64,
    pub bytes_per_second: f64,
}

impl Transfer {
    pub fn eta(self, reuse_progress: bool) -> Option<f64> {
        if self.length == 0 || !self.bytes_per_second.is_finite() || self.bytes_per_second <= 0.0 {
            return None;
        }
        let remaining = if reuse_progress {
            self.length.saturating_sub(self.downloaded)
        } else {
            self.length
        };
        Some(remaining as f64 / self.bytes_per_second)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Observation {
    pub health: TorrentHealth,
    pub transfer: Option<Transfer>,
}

impl Observation {
    pub fn trial_eta(self) -> Option<f64> {
        if self.health.availability() == 0 {
            return None;
        }
        Some(self.transfer?.eta(false)? + PREPARATION_SECONDS)
    }
}

#[derive(Default)]
pub struct TorrentHealthChecker {
    observations: HashMap<String, (Instant, Observation)>,
}

impl TorrentHealthChecker {
    pub fn record(&mut self, key: String, now: Instant, observation: Observation) {
        self.observations
            .retain(|_, (time, _)| now.saturating_duration_since(*time) < HEALTH_TTL);
        if self.observations.len() >= MAX_OBSERVATIONS
            && let Some(key) = self
                .observations
                .iter()
                .min_by_key(|(_, (time, _))| *time)
                .map(|(key, _)| key.clone())
        {
            self.observations.remove(&key);
        }
        self.observations.insert(key, (now, observation));
    }

    pub fn observation(&self, key: &str, now: Instant) -> Observation {
        self.observations
            .get(key)
            .filter(|(time, _)| now.saturating_duration_since(*time) < HEALTH_TTL)
            .map(|(_, observation)| *observation)
            .unwrap_or_default()
    }
}

pub fn candidate_order(left: Observation, right: Observation) -> std::cmp::Ordering {
    match (left.trial_eta(), right.trial_eta()) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => right.health.availability().cmp(&left.health.availability()),
    }
}

/// Prefer a different provider after a failed cold start. Addon counts only
/// break ties between alternatives in broad bands, preserving rank within a band.
pub fn prefer_untried_swarms<T>(candidates: &mut [T], was_tried: impl Fn(&T) -> bool) {
    candidates.sort_by_key(was_tried);
}

#[test]
fn automatic_fallback_keeps_a_previous_swarm_behind_new_sources() {
    let mut ranked = [("same", "other-provider"), ("new-1", "A"), ("same", "other-file"), ("new-2", "B")];
    prefer_untried_swarms(&mut ranked, |(hash, _)| *hash == "same");
    assert_eq!(ranked, [("new-1", "A"), ("new-2", "B"), ("same", "other-provider"), ("same", "other-file")]);
}

pub fn cold_fallback_index<'a>(
    previous_provider: &str,
    candidates: impl IntoIterator<Item = (&'a str, Option<u32>)>,
) -> Option<usize> {
    if previous_provider.is_empty() {
        return None;
    }
    candidates.into_iter().enumerate()
        .filter(|(_, (provider, _))| !provider.is_empty() && *provider != previous_provider)
        .min_by_key(|(index, (_, seeders))| (std::cmp::Reverse(match seeders {
            Some(20..) => 4,
            Some(5..=19) => 3,
            Some(1..=4) => 2,
            None => 1,
            Some(0) => 0,
        }), *index))
        .map(|(index, _)| index)
}

#[cfg(test)]
#[test]
fn cold_fallback_rotates_provider_and_uses_reported_seeder_bands() {
    assert_eq!(
        cold_fallback_index("comet", [
            ("comet", None), ("comet", None), ("comet", None), ("comet", None),
            ("comet", None), ("torrentio", Some(2)), ("torrentio", Some(18)),
        ]),
        Some(6)
    );
    assert_eq!(cold_fallback_index("comet", [("comet", Some(999))]), None);
    assert_eq!(cold_fallback_index("comet", [("other", Some(20)), ("other", Some(999))]), Some(0));
}

pub fn retain_unique<T, K: Eq + std::hash::Hash>(
    candidates: &mut Vec<T>,
    key: impl Fn(&T) -> Option<K>,
) {
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|candidate| key(candidate).is_none_or(|key| seen.insert(key)));
}

#[path = "episodes.rs"]
mod episodes;

pub use episodes::{EpisodeMatch, EpisodeTarget, episode_title_agrees, episode_title_conflicts, is_short_clip_for_episode, runtime_minutes};

pub const PLAYBACK_EPISODE_QUERY: &str = "pajdflix-episode";
pub const PLAYBACK_EPISODE_DATE_QUERY: &str = "pajdflix-episode-date";
pub const PLAYBACK_SERIES_NAME_QUERY: &str = "pajdflix-series-name";

pub fn mismatched_episode(video_id: &str, filename: &str) -> bool {
    EpisodeTarget::from_video_id(video_id)
        .is_some_and(|target| target.matches(filename) == EpisodeMatch::Mismatch)
}

pub fn should_switch(current: Transfer, alternative: Observation, strikes: u8) -> bool {
    if strikes < 3 || current.length == 0 || current.downloaded >= current.length.div_ceil(4) {
        return false;
    }
    let Some(alternative_eta) = alternative.trial_eta() else {
        return false;
    };
    if current.bytes_per_second == 0.0 {
        return true;
    }
    current.eta(true).is_some_and(|current_eta| {
        alternative_eta <= current_eta * 0.75 && alternative_eta + 30.0 <= current_eta
    })
}

#[derive(Default)]
pub struct DownloadPerformanceMonitor {
    points: VecDeque<(Instant, u64)>,
    length: Option<u64>,
    strikes: u8,
    last_evaluation: Option<Instant>,
}

impl DownloadPerformanceMonitor {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe(&mut self, now: Instant, downloaded: u64, length: u64) -> Option<Transfer> {
        if self.length != Some(length)
            || self.points.back().is_some_and(|(time, previous)| {
                downloaded < *previous || now.saturating_duration_since(*time) > SAMPLE_INTERVAL
            })
        {
            self.reset();
        }
        self.length = Some(length);
        self.points.push_back((now, downloaded));
        while self
            .points
            .get(1)
            .is_some_and(|(time, _)| now.saturating_duration_since(*time) >= WINDOW)
        {
            self.points.pop_front();
        }
        let &(start, previous) = self.points.front()?;
        let elapsed = now.saturating_duration_since(start);
        if self.points.len() < 4 || elapsed < WINDOW || length == 0 {
            return None;
        }
        let bytes = downloaded.saturating_sub(previous);
        if bytes > 0 && bytes < 128 * 1024 {
            // Too little data to trust it as a positive speed measurement.
            return None;
        }
        Some(Transfer {
            downloaded,
            length,
            bytes_per_second: bytes as f64 / elapsed.as_secs_f64(),
        })
    }

    pub fn confirm_slow(&mut self, now: Instant, advantage: bool) -> u8 {
        if !advantage {
            self.strikes = 0;
            self.last_evaluation = None;
        } else if self
            .last_evaluation
            .is_none_or(|last| now.saturating_duration_since(last) >= SAMPLE_INTERVAL)
        {
            self.strikes = self.strikes.saturating_add(1);
            self.last_evaluation = Some(now);
        }
        self.strikes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(length: u64, bytes_per_second: f64) -> Observation {
        Observation {
            health: TorrentHealth {
                connected_peers: Some(1),
                ..TorrentHealth::default()
            },
            transfer: Some(Transfer {
                downloaded: 0,
                length,
                bytes_per_second,
            }),
        }
    }

    #[test]
    fn verified_seeds_outweigh_dead_swarm_even_if_declared_seeders_ranked_it_first() {
        let dead = Observation {
            health: TorrentHealth {
                connected_peers: Some(0),
                metadata_ready: Some(true),
                ..TorrentHealth::default()
            },
            transfer: None,
        };
        let verified = Observation {
            health: TorrentHealth {
                verified_seeds: Some(20),
                ..TorrentHealth::default()
            },
            transfer: None,
        };
        let mut pre_ranked = [dead, verified]; // The first result declared 200 seeds.
        pre_ranked.sort_by(|left, right| candidate_order(*left, *right));
        assert_eq!(pre_ranked[0].health.verified_seeds, Some(20));
    }

    #[test]
    fn smaller_file_can_finish_first_at_lower_rate() {
        assert!(candidate_order(measured(1_000, 20.0), measured(10_000, 40.0)).is_lt());
    }

    #[test]
    fn duplicate_addons_share_one_trial_but_file_variants_and_unresolved_files_remain() {
        let mut variants = [
            Some(("hash", 1, "PL")),
            Some(("hash", 1, "PL")),
            Some(("hash", 1, "EN")),
            Some(("hash", 2, "PL")),
            None,
            None,
        ]
        .to_vec();
        retain_unique(&mut variants, |variant| *variant);
        assert_eq!(variants.len(), 5);
    }

    #[test]
    fn only_clear_episode_mismatches_are_rejected() {
        assert!(mismatched_episode("tt0123:1:4", "Show.S01E03.720p.mkv"));
        assert!(!mismatched_episode("tt0123:1:4", "Show.S01E04.720p.mkv"));
        assert!(mismatched_episode("tt14688458:1:4", "Silo (2023) - S03E10 - Troy.mkv"));
        assert!(!mismatched_episode("tt14688458:1:4", "Silo.S01E04.720p.mkv"));
        assert!(!mismatched_episode("tt0123:1:4", "Show.S01E03E04.mkv"));
        assert!(!mismatched_episode("tt0123:1:4", "Show.S01E03-E04.mkv"));
        assert!(mismatched_episode("tt0123:1:5", "Show.S01E03-E04.mkv"));
        assert!(!mismatched_episode("tt0123:1:4", "Show.S01E03-04.mkv"));
        assert!(!mismatched_episode("tt0123:1:4", "Show.S01E03-S01E05.mkv"));
        assert!(mismatched_episode("tt0123:1:2", "Show.S01E01.E03.mkv"));
        assert!(mismatched_episode("tt0123:1:2", "Show.S01E01E03.mkv"));
        assert!(mismatched_episode("tt0123:1:4", "Show.S01E03-1080p.mkv"));
        assert!(!mismatched_episode("opaque", "Show.S01E03.mkv"));
    }

    #[test]
    fn episode_formats_reject_other_episodes_without_confusing_technical_tags() {
        let video = "tt14688458:1:4";
        for filename in [
            "Silo.S03.E10.mkv",
            "Silo.S03_E10.mkv",
            "Silo.3x10.mkv",
            "Silo.3×10.mkv",
            "Silo.Season.3.Episode.10.mkv",
            "Silo Sezon 3 Odcinek 10.mkv",
            "Silo.Temporada.3.Episodio.10.mkv",
            "Silo.T03E10.mkv",
        ] {
            assert!(mismatched_episode(video, filename), "{filename}");
        }
        for filename in [
            "Silo.S01.E04.mkv",
            "Silo.1x04.mkv",
            "Silo.S01E04.1920x1080.x265.10bit.v2.mkv",
            "Silo.2023.1920x1080.x264.DDP5.1.v2.mkv",
            "Silo.104.mkv",
        ] {
            assert!(!mismatched_episode(video, filename), "{filename}");
        }
    }

    #[test]
    fn absent_dht_trackers_and_probe_still_have_a_neutral_order() {
        let unknown = Observation::default();
        assert!(candidate_order(unknown, unknown).is_eq());
        assert_eq!(unknown.trial_eta(), None);
    }

    #[test]
    fn stale_health_loses_its_ranking_advantage() {
        let mut checker = TorrentHealthChecker::default();
        let now = Instant::now();
        checker.record("release".to_owned(), now, measured(1_000, 20.0));
        assert!(checker.observation("release", now).trial_eta().is_some());
        assert!(
            checker
                .observation("release", now + HEALTH_TTL)
                .trial_eta()
                .is_none()
        );
    }

    #[test]
    fn window_reports_real_bytes_and_requires_continuous_samples() {
        let mut monitor = DownloadPerformanceMonitor::default();
        let now = Instant::now();
        for seconds in 0..=12 {
            let sample = monitor.observe(
                now + Duration::from_secs(seconds),
                seconds * 200_000,
                20_000_000,
            );
            if seconds < 12 {
                assert!(sample.is_none());
            } else {
                assert_eq!(sample.unwrap().bytes_per_second, 200_000.0);
            }
        }
        assert!(
            monitor
                .observe(now + Duration::from_secs(30), 4_000_000, 20_000_000)
                .is_none()
        );
    }

    #[test]
    fn brief_dips_and_recovery_do_not_accumulate_strikes() {
        let mut monitor = DownloadPerformanceMonitor::default();
        let now = Instant::now();
        assert_eq!(monitor.confirm_slow(now, true), 1);
        assert_eq!(monitor.confirm_slow(now + Duration::from_secs(1), true), 1);
        assert_eq!(monitor.confirm_slow(now + Duration::from_secs(2), false), 0);
    }

    #[test]
    fn sustained_large_advantage_can_win_but_progress_and_unknown_eta_are_protected() {
        let current = Transfer {
            downloaded: 5_000,
            length: 100_000,
            bytes_per_second: 100.0,
        };
        let alternate = measured(100_000, 500.0);
        assert!(!should_switch(current, alternate, 2));
        assert!(should_switch(current, alternate, 3));
        assert!(!should_switch(current, measured(100_000, 110.0), 3));
        assert!(!should_switch(current, Observation::default(), 3));
        assert!(!should_switch(
            Transfer {
                downloaded: 31_000,
                ..current
            },
            alternate,
            3
        ));
    }
}
