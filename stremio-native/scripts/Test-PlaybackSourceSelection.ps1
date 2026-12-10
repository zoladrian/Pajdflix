<#
.SYNOPSIS
    Runs six paired startup tests and repeats one-sided successes in reverse order.
#>
[CmdletBinding()]
param(
    [ValidateRange(1,120)][int]$PlaybackTimeoutMinutes = 8,
    [string]$Executable,
    [string]$ResumePilot,
    [switch]$PlanOnly
)

$ErrorActionPreference = 'Stop'
$benchmark = Join-Path $PSScriptRoot 'Test-PlaybackBenchmark.ps1'
$auditScript = Join-Path $PSScriptRoot 'Get-PlaybackBenchmarkAudit.ps1'
$cases = @(
    'tt14452776:2:5'  # The Bear S02E05
    'tt0098904:1:5'   # Seinfeld S01E05
    'tt3230854:1:3'   # The Expanse S01E03
    'tt11280740:2:4'  # Severance S02E04
    'tt0411008:1:5'   # Lost S01E05
    'tt1475582:1:3'   # Sherlock S01E03
)
$options = @{
    Experiment = 'ProbeCap'
    PlaybackTimeoutMinutes = $PlaybackTimeoutMinutes
}
if ($Executable) { $options.Executable = $Executable }
if ($PlanOnly -and !$ResumePilot) {
    & $benchmark @options -CaseId $cases -PlanOnly
    return
}

if ($ResumePilot) {
    $directory = (Resolve-Path -LiteralPath $ResumePilot).Path
    $plan = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $directory 'benchmark.json') | ConvertFrom-Json
    if ($plan.experiment -ne 'ProbeCap' -or ($plan.cases.id -join ',') -ne ($cases -join ',')) {
        throw 'Wskaz katalog pierwszej serii pilota.'
    }
    if ((Get-FileHash -LiteralPath $plan.executable -Algorithm SHA256).Hash -ne $plan.executable_sha256) {
        throw 'Powtorki wymagaja dokladnie tego samego EXE co pierwsza seria pilota.'
    }
    $options.PlaybackTimeoutMinutes = $plan.playback_timeout_minutes
    $pilot = [pscustomobject]@{ Directory = $directory; Executable = $plan.executable }
} else {
    $pilot = & $benchmark @options -CaseId $cases -PassThru
    if (!$pilot.Completed -or $pilot.StopRequested) { return }
}
$auditPath = Join-Path $pilot.Directory 'audit.json'
$audit = if ($ResumePilot -or !(Test-Path -LiteralPath $auditPath -PathType Leaf)) {
    & $auditScript -RunDirectory $pilot.Directory -AsJson -Save | ConvertFrom-Json
} else {
    Get-Content -Raw -Encoding UTF8 -LiteralPath $auditPath | ConvertFrom-Json
}
if ($audit.CompletedPairs -ne $cases.Count) {
    throw 'Powtorki wymagaja zakonczonej pierwszej serii szesciu par.'
}
$options.Executable = $pilot.Executable
$summary = Join-Path $pilot.Directory 'pilot-powtorki.txt'
if (!$PlanOnly -and !(Test-Path -LiteralPath $summary -PathType Leaf)) {
    Set-Content -LiteralPath $summary -Encoding UTF8 -Value 'Powtorki z ta sama lista zrodel i odwrocona kolejnoscia.'
}
$previousLines = if (Test-Path -LiteralPath $summary -PathType Leaf) {
    Get-Content -LiteralPath $summary -Encoding UTF8
}
$pending = @(foreach ($id in $audit.ProbeComparison.RetestIds) {
    $initial = $audit.Pairs | Where-Object Id -eq $id | Select-Object -First 1
    $prefix = "$($initial.Title): $($initial.Outcome) -> "
    $previous = $previousLines | Where-Object { $_.StartsWith($prefix, [StringComparison]::Ordinal) } |
        Select-Object -Last 1
    if (!$previous -or $previous.StartsWith($prefix + 'excluded. ', [StringComparison]::Ordinal)) {
        [pscustomobject]@{ Initial = $initial; PreviouslyExcluded = [bool]$previous }
    }
})
foreach ($pendingCase in ($pending | Sort-Object PreviouslyExcluded)) {
    $initial = $pendingCase.Initial
    $id = $initial.Id
    # A one-case benchmark starts at index zero. Reverse it if the original
    # case started with cap-12.
    $reverse = ([array]::IndexOf($cases, $id) % 2 -eq 0) -xor [bool]$plan.reverse_order
    if ($PlanOnly) {
        & $benchmark @options -CaseId $id -ReplaySnapshotsFrom $pilot.Directory -ReverseOrder:$reverse -PlanOnly
        continue
    }
    $retry = & $benchmark @options -CaseId $id -ReplaySnapshotsFrom $pilot.Directory -ReverseOrder:$reverse -PassThru
    if (!$retry.Completed -or $retry.StopRequested) { break }
    $retryPath = Join-Path $retry.Directory 'audit.json'
    $retryAudit = if (Test-Path -LiteralPath $retryPath -PathType Leaf) {
        Get-Content -Raw -Encoding UTF8 -LiteralPath $retryPath | ConvertFrom-Json
    } else {
        & $auditScript -RunDirectory $retry.Directory -AsJson -Save | ConvertFrom-Json
    }
    $outcome = $retryAudit.Pairs[0].Outcome
    $line = "$($initial.Title): $($initial.Outcome) -> $outcome. $($retry.Directory)"
    Add-Content -LiteralPath $summary -Encoding UTF8 -Value $line
}
if ($PlanOnly) { return }
if (!$audit.ProbeComparison.RetestIds.Count) {
    Add-Content -LiteralPath $summary -Encoding UTF8 -Value 'Brak porownywalnych par z udanym startem tylko w jednym wariancie.'
}
Get-Content -LiteralPath $summary -Encoding UTF8 | Out-Host
Write-Host "Raport pilota: $(Join-Path $pilot.Directory 'wnioski.txt')"
Write-Host "Powtorki: $summary"
