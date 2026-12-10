[CmdletBinding()]
param(
    [Parameter(Mandatory, ParameterSetName = 'Movie')]
    [ValidatePattern('^tt[0-9]+$')]
    [string[]]$MovieId,
    [Parameter(Mandatory, ParameterSetName = 'Episode')]
    [ValidatePattern('^tt[0-9]+:[0-9]+:[0-9]+$')]
    [string[]]$EpisodeId,
    [ValidateSet('App', 'Fast', 'Balanced')]
    [string]$Budget = 'App',
    [string]$Executable,
    [ValidateRange(1, 999)]
    [int]$ExpectedPolicyVersion,
    [ValidateSet('1+3', '3+6', '6+9', '9+12', 'cap-9', 'cap-12', 'cap-12-reserve-read', 'cap-12-handoff-5s', 'cap-12-metadata-8s', 'cap-12-retain-reserve', 'cap-20', 'single-read-backup', 'single-read-backup-handoff-5s')]
    [string]$ProbeSchedule,
    [string]$RequiredProbeSchedule,
    [bool]$ExpectedRetainedReserve,
    [ValidateRange(1, 8000)] [int]$ExpectedHandoffConfirmationMs,
    [string]$ProfileDatabase,
    [string]$OutputDirectory,
    [string]$StreamSnapshot,
    [switch]$CaptureStreamSnapshot,
    [string]$StopFile,
    [switch]$CleanupIsolatedProfile,
    [switch]$ObserveFirstMinute,
    [switch]$RequirePreviewMetrics,
    [switch]$ContinueOnApplicationExit,
    [ValidateRange(1, 1800)] [int]$DiscoveryTimeoutSeconds,
    [ValidateRange(1, 120)] [int]$PlaybackTimeoutMinutes,
    [ValidateRange(0, 60)] [int]$WaitForAppExitSeconds = 0
)

$ErrorActionPreference = 'Stop'
$verifyRetainedReserve = $PSBoundParameters.ContainsKey('ExpectedRetainedReserve')
if ($CleanupIsolatedProfile -and !$ProfileDatabase) { throw 'Sprzatanie wymaga izolowanego profilu testowego.' }
$isEpisode = $PSCmdlet.ParameterSetName -eq 'Episode'
$playbackIds = if ($isEpisode) { $EpisodeId } else { $MovieId }
if ($StreamSnapshot) {
    if (!$ProfileDatabase -or @($playbackIds).Count -ne 1) { throw 'Zapis listy zrodel wymaga jednej proby z izolowanym profilem.' }
    $StreamSnapshot = [IO.Path]::GetFullPath($StreamSnapshot)
    if (!$CaptureStreamSnapshot -and !(Test-Path -LiteralPath $StreamSnapshot -PathType Leaf)) {
        throw "Brak zapisanej listy zrodel: $StreamSnapshot"
    }
}

function Test-ExecutableMarker([string]$Path, [string]$Marker) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $buffer = New-Object byte[] 65536
        $tail = ''
        while (($count = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $chunk = $tail + [Text.Encoding]::ASCII.GetString($buffer, 0, $count)
            if ($chunk.Contains($Marker)) { return $true }
            $tail = $chunk.Substring([Math]::Max(0, $chunk.Length - $Marker.Length + 1))
        }
        return $false
    } finally {
        $stream.Dispose()
    }
}

function Get-TestProcess([int]$ProcessId, [datetime]$StartedAt) {
    $current = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    try {
        if ($current -and !$current.HasExited -and $current.StartTime -eq $StartedAt) { return $current }
    } catch [System.InvalidOperationException] { }
}

function Get-RunningPajdflix {
    foreach ($process in (Get-Process stremio-native -ErrorAction SilentlyContinue)) {
        try {
            if (!$process.HasExited) { $process }
        } catch [System.InvalidOperationException] { }
    }
}

function Wait-TestProcessExit([int]$ProcessId, [datetime]$StartedAt, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (!(Get-TestProcess $ProcessId $StartedAt)) { return $true }
        Start-Sleep -Milliseconds 250
    } while ($clock.ElapsedMilliseconds -lt $TimeoutMs)
    return !(Get-TestProcess $ProcessId $StartedAt)
}

