param(
    [string]$CursorProject = 'C:\Users\Gigabyte\source\repos\Pajdflix-android'
)
$ErrorActionPreference = 'Stop'
$nativeRoot = Split-Path $PSScriptRoot -Parent
$staged = Join-Path $nativeRoot 'mobile-android'
$destination = (Resolve-Path -LiteralPath $CursorProject).Path
if ($destination -ne 'C:\Users\Gigabyte\source\repos\Pajdflix-android') {
    throw 'Unexpected destination. This merge only supports the existing Cursor Android project.'
}
$baseline = Get-Content -Raw -Encoding UTF8 (Join-Path $PSScriptRoot 'android-cursor-merge-base.json') | ConvertFrom-Json
foreach ($entry in $baseline.PSObject.Properties) {
    if ((Get-FileHash -LiteralPath (Join-Path $destination $entry.Name)).Hash -ne $entry.Value) {
        throw "Cursor changed $($entry.Name) since the comparison. Compare again before merging. No files were modified."
    }
}
$backup = Join-Path $nativeRoot ('artifacts\android-merge-backup-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$relativeFiles = @(
    'app\src\main\java\com\pajdflix\phone\MainActivity.kt',
    'app\src\main\java\com\pajdflix\phone\Cinemeta.kt',
    'app\src\main\java\com\pajdflix\phone\Sources.kt',
    'app\src\main\jniLibs\arm64-v8a\libc++_shared.so'
)
# Preserve Cursor's player, build configuration, resources and native engine.
$metadata = Join-Path $destination 'app\build.gradle.kts'
$buildText = [IO.File]::ReadAllText($metadata)
$versionMatch = [regex]::Match($buildText, 'versionCode\s*=\s*(\d+)')
if (-not $versionMatch.Success) { throw 'Cannot find Android versionCode.' }
$nextCode = [Math]::Max(2, ([int]$versionMatch.Groups[1].Value + 1))
$updatedBuild = [regex]::Replace($buildText, 'versionCode\s*=\s*\d+', "versionCode = $nextCode")
$updatedBuild = [regex]::Replace($updatedBuild, 'versionName\s*=\s*"[^"]+"', 'versionName = "1.0.1-mvp"')
foreach ($relative in $relativeFiles) {
    if (-not (Test-Path -LiteralPath (Join-Path $staged $relative))) { throw "Missing merge input: $relative" }
}
New-Item -ItemType Directory -Path $backup | Out-Null
foreach ($relative in @($relativeFiles) + @('app\build.gradle.kts', 'AGENTS.md')) {
    $existing = Join-Path $destination $relative
    if (Test-Path -LiteralPath $existing) {
        $saved = Join-Path $backup $relative
        New-Item -ItemType Directory -Force (Split-Path $saved -Parent) | Out-Null
        Copy-Item -LiteralPath $existing -Destination $saved
    }
}
foreach ($relative in $relativeFiles) {
    $output = Join-Path $destination $relative
    New-Item -ItemType Directory -Force (Split-Path $output -Parent) | Out-Null
    Copy-Item -LiteralPath (Join-Path $staged $relative) -Destination $output -Force
    if ((Get-FileHash -LiteralPath $output).Hash -ne (Get-FileHash -LiteralPath (Join-Path $staged $relative)).Hash) {
        throw "Merge verification failed: $relative"
    }
}
[IO.File]::WriteAllText($metadata, $updatedBuild, [Text.UTF8Encoding]::new($false))
$instructions = @'
# Pajdflix Android — wspólny projekt Cursor i Codex

Jedyny aktywny projekt Androida: C:\Users\Gigabyte\source\repos\Pajdflix-android.
Wersja Cursora stanowi bazę. Katalog Pajdflix\stremio-native\mobile-android to historyczna kopia i materiały do scalenia, nie drugi aktywny projekt.
Nie buduj ani nie instaluj APK z historycznej kopii. Wszystkie następne zmiany Androida wykonuj tutaj.
Zachowuj wygląd, odtwarzacz i konfigurację kompilacji istniejącej aplikacji Cursora.
Zmiany scalone z Codexa: wybór jakości i polskiej wersji, preferencja lektora, karta filmu z metadanymi, przełącznik dziecięcy, przekazywanie trackerów.
Przed instalacją sprawdź wersję APK i pakiet com.pajdflix.phone. Aktualizacja powinna zachować dane użytkownika (adb install -r).
Silnik ARM64 wymaga libstream_server.so oraz libc++_shared.so.
'@
$instructionsFile = Join-Path $destination 'AGENTS.md'
if (Test-Path -LiteralPath $instructionsFile) {
    [IO.File]::AppendAllText($instructionsFile, "`r`n" + $instructions, [Text.UTF8Encoding]::new($false))
} else {
    [IO.File]::WriteAllText($instructionsFile, $instructions, [Text.UTF8Encoding]::new($false))
}
Write-Output "Merged into Cursor project: $destination"
Write-Output "Backup: $backup"
Write-Output "Android version: 1.0.1-mvp ($nextCode)"
