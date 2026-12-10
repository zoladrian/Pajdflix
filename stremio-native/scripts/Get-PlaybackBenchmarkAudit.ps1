<#
.SYNOPSIS
    Summarizes completed playback pairs while a benchmark is running.
.DESCRIPTION
    Reads published pair reports. Counts startup wins alongside attempts with
    no data, coverage of the first-minute measurement and cache sample gaps.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$RunDirectory,
    [switch]$AsJson,
    [switch]$Save
)

$ErrorActionPreference = 'Stop'
$directory = (Resolve-Path -LiteralPath $RunDirectory).Path
$plan = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $directory 'benchmark.json') | ConvertFrom-Json

function Get-ConfirmedFrameMs($Trial) {
    if ($Trial.video_progress_30s -and $Trial.click_to_confirmed_source_frame_ms -is [ValueType]) {
        return [long]$Trial.click_to_confirmed_source_frame_ms
    }
    return $null
}

function Get-OptionalNumber($Value) {
    # Windows PowerShell can deserialize an absent pipeline value as an empty object.
    if ($Value -is [int] -or $Value -is [long] -or $Value -is [double] -or $Value -is [decimal]) {
        return $Value
    }
}

function Get-TimeoutStages($Trial) {
    foreach ($attempt in $Trial.attempt_stages) {
        if ($attempt.end_reason -ne 'video_start_timeout') { continue }
        if ($null -ne (Get-OptionalNumber $attempt.first_http_body_observed_ms) -or
            (Get-OptionalNumber $attempt.last_http_body_bytes) -gt 0) {
            'data_sent_to_player'
        } elseif ($null -ne (Get-OptionalNumber $attempt.first_selected_file_data_observed_ms) -or
            (Get-OptionalNumber $attempt.last_selected_file_bytes) -gt 0) {
            'file_data_without_player_bytes'
        } elseif ($null -ne (Get-OptionalNumber $attempt.first_metadata_ready_ms) -or $attempt.last_metadata_ready -eq $true) {
            'metadata_without_file_data'
        } elseif ($attempt.last_metadata_ready -is [bool]) {
            'metadata_not_observed'
        } else {
            'no_torrent_sample'
        }
    }
}

