//! Subtitle timing checks against the playing file.
//!
//! A subtitle made for a 23.976 fps release drifts on a 25 fps (PAL) rip of the
//! same episode: the rip is ~4% shorter, so every cue lands a little later than
//! the last. A constant `sub-delay` cannot fix that. This module reads the cue
//! times of a downloaded subtitle and compares them with the video duration:
//!
//! * a subtitle whose dialogue ends inside the video is taken as it is;
//! * one that overruns the video, but fits once its timestamps are scaled by a
//!   known frame-rate ratio, gets that ratio as mpv `sub-speed`;
//! * one that overruns either way is marked as not matching.
//!
//! The rules only ever change speed when the plain timing is impossible
//! (dialogue after the end of the file), so a subtitle that already fits is
//! never touched.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{OnceLock, RwLock};

/// mpv `sub-speed` for a subtitle timed for 23.976 fps shown on a 25 fps rip.
pub const NTSC_ON_PAL: f64 = (24_000.0 / 1_001.0) / 25.0;
/// mpv `sub-speed` for a subtitle timed for 24 fps shown on a 25 fps rip.
pub const FILM_ON_PAL: f64 = 24.0 / 25.0;
/// mpv `sub-speed` for a subtitle timed for 25 fps shown on a 23.976 fps file.
pub const PAL_ON_NTSC: f64 = 25.0 / (24_000.0 / 1_001.0);

/// Ratios tried, in order, when the plain timing overruns the video.
const OVERRUN_SPEEDS: [f64; 2] = [NTSC_ON_PAL, FILM_ON_PAL];
/// Dialogue may end this much after the reported duration (rounding, last frame).
const END_TOLERANCE_SECONDS: f64 = 2.0;
/// A trailing cue this far after the previous one is treated as a credit/advert.
const TRAILING_GAP_SECONDS: f64 = 150.0;
/// Durations shorter than this are not trusted (still loading, trailers).
const MIN_DURATION_SECONDS: f64 = 300.0;

/// Cue times of one subtitle file, with adverts and lone trailing credits left out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    /// Start of the first dialogue cue, in seconds.
    pub first: f64,
    /// End of the last dialogue cue, in seconds.
    pub end: f64,
    /// Number of dialogue cues.
    pub cues: usize,
}

impl Timing {
    /// `true` when two files carry the same cues at the same times (the same
    /// subtitle delivered by two add-ons or under two names).
    pub fn same_cues(&self, other: &Timing) -> bool {
        self.cues.abs_diff(other.cues) <= 2
            && (self.first - other.first).abs() < 0.5
            && (self.end - other.end).abs() < 0.5
    }
}

/// How a subtitle relates to the playing file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fit {
    /// Dialogue ends inside the video; used without changes.
    Matches,
    /// Plain timing overruns the video; this mpv `sub-speed` makes it fit.
    Speed(f64),
    /// Dialogue ends after the video even with the known frame-rate ratios.
    Mismatch,
    /// Duration or cue times are not known yet, or the file is not text.
    Unknown,
}

impl Fit {
    /// Ranking for automatic selection: higher is better.
    pub fn rank(self) -> u8 {
        match self {
            Fit::Matches | Fit::Unknown => 2,
            Fit::Speed(_) => 1,
            Fit::Mismatch => 0,
        }
    }

    /// The `sub-speed` this fit asks for.
    pub fn speed(self) -> f64 {
        match self {
            Fit::Speed(speed) => speed,
            _ => 1.0,
        }
    }

    /// Short Polish note for the subtitle menu.
    pub fn menu_note(self) -> Option<&'static str> {
        match self {
            Fit::Matches => Some("pasuje do filmu"),
            Fit::Speed(_) => Some("dopasowane tempo"),
            Fit::Mismatch => Some("nie pasuje do filmu"),
            Fit::Unknown => None,
        }
    }

    /// Stable name for logs.
    pub fn log_name(self) -> &'static str {
        match self {
            Fit::Matches => "matches",
            Fit::Speed(_) => "speed_corrected",
            Fit::Mismatch => "mismatch",
            Fit::Unknown => "unknown",
        }
    }
}

/// Compares subtitle timing with the video duration.
pub fn fit(timing: &Timing, duration: f64) -> Fit {
    if !duration.is_finite() || duration < MIN_DURATION_SECONDS || timing.cues < 20 {
        return Fit::Unknown;
    }
    let limit = duration + END_TOLERANCE_SECONDS;
    if timing.end <= limit {
        return Fit::Matches;
    }
    // Credits without dialogue rarely run longer than this at the end.
    let max_tail = (duration * 0.12).max(360.0);
    OVERRUN_SPEEDS
        .iter()
        .copied()
        .find(|speed| {
            let end = timing.end * speed;
            end <= limit && duration - end <= max_tail
        })
        .map_or(Fit::Mismatch, Fit::Speed)
}

