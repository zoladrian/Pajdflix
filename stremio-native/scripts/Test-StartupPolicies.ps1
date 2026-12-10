<# Runs dependency-free policy tests. Does not build the Windows application.
   Temporary copies omit serde derives and replace diagnostic I/O with a no-op;
   all ranking, progress and timing code and their tests remain from source.
   This does not type-check Slint, the application or its integration code. #>
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$work = Join-Path $repo ('artifacts\startup-policy-tests\' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $work -Force | Out-Null
$utf8 = [Text.UTF8Encoding]::new($false)
function Write-TestSource([string]$Name, [string]$Text) {
    [IO.File]::WriteAllText((Join-Path $work $Name), $Text, $utf8)
}
function Without-Serialization([string]$Text) {
    $Text = $Text -replace '(?m)^use serde::[^\r\n]+\r?\n', ''
    $Text = $Text -replace '(?m)^\s*#\[serde\([^\r\n]*\)\]\r?\n', ''
    $Text = $Text -replace '(?m)^#\[derive\(Deserialize\)\]\r?\n', ''
    $Text = $Text -replace 'Deserialize,\s*', '' -replace ',\s*Serialize', ''
    return $Text
}
Copy-Item -LiteralPath (Join-Path $repo 'app\src\addon_policy.rs') -Destination (Join-Path $work 'addon_policy.rs')
Copy-Item -LiteralPath (Join-Path $repo 'stream-ranking\src\polish_versions.rs') -Destination (Join-Path $work 'polish_versions.rs')
Copy-Item -LiteralPath (Join-Path $repo 'stream-ranking\src\torrent_selection.rs') -Destination (Join-Path $work 'torrent_selection.rs')
Copy-Item -LiteralPath (Join-Path $repo 'stream-ranking\src\episodes.rs') -Destination (Join-Path $work 'episodes.rs')
Copy-Item -LiteralPath (Join-Path $repo 'stream-ranking\src\startup.rs') -Destination (Join-Path $work 'startup.rs')
Copy-Item -LiteralPath (Join-Path $repo 'stream-ranking\src\subtitle_promotions.rs') -Destination (Join-Path $work 'subtitle_promotions.rs')
Write-TestSource 'subtitle_repair.rs' (Without-Serialization ([IO.File]::ReadAllText((Join-Path $repo 'stream-ranking\src\subtitle_repair.rs'))))
Write-TestSource 'ranking.rs' (Without-Serialization ([IO.File]::ReadAllText((Join-Path $repo 'stream-ranking\src\lib.rs'))))
Write-TestSource 'progress.rs' (Without-Serialization ([IO.File]::ReadAllText((Join-Path $repo 'app\src\startup_progress.rs'))))
$diagnostics = [IO.File]::ReadAllText((Join-Path $repo 'app\src\startup_diagnostics.rs'))
$diagnostics = $diagnostics.Substring($diagnostics.IndexOf('#[cfg(test)]'))
$diagnostics = Without-Serialization $diagnostics
$diagnostics = [regex]::Replace($diagnostics, '(?s)    pub fn event\(&self, name: &str, fields: Value\).*?(?=    pub fn observe)', '    pub fn event(&self, _name: &str, _fields: ()) {}' + "`n`n")
$diagnostics = $diagnostics.Replace('uuid::Uuid::new_v4().to_string()', '"test-session".to_owned()')
Write-TestSource 'diagnostics.rs' ("use std::time::Instant;`nmacro_rules! json { (`$(`$tokens:tt)*) => { () }; }`n" + $diagnostics)
$sysroot = (& rustc --print sysroot).Trim()
$linker = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-msvc\bin\rust-lld.exe'
$shared = "extern crate self as stream_ranking;`nmod startup;`n"
foreach ($suite in @('progress', 'diagnostics')) {
    $source = Join-Path $work "$suite.rs"
    Write-TestSource "$suite.rs" ($shared + [IO.File]::ReadAllText($source))
}
foreach ($suite in @('addon_policy', 'ranking', 'progress', 'diagnostics')) {
    $source = Join-Path $work "$suite.rs"
    $exe = Join-Path $work "$suite.exe"
    & rustc --edition=2024 --test $source -C "linker=$linker" -o $exe
    if ($LASTEXITCODE -ne 0) { throw "Failed to compile isolated $suite tests." }
    & $exe --quiet
    if ($LASTEXITCODE -ne 0) { throw "Failed $suite tests." }
}
Write-Output "Policy tests passed. Temporary test sources and executables: $work"
