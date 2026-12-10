<#
.SYNOPSIS
    Runs and resumes a paired Windows playback benchmark with an isolated profile.
.DESCRIPTION
    Each episode gets the same source list in both arms. The starting arm
    alternates across episodes. The summary is updated after each completed pair.
    A cancelled pair is rerun from its saved list when the benchmark is resumed.
#>
[CmdletBinding(DefaultParameterSetName = 'Start')]
param(
    [Parameter(ParameterSetName = 'Start')][ValidateSet('Metadata','Handoff','ReserveRead','SingleReadBackup','SingleReadHandoff','SingleReadFiveSeconds','ProbeCap')][string]$Experiment = 'Metadata',
    [Parameter(ParameterSetName = 'Start')][string]$Executable,
    [Parameter(ParameterSetName = 'Start')][string[]]$ReplaySnapshotsFrom,
    [Parameter(ParameterSetName = 'Start')][ValidateRange(1,120)][int]$PlaybackTimeoutMinutes = 30,
    [Parameter(ParameterSetName = 'Start')][ValidateRange(1,1800)][int]$DiscoveryTimeoutSeconds = 45,
    [Parameter(ParameterSetName = 'Start')][ValidateRange(1,1000)][int]$CaseLimit,
    [Parameter(ParameterSetName = 'Start')][ValidatePattern('^tt[0-9]+(?::[0-9]+:[0-9]+)?$')][string[]]$CaseId,
    [Parameter(ParameterSetName = 'Start')][switch]$PlanOnly,
    [Parameter(ParameterSetName = 'Start')][switch]$ReverseOrder,
    [Parameter(ParameterSetName = 'Start')][switch]$PassThru,
    [Parameter(Mandatory, ParameterSetName = 'Resume')][string]$ResumeRun,
    [Parameter(Mandatory, ParameterSetName = 'Stop')][string]$StopRun,
    [Parameter(Mandatory, ParameterSetName = 'Status')][string]$StatusRun
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$utf8 = [Text.UTF8Encoding]::new($false)
$variant = @{
    SingleReadBackup = @{ Switch = 'CompareSingleReadBackup'; Schedule = 'single-read-backup' }
    SingleReadHandoff = @{ Switch = 'CompareSingleReadHandoff'; Baseline = 'single-read-backup'; Schedule = 'single-read-backup-handoff-5s' }
    SingleReadFiveSeconds = @{ Switch = 'CompareSingleReadFiveSeconds'; Schedule = 'single-read-backup-handoff-5s' }
    ProbeCap = @{ Switch = 'CompareProbeCapPair'; Schedule = 'cap-20' }
    Metadata = @{ Switch = 'CompareMetadataWindow'; Schedule = 'cap-12-metadata-8s' }
    Handoff = @{ Switch = 'CompareHandoff'; Schedule = 'cap-12-handoff-5s' }
    ReserveRead = @{ Switch = 'CompareReserveRead'; Schedule = 'cap-12-reserve-read' }
}

function Read-Benchmark([string]$Directory) {
    Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $Directory 'benchmark.json') | ConvertFrom-Json
}

function Assert-PajdflixClosed([int]$WaitSeconds = 0) {
    $deadline = (Get-Date).AddSeconds($WaitSeconds)
    do {
        $running = @(Get-Process stremio-native -ErrorAction SilentlyContinue)
        if (!$running.Count) { return }
        if ((Get-Date) -ge $deadline) { break }
        Start-Sleep -Milliseconds 500
    } while ($true)
    throw "Zamknij Pajdflix przed uruchomieniem benchmarku. Aktywne PID: $($running.Id -join ', ')."
}

