<#
.SYNOPSIS
    Runs targeted Windows playback tests for episodic sources.
.DESCRIPTION
    Default: one cap-12 trial per episode in an isolated profile.
    CompareHandoff runs the existing 2.5 s versus 5 s handoff confirmation A/B.
    The default playback observation is 30 minutes per arm, with a separate
    discovery budget. The main reporting checkpoints are 30, 60 and 120 s.
    CompareRetainedReserve pairs cap-12 and cap-12-retain-reserve on one source
    snapshot. Playback requires an EXE that reports startup_reserve_enabled.
    The retained-reserve build should emit startup_reserve_retained and
    startup_reserve_reused, including reused_bytes when cached data is reused.
    Cache peak is sampled from the logical sizes of test payload files.
    PlanOnly writes the plan without launching or building the application.
    StopRun signals the active case to save its result and clean its profile.
#>
[CmdletBinding(DefaultParameterSetName = 'Run')]
param(
    [Parameter(ParameterSetName = 'Run')][switch]$CompareRetainedReserve,
    [Parameter(ParameterSetName = 'Run')][switch]$CompareHandoff,
    [Parameter(ParameterSetName = 'Run')][ValidateRange(1, 120)][int]$PlaybackTimeoutMinutes = 30,
    [Parameter(ParameterSetName = 'Run')][ValidateRange(1, 1800)][int]$DiscoveryTimeoutSeconds = 45,
    [Parameter(ParameterSetName = 'Run')][switch]$PlanOnly,
    [Parameter(ParameterSetName = 'Run')][string]$Executable,
    [Parameter(ParameterSetName = 'Run')][string]$ProfileDatabase,
    [Parameter(ParameterSetName = 'Run')][string]$OutputDirectory,
    [Parameter(Mandatory, ParameterSetName = 'Stop')][string]$StopRun
)

$ErrorActionPreference = 'Stop'
if ($PSCmdlet.ParameterSetName -eq 'Stop') {
    $directory = (Resolve-Path -LiteralPath $StopRun).Path
    if (!(Test-Path -LiteralPath (Join-Path $directory 'plan.csv') -PathType Leaf)) {
        throw 'Podaj katalog raportu wypisany przez tester.'
    }
    [IO.File]::WriteAllText((Join-Path $directory 'stop.request'), '')
    Write-Host 'Tester zapisze wyniki i posprzata izolowany profil po zamknieciu procesu.'
    return
}

$options = @{} + $PSBoundParameters
$options.PlaybackTimeoutMinutes = $PlaybackTimeoutMinutes
$options.DiscoveryTimeoutSeconds = $DiscoveryTimeoutSeconds
if (!$CompareRetainedReserve -and !$CompareHandoff) { $options.BaselineOnly = $true }
$suite = Join-Path $PSScriptRoot 'test-suites\episode-startup.json'
$matrix = Join-Path $PSScriptRoot 'Test-PlaybackStartupMatrix.ps1'
& $matrix -Suite $suite @options
