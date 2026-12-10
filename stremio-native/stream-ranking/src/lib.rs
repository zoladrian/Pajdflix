use serde::{Deserialize, Serialize};
pub mod playback_policy;
pub mod polish_versions;
pub mod startup;
pub mod subtitle_promotions;
pub mod subtitle_repair;
pub mod torrent_selection;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RankingMode {
    #[default]
    Smart,
    Quality,
    Smallest,
    Seeders,
    Original,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebridAvailability {
    Cached,
    Uncached,
    Unknown,
    ProviderUnavailable,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourcePreference {
    #[default]
    Automatic,
    HttpOrCached,
    Torrent,
    Smaller,
}

impl SourcePreference {
    pub fn key(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::HttpOrCached => "http_or_cached",
            Self::Torrent => "torrent",
            Self::Smaller => "smaller",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatycznie",
            Self::HttpOrCached => "HTTP i debrid z cache",
            Self::Torrent => "Torrenty",
            Self::Smaller => "Mniejsze pliki",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Automatic, Self::HttpOrCached, Self::Torrent, Self::Smaller]
            .into_iter()
            .find(|preference| preference.label() == label)
    }

    pub fn priority(self, http: bool, torrent: bool, cached: bool, bytes: Option<u64>) -> u64 {
        match self {
            Self::Automatic => 0,
            Self::HttpOrCached => u64::from(!(http || cached)),
            Self::Torrent => u64::from(!torrent || cached),
            Self::Smaller => bytes.filter(|bytes| *bytes > 0).unwrap_or(u64::MAX),
        }
    }
}

#[cfg(test)]
#[test]
fn source_preferences_rank_their_own_signals_with_unknown_size_last() {
    let http = |mode: SourcePreference| mode.priority(true, false, false, Some(800));
    let torrent = |mode: SourcePreference| mode.priority(false, true, false, Some(500));
    let cached = |mode: SourcePreference| mode.priority(false, true, true, Some(1000));
    assert_eq!(http(SourcePreference::Automatic), torrent(SourcePreference::Automatic));
    assert!(http(SourcePreference::HttpOrCached) < torrent(SourcePreference::HttpOrCached));
    assert_eq!(http(SourcePreference::HttpOrCached), cached(SourcePreference::HttpOrCached));
    assert!(torrent(SourcePreference::Torrent) < http(SourcePreference::Torrent));
    assert!(torrent(SourcePreference::Torrent) < cached(SourcePreference::Torrent));
    assert!(torrent(SourcePreference::Smaller) < http(SourcePreference::Smaller));
    assert_eq!(SourcePreference::Smaller.priority(true, false, false, None), u64::MAX);
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RankInput {
    pub id: String,
    pub name: String,
    pub description: String,
    pub addon: String,
    pub original_index: usize,
    pub size_bytes: Option<u64>,
    pub seeders: Option<u32>,
    pub debrid: Option<DebridAvailability>,
    /// Direct HTTP/YouTube/etc. can start without waiting on torrent pieces.
    #[serde(default)]
    pub http: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReasonKind {
    Positive,
    Negative,
    Neutral,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScoreReason {
    pub kind: ReasonKind,
    pub label: String,
    pub points: i32,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ParsedStream {
    pub quality_height: Option<u16>,
    pub source: Option<String>,
    pub codec: Option<String>,
    pub hdr: bool,
    pub dolby_vision: bool,
    pub audio: Option<String>,
    pub languages: Vec<String>,
    pub release_group: Option<String>,
    pub container: Option<String>,
    pub suspicious: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RankedStream {
    pub input: RankInput,
    pub parsed: ParsedStream,
    pub score: i32,
    pub reasons: Vec<ScoreReason>,
    pub filtered: bool,
}

/// Groups a parsed height into the source-picker tabs. Unlabeled sources land
/// on Auto, rather than advertising a resolution the provider did not report.
pub fn quality_tab(height: Option<u16>) -> &'static str {
    match height {
        Some(height) if height >= 4320 => "8K",
        Some(height) if height >= 2160 => "4K",
        Some(height) if height >= 1440 => "1440p",
        Some(height) if height >= 1080 => "1080p",
        Some(height) if height >= 720 => "720p",
        Some(height) if height >= 480 => "480p",
        Some(_) => "SD",
        None => "Auto",
    }
}

pub const KNOWN_QUALITY_TABS: [&str; 7] = ["SD", "480p", "720p", "1080p", "1440p", "4K", "8K"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QualityRange {
    minimum: usize,
    maximum: usize,
}

impl QualityRange {
    pub fn new(minimum: usize, maximum: usize) -> Option<Self> {
        (minimum <= maximum && maximum < KNOWN_QUALITY_TABS.len()).then_some(Self { minimum, maximum })
    }

    pub fn parse(policy: &str) -> Option<Self> {
        let (minimum, maximum) = policy.split_once("..")?;
        Self::new(quality_index(minimum)?, quality_index(maximum)?)
    }

    pub fn bounds(self) -> (usize, usize) {
        (self.minimum, self.maximum)
    }

    pub fn priority(self, candidate: &str) -> Option<usize> {
        let index = quality_index(candidate)?;
        (self.minimum..=self.maximum).contains(&index).then(|| self.maximum - index)
    }

    pub fn contains(self, candidate: &str) -> bool {
        self.priority(candidate).is_some()
    }
}

impl std::fmt::Display for QualityRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}..{}", KNOWN_QUALITY_TABS[self.minimum], KNOWN_QUALITY_TABS[self.maximum])
    }
}

fn quality_index(quality: &str) -> Option<usize> {
    KNOWN_QUALITY_TABS.iter().position(|&tab| tab == quality)
}

/// Zero for the requested quality, then increasing distance down the ladder.
/// Unknown resolutions are never inferred to be lower than a known one.
pub fn lower_quality_distance(requested: &str, candidate: &str) -> Option<usize> {
    if requested == candidate {
        return Some(0);
    }
    let requested = quality_index(requested)?;
    let candidate = quality_index(candidate)?;
    requested.checked_sub(candidate)
}

/// When a source has failed, try the closest lower resolution first. Keep
/// alternatives at the same resolution available when no lower one remains.
pub fn initial_quality_priority(requested: &str, candidate: &str, auto_quality: &str) -> Option<usize> {
    if requested == polish_versions::AUTO {
        Some(usize::from(candidate != auto_quality))
    } else if let Some(range) = QualityRange::parse(requested) {
        range.priority(candidate)
    } else {
        lower_quality_distance(requested, candidate)
    }
}

pub fn failover_quality_order(current: &str, candidate: &str) -> Option<(bool, usize)> {
    let distance = lower_quality_distance(current, candidate)?;
    Some((distance == 0, distance))
}

/// Only the qualities actually reported by the current sources.
pub fn ordered_quality_tabs<I, S>(tabs: I) -> Vec<&'static str>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    const ORDER: [&str; 8] = ["SD", "480p", "720p", "1080p", "1440p", "4K", "8K", "Auto"];
    let mut found = [false; 8];
    for tab in tabs {
        if let Some(index) = ORDER.iter().position(|q| *q == tab.as_ref()) { found[index] = true; }
    }
    ORDER.into_iter().zip(found).filter_map(|(q, present)| present.then_some(q)).collect()
}

/// Watch defaults to 1080p, then 720p, then 4K when the preferred rung is missing.
pub fn preferred_quality_tab(tabs: &[&str]) -> &'static str {
    ["1080p", "720p", "1440p", "480p", "4K", "SD", "8K", "Auto"]
        .into_iter().find(|q| tabs.contains(q)).unwrap_or("")
}

/// A provider can attach a clip to a movie's stream response. Keep it available
/// for explicit selection, but never use it as the movie's automatic source.
pub fn movie_autoplay_exclusion(youtube: bool, name: &str, description: &str) -> Option<&'static str> {
    if youtube {
        return Some("Źródło YouTube wymaga ręcznego wyboru; nie potwierdza pełnego filmu");
    }
    let text = format!("{name} {description}").to_lowercase()
        .split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty())
        .collect::<Vec<_>>().join(" ");
    let words = text.split_whitespace().collect::<Vec<_>>();
    let bounded = format!(" {text} ");
    if ["music video", "music videos", "lyric video", "official audio", "audio only"]
        .iter().any(|phrase| bounded.contains(&format!(" {phrase} ")))
        || words.contains(&"teledysk")
        || words.contains(&"videoclip")
    {
        return Some("Oznaczenie teledysku lub nagrania muzycznego; tylko wybór ręczny");
    }
    if text.contains("official trailer") || text.contains("official teaser")
        || matches!(name.trim().to_ascii_lowercase().as_str(), "trailer" | "teaser" | "zwiastun")
    {
        return Some("Oznaczenie zwiastuna; tylko wybór ręczny");
    }
    None
}