function Write-BenchmarkSummary([string]$Directory, $Plan) {
    $completed = @(Get-ChildItem -LiteralPath $Directory -Directory -Filter 'pair-*' | ForEach-Object {
        $pointer = Join-Path $_.FullName 'complete.txt'
        if (Test-Path -LiteralPath $pointer -PathType Leaf) {
            $attempt = (Get-Content -Raw -Encoding UTF8 -LiteralPath $pointer).Trim()
            Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $_.FullName "$attempt\comparison.json") | ConvertFrom-Json
        }
    })
    $comparable = @($completed | Where-Object comparable_pairs -eq 1)
    $limits = @(30,60,120,240,600,1200,1800,($Plan.playback_timeout_minutes * 60) |
        Where-Object { $_ -le $Plan.playback_timeout_minutes * 60 } | Sort-Object -Unique)
    $summary = [pscustomobject]@{
        baseline = $(if ($variant[$Plan.experiment].Baseline) { $variant[$Plan.experiment].Baseline } else { 'cap-12' })
        challenger = $variant[$Plan.experiment].Schedule
        planned_pairs = $Plan.cases.Count
        completed_pairs = $completed.Count
        comparable_pairs = $comparable.Count
        pairs_with_either_start = [int](($comparable | Measure-Object pairs_with_either_start -Sum).Sum)
        baseline_handoff_checks = [int](($comparable | ForEach-Object { $_.handoff.baseline_checks } | Measure-Object -Sum).Sum)
        challenger_handoff_checks = [int](($comparable | ForEach-Object { $_.handoff.challenger_checks } | Measure-Object -Sum).Sum)
        baseline_handoff_checks_ready = [int](($comparable | ForEach-Object { $_.handoff.baseline_checks_ready } | Measure-Object -Sum).Sum)
        challenger_handoff_checks_ready = [int](($comparable | ForEach-Object { $_.handoff.challenger_checks_ready } | Measure-Object -Sum).Sum)
        baseline_handoff_played_30s = [int](($comparable | ForEach-Object { $_.handoff.baseline_played_30s_after_switch } | Measure-Object -Sum).Sum)
        challenger_handoff_played_30s = [int](($comparable | ForEach-Object { $_.handoff.challenger_played_30s_after_switch } | Measure-Object -Sum).Sum)
        metadata_extensions = [int](($comparable | ForEach-Object { $_.metadata_window.extensions } | Measure-Object -Sum).Sum)
        metadata_resolved = [int](($comparable | ForEach-Object { $_.metadata_window.resolved } | Measure-Object -Sum).Sum)
        metadata_payload_ready = [int](($comparable | ForEach-Object { $_.metadata_window.payload_ready } | Measure-Object -Sum).Sum)
        successful_starts = @(foreach ($limit in $limits) {
            $rows = @($comparable | ForEach-Object { $_.successful_starts | Where-Object seconds -eq $limit })
            [pscustomobject]@{
                seconds = $limit
                baseline = [int](($rows | Measure-Object baseline -Sum).Sum)
                challenger = [int](($rows | Measure-Object reserve -Sum).Sum)
                both = [int](($rows | Measure-Object both -Sum).Sum)
                baseline_only = [int](($rows | Measure-Object baseline_only -Sum).Sum)
                challenger_only = [int](($rows | Measure-Object challenger_only -Sum).Sum)
            }
        })
    }
    $path = Join-Path $Directory 'comparison.json'
    if (($Plan.experiment -like 'SingleRead*' -or $Plan.experiment -eq 'ProbeCap') -and $completed.Count) {
        foreach ($report in 'results.csv','probe-phases.csv','pairs.csv','attempts.csv') {
            $rows = foreach ($pair in Get-ChildItem -LiteralPath $Directory -Directory -Filter 'pair-*') {
                $pointer = Join-Path $pair.FullName 'complete.txt'
                if (!(Test-Path -LiteralPath $pointer)) { continue }
                $attempt = (Get-Content -Raw -LiteralPath $pointer).Trim()
                $child = Join-Path $pair.FullName "$attempt\$report"
                if (Test-Path -LiteralPath $child) { Import-Csv -LiteralPath $child -Delimiter ';' -Encoding UTF8 }
            }
            if ($rows) {
                $rows | Export-Csv -LiteralPath (Join-Path $Directory $report) -Delimiter ';' -Encoding UTF8 -NoTypeInformation
            }
        }
    }
    [IO.File]::WriteAllText($path, ($summary | ConvertTo-Json -Depth 5), $utf8)
    $summary
}

if ($PSCmdlet.ParameterSetName -in 'Stop','Status') {
    $directory = (Resolve-Path -LiteralPath $(if ($StopRun) { $StopRun } else { $StatusRun })).Path
    $plan = Read-Benchmark $directory
    if ($StopRun) {
        [IO.File]::WriteAllText((Join-Path $directory 'stop.request'), '')
        Write-Host 'Zatrzymanie zlecone. Tester zapisze i posprzata biezaca probe.'
    } else {
        $path = Join-Path $directory 'comparison.json'
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { Write-Host 'Brak zakonczonej pary.'; return }
        $summary = Get-Content -Raw -Encoding UTF8 -LiteralPath $path | ConvertFrom-Json
        $summary.successful_starts | Format-Table -AutoSize
        Write-Host "Pary zakonczone: $($summary.completed_pairs)/$($plan.cases.Count). Porownywalne: $($summary.comparable_pairs)."
        if ($plan.experiment -eq 'ProbeCap') {
            & (Join-Path $PSScriptRoot 'Get-PlaybackBenchmarkAudit.ps1') -RunDirectory $directory
        }
    }
    return
}

