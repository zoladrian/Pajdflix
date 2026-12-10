#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EpisodeMatch {
    Match,
    Mismatch,
    Unknown,
    Combined,
    Extra,
}

pub fn runtime_minutes(runtime: &str) -> Option<u16> {
    let runtime = runtime.trim();
    runtime
        .strip_suffix("minutes")
        .or_else(|| runtime.strip_suffix("min"))
        .unwrap_or(runtime)
        .trim()
        .parse::<u16>()
        .ok()
}

pub fn is_short_clip_for_episode(runtime: &str, duration_seconds: f64) -> bool {
    runtime_minutes(runtime).is_some_and(|minutes| minutes >= 10)
        && duration_seconds.is_finite()
        && duration_seconds > 0.0
        && duration_seconds < 60.0
}

#[derive(Clone, Copy, Debug)]
pub struct EpisodeTarget {
    season: u16,
    episode: u16,
    pub air_date: Option<u32>,
    pub absolute: Option<u16>,
}

impl EpisodeTarget {
    pub fn new(season: u16, episode: u16) -> Self {
        Self {
            season,
            episode,
            air_date: None,
            absolute: None,
        }
    }

    pub fn from_video_id(id: &str) -> Option<Self> {
        let (series_and_season, episode) = id.rsplit_once(':')?;
        let (series, season) = series_and_season.rsplit_once(':')?;
        if series.is_empty() {
            return None;
        }
        Some(Self::new(number(season)?, number(episode)?))
    }

    pub fn matches(self, path: &str) -> EpisodeMatch {
        use EpisodeMatch::*;

        let mut components = path.rsplit(['/', '\\']).filter(|item| !item.is_empty());
        let Some(filename) = components.next() else {
            return Unknown;
        };
        let stem = filename
            .rsplit_once('.')
            .map_or(filename, |(stem, extension)| {
                if ["mkv", "mp4", "avi", "mov", "m4v", "ts", "webm", "wmv"]
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
                {
                    stem
                } else {
                    filename
                }
            });
        let normalized = stem.replace('×', "x").to_ascii_lowercase();
        let tokens = tokens(&normalized);
        let mut folder = None;
        for component in components {
            if [
                "extras",
                "trailers",
                "samples",
                "featurettes",
                "behind the scenes",
            ]
            .iter()
            .any(|name| component.eq_ignore_ascii_case(name))
            {
                return Extra;
            }
            folder = folder.or_else(|| folder_season(component));
        }
        if tokens
            .first()
            .is_some_and(|token| matches!(token.word, "sample" | "trailer" | "ncop" | "nced"))
            || tokens.last().is_some_and(|token| {
                matches!(
                    token.word,
                    "sample" | "trailer" | "featurette" | "ncop" | "nced"
                )
            })
        {
            return Extra;
        }

        if let Some(parsed) = markers(&tokens, folder) {
            if parsed.conflict {
                return Unknown;
            }
            if parsed.season != self.season || !parsed.contains(self.episode) {
                return Mismatch;
            }
            if folder.is_some_and(|season| season != parsed.season) {
                return Unknown;
            }
            return if parsed.combined { Combined } else { Match };
        }
        if let Some(expected) = self.air_date
            && let Some(actual) = tokens.windows(3).find_map(date)
        {
            return if actual == expected { Match } else { Mismatch };
        }
        if let Some(expected) = self.absolute
            && let Some(actual) = absolute_episode(&tokens)
        {
            return if actual == expected { Match } else { Mismatch };
        }
        Unknown
    }

    /// Trust the selected index when it is verified. Otherwise require exactly
    /// one verified video in the torrent before overriding the addon's index.
    pub fn select_file<'a>(
        self,
        requested: Option<usize>,
        files: impl Iterator<Item = (usize, &'a str)> + Clone,
    ) -> Result<usize, EpisodeMatch> {
        self.select_file_for_series(requested, files, &[])
    }

