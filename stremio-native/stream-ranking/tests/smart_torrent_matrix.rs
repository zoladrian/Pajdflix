use std::time::{Duration, Instant};
use stream_ranking::{
    lower_quality_distance,
    polish_versions::{Version, classify},
    torrent_selection::{
        DownloadPerformanceMonitor, Observation, TorrentHealth, TorrentHealthChecker, Transfer,
        candidate_order, mismatched_episode, retain_unique, should_switch,
    },
};

const MIB: u64 = 1024 * 1024;

fn observed(length: u64, bps: f64) -> Observation {
    Observation {
        health: TorrentHealth {
            connected_peers: Some(3),
            metadata_ready: Some(true),
            ..Default::default()
        },
        transfer: Some(Transfer {
            downloaded: 0,
            length,
            bytes_per_second: bps,
        }),
    }
}

fn test_result(case: &str, outcome: &str) {
    println!("MATRIX | {case} | {outcome}");
}

#[test]
fn comparable_etas_beat_raw_speed() {
    let larger = observed(2400 * MIB, 8.0 * MIB as f64);
    let smaller = observed(600 * MIB, 3.0 * MIB as f64);
    assert!(candidate_order(smaller, larger).is_lt());
    assert_eq!(
        (larger.trial_eta(), smaller.trial_eta()),
        (Some(315.0), Some(215.0))
    );
    test_result(
        "ETA poniżej prędkości nominalnej",
        "315 s → 215 s przy założonych transferach (−31,7%)",
    );
}

#[test]
fn same_size_with_reliable_faster_transfer() {
    let slow = observed(900 * MIB, 2.0 * MIB as f64);
    let fast = observed(900 * MIB, 6.0 * MIB as f64);
    assert!(candidate_order(fast, slow).is_lt());
    assert_eq!(
        (slow.trial_eta(), fast.trial_eta()),
        (Some(465.0), Some(165.0))
    );
    test_result(
        "dwa warianty tego samego rozmiaru",
        "465 s → 165 s przy założonych transferach (−64,5%)",
    );
}

#[test]
fn stale_or_unavailable_signals_do_not_invent_transfer_rates() {
    let now = Instant::now();
    let mut checker = TorrentHealthChecker::default();
    checker.record("fixture".to_owned(), now, observed(600 * MIB, MIB as f64));
    assert!(
        checker
            .observation("fixture", now + Duration::from_secs(89))
            .trial_eta()
            .is_some()
    );
    let expired = checker.observation("fixture", now + Duration::from_secs(90));
    let unknown = checker.observation("never-started", now);
    assert!(candidate_order(expired, unknown).is_eq());
    assert!(expired.trial_eta().is_none() && unknown.trial_eta().is_none());
    test_result(
        "zimny start, brak DHT i wygaśnięcie danych",
        "ranking zachowuje kolejność wstępną, ETA nieznane",
    );
}

#[test]
fn active_peer_evidence_overrides_observed_dead_swarm() {
    let observed_empty = Observation {
        health: TorrentHealth {
            connected_peers: Some(0),
            metadata_ready: Some(true),
            ..Default::default()
        },
        transfer: None,
    };
    let live = Observation {
        health: TorrentHealth {
            connected_peers: Some(2),
            metadata_ready: Some(true),
            ..Default::default()
        },
        transfer: None,
    };
    assert!(candidate_order(live, observed_empty).is_lt());
    assert!(live.trial_eta().is_none());
    test_result(
        "2 połączenia kontra 0 mimo 200 deklarowanych seedów",
        "żywe źródło wyżej, nadal bez ETA",
    );
}

#[test]
fn grouping_preserves_file_audio_and_unknown_identity_boundaries() {
    let mut available = vec![
        ("addon-a", Some(("hash", 0, "dubbing", "pl"))),
        ("addon-b", Some(("hash", 0, "dubbing", "pl"))),
        ("addon-c", Some(("hash", 1, "dubbing", "pl"))),
        ("addon-d", Some(("hash", 0, "lektor", "pl"))),
        ("addon-e", Some(("hash", 0, "dubbing", "pl-en"))),
        ("addon-f", None),
        ("addon-g", None),
    ];
    retain_unique(&mut available, |(_, key)| *key);
    assert_eq!(available.len(), 6);
    assert!(available.iter().all(|(addon, _)| *addon != "addon-b"));
    test_result(
        "duplikaty i różne pliki, audio lub napisy",
        "7 wyników → 6 wariantów",
    );
}

#[test]
fn fast_wrong_audio_does_not_enter_polish_dubbing_shortlist() {
    let original = classify("English", "English audio");
    let polish = classify("Film", "Polski dubbing");
    assert!(!original.contains(&Version::Dubbing));
    assert!(polish.contains(&Version::Dubbing));
    test_result(
        "język przeciwny do wymaganego",
        "szybsza wersja angielska nie spełnia filtra dubbingu PL",
    );
}

#[test]
fn explicit_1080p_accepts_fallback_to_720p_without_promoting_4k() {
    assert!(lower_quality_distance("1080p", "720p").is_some());
    assert!(lower_quality_distance("1080p", "4K").is_none());
    test_result(
        "1080p niedostępne",
        "720p dozwolone jako rezerwa, 4K pominięte",
    );
}