/// Season packs, anthologies and multi-film dumps start slowly and often match
/// the wrong title/episode. Keep them selectable, never as autoplay #1.
pub fn bulk_rip_autoplay_exclusion(
    name: &str,
    description: &str,
    size_bytes: Option<u64>,
) -> Option<&'static str> {
    if looks_like_season_pack(name, description, size_bytes) {
        Some("Sezon / kolekcja / bardzo duży rip; tylko wybór ręczny")
    } else {
        None
    }
}

/// Reject explicit multi-film releases unless an indexed file identifies the requested movie.
pub fn unresolved_movie_collection(
    name: &str,
    description: &str,
    movie_title: Option<&str>,
    indexed_filename: Option<&str>,
) -> bool {
    fn words(text: &str) -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    }

    let release = format!(" {} ", words(&format!("{name} {description}")).join(" "));
    let title_words = words(movie_title.unwrap_or_default());
    let title = format!(" {} ", title_words.join(" "));
    let explicit_collection = [
        "movie collection", "film collection", "complete collection",
        "complete trilogy", "complete saga", "complete anthology", "box set", "boxset",
    ].into_iter().any(|marker| {
        let marker = format!(" {marker} ");
        release.contains(&marker) && !title.contains(&marker)
    });
    if !explicit_collection {
        return false;
    }
    // Verify the indexed file's title, rather than accepting a substring of a sequel's title.
    indexed_filename.is_none_or(|filename| {
        let basename = filename.rsplit(['/', '\\']).next().unwrap_or_default();
        let stem = basename.rsplit_once('.').map_or(basename, |(stem, _)| stem);
        let filename_words = words(stem);
        let Some(suffix) = filename_words.strip_prefix(title_words.as_slice()) else {
            return true;
        };
        title_words.is_empty() || (!suffix.is_empty() && !suffix.first().is_some_and(|token| {
            token.len() == 4 && token.parse::<u16>().is_ok_and(|year| (1888..=2099).contains(&year))
        }))
    })
}

pub fn youtube_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    ["youtube.com", "youtu.be", "youtube-nocookie.com"].iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

#[cfg(test)]
mod movie_autoplay_tests {
    use super::*;

    #[test]
    fn only_explicit_movie_collections_need_a_matching_indexed_file() {
        assert!(!unresolved_movie_collection(
            "The Twilight Saga Eclipse 1080p", "", Some("The Twilight Saga Eclipse"), None,
        ));
        assert!(!unresolved_movie_collection("Alien 2160p REMUX", "", Some("Alien"), None));
        assert!(unresolved_movie_collection("Alien Complete Collection", "", Some("Alien"), None));
        assert!(unresolved_movie_collection(
            "Alien Complete Collection", "", Some("Alien"), Some("Films/Alien.3.1992.mkv"),
        ));
        assert!(!unresolved_movie_collection(
            "Alien Complete Collection", "", Some("Alien"), Some("Films/Alien.1979.1080p.mkv"),
        ));
    }

    #[test]
    fn clips_cannot_be_the_automatic_movie_source() {
        assert!(movie_autoplay_exclusion(true, "Michael Jackson", "1080p").is_some());
        assert!(movie_autoplay_exclusion(false, "Michael Jackson", "Official Music Video 1080p").is_some());
        assert!(movie_autoplay_exclusion(false, "Michael", "Teledysk 2160p PL").is_some());
        assert!(movie_autoplay_exclusion(false, "Michael", "Official Trailer 1080p").is_some());
        // Musical subjects and titles containing 'Trailer' are still movies.
        for title in ["Michael.2026.1080p.WEB-DL", "Michael Jackson This Is It 2009",
            "Thriller", "Music (2021)", "Trailer Park Boys The Movie", "Music Videography Documentary"] {
            assert_eq!(movie_autoplay_exclusion(false, title, ""), None, "{title}");
        }
    }

    #[test]
    fn youtube_hosts_are_checked_at_domain_boundaries() {
        for host in ["youtu.be", "www.youtube.com", "M.YouTube.Com", "www.youtube-nocookie.com."] {
            assert!(youtube_host(host), "{host}");
        }
        assert!(!youtube_host("youtube.com.example.org"));
        assert!(!youtube_host("notyoutube.com"));
    }
}