if ($ResumeRun) {
    $directory = (Resolve-Path -LiteralPath $ResumeRun).Path
    $plan = Read-Benchmark $directory
    $Executable = $plan.executable
} else {
    if ($Experiment -eq 'ProbeCap' -and !$PSBoundParameters.ContainsKey('PlaybackTimeoutMinutes')) {
        $PlaybackTimeoutMinutes = 8
    }
    $suiteName = if ($Experiment -eq 'ProbeCap') { 'probe-cap-benchmark.json' } else { 'episode-benchmark.json' }
    $suite = Join-Path (Join-Path $PSScriptRoot 'test-suites') $suiteName
    $cases = @((Get-Content -Raw -Encoding UTF8 -LiteralPath $suite | ConvertFrom-Json).cases)
    if ($Experiment -like 'SingleRead*') {
        $cases += @(
            @{kind='movie'; id='tt0137523'; name='Fight Club'}
            @{kind='movie'; id='tt0300140'; name='Lilja 4-ever'}
            @{kind='movie'; id='tt0054215'; name='Psycho'}
            @{kind='movie'; id='tt0078748'; name='Alien'}
            @{kind='movie'; id='tt0081505'; name='The Shining'}
            @{kind='movie'; id='tt0816692'; name='Interstellar'}
        )
    }
    if ($CaseId) {
        $catalog = @{}
        foreach ($case in $cases) { $catalog[$case.id] = $case }
        $cases = @(foreach ($id in ($CaseId | Select-Object -Unique)) {
            if (!$catalog.ContainsKey($id)) { throw "Tytul $id nie wystepuje w zestawie dla wariantu $Experiment." }
            $catalog[$id]
        })
    }
    if ($ReplaySnapshotsFrom) {
        $snapshotPaths = @{}
        foreach ($replayDirectory in $ReplaySnapshotsFrom) {
            $source = (Resolve-Path -LiteralPath $replayDirectory).Path
            foreach ($case in $cases) {
                $name = 'streams-' + $case.id.Replace(':','-') + '.json'
                $flat = Join-Path $source $name
                if (!$snapshotPaths.ContainsKey($case.id) -and (Test-Path -LiteralPath $flat -PathType Leaf)) {
                    $snapshotPaths[$case.id] = $flat
                }
            }
            foreach ($pair in Get-ChildItem -LiteralPath $source -Directory -Filter 'pair-*') {
                $pointer = Join-Path $pair.FullName 'complete.txt'
                if (!(Test-Path -LiteralPath $pointer -PathType Leaf)) { continue }
                $attempt = (Get-Content -Raw -Encoding UTF8 -LiteralPath $pointer).Trim()
                if (!$attempt) { continue }
                foreach ($snapshot in Get-ChildItem -LiteralPath (Join-Path $pair.FullName $attempt) -File -Filter 'streams-tt*.json') {
                    $id = $snapshot.BaseName.Substring('streams-'.Length).Replace('-', ':')
                    if (!$snapshotPaths.ContainsKey($id)) { $snapshotPaths[$id] = $snapshot.FullName }
                }
            }
        }
        $missing = @($CaseId | Where-Object { $_ -and !$snapshotPaths.ContainsKey($_) })
        if ($missing.Count) { throw "Brak zapisanej listy zrodel dla: $($missing -join ', ')." }
        $cases = @($cases | Where-Object {
            $snapshotPaths.ContainsKey($_.id)
        })
        if (!$cases.Count) { throw 'Brak zapisanych list zrodel dla tytulow z zestawu.' }
    }
    if ($CaseLimit) {
        if ($Experiment -like 'SingleRead*') {
            $seriesCases = @($cases | Where-Object kind -eq 'series')
            $movieCases = @($cases | Where-Object kind -eq 'movie')
            $cases = @(for ($i = 0; $i -lt [Math]::Max($seriesCases.Count, $movieCases.Count); $i++) {
                if ($i % 2 -eq 1 -and $i -lt $movieCases.Count) { $movieCases[$i] }
                if ($i -lt $seriesCases.Count) { $seriesCases[$i] }
                if ($i % 2 -eq 0 -and $i -lt $movieCases.Count) { $movieCases[$i] }
            })
        }
        $cases = @($cases | Select-Object -First $CaseLimit)
    }
    if ($PlanOnly) {
        for ($i = 0; $i -lt $cases.Count; $i++) {
            [pscustomobject]@{
                Number = $i + 1
                Episode = $cases[$i].name
                Id = $cases[$i].id
                ChallengerFirst = (($i % 2 -eq 1) -xor [bool]$ReverseOrder)
            }
        }
        return
    }
    if ($Experiment -like 'SingleRead*' -or $Experiment -eq 'ProbeCap') {
        foreach ($previous in Get-ChildItem -LiteralPath (Join-Path $repo 'artifacts') -Directory -Filter 'benchmark-*') {
            $previousLock = Join-Path $previous.FullName 'benchmark.lock'
            if (!(Test-Path -LiteralPath $previousLock -PathType Leaf)) { continue }
            try { [IO.File]::Open($previousLock, 'Open', 'Read', 'ReadWrite').Dispose() }
            catch [IO.IOException] { throw "Inny benchmark jest aktywny: $($previous.FullName). Uruchom nowa serie po jego zakonczeniu." }
        }
    }
    Assert-PajdflixClosed -WaitSeconds $(if ($Experiment -eq 'ProbeCap') { 8 } else { 0 })
    $seed = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'stremio-native\stremio.db'
    if ((Test-Path -LiteralPath "$seed-wal") -and (Get-Item -LiteralPath "$seed-wal").Length -gt 0) {
        throw 'Profil ma niezapisane zmiany. Zamknij aplikacje przed testem.'
    }
    if (!$Executable) {
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'Build-Pajdflix.ps1') -Mode Fast -KeepRunningApp -SkipShortcut -WaitForCargo | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Kompilacja zakonczyla sie kodem $LASTEXITCODE." }
        $Executable = Join-Path $repo 'target\local\stremio-native.exe'
    }
    $Executable = (Resolve-Path -LiteralPath $Executable).Path
    $directory = Join-Path $repo ('artifacts\benchmark-' + $Experiment.ToLowerInvariant() + '-' + (Get-Date -Format 'yyyyMMdd-HHmmssfff'))
    New-Item -ItemType Directory -Path $directory | Out-Null
    Copy-Item -LiteralPath $seed -Destination (Join-Path $directory 'seed.db')
    if ($ReplaySnapshotsFrom) {
        $saved = New-Item -ItemType Directory -Path (Join-Path $directory 'snapshots')
        foreach ($case in $cases) {
            Copy-Item -LiteralPath $snapshotPaths[$case.id] -Destination $saved.FullName
        }
    }
    $plan = [pscustomobject]@{
        experiment = $Experiment
        executable = $Executable
        executable_sha256 = (Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
        playback_timeout_minutes = $PlaybackTimeoutMinutes
        discovery_timeout_seconds = $DiscoveryTimeoutSeconds
        replay = [bool]$ReplaySnapshotsFrom
        reverse_order = [bool]$ReverseOrder
        cases = $cases
    }
    [IO.File]::WriteAllText((Join-Path $directory 'benchmark.json'), ($plan | ConvertTo-Json -Depth 5), $utf8)
}

