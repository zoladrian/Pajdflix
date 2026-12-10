use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use serde::{Deserialize, Serialize};

const LOST: char = '\u{fffd}';
const ACCENTS: &str = "ąćęłńóśźżĄĆĘŁŃÓŚŹŻ";
const MAX_CAPTION_CHARS: usize = 240;
const MAX_REFERENCE_LINES: usize = 8_000;

#[derive(Debug, Serialize)]
pub struct Repair {
    pub text: String,
    pub reference_fixes: usize,
    pub context_fixes: usize,
    pub remaining: usize,
}

/// The catalog returns files for the title, so their timing is never used here.
pub fn reference_lookup(media_id: &str) -> Option<String> {
    let mut parts = media_id.split(':');
    let imdb = parts.next()?;
    let digits = imdb.strip_prefix("tt")?;
    if !(7..=12).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut url = format!(
        "https://api.thesubtitledb.org/v1/by-imdb/{imdb}?lang=pl&format=srt&limit=6&client=pajdflix"
    );
    match (parts.next(), parts.next(), parts.next()) {
        (None, None, None) => {}
        (Some(season), Some(episode), None) => {
            let season = season.parse::<u16>().ok()?;
            let episode = episode.parse::<u16>().ok()?;
            if episode == 0 {
                return None;
            }
            write!(url, "&season={season}&episode={episode}").ok()?;
        }
        _ => return None,
    }
    Some(url)
}

#[derive(Deserialize)]
pub struct ReferenceBundle {
    title: ReferenceTitle,
    subtitles: ReferencePage,
}

#[derive(Deserialize)]
struct ReferenceTitle {
    imdb: String,
    name: String,
    media_type: Option<String>,
}

#[derive(Deserialize)]
struct ReferencePage {
    items: Vec<ReferenceItem>,
}

#[derive(Deserialize)]
struct ReferenceItem {
    id: u64,
    language: String,
    format: String,
    download_url: String,
}

impl ReferenceBundle {
    pub fn urls(&self, media_id: &str) -> Vec<String> {
        let imdb = media_id.split(':').next().unwrap_or_default();
        let kind = if media_id.contains(':') {
            "tv"
        } else {
            "movie"
        };
        if self.title.imdb != imdb
            || self.title.name.trim().is_empty()
            || self.title.media_type.as_deref() != Some(kind)
        {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        self.subtitles
            .items
            .iter()
            .filter_map(|item| {
                if item.language != "pl" || item.format != "srt" {
                    return None;
                }
                let expected = format!("https://api.thesubtitledb.org/get/{}", item.id);
                (item.download_url == expected && seen.insert(item.id))
                    .then(|| format!("{expected}?client=pajdflix"))
            })
            .take(6)
            .collect()
    }
}

/// Fill only U+FFFD in SRT/WebVTT dialogue. Preserve cue times, formatting and
/// all readable characters. Clean copies are used as text evidence only.
pub fn repair(text: &str, references: &[String]) -> Repair {
    let lines_by_length = reference_lines(references.iter().map(String::as_str).chain([text]));
    let phrases: Vec<Vec<&str>> = CONTEXT_PHRASES
        .lines()
        .map(|phrase| phrase.split_whitespace().collect())
        .collect();
    let mut result = Repair {
        text: String::with_capacity(text.len()),
        reference_fixes: 0,
        context_fixes: 0,
        remaining: 0,
    };
    let mut cues = CueLines::default();
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if !cues.is_dialogue(body) || !body.contains(LOST) {
            result.text.push_str(line);
            continue;
        }
        let trimmed = body.trim();
        let mut chars: Vec<_> = trimmed.chars().collect();
        if chars.len() > MAX_CAPTION_CHARS {
            result.remaining += chars.iter().filter(|&&character| character == LOST).count();
            result.text.push_str(line);
            continue;
        }
        let markup = markup_positions(&chars);
        let (positions, pattern): (Vec<_>, Vec<_>) = text_positions(&chars, &markup).unzip();
        let visible = pattern
            .iter()
            .filter(|character| character.is_alphabetic())
            .count();
        if visible >= 12
            && let Some(lines) = lines_by_length.get(&pattern.len())
            && lines.len() <= 512
            && let Some(reference) = agreeing_reference(&pattern, lines)
        {
            for (index, replacement) in reference {
                chars[positions[index]] = replacement;
                result.reference_fixes += 1;
            }
        }
        if chars.contains(&LOST) {
            result.context_fixes += fix_context(&mut chars, &markup, &phrases);
        }
        result.remaining += chars.iter().filter(|&&character| character == LOST).count();
        let leading = body.len() - body.trim_start().len();
        result.text.push_str(&body[..leading]);
        result.text.extend(chars);
        result.text.push_str(&line[leading + trimmed.len()..]);
    }
    result
}