pub fn rank_streams(
    inputs: impl IntoIterator<Item = RankInput>,
    mode: RankingMode,
    show_filtered: bool,
) -> Vec<RankedStream> {
    let mut streams = inputs
        .into_iter()
        .map(rank_one)
        .filter(|stream| show_filtered || !stream.filtered)
        .collect::<Vec<_>>();

    match mode {
        RankingMode::Original => streams.sort_by_key(|stream| stream.input.original_index),
        RankingMode::Quality => streams.sort_by(|left, right| {
            right
                .parsed
                .quality_height
                .cmp(&left.parsed.quality_height)
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
        RankingMode::Smallest => streams.sort_by(|left, right| {
            let left_size = left
                .input
                .size_bytes
                .or_else(|| parse_size_bytes_from_text(&left.input.description))
                .or_else(|| parse_size_bytes_from_text(&left.input.name));
            let right_size = right
                .input
                .size_bytes
                .or_else(|| parse_size_bytes_from_text(&right.input.description))
                .or_else(|| parse_size_bytes_from_text(&right.input.name));
            left_size
                .unwrap_or(u64::MAX)
                .cmp(&right_size.unwrap_or(u64::MAX))
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
        RankingMode::Seeders => streams.sort_by(|left, right| {
            let left_seeds = left
                .input
                .seeders
                .or_else(|| parse_seeders_from_text(&left.input.description))
                .or_else(|| parse_seeders_from_text(&left.input.name));
            let right_seeds = right
                .input
                .seeders
                .or_else(|| parse_seeders_from_text(&right.input.description))
                .or_else(|| parse_seeders_from_text(&right.input.name));
            right_seeds
                .unwrap_or_default()
                .cmp(&left_seeds.unwrap_or_default())
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
        RankingMode::Smart => streams.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| seeder_count(right).cmp(&seeder_count(left)))
                .then_with(|| stream_size(left).cmp(&stream_size(right)))
                .then_with(|| left.input.original_index.cmp(&right.input.original_index))
        }),
    }
    streams
}

/// Language tiers are stronger than quality/size preferences in children's mode.
/// Labels are provider hints; the player verifies the actual audio tracks later.
pub fn children_audio_priority(name: &str, description: &str) -> u8 {
    let raw = format!("{name} {description}").to_lowercase();
    let words = raw
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let has = |word: &str| words.contains(&word);
    let polish = has("pl")
        || has("pol")
        || has("polish")
        || has("polski")
        || has("polskie")
        || raw.contains("🇵🇱");
    let dubbing = has("dubbing")
        || has("dub")
        || has("dubbed")
        || has("dubbingpl")
        || has("pldub")
        || has("dubpl");
    let subtitles = has("sub")
        || has("subs")
        || has("subtitles")
        || has("napisy")
        || has("subbed")
        || has("plsub")
        || has("subpl");
    let explicit_polish_dub = words.windows(2).any(|pair| {
        let is_pl = |word: &str| matches!(word, "pl" | "pol" | "polish" | "polski");
        let is_dub = |word: &str| matches!(word, "dubbing" | "dub" | "dubbed");
        (is_pl(pair[0]) && is_dub(pair[1])) || (is_dub(pair[0]) && is_pl(pair[1]))
    });
    if explicit_polish_dub
        || (polish && dubbing && !subtitles)
        || has("dubbingpl")
        || has("pldub")
        || has("dubpl")
    {
        0
    } else if has("lektor") {
        2
    } else if subtitles || has("plsub") || has("subpl") {
        4
    } else if polish {
        1
    } else if has("eng") || has("english") || has("french") || has("german") || has("spanish") {
        5
    } else {
        3
    }
}

pub fn prefer_children_audio(streams: &mut [RankedStream]) {
    for stream in streams.iter_mut() {
        let tier = children_audio_priority(&stream.input.name, &stream.input.description);
        let label = match tier {
            0 => "Polski dubbing — oznaczenie źródła",
            1 => "Polski dźwięk — rodzaj ścieżki do sprawdzenia",
            2 => "Lektor — dubbing ma pierwszeństwo",
            4 => "Napisy — wariant awaryjny",
            _ => "Niepotwierdzony polski dźwięk",
        };
        stream.reasons.push(ScoreReason {
            kind: if tier <= 1 {
                ReasonKind::Positive
            } else {
                ReasonKind::Neutral
            },
            label: label.into(),
            points: 0,
        });
    }
    streams.sort_by_key(|stream| {
        children_audio_priority(&stream.input.name, &stream.input.description)
    });
}

/// Alphanumeric lowercase fingerprint so addon label noise does not break recall.
pub fn normalize_release_name(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

pub fn release_name_match(candidate: &str, remembered: &str) -> bool {
    let left = normalize_release_name(candidate);
    let right = normalize_release_name(remembered);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    left == right || left.contains(&right) || right.contains(&left)
}

/// After a successful watch we keep the release name (not the torrent bytes).
/// Boost matching addon rows so the next attempt starts with that rip.
pub fn prefer_remembered_release(streams: &mut [RankedStream], remembered: &str) {
    let remembered = remembered.trim();
    if remembered.is_empty() {
        return;
    }
    let matches = streams.iter().filter(|stream|
        release_name_match(&stream.input.name, remembered)
            || release_name_match(&stream.input.description, remembered)).count();
    // A legacy provider label can match every release in the list.
    if matches != 1 { return; }
    let mut hit = false;
    for stream in streams.iter_mut() {
        if release_name_match(&stream.input.name, remembered)
            || release_name_match(&stream.input.description, remembered)
        {
            stream.score = stream.score.saturating_add(90);
            stream.reasons.push(ScoreReason {
                kind: ReasonKind::Positive,
                label: "Previously watched release".to_owned(),
                points: 90,
            });
            hit = true;
        }
    }
    if !hit {
        return;
    }
    streams.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| seeder_count(right).cmp(&seeder_count(left)))
            .then_with(|| stream_size(left).cmp(&stream_size(right)))
            .then_with(|| left.input.original_index.cmp(&right.input.original_index))
    });
}

#[cfg(test)]
mod children_audio_tests {
    use super::*;
    #[test]
    fn polish_subtitles_are_never_evidence_of_polish_dubbing() {
        assert_eq!(children_audio_priority("Movie.1080p.PL.DUB", ""), 0);
        assert_eq!(
            children_audio_priority("Movie", "Polish subtitles, English dubbing"),
            4
        );
        assert_eq!(children_audio_priority("Movie.PLSUB", ""), 4);
        assert_eq!(children_audio_priority("Movie PL", "lektor"), 2);
        assert_eq!(children_audio_priority("Movie MULTI PL", ""), 1);
        assert_eq!(children_audio_priority("Movie", "🇵🇱 dubbing"), 0);
    }
    #[test]
    fn dubbing_beats_resolution_and_preserves_original_ranking_within_tiers() {
        let input = |id: &str, name: &str| RankInput {
            id: id.into(),
            name: name.into(),
            description: "".into(),
            addon: "test".into(),
            original_index: 0,
            size_bytes: None,
            seeders: None,
            debrid: None,
            http: true,
        };
        let mut ranked = rank_streams(
            [
                input("subs", "4K PLSUB"),
                input("dub", "720p DUBBING PL"),
                input("dub2", "1080p DUBBING PL"),
            ],
            RankingMode::Quality,
            false,
        );
        prefer_children_audio(&mut ranked);
        assert_eq!(
            ranked
                .iter()
                .map(|stream| stream.input.id.as_str())
                .collect::<Vec<_>>(),
            ["dub2", "dub", "subs"]
        );
    }
}

fn seeder_count(stream: &RankedStream) -> u32 {
    stream
        .input
        .seeders
        .or_else(|| parse_seeders_from_text(&stream.input.description))
        .or_else(|| parse_seeders_from_text(&stream.input.name))
        .unwrap_or_default()
        .min(50)
}

fn stream_size(stream: &RankedStream) -> u64 {
    stream
        .input
        .size_bytes
        .or_else(|| parse_size_bytes_from_text(&stream.input.description))
        .or_else(|| parse_size_bytes_from_text(&stream.input.name))
        .unwrap_or(u64::MAX)
}

fn rank_one(input: RankInput) -> RankedStream {
    let parsed = parse_stream(&input);
    let mut score = 0;
    let mut reasons = Vec::new();
    let mut reason = |kind, label: String, points| {
        score += points;
        reasons.push(ScoreReason {
            kind,
            label,
            points,
        });
    };

    // Smart mode is the streaming default: a source that can start playback
    // quickly outranks a larger, higher-resolution file.
    if let Some(height) = parsed.quality_height {
        // First-hit measure: dead 1080p/4K remuxes dominated failover chains.
        // Prefer lively 720p/1080p WEB over 4K vanity labels.
        let points = match height {
            1080..=1439 => 34,
            720..=1079 => 30,
            1440..=2159 => 10,
            480..=719 => 8,
            2160.. => 0,
            _ => 0,
        };
        reason(ReasonKind::Positive, format!("{height}p video"), points);
    }
    if let Some(source) = parsed.source.as_deref() {
        let points = match source {
            "WEB-DL" => 12,
            "WEBRip" => 8,
            "HDTV" => 2,
            "BluRay" => -5,
            "REMUX" => -18,
            "CAM" | "TS" => -40,
            _ => 0,
        };
        reason(
            if points >= 0 {
                ReasonKind::Positive
            } else {
                ReasonKind::Negative
            },
            format!("{source} source"),
            points,
        );
    }
    if let Some(codec) = parsed.codec.as_deref() {
        let points = match codec {
            "H.264" => 4,
            "HEVC" => 2,
            "AV1" => 1,
            _ => 0,
        };
        reason(ReasonKind::Positive, format!("{codec} codec"), points);
    }
    if let Some(audio) = parsed.audio.as_deref() {
        reason(ReasonKind::Neutral, format!("{audio} audio"), 1);
    }
    let effective_seeders = input
        .seeders
        .or_else(|| parse_seeders_from_text(&input.description))
        .or_else(|| parse_seeders_from_text(&input.name));
    if let Some(seeders) = effective_seeders {
        // Reported counts remain a bounded hint until transfer progress is observed.
        let points = match seeders {
            50.. => 10,
            10..=49 => 6,
            1..=9 => 0,
            0 => -12,
        };
        reason(
            if points >= 0 {
                ReasonKind::Positive
            } else {
                ReasonKind::Negative
            },
            format!("{seeders} reported seeders (unverified)"),
            points,
        );
    } else {
        reason(
            ReasonKind::Negative,
            "unreported seeders".to_owned(),
            -6,
        );
    }
    let effective_size = input
        .size_bytes
        .or_else(|| parse_size_bytes_from_text(&input.description))
        .or_else(|| parse_size_bytes_from_text(&input.name));
    if let Some(size) = effective_size {
        let gib = size as f64 / 1_073_741_824.0;
        // Prefer episode/single-title sizes that can start quickly.
        let points = if gib <= 0.2 {
            -16
        } else if gib <= 3.0 {
            22
        } else if gib <= 6.0 {
            16
        } else if gib <= 10.0 {
            2
        } else if gib <= 20.0 {
            -18
        } else if gib <= 40.0 {
            -36
        } else {
            -60
        };
        reason(
            if points >= 0 {
                ReasonKind::Positive
            } else {
                ReasonKind::Negative
            },
            format!("{gib:.1} GiB"),
            points,
        );
    }
    if looks_like_season_pack(&input.name, &input.description, effective_size) {
        reason(
            ReasonKind::Negative,
            "season pack / bulk rip".to_owned(),
            -70,
        );
    }
    match input.debrid {
        Some(DebridAvailability::Cached) => reason(
            ReasonKind::Positive,
            "Instant on debrid provider".to_owned(),
            80,
        ),
        Some(DebridAvailability::Uncached) => reason(
            ReasonKind::Negative,
            "Not cached on debrid provider".to_owned(),
            -8,
        ),
        Some(DebridAvailability::Unknown | DebridAvailability::ProviderUnavailable) | None => {
            reason(
                ReasonKind::Neutral,
                "Debrid availability unknown".to_owned(),
                0,
            )
        }
    }
    if input.http {
        reason(
            ReasonKind::Positive,
            "Starts immediately without torrent pieces".to_owned(),
            20,
        );
    }
    if let Some(container) = parsed.container.as_deref() {
        let (points, label) = match container {
            "MKV" | "WebM" => (16, format!("{container} starts from the first pieces")),
            "TS" => (8, "MPEG-TS plays as it downloads".to_owned()),
            "MP4" => (8, "MP4 usually starts before the full download".to_owned()),
            "AVI" => (-18, "AVI index is usually at the end".to_owned()),
            "WMV" | "FLV" => (-12, format!("{container} is a poor streaming container")),
            "ISO" | "VOB" => (-24, "Disc image needs most of the file".to_owned()),
            "RAR" | "ZIP" => (-30, "Archive cannot play while downloading".to_owned()),
            _ => (0, format!("{container} container")),
        };
        if points != 0 {
            reason(
                if points >= 0 {
                    ReasonKind::Positive
                } else {
                    ReasonKind::Negative
                },
                label,
                points,
            );
        }
    }
    if parsed.suspicious {
        reason(
            ReasonKind::Negative,
            "Potential fake, password, or scam result".to_owned(),
            -1_000,
        );
    }

    RankedStream {
        input,
        parsed: parsed.clone(),
        score,
        reasons,
        filtered: parsed.suspicious,
    }
}

pub fn parse_stream(input: &RankInput) -> ParsedStream {
    let combined = format!("{} {}", input.name, input.description);
    let upper = combined.to_ascii_uppercase();
    let quality_height = [4320_u16, 2160, 1440, 1080, 720, 576, 540, 480, 360]
        .into_iter()
        .find(|height| {
            upper.contains(&format!("{height}P"))
                || (*height == 2160 && upper.contains("4K"))
                || (*height == 4320 && upper.contains("8K"))
        });
    let source = [
        ("REMUX", "REMUX"),
        ("BLURAY", "BluRay"),
        ("BLU-RAY", "BluRay"),
        ("WEB-DL", "WEB-DL"),
        ("WEBDL", "WEB-DL"),
        ("WEBRIP", "WEBRip"),
        ("HDTV", "HDTV"),
        ("CAM", "CAM"),
        ("TELESYNC", "TS"),
    ]
    .into_iter()
    .find_map(|(marker, normalized)| upper.contains(marker).then(|| normalized.to_owned()));
    let codec = [
        (&["AV1", "AV01"][..], "AV1"),
        (&["HEVC", "H265", "H.265", "X265"][..], "HEVC"),
        (&["H264", "H.264", "X264", "AVC"][..], "H.264"),
    ]
    .into_iter()
    .find_map(|(markers, normalized)| {
        markers
            .iter()
            .any(|marker| upper.contains(marker))
            .then(|| normalized.to_owned())
    });
    let dolby_vision = ["DOLBY VISION", "DOVI", " DV "]
        .iter()
        .any(|marker| upper.contains(marker));
    let hdr = dolby_vision
        || ["HDR10+", "HDR10", " HDR ", "HLG"]
            .iter()
            .any(|marker| upper.contains(marker));
    let audio = [
        "TRUEHD ATMOS",
        "ATMOS",
        "TRUEHD",
        "DTS-HD",
        "DTS",
        "EAC3",
        "DDP",
        "AAC",
    ]
    .into_iter()
    .find(|marker| upper.contains(marker))
    .map(ToOwned::to_owned);
    let languages = [
        ("ENGLISH", "English"),
        ("HINDI", "Hindi"),
        ("PORTUGUESE", "Portuguese"),
        ("ARABIC", "Arabic"),
        ("SPANISH", "Spanish"),
        ("FRENCH", "French"),
        ("JAPANESE", "Japanese"),
        ("MULTI", "Multi"),
    ]
    .into_iter()
    .filter(|(marker, _)| upper.contains(marker))
    .map(|(_, language)| language.to_owned())
    .collect();
    let release_group = combined
        .split_whitespace()
        .rev()
        .find_map(|token| token.strip_prefix('-'))
        .filter(|group| !group.is_empty() && group.len() <= 24)
        .map(ToOwned::to_owned);
    let suspicious = [
        "PASSWORD",
        "PASSW0RD",
        "CLICK HERE",
        "FREE BITCOIN",
        "INSTALL CODEC",
        "EXE INCLUDED",
        "SCAM",
        "FAKE",
    ]
    .iter()
    .any(|marker| upper.contains(marker));
    let container = parse_container(&upper);

    ParsedStream {
        quality_height,
        source,
        codec,
        hdr,
        dolby_vision,
        audio,
        languages,
        release_group,
        container,
        suspicious,
    }
}

fn parse_container(upper: &str) -> Option<String> {
    [
        (".MKV", "MKV"),
        (".MK3D", "MKV"),
        (".WEBM", "WebM"),
        (".M2TS", "TS"),
        (".MTS", "TS"),
        (".MP4", "MP4"),
        (".M4V", "MP4"),
        (".MOV", "MP4"),
        (".AVI", "AVI"),
        (".WMV", "WMV"),
        (".FLV", "FLV"),
        (".ISO", "ISO"),
        (".VOB", "VOB"),
        (".RAR", "RAR"),
        (".ZIP", "ZIP"),
        (".TS", "TS"),
    ]
    .into_iter()
    .find_map(|(marker, name)| upper.contains(marker).then(|| name.to_owned()))
}

pub fn parse_size_bytes_from_text(text: &str) -> Option<u64> {
    if let Some(idx) = text.find('💾') {
        let after = &text[idx + '💾'.len_utf8()..];
        if let Some(bytes) = parse_first_size(after) {
            return Some(bytes);
        }
    }
    parse_first_size(text)
}

fn parse_first_size(text: &str) -> Option<u64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    for (i, word) in words.iter().enumerate() {
        let clean_word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.');
        if let Some(bytes) = parse_size_token(clean_word) {
            return Some(bytes);
        }
        if let Ok(num) = clean_word.parse::<f64>()
            && let Some(unit) = words.get(i + 1)
            && let Some(multiplier) =
                unit_multiplier(unit.trim_matches(|c: char| !c.is_ascii_alphabetic()))
        {
            return Some((num * multiplier) as u64);
        }
    }
    None
}