$lock = [IO.File]::Open((Join-Path $directory 'benchmark.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::Write, [IO.FileShare]::None)
try {
    if ($ResumeRun -and (Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash -ne $plan.executable_sha256) {
        throw 'Plik EXE zmienil sie od poczatku serii. Rozpocznij osobny benchmark albo przywroc oryginalny plik.'
    }
    Assert-PajdflixClosed
    $buildTime = (Get-Item -LiteralPath $Executable).LastWriteTimeUtc
    $stop = Join-Path $directory 'stop.request'
    if ($ResumeRun -and (Test-Path -LiteralPath $stop -PathType Leaf)) { Remove-Item -LiteralPath $stop }
    Write-Host "KATALOG BENCHMARKU: $directory"
    $summary = Write-BenchmarkSummary $directory $plan
    $matrix = Join-Path $PSScriptRoot 'Test-PlaybackStartupMatrix.ps1'
    for ($i = 0; $i -lt $plan.cases.Count; $i++) {
        if (Test-Path -LiteralPath $stop -PathType Leaf) { break }
        if ((Get-Item -LiteralPath $Executable).LastWriteTimeUtc -ne $buildTime) { throw 'Plik EXE zmienil sie podczas benchmarku.' }
        $case = $plan.cases[$i]
        $pairDirectory = Join-Path $directory ('pair-{0:D2}-{1}' -f ($i+1), $case.id.Replace(':','-'))
        $complete = Join-Path $pairDirectory 'complete.txt'
        if (Test-Path -LiteralPath $complete -PathType Leaf) { continue }
        New-Item -ItemType Directory -Force -Path $pairDirectory | Out-Null
        $attempt = 'run-' + (Get-Date -Format 'yyyyMMdd-HHmmssfff')
        $attemptDirectory = Join-Path $pairDirectory $attempt
        $suite = Join-Path $pairDirectory 'suite.json'
        [IO.File]::WriteAllText($suite, (@{cases = @($case)} | ConvertTo-Json -Depth 4), $utf8)
        $options = @{}
        $options[$variant[$plan.experiment].Switch] = $true
        if ($plan.replay) { $options.ReplaySnapshotsFrom = Join-Path $directory 'snapshots' }
        else {
            $prior = Get-ChildItem -LiteralPath $pairDirectory -Directory -Filter 'run-*' | Sort-Object Name -Descending |
                Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName ('streams-' + $case.id.Replace(':','-') + '.json')) -PathType Leaf } |
                Select-Object -First 1
            if ($prior) { $options.ReplaySnapshotsFrom = $prior.FullName }
        }
        Write-Host "Para $($i+1)/$($plan.cases.Count) $($case.name)"
        $challengerFirst = ($i % 2 -eq 1) -xor [bool]$plan.reverse_order
        & $matrix -Suite $suite -OutputDirectory $attemptDirectory -Executable $Executable `
            -ProfileDatabase (Join-Path $directory 'seed.db') -PlaybackTimeoutMinutes $plan.playback_timeout_minutes `
            -DiscoveryTimeoutSeconds $plan.discovery_timeout_seconds -ChallengerFirst:$challengerFirst -StopFile $stop @options |
                Out-Host
        if ((Get-Item -LiteralPath $Executable).LastWriteTimeUtc -ne $buildTime) { throw 'Plik EXE zmienil sie podczas benchmarku.' }
        $results = @(Get-ChildItem -LiteralPath $attemptDirectory -Directory | ForEach-Object {
            $path = Join-Path $_.FullName 'results.json'
            if (Test-Path -LiteralPath $path -PathType Leaf) {
                Get-Content -Raw -Encoding UTF8 -LiteralPath $path | ConvertFrom-Json | Select-Object -First 1
            }
        })
        if ($results.Count -eq 2 -and !($results | Where-Object status -eq 'test_cancelled')) {
            [IO.File]::WriteAllText($complete, $attempt, $utf8)
            $summary = Write-BenchmarkSummary $directory $plan
        }
        if (Test-Path -LiteralPath $stop -PathType Leaf) { break }
    }
    $summary.successful_starts | Format-Table -AutoSize | Out-Host
    Write-Host "Pary zakonczone: $($summary.completed_pairs)/$($summary.planned_pairs). Porownywalne: $($summary.comparable_pairs)."
    if (!$summary.pairs_with_either_start) { Write-Warning 'Brak porownywalnych par z udanym startem.' }
    if ($PassThru) {
        [pscustomobject]@{
            Directory = $directory
            Executable = $Executable
            Completed = $summary.completed_pairs -eq $summary.planned_pairs
            StopRequested = Test-Path -LiteralPath $stop -PathType Leaf
        }
    }
} finally {
    try {
        if ($plan.experiment -eq 'ProbeCap') {
            $audit = & (Join-Path $PSScriptRoot 'Get-PlaybackBenchmarkAudit.ps1') -RunDirectory $directory -AsJson -Save
            $findings = ($audit | ConvertFrom-Json).ProbeComparison.Findings
            $findings | ForEach-Object { Write-Host $_ }
            $findingsPath = Join-Path $directory 'wnioski.txt'
            Write-Host "Wnioski benchmarku: $findingsPath"
        }
    } catch {
        Write-Warning "Nie udalo sie zapisac audytu: $_"
    } finally {
        $lock.Dispose()
    }
}