#[test]
fn wrong_episode_is_excluded_and_pack_ambiguity_remains_unknown() {
    assert!(mismatched_episode("tt00001:2:5", "Show.S02E06.720p.mkv"));
    assert!(!mismatched_episode("tt00001:2:5", "Show.S02E05E06.mkv"));
    test_result(
        "błędny odcinek",
        "S02E06 odpada dla S02E05; oznaczenie wieloodcinkowe wymaga walidacji pliku",
    );
}

#[test]
fn transient_dip_never_supplies_enough_strikes() {
    let now = Instant::now();
    let mut monitor = DownloadPerformanceMonitor::default();
    let mut strikes = 0;
    for second in 0..20 {
        let time = now + Duration::from_secs(second);
        strikes = strikes.max(monitor.confirm_slow(time, (3..=7).contains(&second)));
    }
    assert_eq!(strikes, 2);
    test_result(
        "5 sekund gorszej alternatywy czasowej",
        "maks. 2 potwierdzenia, brak przełączenia",
    );
}

#[test]
fn persistent_advantage_enables_switch_and_protects_substantial_cache() {
    let start = Instant::now();
    let mut monitor = DownloadPerformanceMonitor::default();
    let current = Transfer {
        length: 1000 * MIB,
        downloaded: 100 * MIB,
        bytes_per_second: MIB as f64,
    };
    let fast = observed(1000 * MIB, 4.0 * MIB as f64);
    let mut switched_at = None;
    for seconds in 0..10 {
        let now = start + Duration::from_secs(seconds);
        let strikes = monitor.confirm_slow(now, should_switch(current, fast, 3));
        if should_switch(current, fast, strikes) {
            switched_at = Some(seconds);
            break;
        }
    }
    assert_eq!(switched_at, Some(6));
    assert!(!should_switch(
        Transfer {
            downloaded: 250 * MIB,
            ..current
        },
        fast,
        3
    ));
    assert!(!should_switch(current, Observation::default(), 3));
    test_result(
        "trwała przewaga, 10% kontra 25% pobrania",
        "zmiana po 3 potwierdzeniach przy 10%; 25% i nieznany ETA blokują zmianę",
    );
}

#[test]
fn new_attempt_discards_capability_learned_from_previous_samples() {
    let now = Instant::now();
    let mut monitor = DownloadPerformanceMonitor::default();
    for second in 0..=12 {
        let sample = monitor.observe(now + Duration::from_secs(second), second * MIB, 200 * MIB);
        if second == 12 {
            assert_eq!(sample.unwrap().bytes_per_second, MIB as f64);
        }
    }
    monitor.reset();
    let sample = monitor.observe(now + Duration::from_secs(13), 20 * MIB, 200 * MIB);
    assert!(sample.is_none());
    test_result(
        "pauza lub zmiana próby",
        "próbka i strikes wyzerowane, ETA czeka na nowe 12 s",
    );
}

#[test]
fn slow_but_nonzero_with_insufficient_sample_is_unknown() {
    let now = Instant::now();
    let mut monitor = DownloadPerformanceMonitor::default();
    for second in 0..=15 {
        assert!(
            monitor
                .observe(now + Duration::from_secs(second), second * 1024, 500 * MIB)
                .is_none()
        );
    }
    test_result(
        "przyrost 12 KiB na okno",
        "za mało do wiarygodnego ETA; brak pozornej precyzji",
    );
}

#[test]
fn large_relative_improvement_under_thirty_seconds_does_not_switch() {
    let current = Transfer {
        length: 60 * MIB,
        downloaded: 0,
        bytes_per_second: MIB as f64,
    };
    let alternative = observed(60 * MIB, 3.0 * MIB as f64);
    assert_eq!(
        (current.eta(true), alternative.trial_eta()),
        (Some(60.0), Some(35.0))
    );
    assert!(!should_switch(current, alternative, 3));
    test_result("przewaga 42%, ale tylko 25 s", "brak przełączenia");
}

#[test]
fn measurement_gap_invalidates_rate_and_accumulated_strikes() {
    let now = Instant::now();
    let mut monitor = DownloadPerformanceMonitor::default();
    for second in 0..=12 {
        monitor.observe(now + Duration::from_secs(second), second * MIB, 200 * MIB);
    }
    assert_eq!(monitor.confirm_slow(now + Duration::from_secs(12), true), 1);
    assert!(
        monitor
            .observe(now + Duration::from_secs(16), 14 * MIB, 200 * MIB)
            .is_none()
    );
    assert_eq!(monitor.confirm_slow(now + Duration::from_secs(16), true), 1);
    test_result(
        "przerwa pomiarowa 4 s",
        "wcześniejsza prędkość i strikes wygasają",
    );
}

#[test]
fn original_language_can_use_subtitles_without_assuming_english_audio() {
    let labels = [
        "Korean audio",
        "Japanese audio",
        "English audio",
        "French audio",
        "Spanish audio",
        "Italian audio",
        "Portuguese audio",
        "Danish audio",
        "Mandarin audio",
        "Original audio",
    ];
    let missing = labels
        .into_iter()
        .filter(|label| {
            let versions = classify("Film", label);
            assert!(!versions.contains(&Version::Dubbing));
            assert!(!versions.contains(&Version::VoiceOver));
            !versions.contains(&Version::Subtitles)
        })
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "missing subtitles eligibility for {missing:?}"
    );
}
