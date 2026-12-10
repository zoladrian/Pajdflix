use anyhow::{Result, ensure};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use stream_ranking::playback_policy::{
    PlaybackEnd, PlaybackSample, StallWatch, SubtitleRelease, SubtitleTarget,
    recovery_frame_matches, startup_switch_allowed, subtitle_release,
};

pub(crate) fn verify(csv: &Path) -> Result<()> {
    let moment = Instant::now();
    let paused = PlaybackSample {
        paused: true,
        ..STALLED
    };
    let seeking = PlaybackSample {
        seeking: true,
        ..STALLED
    };
    let progressing = PlaybackSample {
        recent_payload: true,
        ..STALLED
    };
    let buffered = PlaybackSample {
        buffered_until: 45.0,
        ..STALLED
    };
    let checks = [
        ("ręczny wybór blokuje opóźnione zakończenie", {
            let mut end = PlaybackEnd::default();
            end.begin(3);
            end.invalidate();
            !end.claim(3)
        }),
        ("stare zakończenie nie zużywa nowego autoplay", {
            let mut end = PlaybackEnd::default();
            end.begin(4);
            !end.claim(3) && end.claim(4) && !end.claim(4)
        }),
        (
            "poprawna klatka potwierdza wznowienie",
            recovery_frame_matches(1800.0, 1800.02),
        ),
        (
            "klatki z początku i końca nie potwierdzają wznowienia",
            !recovery_frame_matches(1800.0, 0.0) && !recovery_frame_matches(1800.0, 3600.0),
        ),
        (
            "brak czasu klatki blokuje wznowienie",
            !recovery_frame_matches(1800.0, f64::NAN),
        ),
        (
            "zacięcie bez danych przez 12 s",
            triggers(moment, STALLED, 12),
        ),
        ("zacięcie krótsze niż próg", !triggers(moment, STALLED, 11)),
        ("pauza użytkownika", !triggers(moment, paused, 20)),
        ("przewijanie", !triggers(moment, seeking, 20)),
        ("nowe dane po zacięciu", !triggers(moment, progressing, 20)),
        ("dostępny bufor", !triggers(moment, buffered, 20)),
        (
            "bufor odżył podczas sprawdzania alternatywy",
            !buffered.stalled(),
        ),
        ("ruch obrazu resetuje czas zacięcia", {
            let mut watch = StallWatch::default();
            watch.observe(moment, STALLED);
            !watch.observe(
                moment + Duration::from_secs(12),
                PlaybackSample {
                    position: 40.8,
                    ..STALLED
                },
            )
        }),
        ("jedno sprawdzenie alternatyw na zacięcie", {
            let mut watch = StallWatch::default();
            watch.observe(moment, STALLED);
            watch.observe(moment + Duration::from_secs(12), STALLED)
                && !watch.observe(moment + Duration::from_secs(13), STALLED)
        }),
        (
            "możliwy failover przed pierwszą klatką",
            startup_switch_allowed(8, 8, false, false),
        ),
        (
            "spóźniona klatka anuluje zmianę źródła",
            !startup_switch_allowed(8, 8, true, false),
        ),
        (
            "stary odcinek nie zmienia nowego źródła",
            !startup_switch_allowed(9, 8, false, false),
        ),
        (
            "pauza anuluje startową zmianę źródła",
            !startup_switch_allowed(8, 8, false, true),
        ),
        (
            "Buddy, dopasowane wydanie",
            subtitle(
                "tt37281055",
                "Buddy.2026.720p.WEBRip.x264.AAC-[YTS.GG - YTS.BZ].mp4",
                "Buddy.2026.720p.WEBRip.x264.AAC-[YTS.GG - YTS.BZ].srt",
                "",
            ) == Some(SubtitleRelease::Verified),
        ),
        (
            "Buddy, ogólny opis wydania pozostaje ręczny",
            subtitle(
                "tt37281055",
                "Buddy.2026.720p.WEBRip.x264.AAC-[YTS.GG - YTS.BZ].mp4",
                "Buddy.srt",
                "[WEB] [PAHE] [PSA] [YTS]",
            ) == Some(SubtitleRelease::Manual),
        ),
        (
            "Buddy, sama nazwa pliku bez wydania pozostaje ręczna",
            subtitle("tt37281055", "Buddy.mkv", "Buddy.srt", "") == Some(SubtitleRelease::Manual),
        ),
        (
            "Andor, ten sam odcinek z innego wydania",
            subtitle(
                "tt9253284:2:4",
                "Andor.S02E04.1080p.WEB-GROUP.mkv",
                "Andor.2x04.DVDRip.srt",
                "",
            ) == Some(SubtitleRelease::Manual),
        ),
        (
            "Severance, inny odcinek",
            subtitle(
                "tt11280740:2:5",
                "Severance.S02E05.mkv",
                "Severance.S02E04.srt",
                "Severance.S02E05.mkv",
            )
            .is_none(),
        ),
        (
            "Dark, inny sezon",
            subtitle("tt5753856:2:4", "Dark.S02E04.mkv", "Dark.S01E04.srt", "").is_none(),
        ),
        (
            "Twin Peaks, plik łączony",
            subtitle(
                "tt0098936:1:3",
                "Twin.Peaks.S01E03.mkv",
                "Twin.Peaks.S01E03E04.srt",
                "",
            )
            .is_none(),
        ),
        (
            "niepełny identyfikator odcinka",
            SubtitleTarget::parse("tt9253284:2").is_none(),
        ),
    ];
    let mut output = String::from("scenariusz;wynik\n");
    for (name, passed) in checks {
        output.push_str(&format!("{name};{}\n", if passed { "OK" } else { "BŁĄD" }));
    }
    std::fs::write(csv, output)?;
    let failed: Vec<_> = checks
        .iter()
        .filter_map(|(name, passed)| (!passed).then_some(*name))
        .collect();
    ensure!(failed.is_empty(), "Nieudane próby: {}", failed.join(", "));
    println!(
        "Sprawdzone scenariusze odtwarzania i napisów: {}",
        checks.len()
    );
    Ok(())
}

const STALLED: PlaybackSample = PlaybackSample {
    position: 40.0,
    buffered_until: 40.2,
    buffering: true,
    paused: false,
    seeking: false,
    recent_payload: false,
};

fn triggers(now: Instant, sample: PlaybackSample, seconds: u64) -> bool {
    let mut watch = StallWatch::default();
    watch.observe(now, STALLED);
    watch.observe(now + Duration::from_secs(seconds), sample)
}

fn subtitle(id: &str, playing_file: &str, file: &str, release: &str) -> Option<SubtitleRelease> {
    subtitle_release(
        &SubtitleTarget::parse(id)?,
        Some(playing_file),
        file,
        release,
    )
}
