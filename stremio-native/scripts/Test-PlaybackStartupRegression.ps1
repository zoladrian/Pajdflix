<#
.SYNOPSIS
    Verifies startup deadlines and preview freshness with offline Rust tests.
.DESCRIPTION
    Playback also builds Pajdflix and requires 30 seconds of verified Sherlock playback.
    The offline tests replay the timing of the late-payload regression.
#>
[CmdletBinding()]
param(
    [switch]$Playback,
    [ValidateSet('cap-12', 'cap-20')]
    [string]$ProbeSchedule = 'cap-12'
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$server = Join-Path (Split-Path $repo -Parent) 'stream-server'

function Test-RustPackage([string]$Directory, [string]$Package, [string]$Filter) {
    Push-Location -LiteralPath $Directory
    try {
        & cargo test --offline -j 1 -p $Package --lib $Filter
        if ($LASTEXITCODE -ne 0) { throw "Testy $Package zakonczone kodem $LASTEXITCODE." }
    } finally {
        Pop-Location
    }
}

Test-RustPackage $repo 'stream-ranking' 'startup::'
Test-RustPackage $server 'enginefs' 'source_preview::'
Push-Location -LiteralPath $server
try {
    & cargo test --offline -j 1 -p pajdflix-source-lab late_payload
    if ($LASTEXITCODE -ne 0) { throw "Testy testera konsolowego zakonczone kodem $LASTEXITCODE." }
} finally {
    Pop-Location
}
if (!$Playback) { return }

if (Get-Process stremio-native -ErrorAction SilentlyContinue) {
    throw 'Zamknij Pajdflix przed testem odtwarzania.'
}
$builder = Join-Path $PSScriptRoot 'Build-Pajdflix.ps1'
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $builder -Mode Fast -KeepRunningApp -SkipShortcut -WaitForCargo
if ($LASTEXITCODE -ne 0) { throw "Kompilacja zakonczona kodem $LASTEXITCODE." }

$report = Join-Path $repo ('artifacts\startup-regression-' + (Get-Date -Format 'yyyyMMdd-HHmmssfff'))
$settings = @{
    EpisodeId = 'tt1475582:1:3'
    ProbeSchedule = $ProbeSchedule
    Executable = Join-Path $repo 'target\local\stremio-native.exe'
    ProfileDatabase = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'stremio-native\stremio.db'
    OutputDirectory = $report
    PlaybackTimeoutMinutes = 4
    DiscoveryTimeoutSeconds = 45
    RequirePreviewMetrics = $true
    CleanupIsolatedProfile = $true
    ObserveFirstMinute = $true
}
& (Join-Path $PSScriptRoot 'Test-PlaybackStartup.ps1') @settings

$result = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $report 'results.json') |
    ConvertFrom-Json | Select-Object -First 1
$log = Get-ChildItem -LiteralPath $report -Recurse -File -Filter 'playback.jsonl' | Select-Object -First 1
if ($log) {
    Get-Content -Encoding UTF8 -LiteralPath $log.FullName | ForEach-Object {
        $event = $_ | ConvertFrom-Json
        if ($event.event -in 'first_frame','attempt_end' -and $event.first_player_payload_active_ms -is [ValueType]) {
            [pscustomobject]@{
                Proba = $event.attempt
                Zdarzenie = $event.event
                Powod = $event.reason
                DanePoMs = $event.first_player_payload_active_ms
                ZdarzeniePoMs = $event.attempt_active_ms
                OdDanychMs = [long]$event.attempt_active_ms - [long]$event.first_player_payload_active_ms
            }
        }
    } | Format-Table -AutoSize
}
if ($result.video_progress_30s -ne $true) {
    throw "Sherlock: brak potwierdzonego odtworzenia ($($result.status)). Raport: $report"
}
Write-Host "Sherlock: potwierdzone 30 s odtwarzania. Raport: $report"
