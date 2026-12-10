use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct StartupVideoProgress {
    played: Duration,
}

impl StartupVideoProgress {
    const TARGET: Duration = Duration::from_secs(30);

    /// Returns true once, when actual playback position accumulates 30 seconds.
    pub fn observe(&mut self, advancing: bool, advanced_seconds: f64) -> bool {
        if self.played >= Self::TARGET || !advancing || !(0.0..=4.0).contains(&advanced_seconds) {
            return false;
        }
        self.played += Duration::from_secs_f64(advanced_seconds);
        self.played >= Self::TARGET
    }

    pub fn played_ms(&self) -> u64 {
        self.played.as_millis() as u64
    }
}

#[test]
fn video_progress_counts_through_brief_buffering_and_ignores_seeks() {
    let mut progress = StartupVideoProgress::default();
    for _ in 0..15 {
        assert!(!progress.observe(true, 1.0));
    }
    assert!(!progress.observe(false, 0.0));
    assert!(!progress.observe(true, 0.0));
    assert!(!progress.observe(true, 55.0));
    assert!(!progress.observe(true, -10.0));
    assert_eq!(progress.played_ms(), 15_000);
    for _ in 0..14 {
        assert!(!progress.observe(true, 1.0));
    }
    assert!(progress.observe(true, 1.0));
    assert!(!progress.observe(true, 1.0));
    assert_eq!(progress.played_ms(), 30_000);
}

pub fn seek_grace_active(now: Instant, last_seek: Option<Instant>) -> bool {
    last_seek.is_some_and(|seek| now.saturating_duration_since(seek) < Duration::from_secs(5))
}

#[test]
fn deliberate_seek_has_a_bounded_grace_period() {
    let seek = Instant::now();
    assert!(!seek_grace_active(seek, None));
    assert!(seek_grace_active(seek + Duration::from_millis(4_999), Some(seek)));
    assert!(!seek_grace_active(seek + Duration::from_secs(5), Some(seek)));
}

#[derive(Default)]
pub struct PlaybackEnd {
    token: u64,
    settled: bool,
}

impl PlaybackEnd {
    pub fn begin(&mut self, token: u64) {
        *self = Self {
            token,
            settled: false,
        };
    }

    pub fn invalidate(&mut self) {
        self.settled = true;
    }

    pub fn claim(&mut self, token: u64) -> bool {
        if self.settled || self.token != token {
            return false;
        }
        self.settled = true;
        true
    }
}

#[derive(Clone, Copy)]
pub struct PlaybackSample {
    pub position: f64,
    pub buffered_until: f64,
    pub buffering: bool,
    pub paused: bool,
    pub seeking: bool,
    pub recent_payload: bool,
}

impl PlaybackSample {
    pub fn stalled(self) -> bool {
        self.position.is_finite()
            && self.buffered_until.is_finite()
            && self.buffered_until - self.position < 2.0
            && self.buffering
            && !self.paused
            && !self.seeking
            && !self.recent_payload
    }
}

#[derive(Default)]
pub struct StallWatch {
    stalled_since: Option<(Instant, f64)>,
    probed: bool,
}

impl StallWatch {
    pub fn observe(&mut self, now: Instant, sample: PlaybackSample) -> bool {
        if !sample.stalled() {
            *self = Self::default();
            return false;
        }
        let (since, position) = self.stalled_since.get_or_insert((now, sample.position));
        if (sample.position - *position).abs() >= 0.5 {
            *self = Self {
                stalled_since: Some((now, sample.position)),
                probed: false,
            };
            return false;
        }
        if self.probed || now.saturating_duration_since(*since) < Duration::from_secs(12) {
            return false;
        }
        self.probed = true;
        true
    }
}

pub fn startup_switch_allowed(
    current: u64,
    expected: u64,
    first_frame: bool,
    paused: bool,
) -> bool {
    current == expected && !first_frame && !paused
}

pub fn pause_target(can_pause: bool, player_paused: bool) -> bool {
    can_pause && !player_paused
}

#[test]
fn pause_toggle_during_startup_requests_playback() {
    assert!(!pause_target(false, false));
    assert!(!pause_target(false, true));
    assert!(pause_target(true, false));
    assert!(!pause_target(true, true));
    assert!(startup_switch_allowed(1, 1, false, pause_target(false, false)));
}

pub fn recovery_frame_matches(requested: f64, decoded: f64) -> bool {
    requested.is_finite()
        && decoded.is_finite()
        && requested >= 0.0
        && decoded >= 0.0
        && (decoded - requested).abs() <= 1.0
}

#[derive(Debug, PartialEq, Eq)]
pub struct SubtitleTarget<'a> {
    pub imdb_id: &'a str,
    pub episode: Option<(u16, u16)>,
}

impl SubtitleTarget<'_> {
    pub fn parse(id: &str) -> Option<SubtitleTarget<'_>> {
        let mut tokens = id.split(':');
        let imdb_id = tokens.next()?;
        let number = imdb_id.strip_prefix("tt")?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let episode = match tokens.next() {
            Some(season) => Some((season.parse().ok()?, tokens.next()?.parse().ok()?)),
            None => None,
        };
        tokens
            .next()
            .is_none()
            .then_some(SubtitleTarget { imdb_id, episode })
    }
}

pub fn same_release(filename: Option<&str>, release: &str) -> bool {
    fn normalize(value: &str) -> String {
        let base = value.rsplit(['/', '\\']).next().unwrap_or(value).trim();
        let stem = base
            .rsplit_once('.')
            .filter(|(_, ext)| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "mkv" | "mp4" | "avi" | "webm" | "srt" | "ass" | "vtt"
                )
            })
            .map_or(base, |(stem, _)| stem);
        stem.split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|token| !token.is_empty())
            .collect::<Vec<_>>()
            .join(".")
            .to_ascii_lowercase()
    }
    let release = normalize(release);
    release.split('.').any(|token| {
        matches!(
            token,
            "480p" | "576p" | "720p" | "1080p" | "2160p" | "webdl" | "webrip" | "bluray" | "dvdrip"
        )
    }) && filename.is_some_and(|filename| normalize(filename) == release)
}

pub fn subtitle_episode_matches(target: &SubtitleTarget<'_>, filename: &str) -> bool {
    use crate::torrent_selection::{EpisodeMatch, EpisodeTarget};

    target.episode.is_none_or(|(season, episode)| {
        EpisodeTarget::new(season, episode).matches(filename) == EpisodeMatch::Match
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleRelease {
    Verified,
    Manual,
}

pub fn subtitle_release(
    target: &SubtitleTarget<'_>,
    playing_file: Option<&str>,
    subtitle_file: &str,
    release: &str,
) -> Option<SubtitleRelease> {
    if !subtitle_episode_matches(target, subtitle_file) {
        return None;
    }
    let verified = same_release(playing_file, subtitle_file)
        || subtitle_episode_matches(target, release) && same_release(playing_file, release);
    Some(if verified {
        SubtitleRelease::Verified
    } else {
        SubtitleRelease::Manual
    })
}
