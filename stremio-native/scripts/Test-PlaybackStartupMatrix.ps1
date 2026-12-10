<#
.SYNOPSIS
    Runs playback-startup comparisons with the current Windows build.
.DESCRIPTION
    Cargo checks the Fast build once before the suite. The tester waits for an
    ongoing build of the same workspace and stops if build verification fails.
    PlanOnly only writes the plan. Executable uses the specified binary.
    The default profile is copied from LocalAppData and reports go to artifacts.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Suite,
    [string]$OutputDirectory,
    [string]$ProfileDatabase,
    [string]$Executable,
    [int]$ExpectedPolicyVersion = 30,
    [switch]$CompareProbeCaps,
    [switch]$CompareProbeCapPair,
    [switch]$CompareReserveRead,
    [switch]$CompareHandoff,
    [switch]$CompareMetadataWindow,
    [switch]$CompareSingleReadBackup,
    [switch]$CompareSingleReadHandoff,
    [switch]$CompareSingleReadFiveSeconds,
    [switch]$CompareRetainedReserve,
    [switch]$BaselineOnly,
    [ValidateRange(1, 120)][int]$PlaybackTimeoutMinutes,
    [ValidateRange(1, 1800)][int]$DiscoveryTimeoutSeconds = 45,
    [string]$ReplaySnapshotsFrom,
    [string]$StopFile,
    [switch]$ChallengerFirst,
    [ValidateRange(1, 2147483647)] [int]$StartAt = 1,
    [switch]$PlanOnly
)