fn reference_lines<'a>(texts: impl Iterator<Item = &'a str>) -> HashMap<usize, HashSet<Vec<char>>> {
    let mut lines_by_length = HashMap::<usize, HashSet<Vec<char>>>::new();
    let mut count = 0;
    for text in texts {
        let mut cues = CueLines::default();
        let mut previous: Option<Vec<char>> = None;
        for line in text.lines() {
            if !cues.is_dialogue(line) || line.contains(LOST) || line.len() > 1_024 {
                previous = None;
                continue;
            }
            let chars: Vec<_> = line.chars().collect();
            let markup = markup_positions(&chars);
            let plain: Vec<_> = text_positions(&chars, &markup)
                .map(|(_, character)| character)
                .collect();
            let joined = previous.replace(plain.clone()).map(|mut earlier| {
                earlier.extend(&plain);
                earlier
            });
            for line in std::iter::once(plain).chain(joined) {
                let len = line.len();
                if (12..=MAX_CAPTION_CHARS).contains(&len)
                    && line.iter().any(|&character| ACCENTS.contains(character))
                    && lines_by_length.entry(len).or_default().insert(line)
                {
                    count += 1;
                    if count == MAX_REFERENCE_LINES {
                        return lines_by_length;
                    }
                }
            }
        }
    }
    lines_by_length
}

fn text_positions<'a>(
    chars: &'a [char],
    markup: &'a [bool],
) -> impl Iterator<Item = (usize, char)> + 'a {
    chars
        .iter()
        .copied()
        .enumerate()
        .filter(move |&(index, character)| {
            !markup[index] && (character.is_alphanumeric() || character == LOST)
        })
}

fn agreeing_reference(damaged: &[char], lines: &HashSet<Vec<char>>) -> Option<Vec<(usize, char)>> {
    let mut best = None;
    for line in lines {
        if let Some(candidate) = replacements(damaged, line.iter().copied()) {
            if best.as_ref().is_some_and(|previous| *previous != candidate) {
                return None;
            }
            best = Some(candidate);
        }
    }
    best
}

fn replacements(damaged: &[char], clean: impl Iterator<Item = char>) -> Option<Vec<(usize, char)>> {
    let mut changes = Vec::new();
    let mut clean = clean;
    for (index, &character) in damaged.iter().enumerate() {
        let suggested = clean.next()?;
        if character == LOST && ACCENTS.contains(suggested) {
            changes.push((index, suggested));
        } else if character != suggested {
            return None;
        }
    }
    clean.next().is_none().then_some(changes)
}

fn apply_replacements(chars: &mut [char], replacements: &[(usize, char)]) -> usize {
    for &(index, value) in replacements {
        chars[index] = value;
    }
    replacements.len()
}

fn markup_positions(chars: &[char]) -> Vec<bool> {
    let mut closing = None;
    chars
        .iter()
        .map(|&character| {
            if let Some(end) = closing {
                if character == end {
                    closing = None;
                }
                return true;
            }
            closing = match character {
                '<' => Some('>'),
                '{' => Some('}'),
                _ => None,
            };
            closing.is_some()
        })
        .collect()
}