    pub fn select_file_for_series<'a>(
        self,
        requested: Option<usize>,
        files: impl Iterator<Item = (usize, &'a str)> + Clone,
        names: &[String],
    ) -> Result<usize, EpisodeMatch> {
        let matches = |file: &str| {
            let verdict = self.matches(file);
            if verdict == EpisodeMatch::Match && episode_title_conflicts(file, names) {
                EpisodeMatch::Mismatch
            } else {
                verdict
            }
        };
        let selected =
            requested.and_then(|requested| files.clone().find(|(index, _)| *index == requested));
        let verdict = selected.map_or(EpisodeMatch::Unknown, |(_, name)| matches(name));
        if let Some((index, _)) = selected
            && verdict == EpisodeMatch::Match
        {
            return Ok(index);
        }

        let mut matches = files.filter(|(_, path)| matches(path) == EpisodeMatch::Match);
        match (matches.next(), matches.next()) {
            (Some((index, _)), None) => Ok(index),
            (None, _) => Err(verdict),
            _ => Err(EpisodeMatch::Unknown),
        }
    }
}

pub fn episode_title_conflicts(path: &str, names: &[String]) -> bool {
    !names.is_empty() && episode_title_agrees(path, names) == Some(false)
}

pub fn episode_title_agrees(path: &str, names: &[String]) -> Option<bool> {
    let filename = path.rsplit(['/', '\\']).next()?;
    let mut filename = filename.trim_start();
    while let Some(group) = filename.strip_prefix('[').and_then(|name| name.split_once(']')) {
        filename = group.1.trim_start();
    }
    let normalized = filename.to_ascii_lowercase();
    let tokens = tokens(&normalized);
    let marker = (0..tokens.len()).find(|&index| explicit(&tokens[index..], None).is_some())?;
    let prefix_end: usize = tokens[..marker].iter().map(|token| token.separator.len() + token.word.len()).sum();
    let title = normalize_title(&normalized[..prefix_end]);
    let without_year = title.rsplit_once(' ').filter(|(_, suffix)| {
        suffix.len() == 4 && suffix.parse::<u16>().is_ok_and(|year| (1900..=2100).contains(&year))
    }).map_or(title.as_str(), |(name, _)| name);
    let generic = without_year.split_whitespace().next().is_some_and(|word| {
        episode_word(word) || season_word(word) || matches!(word, "part" | "disc" | "disk")
    });
    if generic || !without_year.chars().any(char::is_alphabetic) {
        return None;
    }
    let mut names = names.iter().map(|name| normalize_title(name)).filter(|name| !name.is_empty()).peekable();
    names.peek()?;
    Some(names.any(|name| name == title || name == without_year))
}

fn normalize_title(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).map(|ch| match ch {
        'ą' => 'a', 'ć' => 'c', 'ę' => 'e', 'ł' => 'l', 'ń' => 'n',
        'ó' => 'o', 'ś' => 's', 'ź' | 'ż' => 'z',
        ch if ch.is_alphanumeric() => ch,
        _ => ' ',
    }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn number(word: &str) -> Option<u16> {
    if word.is_empty() || !word.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    word.parse().ok()
}

#[derive(Clone, Copy)]
struct Token<'a> {
    separator: &'a str,
    word: &'a str,
}

fn tokens(mut name: &str) -> Vec<Token<'_>> {
    let word_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '第' | '話' | '话' | '集');
    let mut tokens = Vec::new();
    while !name.is_empty() {
        let start = name.trim_start_matches(|c| !word_char(c));
        let separator = &name[..name.len() - start.len()];
        let end = start.find(|c| !word_char(c)).unwrap_or(start.len());
        if end == 0 {
            break;
        }
        tokens.push(Token {
            separator,
            word: &start[..end],
        });
        name = &start[end..];
    }
    tokens
}

fn season_prefix(word: &str) -> Option<&str> {
    word.strip_prefix('s').or_else(|| word.strip_prefix('t'))
}

fn season_word(word: &str) -> bool {
    matches!(
        word,
        "season" | "sezon" | "temporada" | "saison" | "staffel" | "stagione"
    )
}