$ErrorActionPreference = 'Stop'
$repository = Split-Path $PSScriptRoot -Parent
if (!$OutputDirectory) {
    $prefix = if ($CompareRetainedReserve) { 'retained-reserve' }
        elseif ($BaselineOnly) { 'episode-startup' }
        elseif ($CompareMetadataWindow) { 'metadata-window' }
        elseif ($CompareHandoff) { 'handoff' }
        elseif ($CompareReserveRead) { 'reserve-read' }
        else { 'playback-startup' }
    $OutputDirectory = Join-Path $repository ('artifacts\' + $prefix + '-' + (Get-Date -Format 'yyyyMMdd-HHmmssfff'))
}
$directory = [IO.Path]::GetFullPath($OutputDirectory)
$cases = @((Get-Content -LiteralPath $Suite -Raw -Encoding UTF8 | ConvertFrom-Json).cases)
if (!$cases.Count -or @($cases | Where-Object {
        ($_.kind -eq 'movie' -and $_.id -notmatch '^tt[0-9]+$') -or
        ($_.kind -eq 'series' -and $_.id -notmatch '^tt[0-9]+:[0-9]+:[0-9]+$') -or
        $_.kind -notin 'movie','series'
    }).Count -or
    @($cases | Group-Object id | Where-Object Count -gt 1).Count) {
    throw 'Zestaw musi zawierac unikalne identyfikatory IMDb filmow lub odcinkow.'
}
$singleRead = $CompareSingleReadBackup -or $CompareSingleReadHandoff -or $CompareSingleReadFiveSeconds
$verifyHandoffBudget = $CompareHandoff -or $CompareSingleReadHandoff -or $CompareSingleReadFiveSeconds
$pairExperiments = @($CompareReserveRead, $CompareHandoff, $CompareMetadataWindow, $CompareRetainedReserve, $CompareSingleReadBackup, $CompareSingleReadHandoff, $CompareSingleReadFiveSeconds, $CompareProbeCapPair | Where-Object { $_ })
$paired = $pairExperiments.Count -gt 0
if ($pairExperiments.Count -gt 1 -or
    ($paired -and ($BaselineOnly -or $CompareProbeCaps -or (!$singleRead -and !$CompareProbeCapPair -and @($cases | Where-Object kind -ne 'series').Count))) -or
    ($BaselineOnly -and $CompareProbeCaps)) {
    throw 'Wybierz dokladnie jeden eksperyment. Filmy w parach obsluguja warianty SingleRead oraz CompareProbeCapPair.'
}
if ($ChallengerFirst -and !$paired) { throw 'Zmiana kolejnosci wymaga porownania parami.' }
if ($ReplaySnapshotsFrom) {
    if (!$paired) { throw 'Odtwarzanie zapisanej listy zrodel wymaga porownania parami.' }
    $snapshotDirectory = (Resolve-Path -LiteralPath $ReplaySnapshotsFrom).Path
    foreach ($case in $cases) {
        $snapshotName = 'streams-' + $case.id.Replace(':', '-') + '.json'
        $path = Join-Path $snapshotDirectory $snapshotName
        $snapshot = Get-Content -LiteralPath $path -Raw -Encoding UTF8 | ConvertFrom-Json
        $matchesTitle = if ($case.kind -eq 'movie') { $snapshot.title -eq $case.id -and !$snapshot.episode }
            else { $snapshot.episode -eq $case.id }
        if (!$matchesTitle -or !$snapshot.resources.Count) {
            throw "Nieprawidlowa lista zrodel dla odcinka $($case.id): $path"
        }
    }
}
New-Item -ItemType Directory -Path $directory | Out-Null

$baselineSchedule = if ($CompareSingleReadHandoff) { 'single-read-backup' } else { 'cap-12' }
$challenger = if ($CompareRetainedReserve) { 'cap-12-retain-reserve' }
    elseif ($CompareProbeCapPair) { 'cap-20' }
    elseif ($CompareSingleReadHandoff -or $CompareSingleReadFiveSeconds) { 'single-read-backup-handoff-5s' }
    elseif ($CompareSingleReadBackup) { 'single-read-backup' }
    elseif ($CompareHandoff) { 'cap-12-handoff-5s' }
    elseif ($CompareReserveRead) { 'cap-12-reserve-read' }
    elseif ($CompareMetadataWindow) { 'cap-12-metadata-8s' }
$playbackSeconds = if ($PlaybackTimeoutMinutes) { $PlaybackTimeoutMinutes * 60 } else { 240 }
$configuredDiscovery = if ($paired -or $BaselineOnly -or $PSBoundParameters.ContainsKey('DiscoveryTimeoutSeconds')) {
    $DiscoveryTimeoutSeconds
}
$orders = if ($paired) {
    if ($ChallengerFirst) { ,@(@($challenger, $baselineSchedule), @($baselineSchedule, $challenger)) }
    else { ,@(@($baselineSchedule, $challenger), @($challenger, $baselineSchedule)) }
} elseif ($BaselineOnly) {
    ,@(@('cap-12'))
} elseif ($CompareProbeCaps) {
    ,@(
        @('cap-9', 'cap-12', 'cap-20'),
        @('cap-12', 'cap-20', 'cap-9'),
        @('cap-20', 'cap-9', 'cap-12'),
        @('cap-20', 'cap-12', 'cap-9'),
        @('cap-12', 'cap-9', 'cap-20'),
        @('cap-9', 'cap-20', 'cap-12')
    )
} else {
    ,@(
        @('1+3', '3+6', '9+12', '6+9'),
        @('3+6', '6+9', '1+3', '9+12'),
        @('6+9', '9+12', '3+6', '1+3'),
        @('9+12', '1+3', '6+9', '3+6')
    )
}
$plan = @(for ($index = 0; $index -lt $cases.Count; $index++) {
    $position = 0
    foreach ($schedule in $orders[$index % $orders.Count]) {
        $position++
        [pscustomobject]@{
            number = $index * $orders[0].Count + $position
            movie_id = $(if ($cases[$index].kind -eq 'movie') { $cases[$index].id })
            episode_id = $(if ($cases[$index].kind -eq 'series') { $cases[$index].id })
            title = $cases[$index].name
            scenario = $cases[$index].scenario
            position = $position
            probe_schedule = $schedule
            discovery_timeout_seconds = $configuredDiscovery
            playback_timeout_seconds = $playbackSeconds
            live_confirmation_ms = $(if ($verifyHandoffBudget) { if ($schedule -eq $challenger) { 5000 } else { 2500 } })
        }
    }
})
$plan | Export-Csv -LiteralPath (Join-Path $directory 'plan.csv') -Encoding UTF8 -Delimiter ';' -NoTypeInformation
if ($PlanOnly) { return }
if ($StartAt -gt $plan.Count) { throw 'Numer pierwszej proby przekracza dlugosc planu.' }
if ($snapshotDirectory) {
    foreach ($case in $cases) {
        $snapshotName = 'streams-' + $case.id.Replace(':', '-') + '.json'
        Copy-Item -LiteralPath (Join-Path $snapshotDirectory $snapshotName) -Destination $directory
    }
}

if (!$ProfileDatabase) {
    $ProfileDatabase = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'stremio-native\stremio.db'
}
if (!(Test-Path -LiteralPath $ProfileDatabase -PathType Leaf)) {
    throw "Nie znaleziono bazy profilu: $ProfileDatabase. Podaj -ProfileDatabase z konfiguracja dodatkow."
}
if (!$Executable) {
    Write-Host 'Sprawdzam aktualnosc aplikacji. Cargo skompiluje zmienione pliki, jesli trzeba.'
    $builder = Join-Path $PSScriptRoot 'Build-Pajdflix.ps1'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $builder -Mode Fast -KeepRunningApp -SkipShortcut -WaitForCargo
    if ($LASTEXITCODE -ne 0) {
        throw "Sprawdzenie lub kompilacja Pajdflixa skonczyla sie kodem $LASTEXITCODE. Proby nie zostaly uruchomione."
    }
    $Executable = Join-Path $repository 'target\local\stremio-native.exe'
}
$Executable = (Resolve-Path -LiteralPath $Executable).Path
Write-Host "Raport testow: $directory"
if (!$StopFile) { $StopFile = Join-Path $directory 'stop.request' }
Write-Host "Aby przerwac z zapisem i sprzataniem, utworz plik: $stopFile"

$runner = Join-Path $PSScriptRoot 'Test-PlaybackStartup.ps1'
$report = Join-Path $directory 'results.csv'
$metadataByTrial = @{}
$previewPeaksByTrial = @{}
foreach ($entry in ($plan | Where-Object number -ge $StartAt)) {
    if (Test-Path -LiteralPath $stopFile -PathType Leaf) { break }
    $target = if ($entry.episode_id) { @{ EpisodeId = $entry.episode_id } } else { @{ MovieId = $entry.movie_id } }
    $targetId = if ($entry.episode_id) { $entry.episode_id.Replace(':', '-') } else { $entry.movie_id }
    $caseDirectory = Join-Path $directory ('{0:D3}-{1}-{2}' -f $entry.number, $targetId, $entry.probe_schedule)
    $options = @{}
    if ($singleRead -or $CompareProbeCapPair) { $options.ObserveFirstMinute = $true }
    if ($CompareProbeCapPair) {
        $options.RequirePreviewMetrics = $true
        $options.ContinueOnApplicationExit = $true
    }
    if ($configuredDiscovery) { $options.DiscoveryTimeoutSeconds = $configuredDiscovery }
    if ($PlaybackTimeoutMinutes) { $options.PlaybackTimeoutMinutes = $PlaybackTimeoutMinutes }
    if ($CompareRetainedReserve) { $options.ExpectedRetainedReserve = $entry.probe_schedule -eq $challenger }
    if ($paired) {
        $snapshot = Join-Path $directory "streams-$targetId.json"
        $options.StreamSnapshot = $snapshot
        $options.CaptureStreamSnapshot = $entry.position -eq 1 -and !$snapshotDirectory
        $options.RequiredProbeSchedule = $challenger
        if ($verifyHandoffBudget) { $options.ExpectedHandoffConfirmationMs = $entry.live_confirmation_ms }
        if ($entry.position -eq 2 -and !(Test-Path -LiteralPath $snapshot -PathType Leaf)) {
            New-Item -ItemType Directory -Path $caseDirectory | Out-Null
            @{status = 'snapshot_unavailable'} | ConvertTo-Json |
                Set-Content -LiteralPath (Join-Path $caseDirectory 'results.json') -Encoding UTF8
        }
    }
    $failure = $null
    try {
        if (!$paired -or $entry.position -eq 1 -or (Test-Path -LiteralPath $snapshot -PathType Leaf)) {
            & $runner @target @options -ProbeSchedule $entry.probe_schedule -OutputDirectory $caseDirectory `
                -ProfileDatabase $ProfileDatabase -Executable $Executable -ExpectedPolicyVersion $ExpectedPolicyVersion `
                -WaitForAppExitSeconds 30 -StopFile $stopFile -CleanupIsolatedProfile
        }
    } catch {
        $failure = $_
    }
    $resultFile = Join-Path $caseDirectory 'results.json'
    if (Test-Path -LiteralPath $resultFile) {
        $result = Get-Content -LiteralPath $resultFile -Raw -Encoding UTF8 | ConvertFrom-Json | Select-Object -First 1
        $extendedReads = $null
        $headReads = $null
        $tailReads = $null
        $payloadReady = $null
        $metadataLookups = $null
        $metadataCacheHits = $null
        $metadataLookupMs = $null
        $probeMetadataCacheHits = $null
        $metadataExtensions = $null
        $metadataResolvedAfterExtension = $null
        $payloadReadyAfterMetadataExtension = $null
        $stderr = Join-Path $caseDirectory 'startup.stderr.log'
        if ($CompareProbeCapPair -and (Test-Path -LiteralPath $stderr -PathType Leaf)) {
            $peaks = @(Select-String -LiteralPath $stderr -Pattern 'event="preview_wave_peak".*?active_probes=(\d+)\s+wave_elapsed_ms=(\d+)' |
                ForEach-Object {
                    [pscustomobject]@{
                        Active = [int]$_.Matches[0].Groups[1].Value
                        WaveMs = [long]$_.Matches[0].Groups[2].Value
                    }
                })
            $firstAbove12 = $peaks | Where-Object Active -gt 12 | Select-Object -First 1
            $fills = @(Select-String -LiteralPath $stderr -Pattern 'event="test_preview_wave_fill".*?launched_probes=(\d+)' |
                ForEach-Object { [int]$_.Matches[0].Groups[1].Value })
            $previewPeaksByTrial[[int]$entry.number] = @{
                Peak = $(if ($peaks.Count) { ($peaks | Measure-Object Active -Maximum).Maximum })
                FirstAbove12WaveMs = $firstAbove12.WaveMs
                MaxLaunched = $(if ($fills.Count) { ($fills | Measure-Object -Maximum).Maximum })
            }
        }
        if ($singleRead -and (Test-Path -LiteralPath $stderr -PathType Leaf)) {
            $phases = Select-String -LiteralPath $stderr -Pattern 'event="(?:(single_backup_\w+)"|playback_source_probe".*?phase="([^"]+)")' |
                ForEach-Object {
                    $match = $_.Matches[0]
                    if ($match.Groups[2].Success) { $match.Groups[2].Value }
                    elseif ($_.Line -match 'event="single_backup_finished".*payload_ready=true') { 'single_backup_payload_ready' }
                    else { $match.Groups[1].Value }
                } | Group-Object
            foreach ($phase in $phases) {
                [pscustomobject]@{Title=$entry.title; Variant=$entry.probe_schedule; Phase=$phase.Name; Count=$phase.Count} |
                    Export-Csv -LiteralPath (Join-Path $directory 'probe-phases.csv') -Encoding UTF8 -Delimiter ';' -NoTypeInformation -Append
            }
        }
        if ($paired -and (Test-Path -LiteralPath $stderr -PathType Leaf)) {
            $readEvents = @(Select-String -LiteralPath $stderr -Pattern 'event="preview_(read_started|range_received|metadata_extended|metadata_resolved_after_extension|metadata_extension_finished)"|event="playback_source_probe"|torrent metadata lookup finished')
            $extendedReads = @($readEvents | Where-Object Line -match 'event="preview_read_started".*extended=true').Count
            $headReads = @($readEvents | Where-Object Line -match 'event="preview_range_received".*tail=false').Count
            $tailReads = @($readEvents | Where-Object Line -match 'event="preview_range_received".*tail=true').Count
            $payloadReady = @($readEvents | Where-Object Line -match 'phase="payload_ready"').Count
            $lookupEvents = @($readEvents | Where-Object Line -match 'torrent metadata lookup finished')
            $metadataLookups = $lookupEvents.Count
            $metadataCacheHits = @($lookupEvents | Where-Object Line -match 'cached_metadata=true').Count
            $metadataLookupMs = [long](($lookupEvents | ForEach-Object {
                if ($_.Line -match '\belapsed_ms=(\d+)') { [long]$Matches[1] }
            } | Measure-Object -Sum).Sum)
            $probeMetadataCacheHits = @($readEvents | Where-Object Line -match 'event="playback_source_probe".*cached_metadata=true').Count
            $metadataExtensions = @($readEvents | Where-Object Line -match 'event="preview_metadata_extended"').Count
            $metadataResolvedAfterExtension = @($readEvents |
                Where-Object Line -match 'event="preview_metadata_resolved_after_extension"').Count
            $payloadReadyAfterMetadataExtension = @($readEvents |
                Where-Object Line -match 'event="preview_metadata_extension_finished".*payload_ready=true').Count
        }
        $metadataByTrial[[int]$entry.number] = @{
            extensions = $metadataExtensions
            resolved = $metadataResolvedAfterExtension
            ready = $payloadReadyAfterMetadataExtension
        }
        [pscustomobject]@{
            Number = $entry.number
            MovieId = $entry.movie_id
            EpisodeId = $entry.episode_id
            VerifiedEpisodeFile = $result.verified_episode_file
            Position = $entry.position
            Variant = $entry.probe_schedule
            ConfirmedAttempt = $result.video_progress_attempt
            Policy = $result.startup_policy_version
            PolicyPath = $result.startup_policy_path
            Status = $result.status
            PlaybackSessions = $result.playback_session_count
            DiscoveryMs = $result.discovery_ms
            ClickToFirstFrameMs = $result.click_to_first_frame_ms
            ClickToConfirmedSourceFrameMs = $result.click_to_confirmed_source_frame_ms
            PlaybackTimeoutMs = $result.playback_timeout_ms
            DiscoveryTimeoutMs = $result.discovery_timeout_ms
            MediaDurationSeconds = $result.media_duration_seconds
            HttpBodyBytesAtFirstFrame = $result.http_body_bytes_at_first_frame
            FirstHttpBodyFromLoadMs = $result.first_http_body_from_load_ms
            LastHttpSampleAttempt = $result.last_http_sample_attempt
            LastHttpSampleBodyBytes = $result.last_http_sample_body_bytes
            DetailToFirstFrameMs = $result.detail_to_first_frame_ms
            Stable30s = $result.stable_30s_on_first_frame_source
            VideoProgress30s = $result.video_progress_30s
            VideoProgressFile = $result.video_progress_file
            FirstMinuteObserved = $result.first_minute_observed
            BufferingCount = $result.buffering_count
            BufferingMs = $result.buffering_ms
            PeakActiveProbes = $previewPeaksByTrial[[int]$entry.number].Peak
            FirstAbove12WaveMs = $previewPeaksByTrial[[int]$entry.number].FirstAbove12WaveMs
            MaxLaunchedProbesInWave = $previewPeaksByTrial[[int]$entry.number].MaxLaunched
            WinningInitialProbePosition = $result.winning_initial_probe_position
            WinningPreviewToSwitchMs = $result.winning_preview_to_switch_ms
            ShortEpisodeMaterial = $result.short_episode_material
            InspectedEpisodeDurationSeconds = $result.inspected_episode_duration_seconds
            SwitchedAfterFirstFrame = $result.source_changed_after_first_frame
            PolishPathReadyMs = $result.polish_path_ready_ms
            ExtendedReads = $extendedReads
            HeadReads = $headReads
            TailReads = $tailReads
            PayloadReady = $payloadReady
            MetadataLookups = $metadataLookups
            MetadataCacheHits = $metadataCacheHits
            MetadataLookupMs = $metadataLookupMs
            ProbeMetadataCacheHits = $probeMetadataCacheHits
            MetadataExtensions = $metadataExtensions
            MetadataResolvedAfterExtension = $metadataResolvedAfterExtension
            PayloadReadyAfterMetadataExtension = $payloadReadyAfterMetadataExtension
            HandoffBudgetMs = $result.handoff_confirmation_limit_ms
            HandoffChecks = $result.handoff_checks
            HandoffChecksReady = $result.handoff_checks_ready
            HandoffTimeouts = $result.handoff_timeouts
            HandoffWins = $result.handoff_wins
            HandoffPrimaryResumed = $result.handoff_primary_resumed
            HandoffSwitches = $result.handoff_switches
            HandoffToVerifiedFirstFrameMs = $result.handoff_to_verified_first_frame_ms
            HandoffPlayed30s = $result.handoff_played_30s
            EmptyAttempts = $result.empty_attempts
            EmptyAttemptsAtLeast15s = $result.empty_attempts_at_least_15s
            EmptyAttemptWaitMs = $result.empty_attempt_wait_ms
            UnmeasuredAttempts = $result.unmeasured_attempts
            LeaderSwitches = $result.leader_switches
            RetainedReserveEnabled = $result.startup_reserve_enabled
            ReserveRetained = $result.reserve_retained
            ReserveReused = $result.reserve_reused
            ReserveReusedBytes = $result.reserve_reused_bytes
            SampledPeakCacheFileBytes = $result.sampled_peak_cache_file_bytes
            MissedCacheSamples = $result.missed_cache_samples
            SampledMinimumFreeBytes = $result.sampled_minimum_free_bytes
            ResultFile = $resultFile
        } | Export-Csv -LiteralPath $report -Append -Encoding UTF8 -Delimiter ';' -NoTypeInformation
        if (($singleRead -or $CompareProbeCapPair) -and $result.attempt_stages) {
            $result.attempt_stages | Select-Object @{Name='Title';Expression={$entry.title}},
                @{Name='Variant';Expression={$entry.probe_schedule}}, * |
                Export-Csv -LiteralPath (Join-Path $directory 'attempts.csv') -Encoding UTF8 -Delimiter ';' -NoTypeInformation -Append
        }
    }
    if ($failure) { throw $failure }
}

if ($paired) {
    $pairs = @(foreach ($case in $cases) {
        $measurements = @{}
        $previewPeaks = @{}
        $reserveMetadata = $null
        foreach ($entry in ($plan | Where-Object { $_.episode_id -eq $case.id -or $_.movie_id -eq $case.id })) {
            $caseDirectory = Join-Path $directory ('{0:D3}-{1}-{2}' -f $entry.number, $case.id.Replace(':', '-'), $entry.probe_schedule)
            $file = Join-Path $caseDirectory 'results.json'
            if (Test-Path -LiteralPath $file) {
                $measurements[$entry.probe_schedule] = Get-Content -LiteralPath $file -Raw -Encoding UTF8 |
                    ConvertFrom-Json | Select-Object -First 1
            }
            if ($entry.probe_schedule -eq $challenger) { $reserveMetadata = $metadataByTrial[[int]$entry.number] }
            $previewPeaks[$entry.probe_schedule] = $previewPeaksByTrial[[int]$entry.number]
        }
        $baseline = $measurements[$baselineSchedule]
        $reserve = $measurements[$challenger]
        $sameSnapshot = [bool]($baseline.stream_snapshot_sha256 -and
            $baseline.stream_snapshot_sha256 -eq $reserve.stream_snapshot_sha256)
        $queuesRecorded = if ($CompareProbeCapPair) {
            $baseline.first_probe_queue_recorded -and $reserve.first_probe_queue_recorded
        } else { $baseline.first_probe_queue.Count -gt 0 }
        $sameStart = [bool]($baseline.first_source_hash -and $baseline.first_source_hash -eq $reserve.first_source_hash -and
            $queuesRecorded -and (ConvertTo-Json -InputObject $baseline.first_probe_queue -Compress -Depth 4) -ceq
            (ConvertTo-Json -InputObject $reserve.first_probe_queue -Compress -Depth 4))
        $validPlayback = $baseline.probe_schedule -eq $baselineSchedule -and
            $reserve.probe_schedule -eq $challenger -and
            $baseline.startup_policy_path -eq 'shared_fast' -and $reserve.startup_policy_path -eq 'shared_fast' -and
            $baseline.status -notin 'application_exited', 'test_cancelled' -and
            $reserve.status -notin 'application_exited', 'test_cancelled'
        if ($verifyHandoffBudget) {
            $validPlayback = $validPlayback -and $baseline.handoff_confirmation_limit_ms -eq 2500 -and
                $reserve.handoff_confirmation_limit_ms -eq 5000
        }
        if ($CompareProbeCapPair) {
            $validPlayback = $validPlayback -and $baseline.source_previews_enabled -and $reserve.source_previews_enabled -and
                $baseline.status -ne 'storage_full' -and $reserve.status -ne 'storage_full'
        }
        if ($CompareRetainedReserve) {
            $validPlayback = $validPlayback -and ($baseline.startup_reserve_enabled -is [bool]) -and
                !$baseline.startup_reserve_enabled -and ($reserve.startup_reserve_enabled -is [bool]) -and
                $reserve.startup_reserve_enabled
        }
        [pscustomobject]@{
            Episode = $case.id
            Title = $case.name
            Comparable = $sameSnapshot -and $sameStart -and $validPlayback
            SameSnapshot = $sameSnapshot
            SameInitialSources = $sameStart
            InitialQueuesRecorded = [bool]$queuesRecorded
            ValidPlayback = [bool]$validPlayback
            BaselineStatus = $baseline.status
            ReserveStatus = $reserve.status
            BaselineFrameMs = $baseline.click_to_first_frame_ms
            ReserveFrameMs = $reserve.click_to_first_frame_ms
            BaselineConfirmedSourceFrameMs = $baseline.click_to_confirmed_source_frame_ms
            ReserveConfirmedSourceFrameMs = $reserve.click_to_confirmed_source_frame_ms
            BaselinePlayed30s = [bool]$baseline.video_progress_30s
            ReservePlayed30s = [bool]$reserve.video_progress_30s
            FrameGainMs = $(if ($baseline.video_progress_30s -and $reserve.video_progress_30s -and
                $baseline.click_to_confirmed_source_frame_ms -is [ValueType] -and
                $reserve.click_to_confirmed_source_frame_ms -is [ValueType]) {
                [long]$baseline.click_to_confirmed_source_frame_ms - [long]$reserve.click_to_confirmed_source_frame_ms
            })
            BaselineHandoffChecks = [int]$baseline.handoff_checks
            ReserveHandoffChecks = [int]$reserve.handoff_checks
            BaselineHandoffReady = [int]$baseline.handoff_checks_ready
            ReserveHandoffReady = [int]$reserve.handoff_checks_ready
            BaselineHandoffSwitches = [int]$baseline.handoff_switches
            ReserveHandoffSwitches = [int]$reserve.handoff_switches
            BaselineHandoffPlayed30s = [bool]$baseline.handoff_played_30s
            ReserveHandoffPlayed30s = [bool]$reserve.handoff_played_30s
            BaselineLeaderSwitches = $baseline.leader_switches
            ReserveLeaderSwitches = $reserve.leader_switches
            BaselinePeakActiveProbes = $previewPeaks[$baselineSchedule].Peak
            ReservePeakActiveProbes = $previewPeaks[$challenger].Peak
            ReserveFirstAbove12WaveMs = $previewPeaks[$challenger].FirstAbove12WaveMs
            BaselineMaxLaunchedProbesInWave = $previewPeaks[$baselineSchedule].MaxLaunched
            ReserveMaxLaunchedProbesInWave = $previewPeaks[$challenger].MaxLaunched
            ReserveRetained = $reserve.reserve_retained
            ReserveReused = $reserve.reserve_reused
            ReserveReusedBytes = $reserve.reserve_reused_bytes
            BaselinePeakCacheFileBytes = $baseline.sampled_peak_cache_file_bytes
            ReservePeakCacheFileBytes = $reserve.sampled_peak_cache_file_bytes
            ReserveMetadataExtensions = $reserveMetadata.extensions
            ReserveMetadataResolved = $reserveMetadata.resolved
            ReservePayloadReadyAfterMetadataExtension = $reserveMetadata.ready
        }
    })
    $pairs | Export-Csv -LiteralPath (Join-Path $directory 'pairs.csv') -Encoding UTF8 -Delimiter ';' -NoTypeInformation
    $comparable = @($pairs | Where-Object Comparable)
    $checkpoints = @(30, 60, 120, 240, 600, 1200, 1800, $playbackSeconds | Where-Object { $_ -le $playbackSeconds } | Sort-Object -Unique)
    $summary = [pscustomobject]@{
        baseline_schedule = $baselineSchedule
        challenger_schedule = $challenger
        planned_pairs = $cases.Count
        comparable_pairs = $comparable.Count
        playback_timeout_seconds = $playbackSeconds
        pairs_with_either_start = @($comparable | Where-Object {
            ($_.BaselinePlayed30s -and $_.BaselineConfirmedSourceFrameMs -is [ValueType] -and $_.BaselineConfirmedSourceFrameMs -le $playbackSeconds * 1000) -or
            ($_.ReservePlayed30s -and $_.ReserveConfirmedSourceFrameMs -is [ValueType] -and $_.ReserveConfirmedSourceFrameMs -le $playbackSeconds * 1000)
        }).Count
        handoff = [pscustomobject]@{
            baseline_checks = [int](($comparable | Measure-Object BaselineHandoffChecks -Sum).Sum)
            challenger_checks = [int](($comparable | Measure-Object ReserveHandoffChecks -Sum).Sum)
            baseline_checks_ready = [int](($comparable | Measure-Object BaselineHandoffReady -Sum).Sum)
            challenger_checks_ready = [int](($comparable | Measure-Object ReserveHandoffReady -Sum).Sum)
            baseline_switches = [int](($comparable | Measure-Object BaselineHandoffSwitches -Sum).Sum)
            challenger_switches = [int](($comparable | Measure-Object ReserveHandoffSwitches -Sum).Sum)
            baseline_played_30s_after_switch = @($comparable | Where-Object BaselineHandoffPlayed30s).Count
            challenger_played_30s_after_switch = @($comparable | Where-Object ReserveHandoffPlayed30s).Count
        }
        metadata_window = [pscustomobject]@{
            extensions = [int](($comparable | Measure-Object ReserveMetadataExtensions -Sum).Sum)
            resolved = [int](($comparable | Measure-Object ReserveMetadataResolved -Sum).Sum)
            payload_ready = [int](($comparable | Measure-Object ReservePayloadReadyAfterMetadataExtension -Sum).Sum)
        }
        successful_starts = @(foreach ($seconds in $checkpoints) {
            $baselineStarts = @($comparable | Where-Object { $_.BaselinePlayed30s -and
                $_.BaselineConfirmedSourceFrameMs -is [ValueType] -and $_.BaselineConfirmedSourceFrameMs -le $seconds * 1000 })
            $reserveStarts = @($comparable | Where-Object { $_.ReservePlayed30s -and
                $_.ReserveConfirmedSourceFrameMs -is [ValueType] -and $_.ReserveConfirmedSourceFrameMs -le $seconds * 1000 })
            $both = @($baselineStarts | Where-Object { $_.Episode -in $reserveStarts.Episode }).Count
            [pscustomobject]@{
                seconds = $seconds
                baseline = $baselineStarts.Count
                reserve = $reserveStarts.Count
                both = $both
                baseline_only = $baselineStarts.Count - $both
                challenger_only = $reserveStarts.Count - $both
            }
        })
    }
    $summary | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $directory 'comparison.json') -Encoding UTF8
    $summary.successful_starts | Format-Table seconds, baseline, reserve, both, baseline_only, challenger_only -AutoSize
    Write-Host "Porownywalne pary: $($summary.comparable_pairs) z $($summary.planned_pairs). Pary z udanym startem: $($summary.pairs_with_either_start)."
    if (!$summary.pairs_with_either_start) {
        Write-Warning 'Brak porownywalnej pary z udanym startem. Ta seria nie rozstrzyga, ktory wariant dziala lepiej.'
    }
}
