use std::ops::Range;

/// The signatures describe branded cards found in downloaded subtitles.
/// Aggregators can forward a card from a different provider, so the card
/// identifies the brand independently of the download host.
fn known_promotion(body: &str) -> bool {
    let text = body.replace('’', "'").to_lowercase();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let domain = |hosts: &[&str]| {
        text.split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-')))
            .map(|token| token.trim_end_matches('.').trim_start_matches("www."))
            .any(|token| hosts.contains(&token))
    };
    (domain(&["wyzie.io", "sub.wyzie.io"]) && text.contains("you're on the free plan"))
        || (domain(&["napiprojekt.pl"])
            && ((text.contains("nowa jako") && text.contains("napis"))
                || text.contains("specjalnie dopasowane do")))
        || (domain(&["ray.app", "getray.app", "tryray.app"])
            && (text.contains("ray generuje je natychmiast")
                || text.contains("ray generates them instantly")
                || (text.contains("ponad 200") && text.contains("jedna aplikacja"))))
}

fn blocks(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut lines = text
        .split_inclusive('\n')
        .scan(0, |offset, line| {
            let at = *offset;
            *offset += line.len();
            Some((at, line))
        })
        .peekable();
    std::iter::from_fn(move || {
        let (start, first) = lines.find(|(_, line)| !line.trim().is_empty())?;
        let mut end = start + first.len();
        while lines
            .peek()
            .is_some_and(|(_, line)| !line.trim().is_empty())
        {
            let (at, line) = lines.next()?;
            end = at + line.len();
        }
        Some(start..end)
    })
}

fn timestamp(value: &str, vtt: bool) -> bool {
    let Some((clock, millis)) = value.rsplit_once(if vtt {
        '.'
    } else if value.contains(',') {
        ','
    } else {
        '.'
    }) else {
        return false;
    };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let colon_count = clock.bytes().filter(|&b| b == b':').count();
    (colon_count == 2 || (vtt && colon_count == 1))
        && clock.split(':').all(digits)
        && millis.len() == 3
        && digits(millis)
}

fn cue_text(block: &str, vtt: bool) -> Option<&str> {
    let (first, rest) = block.split_once('\n')?;
    let (timing, body) = if first.contains("-->") {
        (first, rest)
    } else if vtt || (!first.trim().is_empty() && first.trim().bytes().all(|b| b.is_ascii_digit()))
    {
        rest.split_once('\n')?
    } else {
        return None;
    };
    let (start, end) = timing.split_once("-->")?;
    (timestamp(start.trim(), vtt) && timestamp(end.split_whitespace().next()?, vtt)).then_some(body)
}

fn timed_promotions(text: &str) -> Option<String> {
    let mut blocks = blocks(text).peekable();
    let first_line = text[blocks.peek()?.clone()].lines().next()?.trim();
    let vtt = first_line.split_whitespace().next() == Some("WEBVTT");
    if vtt {
        blocks.next();
        while blocks.peek().is_some_and(|range| {
            text[range.clone()]
                .split_whitespace()
                .next()
                .is_some_and(|line| matches!(line, "NOTE" | "STYLE" | "REGION"))
        }) {
            blocks.next();
        }
    }
    let start = blocks.peek()?.start;
    let mut removed = false;
    for range in blocks {
        if !cue_text(&text[range.clone()], vtt).is_some_and(known_promotion) {
            return removed.then(|| format!("{}{}", &text[..start], &text[range.start..]));
        }
        removed = true;
    }
    removed.then(String::new)
}

fn microdvd_promotions(text: &str) -> Option<String> {
    let text_start = text.len() - text.trim_start().len();
    let mut offset = text_start;
    let mut removed_from = None;
    for line in text[text_start..].split_inclusive('\n') {
        let at = offset;
        offset += line.len();
        let cue = line
            .trim()
            .strip_prefix('{')
            .and_then(|line| line.split_once("}{"))
            .and_then(|(first, rest)| rest.split_once('}').map(|(last, body)| (first, last, body)));
        let Some((first, last, body)) = cue
            .filter(|(first, last, _)| first.parse::<u64>().is_ok() && last.parse::<u64>().is_ok())
        else {
            return removed_from.map(|start| format!("{}{}", &text[..start], &text[at..]));
        };
        if at == text_start
            && first == last
            && body
                .parse::<f64>()
                .is_ok_and(|fps| fps.is_finite() && fps > 0.0)
        {
            continue;
        }
        if !known_promotion(&body.replace('|', " ")) {
            return removed_from.map(|start| format!("{}{}", &text[..start], &text[at..]));
        }
        removed_from.get_or_insert(at);
    }
    removed_from.map(|_| String::new())
}

/// Remove only contiguous leading promotional cues. `None` preserves the
/// original bytes, and an empty replacement means the file contained only ads.
pub fn strip_leading_promotions(text: &str) -> Option<String> {
    if text.trim_start().starts_with('{') {
        microdvd_promotions(text)
    } else {
        timed_promotions(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WYZIE: &str =
        "1\r\n00:00:00,000 --> 00:00:05,000\r\nYou're on the free plan. sub.wyzie.io\r\n\r\n";
    const DIALOGUE: &str = "2\r\n00:00:12,000 --> 00:00:15,000\r\nZażółć gęślą jaźń.\r\n";

    #[test]
    fn strips_the_leading_banner_without_touching_times_or_polish_dialogue() {
        assert_eq!(
            strip_leading_promotions(&format!("{WYZIE}{DIALOGUE}\r\n{WYZIE}")),
            Some(format!("{DIALOGUE}\r\n{WYZIE}"))
        );
        assert_eq!(strip_leading_promotions(WYZIE).as_deref(), Some(""));
    }

    #[test]
    fn leaves_links_unknown_slogans_and_later_ads_alone() {
        let link = "1\n00:00:00,000 --> 00:00:03,000\nhttps://getray.app\n\n";
        let other = "1\n00:00:00,000 --> 00:00:03,000\nPobierz napisy za darmo: example.com\n\n";
        for text in [link, other, &format!("{DIALOGUE}\r\n{WYZIE}")] {
            assert_eq!(strip_leading_promotions(text), None);
        }
    }

    #[test]
    fn preserves_webvtt_headers_and_microdvd_frame_numbers() {
        let header = "WEBVTT\n\nNOTE Zachowaj opis\n\n";
        let ads = "banner\n00:00.000 --> 00:04.000\nRay generates them instantly: getray.app\n\n";
        let cue = "02:00.000 --> 02:03.000 align:start\nŻółć i śnieg.\n";
        assert_eq!(
            strip_leading_promotions(&format!("{header}{ads}{cue}")),
            Some(format!("{header}{cue}"))
        );
        let frames =
            "{1}{1}25.000\n{5}{45}www.NapiProjekt.pl - nowa jakość napisów.\n{80}{120}Śnieg.\n";
        assert_eq!(
            strip_leading_promotions(frames).as_deref(),
            Some("{1}{1}25.000\n{80}{120}Śnieg.\n")
        );
    }
}