fn episode_word(word: &str) -> bool {
    matches!(
        word,
        "episode" | "ep" | "odcinek" | "episodio" | "folge" | "e"
    )
}

fn folder_season(component: &str) -> Option<u16> {
    let lower = component.to_ascii_lowercase();
    let parts = tokens(&lower);
    match parts.as_slice() {
        [token] if token.word == "specials" => Some(0),
        [token] => number(season_prefix(token.word)?),
        [token, season] if season_word(token.word) => number(season.word),
        _ => None,
    }
}

fn episode_mark(word: &str) -> Option<&str> {
    word.strip_prefix("episode")
        .or_else(|| word.strip_prefix("ep"))
        .or_else(|| word.strip_prefix('e'))
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

fn explicit(tokens: &[Token<'_>], folder: Option<u16>) -> Option<(u16, Vec<u16>, usize)> {
    let word = tokens.first()?.word;
    if let Some((season, marker)) = season_prefix(word).and_then(|rest| {
        let index = rest.find('e')?;
        Some(rest.split_at(index))
    })
        && let Some(season) = number(season)
        && let Some(sequence) = episode_mark(marker)
    {
        return Some((
            season,
            sequence.split('e').map(number).collect::<Option<_>>()?,
            1,
        ));
    }
    if let Some((season, sequence)) = word.split_once('x')
        && season.len() <= 2
        && sequence.split('x').all(|part| part.len() <= 3)
    {
        return Some((
            number(season)?,
            sequence.split('x').map(number).collect::<Option<_>>()?,
            1,
        ));
    }
    let (season, offset) = if let Some(season) = season_prefix(word).and_then(number) {
        (season, 1)
    } else if season_word(word) {
        (number(tokens.get(1)?.word)?, 2)
    } else {
        (folder?, 0)
    };
    let token = tokens.get(offset)?.word;
    if let Some(sequence) = episode_mark(token) {
        Some((
            season,
            sequence.split('e').map(number).collect::<Option<_>>()?,
            offset + 1,
        ))
    } else if episode_word(token) {
        Some((
            season,
            vec![number(tokens.get(offset + 1)?.word)?],
            offset + 2,
        ))
    } else {
        None
    }
}

struct Markers {
    season: u16,
    spans: Vec<(u16, u16)>,
    combined: bool,
    conflict: bool,
}

impl Markers {
    fn contains(&self, episode: u16) -> bool {
        self.spans
            .iter()
            .any(|&(start, end)| (start..=end).contains(&episode))
    }

    fn append(&mut self, season: u16, mut episodes: Vec<u16>, range: bool, connected: bool) {
        if season != self.season
            || (!connected && episodes.iter().any(|&episode| !self.contains(episode)))
        {
            self.conflict = true;
            return;
        }
        if range {
            let last = self
                .spans
                .last_mut()
                .expect("range requires a starting episode");
            let end = episodes.remove(0);
            if end < last.1 {
                self.conflict = true;
                return;
            }
            self.combined |= end != last.1;
            last.1 = end;
        }
        for episode in episodes {
            if !self.contains(episode) {
                self.spans.push((episode, episode));
                self.combined = true;
            }
        }
    }
}

fn markers(tokens: &[Token<'_>], folder: Option<u16>) -> Option<Markers> {
    let mut matched: Option<Markers> = None;
    let mut index = 0;
    let mut adjacent = false;
    while let Some(token) = tokens.get(index) {
        let range = adjacent && token.separator == "-";
        let continuation = matched.as_ref().filter(|_| adjacent).and_then(|prior| {
            let episode = episode_mark(token.word)
                .or_else(|| (range && token.word.len() <= 3).then_some(token.word))?;
            Some((prior.season, vec![number(episode)?], 1))
        });
        if let Some((season, episodes, consumed)) =
            explicit(&tokens[index..], folder).or(continuation)
        {
            if let Some(previous) = matched.as_mut() {
                previous.append(
                    season,
                    episodes,
                    range,
                    range || (adjacent && episode_mark(token.word).is_some()),
                );
            } else {
                let combined = episodes.len() > 1;
                matched = Some(Markers {
                    season,
                    spans: episodes
                        .into_iter()
                        .map(|episode| (episode, episode))
                        .collect(),
                    combined,
                    conflict: false,
                });
            }
            adjacent = true;
            index += consumed;
        } else {
            adjacent = false;
            index += 1;
        }
    }
    matched
}

fn date(tokens: &[Token<'_>]) -> Option<u32> {
    let [year, month, day] = tokens else {
        return None;
    };
    if year.word.len() != 4
        || month.word.len() != 2
        || day.word.len() != 2
        || !matches!(month.separator, "." | "-" | "_")
        || day.separator != month.separator
    {
        return None;
    }
    let (year, month, day) = (number(year.word)?, number(month.word)?, number(day.word)?);
    let days = match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    ((1900..=2200).contains(&year) && (1..=days).contains(&day))
        .then_some(u32::from(year) * 10_000 + u32::from(month) * 100 + u32::from(day))
}

fn absolute_episode(tokens: &[Token<'_>]) -> Option<u16> {
    for (index, token) in tokens.iter().enumerate() {
        let word = token.word;
        let explicit = episode_mark(word)
            .or_else(|| {
                episode_word(word)
                    .then(|| tokens.get(index + 1).map(|next| next.word))
                    .flatten()
            })
            .or_else(|| word.strip_prefix('第')?.strip_suffix(['話', '话', '集']));
        let candidate = explicit.or_else(|| (token.separator.trim() == "-").then_some(word));
        if let Some(candidate) = candidate {
            let (digits, revision) = candidate.split_once('v').unwrap_or((candidate, "1"));
            if number(revision).is_some()
                && let Some(digits) = number(digits)
                && (explicit.is_some() || !matches!(digits, 264 | 265 | 480 | 720 | 1080 | 2160))
            {
                // An explicit fractional or ranged absolute number needs its own mapping.
                if tokens
                    .get(
                        index
                            + if candidate == word || !episode_word(word) {
                                1
                            } else {
                                2
                            },
                    )
                    .is_some_and(|next| {
                        matches!(next.separator, "." | "-") && number(next.word).is_some()
                    })
                {
                    return None;
                }
                return Some(digits);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{EpisodeMatch::*, EpisodeTarget};

    #[test]
    fn episode_numbers_do_not_confirm_a_different_series() {
        let thrones = vec!["Game of Thrones".to_owned(), "Gra o tron".to_owned()];
        let target = EpisodeTarget::new(2, 1);
        let files = [
            (0, "The.Game.2021.S02E01.FRENCH.1080p.WEB.x264.mp4"),
            (1, "Season 2/Game.of.Thrones.S02E01.1080p.BluRay.mkv"),
        ];
        assert_eq!(target.select_file_for_series(Some(0), files.into_iter(), &thrones), Ok(1));
        assert_eq!(target.select_file_for_series(None, files.into_iter(), &thrones), Ok(1));
        let ambiguous = [files[1], (2, "Game.of.Thrones.S02E01.WEB.mkv")];
        assert_eq!(target.select_file_for_series(None, ambiguous.into_iter(), &thrones), Err(Unknown));
        assert_eq!(target.select_file_for_series(Some(0), files[..1].iter().copied(), &thrones), Err(Mismatch));
        for file in ["Gra.o.tron.S02E01.mkv", "[Group] Game.of.Thrones.2011.S02E01.mkv", "S02E01.mkv"] {
            assert!(!super::episode_title_conflicts(file, &thrones), "{file}");
        }

        let sherlock = vec!["Sherlock".to_owned()];
        assert!(super::episode_title_conflicts("Sealook.S01E003.mkv", &sherlock));
        assert!(super::episode_title_conflicts("Young Sherlock 2026 S01E03 The Case of the Unarmed Man.mkv", &sherlock));
        assert!(!super::episode_title_conflicts("Sherlock.2010.S01E03.The.Great.Game.mkv", &sherlock));
    }

    #[test]
    fn distinguishes_combined_and_ambiguous_files_from_matching_episodes() {
        let target = EpisodeTarget::new(1, 4);
        for (file, verdict) in [
            ("Season 01/Episode 04.mkv", Match),
            ("Season 03/Episode 04.mkv", Mismatch),
            ("Season 01\\Silo.S03E10.mkv", Mismatch),
            ("Season 03/Silo.S01E04.mkv", Unknown),
            ("Silo.S01E04.3x10.mkv", Unknown),
            ("Silo.S01E03E04.mkv", Combined),
            ("Silo.S01EP04.mkv", Match),
            ("Silo.S01Episode04.mkv", Match),
            ("Silo.S02EP04.mkv", Mismatch),
            ("Silo.S01EP04E05.mkv", Combined),
            ("Silo.S01E03-E05.mkv", Combined),
            ("Silo.S01E03E05.mkv", Mismatch),
            ("Silo.1x03x04.mkv", Combined),
            ("Silo.1x03-1x04.mkv", Combined),
            ("Silo.S01E05-E03.mkv", Unknown),
            ("Silo.S01E04.3.Dni.mkv", Match),
            ("Silo.1920x1080.x264.v2.mkv", Unknown),
            ("Silo.S01.COMPLETE.mkv", Unknown),
            ("Extras/Silo.S01E04.Behind.the.Scenes.mkv", Extra),
        ] {
            assert_eq!(target.matches(file), verdict, "{file}");
        }
        assert_eq!(
            EpisodeTarget::new(0, 2).matches("Specials/Episode 02.mkv"),
            Match
        );
    }

    #[test]
    fn dates_and_absolute_numbers_need_an_explicit_mapping() {
        let mut target = EpisodeTarget::new(2, 4);
        assert_eq!(target.matches("Show.2026.11.27.mkv"), Unknown);
        assert_eq!(target.matches("[Studio] Show - 042v2 [1080p].mkv"), Unknown);

        target.air_date = Some(20261127);
        target.absolute = Some(42);
        assert_eq!(target.matches("Show.2026.11.27.mkv"), Match);
        assert_eq!(target.matches("Show.2026-11-28.mkv"), Mismatch);
        assert_eq!(target.matches("Show.2026-02-30.mkv"), Unknown);
        assert_eq!(target.matches("[Studio] Show - 042v2 [1080p].mkv"), Match);
        assert_eq!(target.matches("Show 第43話.mkv"), Mismatch);
        assert_eq!(target.matches("[Studio] Show - 042.5 [1080p].mkv"), Unknown);
    }

    #[test]
    fn an_invalid_index_can_only_be_replaced_by_a_unique_verified_video() {
        let target = EpisodeTarget::new(1, 4);
        let pack = [
            (0, "Silo.S03E10.mkv"),
            (1, "Silo.1x04.mkv"),
            (2, "Silo.S01E03-E04.mkv"),
        ];
        assert_eq!(target.select_file(Some(0), pack.into_iter()), Ok(1));
        assert_eq!(target.select_file(None, pack.into_iter()), Ok(1));
        assert_eq!(
            target.select_file(Some(0), pack[..1].iter().copied()),
            Err(Mismatch)
        );

        let duplicates = pack.into_iter().chain([(3, "Silo.S01E04.720p.mkv")]);
        assert_eq!(
            target.select_file(Some(0), duplicates.clone()),
            Err(Unknown)
        );
        assert_eq!(target.select_file(Some(3), duplicates), Ok(3));
    }

    #[test]
    fn a_thirty_second_clip_is_not_a_full_length_episode() {
        assert!(super::is_short_clip_for_episode("90 min", 30.656));
        assert!(super::is_short_clip_for_episode("42 minutes", 59.0));
        assert!(!super::is_short_clip_for_episode("90 min", 5000.0));
        assert!(!super::is_short_clip_for_episode("2 min", 30.656));
        assert!(!super::is_short_clip_for_episode("", 30.656));
        assert!(!super::is_short_clip_for_episode("90 min", f64::NAN));
    }
}