/// Human description of a speed for status messages.
pub fn speed_description(speed: f64) -> &'static str {
    if (speed - 1.0).abs() < 1e-4 {
        "normalne tempo"
    } else if (speed - NTSC_ON_PAL).abs() < 1e-4 {
        "tempo 23,976 → 25 kl./s"
    } else if (speed - FILM_ON_PAL).abs() < 1e-4 {
        "tempo 24 → 25 kl./s"
    } else if (speed - PAL_ON_NTSC).abs() < 1e-4 {
        "tempo 25 → 23,976 kl./s"
    } else {
        "zmienione tempo"
    }
}

/// Reads cue times from SRT, WebVTT or ASS/SSA text.
pub fn parse(text: &str) -> Option<Timing> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut cues: Vec<(f64, f64, bool)> = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Dialogue:") {
            if let Some(cue) = parse_ass_dialogue(rest) {
                cues.push(cue);
            }
            continue;
        }
        let Some((start, end)) = parse_arrow_line(line) else {
            continue;
        };
        let mut body = String::new();
        while let Some(next) = lines.peek() {
            let next = next.trim();
            if next.is_empty() || parse_arrow_line(next).is_some() {
                break;
            }
            body.push_str(next);
            body.push(' ');
            lines.next();
        }
        cues.push((start, end, is_advert(&body)));
    }
    timing_from_cues(cues)
}

fn timing_from_cues(mut cues: Vec<(f64, f64, bool)>) -> Option<Timing> {
    cues.retain(|(start, end, advert)| !advert && end >= start && *start >= 0.0);
    cues.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Drop at most two lone cues after a long silence at the end (credits,
    // "synced by", release notes). Never drop dialogue from the middle.
    for _ in 0..2 {
        let len = cues.len();
        if len >= 3 && cues[len - 1].0 - cues[len - 2].1 > TRAILING_GAP_SECONDS {
            cues.pop();
        }
    }
    let first = cues.first()?.0;
    let end = cues.iter().map(|cue| cue.1).fold(f64::MIN, f64::max);
    Some(Timing { first, end, cues: cues.len() })
}

fn parse_arrow_line(line: &str) -> Option<(f64, f64)> {
    let (left, right) = line.split_once("-->")?;
    let start = parse_clock(left.trim())?;
    // WebVTT may append cue settings after the end time.
    let end = parse_clock(right.trim().split_whitespace().next()?)?;
    Some((start, end))
}

fn parse_ass_dialogue(rest: &str) -> Option<(f64, f64, bool)> {
    let mut fields = rest.splitn(10, ',');
    let _layer = fields.next()?;
    let start = parse_clock(fields.next()?.trim())?;
    let end = parse_clock(fields.next()?.trim())?;
    let text = fields.nth(6).unwrap_or_default();
    Some((start, end, is_advert(text)))
}

/// Parses `HH:MM:SS,mmm`, `HH:MM:SS.mmm`, `MM:SS.mmm` and ASS `H:MM:SS.cc`.
fn parse_clock(value: &str) -> Option<f64> {
    let value = value.replace(',', ".");
    let parts: Vec<&str> = value.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [h, m, s] => (h.parse::<f64>().ok()?, m.parse::<f64>().ok()?, s.parse::<f64>().ok()?),
        [m, s] => (0.0, m.parse::<f64>().ok()?, s.parse::<f64>().ok()?),
        _ => return None,
    };
    if !(0.0..60.0).contains(&minutes) || !(0.0..61.0).contains(&seconds) || hours < 0.0 {
        return None;
    }
    Some(hours * 3_600.0 + minutes * 60.0 + seconds)
}

