[CmdletBinding()]
param(
    [string]$LogDirectory = (Join-Path $env:LOCALAPPDATA 'stremio-native\logs'),
    [string]$SessionId,
    [switch]$CompareLatest,
    [ValidateRange(1, 100)][int]$RecentTests,
    [string]$RunLabel,
    [string]$CsvPath,
    [string]$SessionCsvPath,
    [switch]$AsJson
)
$ErrorActionPreference = 'Stop'
$records = @(foreach ($file in Get-ChildItem -LiteralPath $LogDirectory -Filter 'playback*.jsonl' -File) {
    foreach ($line in [IO.File]::ReadLines($file.FullName)) {
        try { $line | ConvertFrom-Json -ErrorAction Stop } catch { }
    }
})
if (-not $records.Count) { throw "No playback diagnostics in $LogDirectory" }
if ($SessionCsvPath) {
    if ($CsvPath -or $RecentTests -or $CompareLatest -or $RunLabel -or $AsJson) {
        throw 'Use -SessionCsvPath separately from other report modes.'
    }
    $rows = @(foreach ($group in ($records | Where-Object { !$SessionId -or $_.session_id -eq $SessionId } | Group-Object platform,session_id)) {
        $events = @($group.Group | Sort-Object elapsed_ms)
        $start = $events | Where-Object event -eq 'session_start' | Select-Object -First 1
        if (!$start) { continue }
        $firstAttempt = $events | Where-Object event -eq 'attempt_start' | Select-Object -First 1
        $frame = $events | Where-Object event -eq 'first_frame' | Select-Object -First 1
        $ready = $events | Where-Object event -eq 'watchable' | Select-Object -First 1
        $end = $events | Where-Object { $_.event -in 'session_failed','session_end' } | Select-Object -Last 1
        $failed = $events | Where-Object event -eq 'session_failed' | Select-Object -First 1
        $minuteResult = if (!$frame) { 'bez_obrazu' } else { 'brak_pelnego_pomiaru' }
        $rebufferMs = 0
        $rebufferCount = 0
        if ($frame) {
            $states = @($events | Where-Object { $_.event -eq 'first_minute_state' -and $_.attempt -eq $frame.attempt } | Sort-Object since_frame_ms)
            $interrupted = @($states | Where-Object { $_.state -eq 'interrupted' -and $_.since_frame_ms -lt 60000 }).Count -gt 0
            for ($i = 0; $i + 1 -lt $states.Count; $i++) {
                $segmentEnd = [Math]::Min(60000, [long]$states[$i + 1].since_frame_ms)
                $duration = $segmentEnd - [long]$states[$i].since_frame_ms
                if ($states[$i].state -eq 'buffering' -and $duration -ge 1000) {
                    $rebufferMs += $duration
                    $rebufferCount++
                }
            }
            $fastEnd = $events | Where-Object { $_.event -eq 'attempt_end' -and $_.attempt -eq $frame.attempt -and
                $_.elapsed_ms -ge $frame.elapsed_ms -and ($_.elapsed_ms - $frame.elapsed_ms) -lt 60000 } | Select-Object -First 1
            if ($fastEnd.reason -eq 'midplay_stall') { $minuteResult = 'zaciecie' }
            elseif ($interrupted) {
                $minuteResult = 'przerwano'
                $rebufferMs = $null
                $rebufferCount = $null
            }
            elseif ($rebufferCount -gt 0) { $minuteResult = 'zaciecie' }
            elseif ($states.Count -ge 2 -and $states[0].since_frame_ms -le 2000 -and $states[-1].since_frame_ms -ge 60000) {
                $minuteResult = 'bez_zaciec'
            }
        }
        [pscustomobject]@{
            Platforma = $start.platform; Sesja = $start.session_id; Polityka = $start.startup_policy_version
            DodatkoweStrojenieSond = $start.source_tuning_enabled
            OdswiezanieSond = $start.source_refresh_enabled; OdraczanieDodatkowejSondy = $start.source_refill_deferral_enabled
            Konfiguracja = $firstAttempt.configuration_key; JakoscPierwszejProby = $firstAttempt.quality
            JakoscPierwszejKlatki = $frame.quality; ZrodloPierwszejKlatki = $frame.source_id
            WynikStartu = $(if ($frame) { 'obraz' } elseif ($failed) { 'blad' } elseif ($end) { 'zamknieto' } else { 'brak_pelnego_pomiaru' })
            OdKliknieciaDoKlatkiMs = $(if ($start.clock_origin -eq 'watch_clicked') { $frame.elapsed_ms })
            GotoweOdKliknieciaMs = $(if ($start.clock_origin -eq 'watch_clicked') { $ready.elapsed_ms })
            NumerProbyZObrazem = $frame.attempt; Proby = @($events | Where-Object event -eq 'attempt_start').Count
            PierwszaMinuta = $minuteResult; ZacieciaMinimumSekunda = $rebufferCount; LacznieZacieciaMs = $rebufferMs
            PowodZakonczenia = $end.reason
        }
    })
    if (!$rows.Count) { throw 'Brak sesji odtwarzania w wybranych logach.' }
    $rows | Export-Csv -LiteralPath $SessionCsvPath -NoTypeInformation -Encoding UTF8 -Delimiter ';'
    return
}
if ($CsvPath) {
    if ($RecentTests -or $CompareLatest -or $RunLabel -or $AsJson) {
        throw 'Use -CsvPath separately from -RecentTests, -CompareLatest, -RunLabel and -AsJson.'
    }
    $trials = $records | Where-Object { $_.attempt -gt 0 -and (!$SessionId -or $_.session_id -eq $SessionId) }
    $retries = @{}
    $switches = @{}
    foreach ($event in ($trials | Where-Object event -eq 'startup_payload_retry')) {
        $retries["$($event.platform)/$($event.session_id)/$($event.retry_attempt)"] = $true
    }
    foreach ($event in ($trials | Where-Object event -eq 'failover_timing' | Sort-Object elapsed_ms)) {
        $switches["$($event.platform)/$($event.session_id)/$($event.attempt)"] = $event
    }
    $rows = @(foreach ($group in ($trials | Group-Object platform,session_id,attempt)) {
        $events = $group.Group | Sort-Object utc_ms
        $start = $events | Where-Object event -eq 'attempt_start' | Select-Object -First 1
        if (!$start) { continue }
        $end = $events | Where-Object event -eq 'attempt_end' | Select-Object -First 1
        $late = $events | Where-Object event -eq 'startup_timeout_waiting_for_late_frame' | Select-Object -Last 1
        $frame = $events | Where-Object event -eq 'first_frame' | Select-Object -First 1
        $ready = $events | Where-Object event -eq 'watchable' | Select-Object -First 1
        $dispatch = $events | Where-Object event -eq 'player_load_dispatched' | Select-Object -First 1
        $prepare = $events | Where-Object event -eq 'server_prepared' | Select-Object -First 1
        $subtitles = $events | Where-Object event -eq 'subtitle_cache' | Select-Object -First 1
        $blockedRange = $events | Where-Object { $_.requested_range -and $null -ne $_.requested_range.waiting_ms } |
            Sort-Object { $_.requested_range.waiting_ms } -Descending | Select-Object -First 1 -ExpandProperty requested_range
        $torrentSamples = $events | Where-Object { $_.event -eq 'torrent_sample' -and $_.sample }
        $switch = $switches["$($start.platform)/$($start.session_id)/$([int]$start.attempt - 1)"]
        $decision = if ($switch -and $null -ne $switch.decision_to_next_ms) { $switch.elapsed_ms - $switch.decision_to_next_ms }
        $measure = if ($end) { $end } elseif ($ready) { $ready } else { $late }
        $category = if ($ready -and (!$end -or $end.attempt_category -eq 'neutral')) { 'ready' } else { $measure.attempt_category }
        $reason = if ($end) { $end.reason } elseif ($ready) { 'watchable' } elseif ($late) { 'video_start_timeout' }
        [pscustomobject]@{
            Platforma = $start.platform; Sesja = $start.session_id; Proba = $start.attempt
            Polityka = $start.startup_policy_version; Zrodlo = $start.source_id; Jakosc = $start.quality
            Powod = $reason
            Klasa = $category; StartOdKliknieciaMs = $start.elapsed_ms
            CzasProbyMs = if ($measure) { $measure.elapsed_ms - $start.elapsed_ms } else { $null }
            PierwszeDaneWideoMs = $measure.first_video_data_ms; OdOstatnichDanychMs = $measure.last_video_data_age_ms
            FazaBlokady = $blockedRange.phase; IdOdczytu = $blockedRange.stream_id
            PlikBlokady = $blockedRange.file_idx; PoczatekZakresu = $blockedRange.range_start; KoniecZakresu = $blockedRange.range_end
            WyslaneBajtyZakresu = $blockedRange.sent_bytes; BlokadaZakresuMs = $blockedRange.waiting_ms
            MaksPobraneBajtyPliku = ($torrentSamples.sample.selected_downloaded_bytes | Measure-Object -Maximum).Maximum
            MaksPolaczeniPeerzy = ($torrentSamples.sample.connected_peers | Measure-Object -Maximum).Maximum
            PierwszaKlatkaMs = if ($frame) { $frame.elapsed_ms - $start.elapsed_ms } else { $null }
            BajtyHttpPrzyPierwszejKlatce = $frame.startup_http.body_bytes
            PierwszeBajtyHttpOdOtwarciaMs = $frame.startup_http.first_body_ms
            GotoweOdKliknieciaMs = $ready.elapsed_ms
            OdDecyzjiDoOtwarciaMs = $(if ($dispatch -and $null -ne $decision) { $dispatch.elapsed_ms - $decision })
            WeryfikacjaZmianyMs = $switch.eligibility_ms; ZatrzymanieOdtwarzaczaMs = $switch.stop_ms
            ZapisHistoriiMs = $switch.history_ms; WyborZrodlaMs = $switch.ranking_ms; KolejkaUiMs = $switch.ui_queue_ms
            KolejkaSerweraMs = $prepare.queue_ms; ZatrzymanieSilnikaMs = $prepare.stop_ms
            SprzatanieCacheMs = $prepare.clear_ms; UruchomienieSilnikaMs = $prepare.engine_ms
            OdczytCacheNapisowMs = $subtitles.lookup_ms
            PonowieniePoDanych = $retries.ContainsKey("$($start.platform)/$($start.session_id)/$($start.attempt)")
        }
    })
    if (!$rows.Count) { throw 'Brak prób odtwarzania w wybranych logach.' }
    $rows | Export-Csv -LiteralPath $CsvPath -NoTypeInformation -Encoding UTF8 -Delimiter ';'
    return
}
if ($RecentTests) {
    if ($SessionId -or $CompareLatest) { throw 'Use -RecentTests separately from -SessionId and -CompareLatest.' }
    $starts = @($records | Where-Object {
        $_.event -eq 'session_start' -and ($_.comparison_id -or $_.test_run_label) -and
        (!$RunLabel -or $_.test_run_label -eq $RunLabel)
    } | Sort-Object utc_ms -Descending | Select-Object -First $RecentTests)
    $httpRecords = @(foreach ($file in Get-ChildItem -LiteralPath $LogDirectory -Filter 'stremio.log*' -File) {
        foreach ($line in [IO.File]::ReadLines($file.FullName)) {
            if ($line -match '^(\S+).*event="playback_http_body" phase="?(\w+)"? stream_id=(\d+) info_hash="?([0-9a-fA-F]{40})"? file_idx=(\d+) range_start=(\d+) range_end=(\d+) bytes=(\d+) elapsed_ms=(\d+) since_data_ms=(\d+)') {
                $fields = $Matches
                $timestamp = [DateTimeOffset]::Parse($fields[1]).ToUnixTimeMilliseconds()
                [pscustomobject]@{
                    RequestUtcMs = $timestamp - [long]$fields[9]; UtcMs = $timestamp
                    Phase = $fields[2]; StreamId = [long]$fields[3]; Hash = $fields[4]
                    FileIndex = [int]$fields[5]; RangeStart = [long]$fields[6]; RangeEnd = [long]$fields[7]
                    Bytes = [long]$fields[8]; ElapsedMs = [long]$fields[9]; SinceDataMs = [long]$fields[10]
                }
            }
        }
    })
    $sessions = @(foreach ($start in $starts) {
        $trial = @($records | Where-Object session_id -EQ $start.session_id | Sort-Object utc_ms)
        $first = $trial | Where-Object event -EQ 'first_frame' | Select-Object -First 1
        $ready = $trial | Where-Object event -EQ 'watchable' | Select-Object -First 1
        $end = $trial | Where-Object { $_.event -in 'session_failed', 'session_end' } | Select-Object -First 1
        $subtitles = $trial | Where-Object event -EQ 'subtitles_pending' | Select-Object -First 1
        $attempts = @(foreach ($group in ($trial | Where-Object { $_.attempt -gt 0 } | Group-Object attempt)) {
            $candidate = $group.Group | Where-Object event -EQ 'candidate_rank' | Select-Object -First 1
            $begin = $group.Group | Where-Object event -EQ 'attempt_start' | Select-Object -First 1
            if (!$begin) { continue }
            $last = $group.Group | Where-Object { $_.event -in 'attempt_end', 'session_failed', 'session_end' } | Select-Object -First 1
            $stop = if ($last) { $last.utc_ms } else { $group.Group[-1].utc_ms }
            $samples = @($group.Group | Where-Object event -EQ 'torrent_sample')
            $http = @($httpRecords | Where-Object {
                $_.Hash -eq $candidate.torrent_hash -and $_.RequestUtcMs -ge ($begin.utc_ms - 5) -and
                $_.RequestUtcMs -le $stop -and $_.UtcMs -le ($stop + 250)
            } | Sort-Object UtcMs)
            [pscustomobject]@{
                Attempt = [int]$group.Name; Release = $candidate.release; Provider = $candidate.provider
                Transport = $candidate.effective_transport; Quality = $begin.quality; EndReason = $last.reason
                AttemptCategory = $last.attempt_category; FirstVideoDataMs = $last.first_video_data_ms; LastVideoDataAgeMs = $last.last_video_data_age_ms
                MaxCheckedBytes = ($samples.sample.initialization_checked_bytes | Measure-Object -Maximum).Maximum
                MaxSelectedDownloadedBytes = ($samples.sample.selected_downloaded_bytes | Measure-Object -Maximum).Maximum
                HttpBodyEvents = $http
            }
        })
        [pscustomobject]@{
            SessionId = $start.session_id; TestRunLabel = $start.test_run_label; ComparisonId = $start.comparison_id
            StartupMode = $start.startup_mode; SourcePreference = $start.source_preference; LimitsMs = $start.startup_limits_ms
            FirstFrameMs = $first.elapsed_ms; WatchableMs = $ready.elapsed_ms
            SubtitlesPendingMs = $subtitles.elapsed_ms; EndReason = $end.reason; Attempts = $attempts
        }
    })
    if ($AsJson) { ConvertTo-Json -InputObject $sessions -Depth 9 } else { $sessions }
    return
}
if ($RunLabel -or $AsJson) { throw 'Use -RunLabel or -AsJson with -RecentTests.' }
if ($CompareLatest) {
    if ($SessionId) { throw 'Use either -CompareLatest or -SessionId.' }
    $tests = @($records | Where-Object { $_.event -eq 'session_start' -and $_.comparison_id })
    $latest = $tests | Sort-Object utc_ms -Descending | Select-Object -First 1
    if (-not $latest) { throw 'Brak prób porównawczych. Wybierz „Testuj wydanie” z menu konkretnego źródła.' }
    foreach ($mode in @('fast', 'single_source')) {
        $label = if ($mode -eq 'fast') { '45 s' } else { '5 min' }
        $start = $tests | Where-Object { $_.comparison_id -eq $latest.comparison_id -and $_.startup_mode -eq $mode } |
            Sort-Object utc_ms -Descending | Select-Object -First 1
        if (-not $start) {
            [pscustomobject]@{ Proba = $label; Wydanie = $null; Transport = $null; KlatkaMs = $null;
                GotoweMs = $null; Wynik = 'brak próby'; CzasZakonczeniaMs = $null; Sesja = $null }
            continue
        }
        $trial = @($records | Where-Object session_id -EQ $start.session_id | Sort-Object elapsed_ms)
        $first = $trial | Where-Object event -EQ 'first_frame' | Select-Object -First 1
        $ready = $trial | Where-Object event -EQ 'watchable' | Select-Object -First 1
        $candidate = $trial | Where-Object event -EQ 'candidate_rank' | Select-Object -First 1
        $end = $trial | Where-Object { $_.event -in 'session_failed', 'session_end' } | Select-Object -First 1
        $subtitles = $trial | Where-Object event -EQ 'subtitles_pending' | Select-Object -First 1
        $result = if ($ready) { 'gotowe' } elseif ($subtitles) { 'obraz działa, napisy w toku' } elseif ($end) { $end.reason } else { 'w trakcie' }
        [pscustomobject]@{ Proba = $label; Wydanie = $candidate.release; Transport = $candidate.effective_transport;
            KlatkaMs = $first.elapsed_ms; GotoweMs = $ready.elapsed_ms; Wynik = $result;
            CzasZakonczeniaMs = $end.elapsed_ms; Sesja = $start.session_id }
    }
    return
}
if (-not $SessionId) {
    $SessionId = ($records | Sort-Object utc_ms -Descending | Select-Object -First 1).session_id
}
$events = @($records | Where-Object session_id -EQ $SessionId | Sort-Object elapsed_ms)
if (-not $events.Count) { throw "Session not found: $SessionId" }
$frames = @($events | Where-Object event -EQ 'first_frame')
$watchable = @($events | Where-Object event -EQ 'watchable')
$subtitles = $events | Where-Object event -EQ 'subtitles_pending' | Select-Object -First 1
[pscustomobject]@{
    SessionId = $SessionId
    PolicyVersion = $events[-1].startup_policy_version
    StartupMode = $events[-1].startup_mode
    SourcePreference = $events[-1].source_preference
    ComparisonId = $events[-1].comparison_id
    TestRunLabel = $events[-1].test_run_label
    StartupLimitsMs = $events[-1].startup_limits_ms
    FirstFrameFromClickMs = if ($frames.Count) { $frames[0].elapsed_ms } else { $null }
    WatchableFromClickMs = if ($watchable.Count) { $watchable[0].elapsed_ms } else { $null }
    SubtitlesPendingFromClickMs = $subtitles.elapsed_ms
    PreviousExeBaselineMs = 275000
}
foreach ($group in $events | Where-Object { $_.attempt -gt 0 } | Group-Object attempt | Sort-Object { [int]$_.Name }) {
    $attempt = @($group.Group | Sort-Object elapsed_ms)
    $start = $attempt | Where-Object event -EQ 'attempt_start' | Select-Object -First 1
    if (-not $start) { continue }
    $end = $attempt | Where-Object { $_.event -in @('attempt_end', 'session_end', 'session_failed') } | Select-Object -First 1
    $frame = $attempt | Where-Object event -EQ 'first_frame' | Select-Object -First 1
    $candidate = $attempt | Where-Object event -EQ 'candidate_rank' | Select-Object -First 1
    [pscustomobject]@{
        Attempt = [int]$group.Name
        SourceId = $start.source_id
        Release = $candidate.release
        Quality = $start.quality
        Version = $start.version
        StartedFromClickMs = $start.elapsed_ms
        DurationMs = if ($end) { $end.elapsed_ms - $start.elapsed_ms } else { $attempt[-1].elapsed_ms - $start.elapsed_ms }
        EndReason = if ($end) { $end.reason } else { 'attempt_still_open' }
        AttemptCategory = $end.attempt_category
        FirstVideoDataMs = $end.first_video_data_ms
        LastVideoDataAgeMs = $end.last_video_data_age_ms
        FirstFrameInAttemptMs = if ($frame) { $frame.elapsed_ms - $start.elapsed_ms } else { $null }
    }
}