$timeoutStages = [Collections.Generic.List[object]]::new()
$pairs = @(foreach ($caseDirectory in Get-ChildItem -LiteralPath $directory -Directory -Filter 'pair-*') {
    $pointer = Join-Path $caseDirectory.FullName 'complete.txt'
    if (!(Test-Path -LiteralPath $pointer -PathType Leaf)) { continue }
    $attempt = (Get-Content -Raw -Encoding UTF8 -LiteralPath $pointer).Trim()
    if (!$attempt) { continue }
    $attemptDirectory = Join-Path $caseDirectory.FullName $attempt
    $comparison = Join-Path $attemptDirectory 'comparison.json'
    if (!(Test-Path -LiteralPath $comparison -PathType Leaf)) { continue }
    $report = Get-Content -Raw -Encoding UTF8 -LiteralPath $comparison | ConvertFrom-Json
    $pair = Import-Csv -Encoding UTF8 -Delimiter ';' -LiteralPath (Join-Path $attemptDirectory 'pairs.csv') |
        Select-Object -First 1
    $trials = @(Get-ChildItem -LiteralPath $attemptDirectory -Directory | ForEach-Object {
        $resultPath = Join-Path $_.FullName 'results.json'
        if (Test-Path -LiteralPath $resultPath -PathType Leaf) {
            $trial = Get-Content -Raw -Encoding UTF8 -LiteralPath $resultPath | ConvertFrom-Json | Select-Object -First 1
            [pscustomobject]@{ Directory = $_.Name; Result = $trial }
        }
    })
    $baseline = ($trials | Where-Object Directory -like "*-$($report.baseline_schedule)" | Select-Object -First 1).Result
    $challenger = ($trials | Where-Object Directory -like "*-$($report.challenger_schedule)" | Select-Object -First 1).Result
    $baselineMs = Get-ConfirmedFrameMs $baseline
    $challengerMs = Get-ConfirmedFrameMs $challenger
    $limitMs = [long]$plan.playback_timeout_minutes * 60000
    $baselineStarted = $null -ne $baselineMs -and $baselineMs -le $limitMs
    $challengerStarted = $null -ne $challengerMs -and $challengerMs -le $limitMs
    $comparable = $report.comparable_pairs -eq 1
    if ($comparable) {
        foreach ($stage in (Get-TimeoutStages $baseline)) {
            $timeoutStages.Add([pscustomobject]@{ Variant = $report.baseline_schedule; Stage = $stage })
        }
        foreach ($stage in (Get-TimeoutStages $challenger)) {
            $timeoutStages.Add([pscustomobject]@{ Variant = $report.challenger_schedule; Stage = $stage })
        }
    }
    $outcome = if (!$comparable) { 'excluded' }
        elseif ($baselineStarted -and $challengerStarted) {
            if ($baselineMs -lt $challengerMs) { 'baseline_faster' }
            elseif ($challengerMs -lt $baselineMs) { 'challenger_faster' }
            else { 'tie' }
        } elseif ($baselineStarted) { 'baseline_only' }
        elseif ($challengerStarted) { 'challenger_only' }
        else { 'both_failed' }
    $exclusion = if ($comparable) { $null }
        elseif (!$baseline -or !$challenger) { 'missing_trial' }
        elseif ($pair.SameSnapshot -ne 'True') { 'different_or_missing_snapshot' }
        elseif ($plan.experiment -eq 'ProbeCap' -and $pair.InitialQueuesRecorded -ne 'True') { 'missing_queue' }
        elseif ($pair.SameInitialSources -ne 'True') { 'different_or_missing_queue' }
        else { 'invalid_playback_policy_or_process' }
    $probeReport = Join-Path $attemptDirectory 'probe-phases.csv'
    $backupPhases = if ($plan.experiment -like 'SingleRead*' -and (Test-Path -LiteralPath $probeReport -PathType Leaf)) {
        Import-Csv -Encoding UTF8 -Delimiter ';' -LiteralPath $probeReport |
            Where-Object Variant -eq $report.challenger_schedule
    }
    [pscustomobject]@{
        Id = $pair.Episode
        Title = $pair.Title
        Outcome = $outcome
        Exclusion = $exclusion
        BaselineStatus = $pair.BaselineStatus
        ChallengerStatus = $pair.ReserveStatus
        BaselineMs = $baselineMs
        ChallengerMs = $challengerMs
        BaselineFirstFrameMs = Get-OptionalNumber $baseline.click_to_first_frame_ms
        ChallengerFirstFrameMs = Get-OptionalNumber $challenger.click_to_first_frame_ms
        BaselinePeakActiveProbes = $(if ($pair.BaselinePeakActiveProbes) { [int]$pair.BaselinePeakActiveProbes })
        ChallengerPeakActiveProbes = $(if ($pair.ReservePeakActiveProbes) { [int]$pair.ReservePeakActiveProbes })
        ChallengerFirstAbove12WaveMs = $(if ($pair.ReserveFirstAbove12WaveMs) { [long]$pair.ReserveFirstAbove12WaveMs })
        Cap20MaxLaunchedProbesInWave = $(if ($pair.ReserveMaxLaunchedProbesInWave) { [int]$pair.ReserveMaxLaunchedProbesInWave })
        BaselineWinningInitialProbePosition = Get-OptionalNumber $baseline.winning_initial_probe_position
        ChallengerWinningInitialProbePosition = Get-OptionalNumber $challenger.winning_initial_probe_position
        BaselineWinningPreviewToSwitchMs = Get-OptionalNumber $baseline.winning_preview_to_switch_ms
        ChallengerWinningPreviewToSwitchMs = Get-OptionalNumber $challenger.winning_preview_to_switch_ms
        BaselineShortEpisodeMaterial = $baseline.short_episode_material
        ChallengerShortEpisodeMaterial = $challenger.short_episode_material
        ChallengerGainMs = $(if ($comparable -and $baselineStarted -and $challengerStarted) { $baselineMs - $challengerMs } else { $null })
        BaselineFirstMinute = $baseline.first_minute_observed -eq $true
        ChallengerFirstMinute = $challenger.first_minute_observed -eq $true
        BaselineBufferingMs = $(if ($baseline.first_minute_observed) { Get-OptionalNumber $baseline.buffering_ms })
        ChallengerBufferingMs = $(if ($challenger.first_minute_observed) { Get-OptionalNumber $challenger.buffering_ms })
        BaselineEmptyAttemptMs = $baseline.empty_attempt_wait_ms
        ChallengerEmptyAttemptMs = $challenger.empty_attempt_wait_ms
        BaselinePeakLogicalCacheBytes = $baseline.sampled_peak_cache_file_bytes
        ChallengerPeakLogicalCacheBytes = $challenger.sampled_peak_cache_file_bytes
        BaselineMinimumFreeBytes = $baseline.sampled_minimum_free_bytes
        ChallengerMinimumFreeBytes = $challenger.sampled_minimum_free_bytes
        BaselineMissedCacheSamples = $baseline.missed_cache_samples
        ChallengerMissedCacheSamples = $challenger.missed_cache_samples
        ChallengerBackupsStarted = $(if ($backupPhases) {
            [int](($backupPhases | Where-Object Phase -eq 'single_backup_started' | Measure-Object Count -Sum).Sum)
        } else { $null })
        ChallengerBackupsWithData = $(if ($backupPhases) {
            [int](($backupPhases | Where-Object Phase -eq 'single_backup_payload_ready' | Measure-Object Count -Sum).Sum)
        } else { $null })
    }
})