fn is_advert(text: &str) -> bool {
    const MARKERS: [&str; 14] = [
        "opensubtitles", "osdb", "subtitles by", "subtitle by", "synced by", "sync by",
        "sync &", "corrected by", "corrections by", "napisy24", "addic7ed", "www.", "http",
        "advertise",
    ];
    let lower = text.to_lowercase();
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn cache() -> &'static RwLock<HashMap<String, Option<Timing>>> {
    static CACHE: OnceLock<RwLock<HashMap<String, Option<Timing>>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Timing of a local (`file:`) subtitle URL, read once and cached.
///
/// Returns `None` for remote URLs, unreadable files and bitmap formats.
pub fn timing_for_url(url: &str) -> Option<Timing> {
    if let Some(cached) = cache().read().unwrap_or_else(|e| e.into_inner()).get(url) {
        return *cached;
    }
    let timing = url::Url::parse(url)
        .ok()
        .filter(|parsed| parsed.scheme() == "file")
        .and_then(|parsed| parsed.to_file_path().ok())
        .and_then(|path| timing_for_path(&path));
    cache().write().unwrap_or_else(|e| e.into_inner()).insert(url.to_owned(), timing);
    timing
}

fn timing_for_path(path: &Path) -> Option<Timing> {
    let bytes = std::fs::read(path).ok()?;
    // Cached subtitles are normalized to UTF-8 by subtitle_download; be lenient anyway.
    parse(&String::from_utf8_lossy(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srt(cues: &[(f64, f64, &str)]) -> String {
        let clock = |t: f64| {
            let ms = (t * 1000.0).round() as u64;
            format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
        };
        cues.iter()
            .enumerate()
            .map(|(i, (s, e, text))| format!("{}\n{} --> {}\n{}\n", i + 1, clock(*s), clock(*e), text))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Evenly spread dialogue from `first` to `end`.
    fn dialogue(first: f64, end: f64, count: usize) -> Vec<(f64, f64, &'static str)> {
        let step = (end - first) / count as f64;
        (0..count)
            .map(|i| {
                let start = first + step * i as f64;
                let stop = if i + 1 == count { end } else { start + step * 0.8 };
                (start, stop, "Ser Ryam był silnym")
            })
            .collect()
    }

    // House of the Dragon S01E02 on the 25 fps "S01E02 720p.mkv" (3098 s).
    const PAL_EPISODE: f64 = 3098.005;

    #[test]
    fn subtitle_ending_inside_video_matches() {
        let timing = parse(&srt(&dialogue(110.461, 2990.834, 540))).unwrap();
        assert_eq!(fit(&timing, PAL_EPISODE), Fit::Matches);
    }

    #[test]
    fn ntsc_subtitle_on_pal_rip_gets_speed() {
        let timing = parse(&srt(&dialogue(130.755, 3134.339, 540))).unwrap();
        assert_eq!(fit(&timing, PAL_EPISODE), Fit::Speed(NTSC_ON_PAL));
        assert!((timing.end * NTSC_ON_PAL - 3005.9).abs() < 1.0);
    }

    #[test]
    fn far_overrun_is_mismatch() {
        let timing = parse(&srt(&dialogue(60.0, 3600.0, 600))).unwrap();
        assert_eq!(fit(&timing, PAL_EPISODE), Fit::Mismatch);
    }

    #[test]
    fn short_or_unknown_duration_is_unknown() {
        let timing = parse(&srt(&dialogue(60.0, 3600.0, 600))).unwrap();
        assert_eq!(fit(&timing, 0.0), Fit::Unknown);
        assert_eq!(fit(&timing, 120.0), Fit::Unknown);
    }

    #[test]
    fn trailing_advert_does_not_count_as_dialogue() {
        let mut cues = dialogue(110.0, 2990.0, 540);
        cues.push((3195.0, 3199.0, "Sync & corrections by honeybunny www.addic7ed.com"));
        let timing = parse(&srt(&cues)).unwrap();
        assert!((timing.end - 2990.0).abs() < 1.0);
        assert_eq!(fit(&timing, PAL_EPISODE), Fit::Matches);
    }

    #[test]
    fn lone_trailing_cue_after_long_silence_is_dropped() {
        let mut cues = dialogue(110.0, 2990.0, 540);
        cues.push((3190.0, 3194.0, "Tłumaczenie: ktoś"));
        let timing = parse(&srt(&cues)).unwrap();
        assert!((timing.end - 2990.0).abs() < 1.0);
    }

    #[test]
    fn same_subtitle_from_two_addons_is_detected() {
        let a = parse(&srt(&dialogue(110.461, 2990.834, 540))).unwrap();
        let b = parse(&format!("\u{feff}{}", srt(&dialogue(110.461, 2990.834, 541)))).unwrap();
        let other = parse(&srt(&dialogue(130.755, 3134.339, 540))).unwrap();
        assert!(a.same_cues(&b));
        assert!(!a.same_cues(&other));
    }

    #[test]
    fn webvtt_and_ass_are_parsed() {
        let vtt = "WEBVTT\n\n00:01.000 --> 00:03.500 align:start\nHej\n\n01:00:00.000 --> 01:00:02.000\nKoniec\n";
        let timing = parse(vtt).unwrap();
        assert_eq!((timing.first, timing.end, timing.cues), (1.0, 3602.0, 2));

        let ass = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: 0,0:00:05.10,0:00:07.20,Default,,0,0,0,,Cześć, jak leci?\n\
                   Dialogue: 0,0:45:00.00,0:45:02.50,Default,,0,0,0,,Do zobaczenia\n";
        let timing = parse(ass).unwrap();
        assert_eq!(timing.cues, 2);
        assert!((timing.first - 5.1).abs() < 1e-9 && (timing.end - 2702.5).abs() < 1e-9);
    }

    #[test]
    fn rank_prefers_fitting_tracks() {
        assert!(Fit::Matches.rank() > Fit::Speed(NTSC_ON_PAL).rank());
        assert!(Fit::Speed(NTSC_ON_PAL).rank() > Fit::Mismatch.rank());
        assert_eq!(Fit::Unknown.rank(), Fit::Matches.rank());
    }
}