fn unit_multiplier(unit: &str) -> Option<f64> {
    match unit.to_ascii_uppercase().as_str() {
        "TB" | "TIB" => Some(1_099_511_627_776.0),
        "GB" | "GIB" => Some(1_073_741_824.0),
        "MB" | "MIB" => Some(1_048_576.0),
        "KB" | "KIB" => Some(1_024.0),
        "B" | "BYTES" => Some(1.0),
        _ => None,
    }
}

fn parse_size_token(token: &str) -> Option<u64> {
    let upper = token.to_ascii_uppercase();
    for (unit, mult) in [
        ("TIB", 1_099_511_627_776.0),
        ("TB", 1_099_511_627_776.0),
        ("GIB", 1_073_741_824.0),
        ("GB", 1_073_741_824.0),
        ("MIB", 1_048_576.0),
        ("MB", 1_048_576.0),
        ("KIB", 1_024.0),
        ("KB", 1_024.0),
    ] {
        if let Some(num_part) = upper.strip_suffix(unit)
            && let Ok(num) = num_part.parse::<f64>()
        {
            return Some((num * mult) as u64);
        }
    }
    None
}

/// Season packs and bulk dumps start slowly and often match the wrong episode.
/// Detect from name/description + oversized payloads without needing meta context.
fn looks_like_season_pack(name: &str, description: &str, size_bytes: Option<u64>) -> bool {
    let text = format!("{name}\n{description}").to_ascii_lowercase();
    let has_episode = regex_lite_contains_episode(&text);
    // Keep markers explicit: bare "complete" / "seria" / "sezon" hit too many
    // single-title releases and Polish descriptions.
    let collection = [
        "antholog",
        "quadrilogie",
        "trilog",
        "collection",
        "saga",
        "boxset",
        "box set",
        "film collection",
        "complete series",
        "complete season",
        "season pack",
        "full season",
        "whole season",
        "komplet sezon",
        "kompletny sezon",
        "pełny sezon",
        "pelny sezon",
        "cały sezon",
        "caly sezon",
        "komplet serii",
        "kompletna seria",
    ]
    .iter()
    .any(|marker| text.contains(marker));
    let season_token = text.contains(".s0")
        || text.contains(" s0")
        || text.contains("-s0")
        || text.contains(".s1")
        || text.contains(" s1")
        || text.contains("-s1")
        || text.contains(".s2")
        || text.contains(" s2")
        || text.contains("-s2");
    let polish_numbered_season = !has_episode
        && ["sezon ", "sezon.", "seria ", "seria."]
            .iter()
            .any(|marker| {
                text.match_indices(marker).any(|(idx, _)| {
                    text[idx + marker.len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit())
                })
            });
    let season_only = !has_episode && (collection || season_token || polish_numbered_season);
    let huge = size_bytes.is_some_and(|bytes| bytes >= 40 * 1_073_741_824);
    season_only || huge
}