function Remove-ClosedTestProfile([string]$CaseDirectory, [string]$ProfilePath) {
    $case = Get-Item -LiteralPath $CaseDirectory -Force
    $profile = Get-Item -LiteralPath $ProfilePath -Force
    if (!$case.PSIsContainer -or !$profile.PSIsContainer -or
        ($case.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        ($profile.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $profile.FullName -ne (Join-Path $case.FullName 'profile')) {
        throw 'Oczekiwano zwyklego katalogu izolowanego profilu testowego.'
    }
    if (Get-ChildItem -LiteralPath $profile.FullName -Recurse -Force -Attributes ReparsePoint | Select-Object -First 1) {
        throw 'Profil testowy zawiera dowiazanie. Dane zostaly zachowane do sprawdzenia.'
    }
    $logDirectory = Join-Path $profile.FullName 'logs'
    if (Test-Path -LiteralPath $logDirectory -PathType Container) {
        Get-ChildItem -LiteralPath $logDirectory -File | Where-Object {
            $_.Name -like 'playback*.jsonl' -or $_.Name -eq 'stremio.log'
        } | Copy-Item -Destination $case.FullName
    }
    Remove-Item -LiteralPath $profile.FullName -Recurse -Force
}

$repo = Split-Path $PSScriptRoot -Parent
if (!$Executable) { $Executable = Join-Path $repo 'target/local/stremio-native.exe' }
$exe = (Resolve-Path -LiteralPath $Executable).Path
$run = 'playback-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
$directory = if ($OutputDirectory) { [IO.Path]::GetFullPath($OutputDirectory) } else { Join-Path $repo "artifacts\$run" }
New-Item -ItemType Directory -Path $directory | Out-Null
$config = Join-Path $directory 'test-settings.json'
$report = Join-Path $directory 'results.json'
$utf8 = [Text.UTF8Encoding]::new($false)
$localAppData = [Environment]::GetFolderPath('LocalApplicationData')
$logs = Join-Path $localAppData 'stremio-native\logs'
$preflightStatus = $null
$preflightReason = $null
if (!(Test-ExecutableMarker $exe 'video_progress_confirmed') -or
    ($ProfileDatabase -and !(Test-ExecutableMarker $exe 'PAJDFLIX_PLAYBACK_TEST_ROOT')) -or
    ($ProbeSchedule -and !(Test-ExecutableMarker $exe 'test_probe_schedule')) -or
    ($ProbeSchedule -like 'cap-*' -and !(Test-ExecutableMarker $exe $ProbeSchedule)) -or
    ($RequirePreviewMetrics -and !(Test-ExecutableMarker $exe 'test_preview_wave_fill')) -or
    ($RequiredProbeSchedule -and $RequiredProbeSchedule -ne $ProbeSchedule -and
        !(Test-ExecutableMarker $exe $RequiredProbeSchedule)) -or
    ($verifyRetainedReserve -and !(Test-ExecutableMarker $exe 'startup_reserve_enabled')) -or
    ($DiscoveryTimeoutSeconds -and $DiscoveryTimeoutSeconds -ne 20 -and
        !(Test-ExecutableMarker $exe 'discovery_timeout_ms')) -or
    ($StreamSnapshot -and !(Test-ExecutableMarker $exe 'PAJDFLIX_TEST_STREAM_SNAPSHOT')) -or
    ($StreamSnapshot -and !(Test-ExecutableMarker $exe 'startup_policy_path')) -or
    ($ExpectedHandoffConfirmationMs -and !(Test-ExecutableMarker $exe 'live_handoff_confirmation_ms')) -or
    ($isEpisode -and !(Test-ExecutableMarker $exe 'autoplay_episode'))) {
    $preflightStatus = 'unsupported_test_build'
    $preflightReason = 'EXE nie obsluguje wybranego trybu testowego. Wymagany jest build z aktualnych zrodel.'
} elseif (!$ProfileDatabase -and (Test-Path -LiteralPath (Join-Path $logs 'stremio.log') -PathType Leaf)) {
    try {
        $handle = [IO.File]::Open((Join-Path $logs 'stremio.log'), [IO.FileMode]::Open,
            [IO.FileAccess]::Write, [IO.FileShare]::ReadWrite)
        $handle.Dispose()
    } catch {
        $preflightStatus = 'profile_log_unwritable'
        $preflightReason = $_.Exception.GetBaseException().Message
    }
}
if (!$preflightStatus) {
    $running = @(Get-RunningPajdflix)
    if ($running.Count -and $WaitForAppExitSeconds) {
        $wait = [Diagnostics.Stopwatch]::StartNew()
        do {
            Start-Sleep -Milliseconds 500
            $running = @(Get-RunningPajdflix)
        } while ($running.Count -and $wait.Elapsed.TotalSeconds -lt $WaitForAppExitSeconds)
    }
    if ($running.Count) {
        $preflightStatus = 'application_already_running'
        $preflightReason = "Zamknij dzialajacego Pajdflixa przed uruchomieniem odtwarzacza testowego (PID $($running.Id -join ', '))."
    }
}
if ($preflightStatus) {
    $failed = @($playbackIds | ForEach-Object {
        [pscustomobject]@{
            movie_id = $(if (!$isEpisode) { $_ })
            episode_id = $(if ($isEpisode) { $_ })
            probe_schedule_expected = $ProbeSchedule
            status = $preflightStatus
            reason = $preflightReason
            click_to_first_frame_ms = $null
        }
    })
    [IO.File]::WriteAllText($report, (ConvertTo-Json -InputObject $failed -Depth 3), $utf8)
    throw "$preflightStatus. $preflightReason Wynik: $report"
}
$testRoot = $null
if ($ProfileDatabase) {
    if (@($playbackIds).Count -ne 1) { throw 'Profil izolowany wymaga jednego tytulu na proces testowy.' }
    $seed = (Resolve-Path -LiteralPath $ProfileDatabase).Path
    if ((Test-Path -LiteralPath "$seed-wal") -and (Get-Item -LiteralPath "$seed-wal").Length -gt 0) {
        throw 'Testowa baza profilu musi być zamknięta i zapisana bez oczekujących zmian w WAL.'
    }
    $testRoot = Join-Path $directory 'profile'
    New-Item -ItemType Directory -Path $testRoot | Out-Null
    Copy-Item -LiteralPath $seed -Destination (Join-Path $testRoot 'stremio.db')
    $logs = Join-Path $testRoot 'logs'
}
$playbackLog = Join-Path $logs 'playback.jsonl'
$previousPlaybackLog = Join-Path $logs 'playback.1.jsonl'
$appLog = Join-Path $logs 'stremio.log'
$oldConfig = $env:PAJDFLIX_PLAYBACK_TEST_FILE
$oldTestRoot = $env:PAJDFLIX_PLAYBACK_TEST_ROOT
$oldSnapshot = $env:PAJDFLIX_TEST_STREAM_SNAPSHOT
$oldCapture = $env:PAJDFLIX_TEST_CAPTURE_STREAM_SNAPSHOT
$attemptMs = switch ($Budget) { Fast { 25000 } Balanced { 45000 } }
$testDeadlineMs = if ($PlaybackTimeoutMinutes) { $PlaybackTimeoutMinutes * 60000 }
    elseif ($attemptMs) { $attemptMs * 4 + 50000 }
    else { 240000 }
$primary = $null
$testProcesses = [System.Collections.Generic.List[object]]::new()
$results = @()

try {
    $env:PAJDFLIX_PLAYBACK_TEST_FILE = $config
    $env:PAJDFLIX_PLAYBACK_TEST_ROOT = $testRoot
    $env:PAJDFLIX_TEST_STREAM_SNAPSHOT = $StreamSnapshot
    $env:PAJDFLIX_TEST_CAPTURE_STREAM_SNAPSHOT = if ($CaptureStreamSnapshot) { '1' } else { $null }
    foreach ($id in $playbackIds) {
        $label = "$run-$($results.Count + 1)"
        $settings = [ordered]@{
            run_label = $label
        }
        if ($isEpisode) {
            $seriesId = ($id -split ':', 2)[0]
            $settings.autoplay_episode = $id
            $link = "stremio:///detail/series/$seriesId/$id"
            $expectedContent = "series:${seriesId}:$id"
        } else {
            $settings.autoplay_movie = $id
            $link = "stremio:///detail/movie/$id"
            $expectedContent = "movie:$id"
        }
        if ($ProbeSchedule) { $settings.probe_schedule = $ProbeSchedule }
        # Both older and current builds already use 20 seconds when omitted.
        if ($DiscoveryTimeoutSeconds -and $DiscoveryTimeoutSeconds -ne 20) {
            $settings.discovery_timeout_ms = $DiscoveryTimeoutSeconds * 1000
        }
        if ($attemptMs) {
            $settings.attempt_ms = $attemptMs
            $settings.engine_missing_ms = if ($Budget -eq 'Fast') { 13000 } else { 25000 }
            $settings.stalled_ms = if ($Budget -eq 'Fast') { 12000 } else { 25000 }
        }
        [IO.File]::WriteAllText($config, ($settings | ConvertTo-Json), $utf8)
        if ($null -eq $primary) {
            $launch = @{
                FilePath = $exe
                ArgumentList = $link
                WorkingDirectory = Split-Path $exe
                WindowStyle = "Hidden"
                RedirectStandardError = Join-Path $directory "startup.stderr.log"
                RedirectStandardOutput = Join-Path $directory "startup.stdout.log"
            }
            $primary = Start-Process @launch -PassThru
            if (!$primary.HasExited) { $testProcesses.Add(@{ Id = $primary.Id; StartedAt = $primary.StartTime }) }
        } else {
            $forwarder = Start-Process -FilePath $exe -ArgumentList $link -WorkingDirectory (Split-Path $exe) -WindowStyle Hidden -PassThru
            if (!$forwarder.HasExited) { $testProcesses.Add(@{ Id = $forwarder.Id; StartedAt = $forwarder.StartTime }) }
        }

        $launchedAt = Get-Date
        # The app owns the discovery budget. Leave process startup time in the watchdog.
        $discoveryDeadline = $launchedAt.AddSeconds($DiscoveryTimeoutSeconds + 15)
        $deadline = $launchedAt.AddMilliseconds($testDeadlineMs)
        if ($DiscoveryTimeoutSeconds -and $deadline -lt $discoveryDeadline) { $deadline = $discoveryDeadline }
        $startupDeadline = $deadline
        $observingStartup = $false
        $observingFrame = $false
        $events = [Collections.Generic.List[object]]::new()
        $seenLines = [Collections.Generic.HashSet[string]]::new()
        $status = 'test_deadline'
        $discoveryMs = $null
        $cachePeak = $null
        $cacheSamplesMissed = 0
        $minimumFreeBytes = $null
        $cache = $null
        $cacheDrive = $null
        if ($testRoot) {
            $cache = Join-Path $testRoot 'cache\streaming-server\rqbit-downloads'
            try {
                $cacheDrive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($testRoot))
                $minimumFreeBytes = $cacheDrive.AvailableFreeSpace
            } catch {
                $cacheDrive = $null
            }
        }
        while ((Get-Date) -lt $deadline) {
            if ($cache) {
                try {
                    $bytes = 0L
                    if (Test-Path -LiteralPath $cache -PathType Container -ErrorAction Stop) {
                        $bytes = (Get-ChildItem -LiteralPath $cache -File -Recurse -Force -ErrorAction Stop |
                            Measure-Object Length -Sum).Sum
                    }
                    $cachePeak = [Math]::Max([long]$cachePeak, [long]$bytes)
                } catch {
                    # The cache can be deleted while the playback engine is switching.
                    $cacheSamplesMissed++
                }
            }
            if ($cacheDrive) {
                try {
                    $minimumFreeBytes = [Math]::Min([long]$minimumFreeBytes, $cacheDrive.AvailableFreeSpace)
                } catch {
                    Write-Verbose 'Nie udalo sie pobrac probki wolnego miejsca.'
                }
            }
            if ($StopFile -and (Test-Path -LiteralPath $StopFile -PathType Leaf)) {
                $status = 'test_cancelled'
                break
            }
            if ($primary.HasExited) {
                $status = 'application_exited'
                break
            }
            foreach ($path in @($previousPlaybackLog, $playbackLog)) {
                if (!(Test-Path -LiteralPath $path)) { continue }
                $lines = Get-Content -LiteralPath $path -Tail 160 -Encoding UTF8 -ErrorAction SilentlyContinue
                foreach ($match in ($lines | Select-String -SimpleMatch $label)) {
                    if ($seenLines.Contains($match.Line)) { continue }
                    try {
                        $entry = $match.Line | ConvertFrom-Json -ErrorAction Stop
                    } catch {
                        continue
                    }
                    [void]$seenLines.Add($match.Line)
                    if ($entry.test_run_label -eq $label) { $events.Add($entry) }
                }
            }
            if (Test-Path -LiteralPath $appLog) {
                $probe = Get-Content -LiteralPath $appLog -Tail 600 -Encoding UTF8 |
                    Select-String -SimpleMatch $label |
                    Where-Object { $_.Line -match 'playback_probe_(watch|no_playable_source)' } |
                    Select-Object -Last 1
                if ($probe -and $probe.Line -match '\bdiscovery_ms=(\d+)') { $discoveryMs = [int]$Matches[1] }
                if ($probe -and $probe.Line -match 'playback_probe_no_playable_source') {
                    $status = if ($probe.Line -notmatch '\bpending=true') { 'no_playable_source' }
                        elseif ($DiscoveryTimeoutSeconds) { 'discovery_deadline' }
                        else { 'sources_still_loading' }
                    break
                }
            }
            $sessionStart = $events | Where-Object event -eq 'session_start' | Select-Object -Last 1
            if ($DiscoveryTimeoutSeconds -and !$sessionStart -and (Get-Date) -ge $discoveryDeadline) {
                $status = 'discovery_deadline'
                break
            }
            if (($DiscoveryTimeoutSeconds -or $PlaybackTimeoutMinutes) -and !$observingStartup -and $sessionStart.utc_ms) {
                $observingStartup = $true
                $startupDeadline = [DateTimeOffset]::FromUnixTimeMilliseconds([long]$sessionStart.utc_ms).LocalDateTime.
                    AddMilliseconds($testDeadlineMs - [long]$sessionStart.elapsed_ms)
                $deadline = $startupDeadline
            }
            $sessionEvents = @($events | Where-Object session_id -eq $sessionStart.session_id)
            if ($ExpectedPolicyVersion -and $sessionStart -and $sessionStart.startup_policy_version -ne $ExpectedPolicyVersion) {
                $status = 'policy_version_mismatch'
                break
            }
            if ($ProbeSchedule -and $sessionStart -and $sessionStart.test_probe_schedule -ne $ProbeSchedule) {
                $status = 'probe_schedule_mismatch'
                break
            }
            if ($RequirePreviewMetrics -and $sessionStart -and
                ($sessionStart.startup_policy_path -ne 'shared_fast' -or !$sessionStart.source_previews_enabled)) {
                $status = 'preview_policy_mismatch'
                break
            }
            if ($verifyRetainedReserve -and $sessionStart -and
                ($sessionStart.startup_reserve_enabled -isnot [bool] -or
                    $sessionStart.startup_reserve_enabled -ne $ExpectedRetainedReserve)) {
                $status = 'reserve_policy_mismatch'
                break
            }
            if ($ExpectedHandoffConfirmationMs -and $sessionStart -and
                ($sessionStart.live_handoff_confirmation_ms -ne $ExpectedHandoffConfirmationMs -or
                    $sessionStart.startup_policy_path -ne 'shared_fast' -or !$sessionStart.source_handoff_enabled -or
                    !$sessionStart.source_previews_enabled)) {
                $status = 'handoff_policy_mismatch'
                break
            }
            if (!$observingFrame -or $PlaybackTimeoutMinutes) {
                $candidateFrame = $sessionEvents | Where-Object event -eq 'first_frame' | Select-Object -Last 1
                if ($candidateFrame -and (!$isEpisode -or ($sessionEvents | Where-Object {
                            $_.event -eq 'verified_episode_file' -and $_.attempt -eq $candidateFrame.attempt -and
                            $_.episode -eq $id -and $_.actual_file
                        } | Select-Object -First 1))) {
                    $observingFrame = $true
                    if ($PlaybackTimeoutMinutes) {
                        $frameAt = [DateTimeOffset]::FromUnixTimeMilliseconds([long]$candidateFrame.utc_ms).LocalDateTime
                        if ($frameAt -le $startupDeadline -and $frameAt.AddSeconds(60) -gt $deadline) {
                            $deadline = $frameAt.AddSeconds(60)
                        }
                    } else {
                        $deadline = (Get-Date).AddSeconds(60)
                    }
                }
            }
            if ($PlaybackTimeoutMinutes -and $observingFrame) {
                $progressEvent = $sessionEvents | Where-Object {
                    $_.event -eq 'video_progress_confirmed' -and $_.played_ms -ge 30000
                } | Select-Object -First 1
                if ($progressEvent) {
                    if (!$ObserveFirstMinute) { break }
                    $progressFrame = $sessionEvents | Where-Object {
                        $_.event -eq 'first_frame' -and $_.attempt -eq $progressEvent.attempt
                    } | Select-Object -First 1
                    if ($progressFrame) {
                        $until = [DateTimeOffset]::FromUnixTimeMilliseconds([long]$progressFrame.utc_ms).LocalDateTime.AddSeconds(65)
                        if ($until -gt $deadline) { $deadline = $until }
                        if ((Get-Date) -ge $until -or ($sessionEvents | Where-Object {
                            $_.event -eq 'first_minute_state' -and $_.attempt -eq $progressEvent.attempt -and $_.since_frame_ms -ge 60000
                        } | Select-Object -First 1)) { break }
                    }
                }
            }
            $terminal = $sessionEvents | Where-Object {
                $_.event -eq 'session_failed' -or
                ($_.event -eq 'session_end' -and $_.reason -ne 'replaced')
            } | Select-Object -First 1
            if ($terminal) {
                $status = if ($terminal.event -in 'session_failed', 'session_end') { $terminal.reason } else { $terminal.event }
                break
            }
            Start-Sleep -Milliseconds 1000
        }

        $sessionStarts = @($events | Where-Object event -eq 'session_start')
        $initialSession = $sessionStarts | Select-Object -First 1
        $sessionStart = $sessionStarts | Select-Object -Last 1
        $sessionEvents = @($events | Where-Object session_id -eq $sessionStart.session_id)
        $firstAttempt = $events | Where-Object event -eq 'attempt_start' | Select-Object -First 1
        $frame = $sessionEvents | Where-Object event -eq 'first_frame' | Select-Object -First 1
        $watchable = $sessionEvents | Where-Object event -eq 'watchable' | Select-Object -First 1
        $stable = $sessionEvents | Where-Object event -eq 'stable_playback' | Select-Object -First 1
        $videoProgress = $sessionEvents | Where-Object event -eq 'video_progress_confirmed' | Select-Object -First 1
        $mediaReady = $sessionEvents | Where-Object { $_.event -eq 'media_ready' -and $_.attempt -eq $frame.attempt } |
            Select-Object -Last 1
        $subtitlesPending = $sessionEvents | Where-Object event -eq 'subtitles_pending' | Select-Object -First 1
        $frameContent = $null
        if ($frame.configuration_key) {
            try { $frameContent = (ConvertFrom-Json $frame.configuration_key -ErrorAction Stop).content }
            catch { }
        }
        $episodeFile = if ($isEpisode -and $frame) {
            $sessionEvents | Where-Object { $_.event -eq 'verified_episode_file' -and
                $_.attempt -eq $frame.attempt -and $_.episode -eq $id -and $_.actual_file } | Select-Object -First 1
        }
        $policyMismatch = $status -in 'policy_version_mismatch','probe_schedule_mismatch','handoff_policy_mismatch','reserve_policy_mismatch','preview_policy_mismatch'
        $verifiedFrame = $frame -and $frameContent -eq $expectedContent -and (!$isEpisode -or $episodeFile) -and
            $initialSession.clock_origin -eq 'watch_clicked' -and !$policyMismatch
        $clickToFrameMs = if ($verifiedFrame) {
            if ($sessionStarts.Count -eq 1) { $frame.elapsed_ms }
            elseif ($initialSession.utc_ms -and $frame.utc_ms -ge $initialSession.utc_ms) {
                [long]$frame.utc_ms - [long]$initialSession.utc_ms + [long]$initialSession.elapsed_ms
            }
        }
        $videoProgressVerified = $false
        if ($verifiedFrame -and $videoProgress.played_ms -ge 30000) {
            $progressFrame = $sessionEvents | Where-Object {
                $_.event -eq 'first_frame' -and $_.attempt -eq $videoProgress.attempt -and
                $_.configuration_key -eq $frame.configuration_key
            } | Select-Object -First 1
            $progressEpisodeFile = $sessionEvents | Where-Object {
                $_.event -eq 'verified_episode_file' -and
                $_.attempt -eq $videoProgress.attempt -and $_.episode -eq $id -and $_.actual_file
            } | Select-Object -First 1
            $videoProgressVerified = [bool]($progressFrame -and (!$isEpisode -or $progressEpisodeFile) -and
                $videoProgress.utc_ms -ge $progressFrame.utc_ms -and $videoProgress.utc_ms - $progressFrame.utc_ms -le 60000)
        }
        $shortEpisodeMaterial = $false
        $measuredMedia = $null
        if ($RequirePreviewMetrics -and $isEpisode -and $frame) {
            $durationAttempt = if ($videoProgressVerified) { $videoProgress.attempt } else { $frame.attempt }
            $measuredMedia = $sessionEvents | Where-Object { $_.event -eq 'media_ready' -and $_.attempt -eq $durationAttempt } |
                Select-Object -Last 1
            # Pilot episodes are full-length. A 31-second clip can pass the progress check.
            $shortEpisodeMaterial = $measuredMedia.duration_seconds -gt 0 -and $measuredMedia.duration_seconds -lt 300
            if ($shortEpisodeMaterial) {
                $videoProgressVerified = $false
                $clickToFrameMs = $null
                if (!$policyMismatch -and $status -ne 'test_cancelled') { $status = 'short_episode_material' }
            }
        }
        $confirmedSourceFrameMs = if ($videoProgressVerified) {
            if ($sessionStarts.Count -eq 1) { $progressFrame.elapsed_ms }
            elseif ($initialSession.utc_ms -and $progressFrame.utc_ms -ge $initialSession.utc_ms) {
                [long]$progressFrame.utc_ms - [long]$initialSession.utc_ms + [long]$initialSession.elapsed_ms
            }
        }
        if ($frame -and !$verifiedFrame -and !$shortEpisodeMaterial -and !$policyMismatch -and $status -ne 'test_cancelled') {
            $status = if ($frameContent -and $frameContent -ne $expectedContent) { 'unexpected_title' }
                elseif ($isEpisode -and !$episodeFile) { 'unverified_episode_file' } else { 'unverified_frame' }
        } elseif ($status -eq 'test_deadline' -and $verifiedFrame) {
            $status = if ($videoProgressVerified) { 'video_progress_confirmed' } else { 'frame_without_video_progress_confirmation' }
        }
        $stableFromFirstSource = $verifiedFrame -and !$shortEpisodeMaterial -and $stable -and $stable.attempt -eq $frame.attempt
        $bufferingMs = $null
        $bufferingCount = $null
        $observedFirstMinute = $false
        $polishPathReady = $null
        if ($verifiedFrame) {
            $observedAttempt = if ($videoProgressVerified) { $videoProgress.attempt } else { $frame.attempt }
            $polishPathReady = $sessionEvents | Where-Object { $_.event -eq 'polish_path_ready' -and
                $_.attempt -eq $observedAttempt } | Select-Object -First 1
            $states = @($sessionEvents | Where-Object { $_.event -eq 'first_minute_state' -and
                $_.attempt -eq $observedAttempt } | Sort-Object since_frame_ms)
            if ($states.Count) {
                $observedFirstMinute = $states[-1].since_frame_ms -ge 60000
                $bufferingCount = @($states | Where-Object { $_.state -eq 'buffering' -and $_.since_frame_ms -lt 60000 }).Count
                $bufferingMs = 0
                for ($i = 0; $i + 1 -lt $states.Count; $i++) {
                    if ($states[$i].state -eq 'buffering') {
                        $end = [Math]::Min(60000, [long]$states[$i + 1].since_frame_ms)
                        $bufferingMs += [Math]::Max(0, $end - [long]$states[$i].since_frame_ms)
                    }
                }
            }
        }
        $previewQueue = $events | Where-Object { $_.session_id -eq $initialSession.session_id -and
            $_.event -eq 'test_preview_queue' -and $_.attempt -eq 1 } | Select-Object -First 1
        $winningRank = if ($videoProgressVerified) {
            $sessionEvents | Where-Object { $_.event -eq 'candidate_rank' -and $_.attempt -eq $videoProgress.attempt } |
                Select-Object -First 1
        }
        $winningQueuePosition = if ($winningRank.selection_id -and $previewQueue.selection_ids) {
            $index = [Array]::IndexOf(@($previewQueue.selection_ids), $winningRank.selection_id)
            if ($index -ge 0) { $index + 1 }
        }
        $winningReady = if ($winningRank.selection_id) {
            $sessionEvents | Where-Object {
                $_.event -eq 'source_previews' -and $_.attempt -lt $winningRank.attempt -and
                $winningRank.selection_id -in $_.payload_ready_selection_ids -and $_.utc_ms -le $winningRank.utc_ms
            } | Select-Object -First 1
        }
        $frameHttp = if ($verifiedFrame) { $frame.startup_http }
        $lastHttpSample = $sessionEvents | Where-Object { $_.event -eq 'startup_sample' -and $_.startup_http } | Select-Object -Last 1
        $handoffs = @($events | Where-Object event -eq 'source_handoff_finished')
        $handoffChecks = @($handoffs | ForEach-Object { $_.checks } | Where-Object { $_ })
        $handoffSwitches = @($events | Where-Object {
            if ($_.event -ne 'attempt_end' -or $_.reason -ne 'confirmed_source_handoff') { return $false }
            $ended = $_
            [bool]($events | Where-Object {
                $_.event -eq 'attempt_start' -and $_.session_id -eq $ended.session_id -and
                [int]$_.attempt -eq ([int]$ended.attempt + 1)
            } | Select-Object -First 1)
        })
        $firstFrameHandoff = if ($verifiedFrame) {
            $handoffSwitches | Where-Object {
                $_.session_id -eq $frame.session_id -and [int]$_.attempt + 1 -eq [int]$frame.attempt -and
                $null -ne $_.elapsed_ms -and $_.elapsed_ms -le $frame.elapsed_ms
            } | Select-Object -Last 1
        }
        $emptyAttempts = 0
        $emptyAtLeast15s = 0
        $emptyWaitMs = 0
        $unmeasuredAttempts = 0
        $attemptStages = [Collections.Generic.List[object]]::new()
        $leaderSwitches = 0
        foreach ($session in ($events | Where-Object event -eq 'attempt_start' | Group-Object session_id)) {
            $previousSource = $null
            foreach ($entry in ($session.Group | Sort-Object utc_ms, attempt)) {
                if ($previousSource -and $entry.source_id -and $entry.source_id -ne $previousSource) { $leaderSwitches++ }
                $previousSource = $entry.source_id
            }
        }
        foreach ($attemptEvents in ($events | Group-Object session_id, attempt)) {
            $started = $attemptEvents.Group | Where-Object event -eq 'attempt_start' | Select-Object -First 1
            if (!$started) { continue }
            $ended = $attemptEvents.Group | Where-Object event -eq 'attempt_end' | Select-Object -First 1
            $sampleEvents = @($attemptEvents.Group | Where-Object {
                !$ended -or $_.utc_ms -le $ended.utc_ms
            } | Sort-Object utc_ms)
            $samples = @($sampleEvents | Where-Object {
                $_.event -eq 'startup_sample' -and $null -ne $_.startup_http.body_bytes
            })
            $torrent = @($sampleEvents | Where-Object { $_.event -eq 'torrent_sample' -and $_.sample })
            $metadata = $torrent | Where-Object { $_.sample.metadata_ready } | Select-Object -First 1
            $peers = $torrent | Where-Object { $_.sample.connected_peers -gt 0 } | Select-Object -First 1
            $fileData = $torrent | Where-Object {
                $null -eq $_.sample.initialization_checked_bytes -and $_.sample.selected_downloaded_bytes -gt 0
            } | Select-Object -First 1
            $httpData = $samples | Where-Object { $_.startup_http.body_bytes -gt 0 } | Select-Object -First 1
            $lastTorrent = $torrent | Select-Object -Last 1
            $lastRead = $samples | Select-Object -Last 1
            $attemptStages.Add([pscustomobject]@{
                session_id = $started.session_id
                attempt = $started.attempt
                source_id = $started.source_id
                quality = $started.quality
                attempt_elapsed_ms = $ended.attempt_elapsed_ms
                end_reason = $ended.reason
                first_metadata_ready_ms = $metadata.attempt_elapsed_ms
                first_connected_peer_ms = $peers.attempt_elapsed_ms
                first_selected_file_data_observed_ms = $fileData.attempt_elapsed_ms
                first_http_body_observed_ms = $httpData.attempt_elapsed_ms
                last_metadata_ready = $lastTorrent.sample.metadata_ready
                last_connected_peers = $lastTorrent.sample.connected_peers
                last_selected_file_bytes = $lastTorrent.sample.selected_downloaded_bytes
                last_http_body_bytes = $lastRead.startup_http.body_bytes
            })
            if (!$ended) { continue }
            if ($samples | Where-Object { $_.startup_http.body_bytes -gt 0 }) { continue }
            if ($sampleEvents | Where-Object {
                $_.event -eq 'torrent_sample' -and $_.recent_selected_file_progress
            }) { continue }
            if (!$samples.Count) {
                $unmeasuredAttempts++
                continue
            }
            $emptyAttempts++
            if ($ended.attempt_elapsed_ms -ge 15000) { $emptyAtLeast15s++ }
            $emptyWaitMs += [long]$ended.attempt_elapsed_ms
        }
        $result = [pscustomobject]@{
            movie_id = $(if (!$isEpisode) { $id })
            episode_id = $(if ($isEpisode) { $id })
            verified_episode_file = $episodeFile.actual_file
            run_label = $label
            session_id = $sessionStart.session_id
            initial_session_id = $initialSession.session_id
            playback_session_count = $sessionStarts.Count
            budget = $Budget
            playback_timeout_ms = $testDeadlineMs
            discovery_timeout_ms = $(if ($DiscoveryTimeoutSeconds) { $DiscoveryTimeoutSeconds * 1000 } else { 20000 })
            status = $status
            process_exit_code = $(if ($primary.HasExited) { $primary.ExitCode })
            process_id = $primary.Id
            process_stderr_path = Join-Path $directory 'startup.stderr.log'
            startup_policy_version = $sessionStart.startup_policy_version
            startup_policy_path = $sessionStart.startup_policy_path
            probe_schedule_expected = $ProbeSchedule
            probe_schedule = $sessionStart.test_probe_schedule
            first_probe_queue = $previewQueue.candidates
            first_probe_queue_recorded = [bool]$previewQueue
            winning_selection_id = $winningRank.selection_id
            winning_initial_probe_position = $winningQueuePosition
            winning_preview_to_switch_ms = $(if ($winningReady) { [long]$winningRank.utc_ms - [long]$winningReady.utc_ms })
            short_episode_material = $shortEpisodeMaterial
            inspected_episode_duration_seconds = $measuredMedia.duration_seconds
            first_source_hash = $previewQueue.primary_hash
            source_previews_enabled = $initialSession.source_previews_enabled
            stream_snapshot_sha256 = $(if ($StreamSnapshot -and (Test-Path -LiteralPath $StreamSnapshot -PathType Leaf)) {
                (Get-FileHash -LiteralPath $StreamSnapshot -Algorithm SHA256).Hash
            })
            startup_limits_ms = $firstAttempt.startup_limits_ms
            clock_origin = $initialSession.clock_origin
            cache_state = $(if ($ProfileDatabase) { 'isolated_seed_profile' } else { 'uncontrolled_profile' })
            starting_resume_ms = $firstAttempt.resume_ms
            discovery_ms = $discoveryMs
            first_frame_ms = $frame.elapsed_ms
            media_duration_seconds = $mediaReady.duration_seconds
            http_body_bytes_at_first_frame = $frameHttp.body_bytes
            first_http_body_from_load_ms = $frameHttp.first_body_ms
            last_http_sample_attempt = $lastHttpSample.attempt
            last_http_sample_body_bytes = $lastHttpSample.startup_http.body_bytes
            handoff_confirmation_limit_ms = $sessionStart.live_handoff_confirmation_ms
            handoff_checks = $handoffChecks.Count
            handoff_checks_ready = @($handoffChecks | Where-Object outcome -eq 'ready').Count
            handoff_timeouts = @($handoffChecks | Where-Object outcome -eq 'timed_out').Count
            handoff_wins = @($handoffs | Where-Object { $_.winner }).Count
            handoff_primary_resumed = @($handoffs | Where-Object { $_.primary_resumed }).Count
            handoff_check_details = $handoffChecks
            handoff_switches = $handoffSwitches.Count
            handoff_to_verified_first_frame_ms = $(if ($firstFrameHandoff) {
                [long]$frame.elapsed_ms - [long]$firstFrameHandoff.elapsed_ms
            })
            handoff_played_30s = [bool]($firstFrameHandoff -and $videoProgressVerified -and $videoProgress.attempt -eq $frame.attempt)
            empty_attempts = $emptyAttempts
            empty_attempts_at_least_15s = $emptyAtLeast15s
            empty_attempt_wait_ms = $emptyWaitMs
            unmeasured_attempts = $unmeasuredAttempts
            leader_switches = $leaderSwitches
            startup_reserve_enabled = $sessionStart.startup_reserve_enabled
            reserve_retained = @($events | Where-Object event -eq 'startup_reserve_retained').Count
            reserve_reused = @($events | Where-Object event -eq 'startup_reserve_reused').Count
            reserve_reused_bytes = [long](($events | Where-Object event -eq 'startup_reserve_reused' |
                Measure-Object -Property reused_bytes -Sum).Sum)
            sampled_peak_cache_file_bytes = $cachePeak
            missed_cache_samples = $cacheSamplesMissed
            sampled_minimum_free_bytes = $minimumFreeBytes
            click_to_first_frame_ms = $clickToFrameMs
            click_to_confirmed_source_frame_ms = $confirmedSourceFrameMs
            detail_to_first_frame_ms = $(if ($null -ne $clickToFrameMs -and $null -ne $discoveryMs) { $discoveryMs + $clickToFrameMs })
            watchable_ms = $watchable.elapsed_ms
            subtitles_pending_ms = $subtitlesPending.elapsed_ms
            polish_path_ready_ms = $polishPathReady.elapsed_ms
            stable_playback_ms = $stable.elapsed_ms
            stable_30s_on_first_frame_source = [bool]$stableFromFirstSource
            video_progress_30s = $videoProgressVerified
            video_progress_attempt = $(if ($videoProgressVerified) { $videoProgress.attempt })
            video_progress_file = $(if ($videoProgressVerified) { $progressEpisodeFile.actual_file })
            first_minute_observed = $observedFirstMinute
            buffering_count = $bufferingCount
            buffering_ms = $bufferingMs
            source_changed_after_first_frame = [bool]($verifiedFrame -and ($sessionEvents |
                Where-Object { $_.event -eq 'attempt_start' -and $_.attempt -gt $frame.attempt } |
                Select-Object -First 1))
            attempt_stages = $attemptStages.ToArray()
            attempts = @($events | Where-Object { $_.event -in 'attempt_start', 'attempt_end' } |
                Select-Object session_id, event, attempt, quality, version, elapsed_ms, reason)
        }
        $results += $result
        [IO.File]::WriteAllText($report, (ConvertTo-Json -InputObject $results -Depth 5), $utf8)
        $result | Select-Object movie_id, episode_id, startup_policy_version, budget, status, discovery_ms, click_to_first_frame_ms, video_progress_30s, buffering_ms
        if ($status -eq 'policy_version_mismatch') {
            throw "Pajdflix zgłosił politykę $($sessionStart.startup_policy_version), a oczekiwano $ExpectedPolicyVersion. Wynik zapisano w $report."
        }
        if ($status -eq 'probe_schedule_mismatch') {
            throw "Pajdflix zgłosił wariant '$($sessionStart.test_probe_schedule)', a oczekiwano '$ProbeSchedule'. Wynik zapisano w $report."
        }
        if ($status -eq 'handoff_policy_mismatch') {
            throw "Test wymaga aktywnych sond, polityki Szybki i budzetu $ExpectedHandoffConfirmationMs ms. Wynik: $report."
        }
        if ($status -eq 'reserve_policy_mismatch') {
            throw "Pajdflix nie potwierdzil wymaganej polityki rezerwy ($ExpectedRetainedReserve). Wynik: $report."
        }
        if ($status -eq 'preview_policy_mismatch') {
            throw "Porownanie limitow wymaga profilu startu Szybki z wlaczonymi sondami zrodel. Wynik: $report."
        }
        if ($status -eq 'application_exited' -and !$ContinueOnApplicationExit) {
            throw "Pajdflix zakończył pracę przed wynikiem próby. Szczegóły startu są w startup.stderr.log i startup.stdout.log obok $report."
        }
        if ($status -eq 'test_cancelled') { break }
    }
} finally {
    $env:PAJDFLIX_PLAYBACK_TEST_FILE = $oldConfig
    $env:PAJDFLIX_PLAYBACK_TEST_ROOT = $oldTestRoot
    $env:PAJDFLIX_TEST_STREAM_SNAPSHOT = $oldSnapshot
    $env:PAJDFLIX_TEST_CAPTURE_STREAM_SNAPSHOT = $oldCapture
    # The crash monitor uses the same executable and is started by the app.
    # Only track it when this case's private stderr identifies its exact PID.
    $stderr = Join-Path $directory 'startup.stderr.log'
    if ($testProcesses.Count -and (Test-Path -LiteralPath $stderr)) {
        $monitor = Select-String -LiteralPath $stderr -Pattern 'out-of-process crash reporter initialized monitor_pid=(\d+)' |
            Select-Object -First 1
        if ($monitor) {
            try {
                $child = Get-Process -Id ([int]$monitor.Matches[0].Groups[1].Value) -ErrorAction SilentlyContinue
                if ($child -and $child.Path -eq $exe -and $child.StartTime -ge $testProcesses[0].StartedAt) {
                    # Close the main process first so the reporter stays available during shutdown.
                    $testProcesses.Insert(0, @{ Id = $child.Id; StartedAt = $child.StartTime })
                }
            } catch [System.InvalidOperationException] { }
        }
    }
    for ($index = $testProcesses.Count - 1; $index -ge 0; $index--) {
        $entry = $testProcesses[$index]
        $process = Get-TestProcess $entry.Id $entry.StartedAt
        if (!$process) { continue }
        [void]$process.CloseMainWindow()
        if (Wait-TestProcessExit $entry.Id $entry.StartedAt 15000) { continue }
        $process = Get-TestProcess $entry.Id $entry.StartedAt
        if ($process) {
            Write-Warning "Instancja testowa PID $($entry.Id) nie zakończyła pracy po zamknięciu okna. Zatrzymuję ją."
            try { $process.Kill() } catch [System.InvalidOperationException] { }
        }
        if (!(Wait-TestProcessExit $entry.Id $entry.StartedAt 30000)) {
            throw "Instancja testowa PID $($entry.Id) nadal działa."
        }
    }
    if ($ProfileDatabase) {
        [IO.File]::WriteAllText((Join-Path $directory 'test-processes-closed'), '')
        if ($CleanupIsolatedProfile) { Remove-ClosedTestProfile $directory $testRoot }
    }
}
Write-Host "Wyniki: $report"