$outcomes = @($pairs | Group-Object Outcome | ForEach-Object {
    [pscustomobject]@{ Outcome = $_.Name; Count = $_.Count }
})
$stages = @($timeoutStages | Group-Object Variant, Stage | ForEach-Object {
    [pscustomobject]@{ Variant = $_.Group[0].Variant; Stage = $_.Group[0].Stage; Count = $_.Count }
})
$pairedResults = @($pairs | Where-Object { !$_.Exclusion })
$probeComparison = if ($plan.experiment -eq 'ProbeCap') {
    $gains = @($pairedResults | Where-Object { $null -ne $_.ChallengerGainMs } |
        Select-Object -ExpandProperty ChallengerGainMs | Sort-Object)
    $medianGain = if ($gains.Count) {
        $middle = [int][Math]::Floor($gains.Count / 2)
        if ($gains.Count % 2) { $gains[$middle] }
        else { ($gains[$middle - 1] + $gains[$middle]) / 2 }
    }
    $limit = $plan.playback_timeout_minutes * 60
    $cap20Measured = @($pairedResults | Where-Object { $null -ne $_.ChallengerPeakActiveProbes }).Count
    $cap20Exceeded = @($pairedResults | Where-Object ChallengerPeakActiveProbes -gt 12).Count
    $cap20LaunchedAbove12 = @($pairedResults | Where-Object {
        $_.Cap20MaxLaunchedProbesInWave -gt 12 -or $_.ChallengerPeakActiveProbes -gt 12
    }).Count
    $checkpoints = @(foreach ($seconds in @(30,60,120,240,$limit | Where-Object { $_ -le $limit } | Sort-Object -Unique)) {
            $cutoff = $seconds * 1000
            [pscustomobject]@{
                Seconds = $seconds
                Cap12FirstFrames = @($pairedResults | Where-Object { $null -ne $_.BaselineFirstFrameMs -and $_.BaselineFirstFrameMs -le $cutoff }).Count
                Cap20FirstFrames = @($pairedResults | Where-Object { $null -ne $_.ChallengerFirstFrameMs -and $_.ChallengerFirstFrameMs -le $cutoff }).Count
                Cap12Confirmed = @($pairedResults | Where-Object { $null -ne $_.BaselineMs -and $_.BaselineMs -le $cutoff }).Count
                Cap20Confirmed = @($pairedResults | Where-Object { $null -ne $_.ChallengerMs -and $_.ChallengerMs -le $cutoff }).Count
            }
    })
    $total = $checkpoints[-1]
    $retestIds = @($pairedResults | Where-Object Outcome -in 'baseline_only','challenger_only' | Select-Object -ExpandProperty Id)
    $early = @($checkpoints | Where-Object { $_.Seconds -le 120 -and $_.Seconds -lt $limit })
    $early12 = @($early | Where-Object { $_.Cap12Confirmed -gt $_.Cap20Confirmed }).Count
    $early20 = @($early | Where-Object { $_.Cap20Confirmed -gt $_.Cap12Confirmed }).Count
    $conclusion = if (!$pairedResults.Count) { 'Brak porownywalnych par.' }
        elseif (!$total.Cap12Confirmed -and !$total.Cap20Confirmed) { 'Brak potwierdzonych startow w budzecie prob.' }
        elseif (!$cap20LaunchedAbove12) { 'Brak pomiaru fali cap-20 z ponad 12 uruchomionymi sondami. Efekt wyzszego limitu pozostaje nierozstrzygniety.' }
        elseif ($total.Cap12Confirmed -gt $total.Cap20Confirmed) { 'W tej serii cap-12 odtworzyl wiecej tytulow.' }
        elseif ($total.Cap20Confirmed -gt $total.Cap12Confirmed) { 'W tej serii cap-20 odtworzyl wiecej tytulow.' }
        elseif ($early12 -and $early20) { 'Tyle samo udanych startow w pelnym budzecie. Przewaga czasowa zalezy od progu.' }
        elseif ($early12) { 'Tyle samo udanych startow w pelnym budzecie. W pierwszych 120 s przewage w progach mial cap-12.' }
        elseif ($early20) { 'Tyle samo udanych startow w pelnym budzecie. W pierwszych 120 s przewage w progach mial cap-20.' }
        else { 'Tyle samo udanych startow w pelnym budzecie i we wczesnych progach.' }
    $firstMinute12 = @($pairedResults | Where-Object BaselineFirstMinute)
    $firstMinute20 = @($pairedResults | Where-Object ChallengerFirstMinute)
    $notes = @(
        $conclusion
        "Pary: $($pairs.Count)/$($plan.cases.Count) zakonczonych, $($pairedResults.Count) porownywalnych."
        if ($pairedResults.Count -lt $plan.cases.Count) { 'Seria ma niepelne pokrycie. Wynik dotyczy wylacznie porownywalnych par.' }
        "Cap-20: $cap20Measured par z pomiarem sond, w tym $cap20Exceeded z ponad 12 aktywnymi."
        "Cap-20 uruchomil lacznie ponad 12 sond w jednej fali w $cap20LaunchedAbove12 parach."
        foreach ($pair in $pairs) {
            if ($pair.Exclusion) {
                "$($pair.Title): wykluczony ($($pair.Exclusion)). Statusy cap-12/cap-20: $($pair.BaselineStatus)/$($pair.ChallengerStatus)."
            }
            if ($pair.BaselineShortEpisodeMaterial -or $pair.ChallengerShortEpisodeMaterial) {
                "$($pair.Title) ($($pair.Id)): wykryto krotki material (cap-12: $($pair.BaselineShortEpisodeMaterial), cap-20: $($pair.ChallengerShortEpisodeMaterial))."
            }
            if ($null -ne $pair.BaselineWinningPreviewToSwitchMs -or $null -ne $pair.ChallengerWinningPreviewToSwitchMs -or
                $pair.ChallengerWinningInitialProbePosition -gt 12) {
                "$($pair.Title): pozycja zwyciezcy w pierwszej kolejce $($pair.BaselineWinningInitialProbePosition)/$($pair.ChallengerWinningInitialProbePosition), czas od danych zapasu do przelaczenia $($pair.BaselineWinningPreviewToSwitchMs)/$($pair.ChallengerWinningPreviewToSwitchMs) ms (cap-12/cap-20)."
            }
        }
        if ($pairedResults.Count) {
            foreach ($row in $checkpoints) {
                "Do $($row.Seconds) s: pierwsza klatka $($row.Cap12FirstFrames)/$($row.Cap20FirstFrames), potwierdzone odtworzenie $($row.Cap12Confirmed)/$($row.Cap20Confirmed) (cap-12/cap-20)."
            }
        }
        if ($null -ne $medianGain) {
            "Mediana zysku cap-20: $medianGain ms w $($gains.Count) parach, w ktorych oba warianty ruszyly. Wartosc dodatnia oznacza szybszy cap-20."
        }
        if ($pairedResults.Count) {
            "Pelna pierwsza minuta: $($firstMinute12.Count)/$($firstMinute20.Count) prob. Zaciecie w $(@($firstMinute12 | Where-Object BaselineBufferingMs -gt 0).Count)/$(@($firstMinute20 | Where-Object ChallengerBufferingMs -gt 0).Count) z tych prob (cap-12/cap-20)."
        }
        if ($retestIds.Count) { "Powtorz w odwrotnej kolejnosci tytuly z udanym startem tylko w jednym wariancie: $($retestIds -join ', ')." }
    )
    [pscustomobject]@{
        ComparablePairs = $pairedResults.Count
        Cap20WithProbeSample = $cap20Measured
        Cap20Exceeded12 = $cap20Exceeded
        Cap20LaunchedAbove12 = $cap20LaunchedAbove12
        MedianGainOfCap20Ms = $medianGain
        Checkpoints = $checkpoints
        RetestIds = $retestIds
        Findings = $notes
    }
}
if ($AsJson -or $Save) {
    $json = [pscustomobject]@{
        Experiment = $plan.experiment
        PlannedPairs = $plan.cases.Count
        CompletedPairs = $pairs.Count
        Outcomes = $outcomes
        TimeoutStages = $stages
        ProbeComparison = $probeComparison
        Pairs = $pairs
    } | ConvertTo-Json -Depth 5
    if ($Save) {
        $utf8 = [Text.UTF8Encoding]::new($false)
        [IO.File]::WriteAllText((Join-Path $directory 'audit.json'), $json, $utf8)
        if ($probeComparison) {
            [IO.File]::WriteAllLines((Join-Path $directory 'wnioski.txt'), [string[]]$probeComparison.Findings, $utf8)
        }
    }
    if ($AsJson) { return $json }
}

Write-Host "Eksperyment $($plan.experiment). Zakonczone pary $($pairs.Count)/$($plan.cases.Count)."
$outcomes | Format-Table -AutoSize
$pairs | Format-Table Title, Outcome, Exclusion, BaselineStatus, ChallengerStatus, BaselineMs, ChallengerMs -AutoSize
$stages | Format-Table -AutoSize
if ($probeComparison) {
    $probeComparison.Findings | ForEach-Object { Write-Host $_ }
}