fn fix_context(chars: &mut [char], markup: &[bool], phrases: &[Vec<&str>]) -> usize {
    let mut words = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        if !is_word_character(chars[start]) || markup[start] {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < chars.len() && is_word_character(chars[end]) && !markup[end] {
            end += 1;
        }
        words.push(start..end);
        start = end;
    }
    let mut suggestions = HashMap::<usize, (usize, Option<char>)>::new();
    for phrase in phrases {
        for window in words.windows(phrase.len()) {
            if window.windows(2).any(|pair| {
                chars[pair[0].end..pair[1].start]
                    .iter()
                    .any(|character| !character.is_whitespace())
            }) {
                continue;
            }
            let mut proposal = Vec::new();
            let matched = window.iter().zip(phrase).all(|(range, expected)| {
                let word = &chars[range.clone()];
                let casing = word.iter().filter(|character| character.is_alphabetic());
                let uppercase = casing.clone().count() > 1
                    && casing.clone().all(|character| character.is_uppercase());
                let lower: Vec<_> = word
                    .iter()
                    .flat_map(|character| character.to_lowercase())
                    .collect();
                if lower.len() != word.len() {
                    return false;
                }
                let Some(changes) = replacements(&lower, expected.chars()) else {
                    return false;
                };
                proposal.extend(changes.into_iter().map(|(index, letter)| {
                    let position = range.start + index;
                    let letter = if uppercase || position == 0 {
                        letter.to_uppercase().next().unwrap_or(letter)
                    } else {
                        letter
                    };
                    (position, letter)
                }));
                true
            });
            if matched {
                for (index, letter) in proposal {
                    suggestions
                        .entry(index)
                        .and_modify(|current| {
                            if current.0 < phrase.len() {
                                *current = (phrase.len(), Some(letter));
                            } else if current.0 == phrase.len() && current.1 != Some(letter) {
                                current.1 = None;
                            }
                        })
                        .or_insert((phrase.len(), Some(letter)));
                }
            }
        }
    }
    let changes: Vec<_> = suggestions
        .into_iter()
        .filter_map(|(index, (_, letter))| Some((index, letter?)))
        .collect();
    apply_replacements(chars, &changes)
}

fn is_word_character(character: char) -> bool {
    character.is_alphabetic() || character == LOST
}

#[derive(Default)]
struct CueLines {
    in_cue: bool,
    in_note: bool,
}

impl CueLines {
    fn is_dialogue(&mut self, line: &str) -> bool {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            self.in_cue = false;
            self.in_note = false;
        } else if !self.in_cue && (line == "NOTE" || line.starts_with("NOTE ")) {
            self.in_note = true;
        } else if !self.in_note
            && line.split_once("-->").is_some_and(|(start, end)| {
                [start, end].into_iter().all(|value| {
                    value
                        .trim()
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_digit)
                        && value.contains(':')
                })
            })
        {
            self.in_cue = true;
        } else {
            return self.in_cue;
        }
        false
    }
}