fn regex_lite_contains_episode(text: &str) -> bool {
    // S01E02 / 1x02 style markers — keep this allocation-free and dependency-free.
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        let b = bytes[i];
        if (b == b's' || b == b'S')
            && bytes[i + 1].is_ascii_digit()
            && (bytes[i + 2].is_ascii_digit() || bytes[i + 2] == b'e' || bytes[i + 2] == b'E')
        {
            // Look ahead for 'e' after one or two season digits.
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'e' || bytes[j] == b'E') {
                let k = j + 1;
                if k < bytes.len() && bytes[k].is_ascii_digit() {
                    return true;
                }
            }
        }
        if bytes[i].is_ascii_digit()
            && i + 2 < bytes.len()
            && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X')
            && bytes[i + 2].is_ascii_digit()
        {
            return true;
        }
        i += 1;
    }
    false
}

pub fn parse_seeders_from_text(text: &str) -> Option<u32> {
    if let Some(idx) = text.find('👤') {
        let after = &text[idx + '👤'.len_utf8()..];
        let num_str: String = after
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(val) = num_str.parse::<u32>() {
            return Some(val);
        }
    }
    let upper = text.to_ascii_uppercase();
    for part in upper.split(['\n', '/', '|', '•', ',', ';']) {
        let tokens: Vec<&str> = part.split_whitespace().collect();
        for (i, token) in tokens.iter().enumerate() {
            let clean = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if matches!(clean, "S" | "SEEDS" | "SEEDERS")
                && let Some(next) = tokens.get(i + 1)
                && let Ok(val) = next
                    .trim_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u32>()
            {
                return Some(val);
            }
            if clean.ends_with("SEEDS") || clean.ends_with("SEEDERS") {
                let num_part = clean.trim_end_matches(|c: char| c.is_ascii_alphabetic());
                if let Ok(val) = num_part.parse::<u32>() {
                    return Some(val);
                }
            }
            if let Ok(val) = clean.parse::<u32>()
                && tokens.get(i + 1).is_some_and(|next| {
                    matches!(
                        next.trim_matches(|c: char| !c.is_ascii_alphabetic()),
                        "SEEDS" | "SEEDERS" | "PEERS" | "S"
                    )
                })
            {
                return Some(val);
            }
        }
    }
    None
}

