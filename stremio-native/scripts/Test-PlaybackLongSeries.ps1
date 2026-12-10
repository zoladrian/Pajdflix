<#
.SYNOPSIS
    Runs two paired playback experiments on six previously measured titles.
.DESCRIPTION
    Compares 2.5 s versus 5 s for one backup, then cap-12 versus one backup
    with 5 s confirmation. Both phases replay the same recorded source lists.
#>
[CmdletBinding()]
param(
    [ValidateRange(1,120)][int]$PlaybackTimeoutMinutes = 8,
    [string]$Executable,
    [switch]$PlanOnly
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$benchmark = Join-Path $PSScriptRoot 'Test-PlaybackBenchmark.ps1'
$snapshots = @(
    (Join-Path $repo 'artifacts/benchmark-singlereadbackup-20261203-091704853'),
    (Join-Path $repo 'artifacts/benchmark-singlereadbackup-20261203-205050957')
)
$cases = @(
    'tt3230854:1:3', # The Expanse
    'tt0137523',     # Fight Club
    'tt11280740:2:4',# Severance
    'tt0386676:1:5', # The Office
    'tt1475582:1:3', # Sherlock
    'tt14452776:2:5' # The Bear
)
$experiments = 'SingleReadHandoff','SingleReadFiveSeconds'
$options = @{
    ReplaySnapshotsFrom = $snapshots
    PlaybackTimeoutMinutes = $PlaybackTimeoutMinutes
    DiscoveryTimeoutSeconds = 45
}

foreach ($experiment in $experiments) {
    $plan = @(& $benchmark @options -Experiment $experiment -CaseId $cases -PlanOnly)
    if ($PlanOnly) {
        Write-Host $experiment
        $plan | Format-Table -AutoSize | Out-Host
    }
    [array]::Reverse($cases)
}
if ($PlanOnly) { return }
if ($Executable) { $options.Executable = $Executable }

$runs = foreach ($experiment in $experiments) {
    Write-Host "Eksperyment $experiment"
    $run = & $benchmark @options -Experiment $experiment -CaseId $cases -PassThru
    $run
    if ($run.StopRequested -or !$run.Completed) { break }
    $options.Executable = $run.Executable
    [array]::Reverse($cases)
}

$runs | Select-Object Directory,Completed,StopRequested | Format-Table -AutoSize