// Explicit forms and phrases used in dialogue. Ambiguous conjugations such as
// "robi�" appear only with a subject. Names and open-ended guesses are omitted.
const CONTEXT_PHRASES: &str = "dziękuję
dziękujemy
oczywiście
naprawdę
się
mną
tobą
twoją
moją
swoją
jakąś
jakiegoś
czegoś
kogoś
czymś
kimś
gdzieś
skąd
kiedyś
jakoś
już
też
chociaż
ponieważ
przecież
wciąż
zresztą
zupełnie
właśnie
również
później
wcześniej
dziś
żeby
żebym
żebyś
żebyśmy
żebyście
że
byłem
byłam
byliśmy
byłyśmy
byłeś
byłaś
będzie
będziesz
będziemy
będziecie
będę
będą
chciałem
chciałam
chciałeś
chciałaś
mogłem
mogłam
mógłbyś
mogłabyś
mogliśmy
mogłyśmy
stąd
dotąd
zostałem
zostałam
zostałeś
zostałaś
rozmawialiśmy
rozmawiałyśmy
spróbuj
próbuję
wróciłem
wróciłam
wróciliśmy
śniadanie
do widzenia
proszę cię
proszą cię
proszę pani
co się stało
co się dzieje
jak się masz
jak się czujesz
nic się nie stało
nie martw się
nie bój się
nie spóźnij się
nie śpiesz się
nie kłóć się
nie ruszaj się
nie poddawaj się
uspokój się
cieszę się
cieszą się
boję się
boją się
chodź tutaj
chodź ze mną
pójdź ze mną
zostań tutaj
zostań ze mną
zostaw mnie w spokoju
nie mogę
nie mogą
nie chcę
nie chcą
nie pójdę
nie pójdą
nie wrócę
nie wrócą
ja robię
my robimy
oni robią
one robią
ja będę
oni będą
one będą
ja nie mogę
oni nie mogą
one nie mogą
ja chcę
oni chcą
one chcą
ja mówię
oni mówią
one mówią
ja to zrobię
chcę ci pomóc
chcą ci pomóc
muszę iść
muszą iść
idę do domu
idą do domu
idź do domu
wrócę do domu
wrócą do domu
wróć do domu
już idę
już idą
już wracam
obiecuję ci
obiecują ci
słucham cię
kocham cię
tęsknię za tobą
w porządku
masz rację
mów prawdę
jeszcze raz dziękuję
załóż kurtkę
zamknij drzwi
otwórz drzwi
wyłącz światło
włącz światło
pokaż mi
daj mi spokój
gdzie jesteś
gdzie byłeś
gdzie byłaś
jestem głodny
jestem głodna
było miło
wszystko będzie dobrze
co będzie dalej
do zobaczenia później
dobrze się baw
miłego dnia";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_matching_dialogue_without_using_reference_times() {
        let raw = "1\r\n00:00:00,123 --> 00:00:02,000\r\n  Kupi�em dzisiaj dobr� ksi��k�.  \r\n";
        let reference = "82\n00:02:30,000 --> 00:02:34,000\nKupiłem dzisiaj dobrą książkę.\n";
        let fixed = repair(raw, &[reference.into()]);
        assert_eq!(
            fixed.text,
            raw.replace(
                "Kupi�em dzisiaj dobr� ksi��k�.",
                "Kupiłem dzisiaj dobrą książkę."
            )
        );
        assert_eq!(fixed.reference_fixes, 5);
        assert_eq!(fixed.remaining, 0);
    }

    #[test]
    fn tolerates_another_releases_wrapping_and_punctuation() {
        let raw = "1\n00:00:00,123 --> 00:00:02,000\n<i>Kupi�em dzisiaj dobr� ksi��k�!</i>\n";
        let reference = "82\n00:02:30,000 --> 00:02:34,000\nKupiłem dzisiaj\ndobrą książkę.\n";
        let fixed = repair(raw, &[reference.into()]);
        assert!(fixed.text.contains("<i>Kupiłem dzisiaj dobrą książkę!</i>"));
        assert_eq!(fixed.reference_fixes, 5);
    }

    #[test]
    fn uses_context_and_keeps_ambiguous_letters() {
        let raw = "WEBVTT\n\nNOTE Prosz� ci�\n\n00:01.000 --> 00:02.000\nJa robi� obiad. Prosz� ci�, zosta� tutaj.\n\n00:03.000 --> 00:04.000\nRobi� obiad.\n";
        let fixed = repair(raw, &[]);
        assert!(
            fixed
                .text
                .contains("Ja robię obiad. Prosz� cię, zostań tutaj.")
        );
        assert!(fixed.text.contains("NOTE Prosz� ci�"));
        assert!(fixed.text.ends_with("Robi� obiad.\n"));
        assert_eq!(fixed.context_fixes, 3);
        assert_eq!(fixed.remaining, 2);
    }

    #[test]
    fn leaves_conflicting_reference_word_unchanged() {
        let raw = "1\n00:00:00,123 --> 00:00:02,000\nWszystkie posiłki robi� w domu.\n";
        let first = raw.replace("robi�", "robię");
        let second = raw.replace("robi�", "robią");
        assert_eq!(repair(raw, &[first, second]).text, raw);
    }

    #[test]
    fn leaves_markup_untouched() {
        let raw = "1\n00:00:00,123 --> 00:00:02,000\n<font face=\"dzi�kuj�\">Dzi�kuj�.</font>\n";
        let fixed = repair(raw, &[]);
        assert!(
            fixed
                .text
                .contains("<font face=\"dzi�kuj�\">Dziękuję.</font>")
        );
        assert_eq!(fixed.context_fixes, 2);
        assert_eq!(fixed.remaining, 2);
    }

    #[test]
    fn grammatical_subject_breaks_a_tie_between_word_forms() {
        let raw =
            "1\n00:00:00,123 --> 00:00:02,000\nJa b�d� gotowy, ale inni nie wiem, czy b�d�.\n";
        let fixed = repair(raw, &[]);
        assert!(
            fixed
                .text
                .contains("Ja będę gotowy, ale inni nie wiem, czy będ�.")
        );
        assert_eq!(fixed.context_fixes, 3);
        assert_eq!(fixed.remaining, 1);
    }

    #[test]
    fn requests_only_known_movie_or_episode_ids() {
        assert!(reference_lookup("tt0300140").unwrap().contains("lang=pl"));
        assert!(
            reference_lookup("tt0903747:2:3")
                .unwrap()
                .ends_with("&season=2&episode=3")
        );
        assert!(reference_lookup("tt0903747:2").is_none());
        assert!(reference_lookup("tt0903747:2:3&lang=en").is_none());
    }
}