pub fn format_size(bytes: u64) -> String {
    let gib = bytes as f64 / 1_073_741_824.0;
    if gib >= 1.0 {
        format!("{:.2} GB", gib)
    } else {
        let mib = bytes as f64 / 1_048_576.0;
        format!("{:.1} MB", mib)
    }
}

pub fn format_stream_description(
    name: &str,
    description: &str,
    size_bytes: Option<u64>,
    seeders: Option<u32>,
) -> String {
    let seeders = seeders
        .or_else(|| parse_seeders_from_text(description))
        .or_else(|| parse_seeders_from_text(name));
    let size_bytes = size_bytes
        .or_else(|| parse_size_bytes_from_text(description))
        .or_else(|| parse_size_bytes_from_text(name));

    let raw_lines: Vec<&str> = description
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    if raw_lines.is_empty() {
        let mut stats = Vec::new();
        if let Some(s) = seeders {
            stats.push(format!("👤 {s}"));
        }
        if let Some(sz) = size_bytes {
            stats.push(format!("💾 {}", format_size(sz)));
        }
        return stats.join(" ");
    }

    let mut title_lines = Vec::new();
    let mut meta_lines = Vec::new();

    for line in &raw_lines {
        let is_meta = line.contains('👤')
            || line.contains('💾')
            || line.contains('⚙')
            || line.contains('≡')
            || line.contains('🗓')
            || line.contains('📺')
            || line.contains('⚡')
            || line.to_ascii_uppercase().contains("SEEDERS")
            || line.to_ascii_uppercase().contains("SEEDS");
        if is_meta {
            meta_lines.push((*line).to_string());
        } else {
            title_lines.push((*line).to_string());
        }
    }

    let title = if title_lines.is_empty() {
        raw_lines[0].to_string()
    } else {
        title_lines[0].clone()
    };

    let mut meta_line = meta_lines.join(" ");
    let meta_upper = meta_line.to_ascii_uppercase();
    if let Some(s) = seeders
        && !meta_line.contains('👤')
        && !meta_upper.contains("SEED")
    {
        if !meta_line.is_empty() {
            meta_line.push(' ');
        }
        meta_line.push_str(&format!("👤 {s}"));
    }
    if let Some(sz) = size_bytes
        && !meta_line.contains('💾')
        && !meta_upper.contains("GB")
        && !meta_upper.contains("MB")
        && !meta_upper.contains("GIB")
        && !meta_upper.contains("MIB")
    {
        if !meta_line.is_empty() {
            meta_line.push(' ');
        }
        meta_line.push_str(&format!("💾 {}", format_size(sz)));
    }

    if meta_line.is_empty() {
        title
    } else {
        format!("{title}\n{meta_line}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(index: usize, name: &str, size: u64, seeders: u32) -> RankInput {
        RankInput {
            id: index.to_string(),
            name: name.to_owned(),
            description: String::new(),
            addon: "Fixture".to_owned(),
            original_index: index,
            size_bytes: Some(size),
            seeders: Some(seeders),
            debrid: None,
            http: false,
        }
    }

    #[test]
    fn preferred_quality_falls_back_from_1080_to_720() {
        assert_eq!(preferred_quality_tab(&["1080p", "4K"]), "1080p");
        assert_eq!(preferred_quality_tab(&["720p", "4K"]), "720p");
        assert_eq!(preferred_quality_tab(&["4K"]), "4K");
        assert_eq!(
            ordered_quality_tabs(["4K", "720p", "1080p"]),
            vec!["720p", "1080p", "4K"]
        );
    }

    #[test]
    fn quality_tab_groups_720_1080_and_4k() {
        assert_eq!(quality_tab(Some(720)), "720p");
        assert_eq!(quality_tab(Some(480)), "480p");
        assert_eq!(quality_tab(Some(1080)), "1080p");
        assert_eq!(quality_tab(None), "Auto");
        assert_eq!(quality_tab(Some(1440)), "1440p");
        assert_eq!(quality_tab(Some(2160)), "4K");
        assert_eq!(
            quality_tab(parse_stream(&input(0, "Torrentio 4k", 1, 1)).quality_height),
            "4K"
        );
        assert_eq!(
            quality_tab(parse_stream(&input(0, "Torrentio 1080p", 1, 1)).quality_height),
            "1080p"
        );
        assert_eq!(
            quality_tab(parse_stream(&input(0, "Torrentio 720p", 1, 1)).quality_height),
            "720p"
        );
    }

    #[test]
    fn ordered_quality_ranges_are_inclusive_and_reject_unlabelled_sources() {
        let range = QualityRange::parse("480p..720p").unwrap();
        assert_eq!(range.to_string(), "480p..720p");
        assert_eq!(initial_quality_priority("480p..720p", "720p", ""), Some(0));
        assert_eq!(initial_quality_priority("480p..720p", "480p", ""), Some(1));
        for quality in ["SD", "1080p", "4K", "Auto"] {
            assert!(!range.contains(quality));
            assert_eq!(initial_quality_priority("480p..720p", quality, ""), None);
        }
        let high = QualityRange::parse("1440p..8K").unwrap();
        assert!(high.contains("1440p") && high.contains("4K") && high.contains("8K"));
        assert!(!high.contains("1080p"));
        assert!(QualityRange::parse("720p..480p").is_none());
        assert!(QualityRange::parse("Auto..8K").is_none());
        let single = QualityRange::parse("720p..720p").unwrap();
        assert!(single.contains("720p") && !single.contains("480p"));
    }

    #[test]
    fn failed_1080p_prefers_720p_then_480p_before_another_1080p() {
        let mut candidates: Vec<_> = ["1080p", "480p", "4K", "Auto", "720p"]
            .into_iter()
            .filter_map(|quality| failover_quality_order("1080p", quality).map(|key| (key, quality)))
            .collect();
        candidates.sort_by_key(|(key, _)| *key);
        assert_eq!(candidates.into_iter().map(|(_, quality)| quality).collect::<Vec<_>>(),
            ["720p", "480p", "1080p"]);
    }

    #[test]
    fn original_mode_exactly_preserves_addon_order() {
        let ranked = rank_streams(
            [
                input(2, "2160p REMUX", 50, 10),
                input(0, "720p WEBRip", 1, 100),
                input(1, "1080p WEB-DL", 2, 50),
            ],
            RankingMode::Original,
            false,
        );
        assert_eq!(
            ranked
                .iter()
                .map(|stream| stream.input.original_index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn smart_ranking_is_deterministic_and_uses_original_order_as_final_tie_breaker() {
        let fixture = [
            input(1, "1080p WEB-DL x265", 2_000_000_000, 50),
            input(0, "1080p WEB-DL x265", 2_000_000_000, 50),
        ];
        let first = rank_streams(fixture.clone(), RankingMode::Smart, false);
        let second = rank_streams(fixture, RankingMode::Smart, false);
        assert_eq!(first, second);
        assert_eq!(first[0].input.original_index, 0);
    }

    #[test]
    fn smart_mode_ranks_sources_that_start_sooner_first() {
        let huge_remux = input(0, "2160p REMUX", 60 * 1_073_741_824, 8);
        let quick = input(1, "1080p WEB-DL", 2 * 1_073_741_824, 200);
        let mut cached = input(2, "1080p WEB-DL", 2 * 1_073_741_824, 5);
        cached.debrid = Some(DebridAvailability::Cached);
        let ranked = rank_streams([huge_remux, quick, cached], RankingMode::Smart, false);
        assert_eq!(
            ranked
                .iter()
                .map(|stream| stream.input.original_index)
                .collect::<Vec<_>>(),
            vec![2, 1, 0]
        );
    }

    #[test]
    fn smart_allows_bluray_and_remux_to_outrank_weaker_web_sources() {
        let gib = 1_073_741_824;
        let bluray = input(1, "1080p BluRay", 3 * gib, 10);
        let quiet_web = input(0, "1080p WEB-DL", 3 * gib, 0);
        let ranked = rank_streams([quiet_web, bluray], RankingMode::Smart, false);
        assert_eq!(ranked[0].input.original_index, 1);

        let remux = input(1, "1080p REMUX", 6 * gib, 50);
        let large_quiet_web = input(0, "1080p WEB-DL", 8 * gib, 0);
        let ranked = rank_streams([large_quiet_web, remux], RankingMode::Smart, false);
        assert_eq!(ranked[0].input.original_index, 1);
    }

    #[test]
    fn smart_prefers_containers_that_start_before_the_full_download() {
        let avi = input(0, "1080p WEB-DL x264.avi", 2 * 1_073_741_824, 200);
        let mkv = input(1, "1080p WEB-DL x264.mkv", 2 * 1_073_741_824, 40);
        let ranked = rank_streams([avi, mkv], RankingMode::Smart, false);
        assert_eq!(ranked[0].input.original_index, 1);
        assert_eq!(
            parse_stream(&input(0, "file.mkv", 1, 1))
                .container
                .as_deref(),
            Some("MKV")
        );
        assert_eq!(
            parse_stream(&input(0, "file.avi", 1, 1))
                .container
                .as_deref(),
            Some("AVI")
        );
    }

    #[test]
    fn suspicious_streams_are_hidden_but_recoverable() {
        let fake = input(0, "2160p FAKE install codec", 1, 9999);
        assert!(rank_streams([fake.clone()], RankingMode::Smart, false).is_empty());
        let visible = rank_streams([fake], RankingMode::Smart, true);
        assert!(visible[0].filtered);
    }

    #[test]
    fn provider_outage_is_neutral() {
        let mut unavailable = input(0, "1080p", 2_000_000_000, 20);
        unavailable.debrid = Some(DebridAvailability::ProviderUnavailable);
        let mut unknown = unavailable.clone();
        unknown.debrid = Some(DebridAvailability::Unknown);
        assert_eq!(
            rank_streams([unavailable], RankingMode::Smart, false)[0].score,
            rank_streams([unknown], RankingMode::Smart, false)[0].score
        );
    }

    #[test]
    fn season_packs_and_huge_rips_rank_below_episode_sized_sources() {
        let pack = input(0, "Show.S01.Complete.1080p.WEB-DL", 80 * 1_073_741_824, 80);
        let episode = input(1, "Show.S01E04.1080p.WEB-DL.mkv", 2 * 1_073_741_824, 25);
        assert!(bulk_rip_autoplay_exclusion(
            &pack.name,
            &pack.description,
            pack.size_bytes
        )
        .is_some());
        assert!(bulk_rip_autoplay_exclusion(
            &episode.name,
            &episode.description,
            episode.size_bytes
        )
        .is_none());
        let ranked = rank_streams([pack, episode], RankingMode::Smart, false);
        assert_eq!(ranked[0].input.original_index, 1);
        assert!(
            ranked
                .iter()
                .any(|stream| stream.reasons.iter().any(|r| r.label.contains("season pack")))
        );
    }

    #[test]
    fn anthology_and_collection_labels_count_as_bulk_rips() {
        assert!(bulk_rip_autoplay_exclusion(
            "Alien Anthologie Version Cinema 1080p",
            "",
            Some(12 * 1_073_741_824)
        )
        .is_some());
        assert!(bulk_rip_autoplay_exclusion(
            "Alien 6-Film Collection",
            "",
            Some(30 * 1_073_741_824)
        )
        .is_some());
        assert!(bulk_rip_autoplay_exclusion(
            "Alien.1979.1080p.WEB-DL.mkv",
            "👤 40 💾 8.2 GB",
            Some(8 * 1_073_741_824)
        )
        .is_none());
        // Bare "complete" / "seria" must not ban ordinary single titles.
        assert!(bulk_rip_autoplay_exclusion(
            "Completely.Broken.2024.1080p.WEB-DL.mkv",
            "seria filmowa PL",
            Some(3 * 1_073_741_824)
        )
        .is_none());
        assert!(bulk_rip_autoplay_exclusion(
            "Show.Sezon.2.Complete.1080p.WEB-DL",
            "",
            Some(12 * 1_073_741_824)
        )
        .is_some());
    }

    #[test]
    fn higher_seeders_beat_slightly_larger_low_seed_rips() {
        let quiet = input(0, "Title.1080p.WEB-DL.mkv", 3 * 1_073_741_824, 2);
        let lively = input(1, "Title.1080p.WEB-DL.mkv", 4 * 1_073_741_824, 60);
        let ranked = rank_streams([quiet, lively], RankingMode::Smart, false);
        assert_eq!(ranked[0].input.original_index, 1);
    }

    #[test]
    fn unknown_seeders_lose_to_known_swarm_webdl() {
        let mut unknown = input(0, "Title.1080p.REMUX.mkv", 25 * 1_073_741_824, 0);
        unknown.seeders = None;
        unknown.description = "Title 1080p REMUX".to_owned();
        let lively = input(1, "Title.720p.WEB-DL.mkv", 2 * 1_073_741_824, 40);
        let ranked = rank_streams([unknown, lively], RankingMode::Smart, false);
        assert_eq!(ranked[0].input.original_index, 1);
    }

    #[test]
    fn remembered_release_is_tried_first_even_against_higher_base_score() {
        let other = input(0, "Other.Title.1080p.WEB-DL.mkv", 2 * 1_073_741_824, 80);
        let remembered = input(1, "Buddy.2026.1080p.AMZN.WEB-DL.mkv", 3 * 1_073_741_824, 5);
        let mut ranked = rank_streams([other, remembered], RankingMode::Smart, false);
        prefer_remembered_release(&mut ranked, "Buddy 2026 1080p AMZN WEB-DL");
        assert_eq!(ranked[0].input.original_index, 1);
        assert!(
            ranked[0]
                .reasons
                .iter()
                .any(|reason| reason.label.contains("Previously watched"))
        );
    }

    #[test]
    fn generic_provider_history_does_not_boost_multiple_releases() {
        let mut first = input(0, "Torrentio 1080p", 2 * 1_073_741_824, 27);
        first.description = "Lilja BDRip AV1 1080p".to_owned();
        let mut second = input(1, "Torrentio 1080p", 2 * 1_073_741_824, 1);
        second.description = "Lilja WEBRip H264 1080p".to_owned();
        let mut ranked = rank_streams([first, second], RankingMode::Seeders, false);
        let before = ranked.iter().map(|s| (s.input.id.clone(), s.score)).collect::<Vec<_>>();
        prefer_remembered_release(&mut ranked, "Torrentio 1080p");
        assert_eq!(before, ranked.iter().map(|s| (s.input.id.clone(), s.score)).collect::<Vec<_>>());
        assert!(ranked.iter().all(|s| s.reasons.iter().all(|r| r.label != "Previously watched release")));
    }

    #[test]
    fn inflated_reported_seeders_have_a_bounded_score() {
        let moderate = input(0, "Title.1080p.WEB-DL.mkv", 2 * 1_073_741_824, 50);
        let inflated = input(1, "Title.1080p.WEB-DL.mkv", 2 * 1_073_741_824, 1_000_000);
        let ranked = rank_streams([moderate, inflated], RankingMode::Smart, false);
        assert_eq!(ranked[0].score, ranked[1].score);
        // The tie-breaker must not reintroduce an unlimited seeder bonus.
        assert_eq!(ranked[0].input.original_index, 0);
    }

    #[test]
    fn parses_seeders_and_size_correctly() {
        let desc = "Musafir.Cafe.2026.S01.1080p.NF.WEB-DL.Multi..DD+.5.1.Atmos.x264-KiN\nMusafir Cafe-S01E01-Arrival.1080p.Multi.WEB-DL.DD+.5.1.Atmos.x264-KiN..mkv\n👤 5 💾 1.24 GB ≡ EZTV";
        assert_eq!(parse_seeders_from_text(desc), Some(5));
        assert_eq!(
            parse_size_bytes_from_text(desc),
            Some((1.24 * 1_073_741_824.0) as u64)
        );

        let formatted = format_stream_description("Torrentio 1080p", desc, None, None);
        assert!(formatted.contains("👤 5"));
        assert!(formatted.contains("💾 1.24 GB"));
        assert_eq!(formatted.lines().count(), 2);
    }

    #[test]
    fn ensures_seeds_and_size_when_only_in_behavior_hints() {
        let formatted = format_stream_description(
            "HTTP Stream",
            "Big Buck Bunny 1080p",
            Some(1_331_691_520),
            Some(12),
        );
        assert!(formatted.contains("👤 12"));
        assert!(formatted.contains("💾 1.24 GB"));
        assert_eq!(formatted.lines().count(), 2);
    }
}
