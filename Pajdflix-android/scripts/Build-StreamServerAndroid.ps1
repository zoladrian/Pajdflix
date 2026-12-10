[CmdletBinding()]
param(
    [string]$SdkPath = "$env:LOCALAPPDATA/Android/Sdk",
    [string]$LlvmBin = "$env:ProgramFiles/LLVM/bin",
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$server = (Resolve-Path (Join-Path $project '../stream-server')).Path
$ndk = (Resolve-Path (Join-Path $SdkPath 'ndk/27.2.12479018')).Path
$toolchain = Join-Path $ndk 'toolchains/llvm/prebuilt/windows-x86_64'
$sysroot = Join-Path $toolchain 'sysroot'
$libraries = Join-Path $sysroot 'usr/lib/aarch64-linux-android'
$api = Join-Path $libraries '26'
$unwind = Join-Path $toolchain 'lib/clang/18/lib/linux/aarch64'
$hostLibraries = (& rustc --print target-libdir).Trim()
if ($LASTEXITCODE -ne 0 -or !$hostLibraries) { throw 'Nie znaleziono narzedzi Rust' }
$linker = Join-Path (Split-Path -Parent $hostLibraries) 'bin/rust-lld.exe'
$llvm = $LlvmBin.Replace('\', '/')
$clang = "$llvm/clang.exe"
$cxx = "$llvm/clang++.exe"
$archiver = "$llvm/llvm-ar.exe"
$begin = Join-Path $api 'crtbegin_so.o'
$end = Join-Path $api 'crtend_so.o'
foreach ($tool in @($linker, $clang, $cxx, $archiver, $begin, $end)) {
    if (!(Test-Path -LiteralPath $tool -PathType Leaf)) { throw "Brak wymaganego pliku: $tool" }
}

$androidFlags = "--target=aarch64-linux-android26 --sysroot=$sysroot"
$buildEnvironment = @{
    ANDROID_NDK_HOME = $ndk
    CC_aarch64_linux_android = $clang
    CXX_aarch64_linux_android = $cxx
    AR_aarch64_linux_android = $archiver
    LIBCLANG_PATH = $llvm
    CFLAGS_aarch64_linux_android = $androidFlags
    CXXFLAGS_aarch64_linux_android = $androidFlags
    CARGO_TARGET_DIR = Join-Path $server 'target'
    CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = $linker
    CARGO_ENCODED_RUSTFLAGS = @(
        '-C','linker-flavor=ld.lld','-L',"native=$api",'-L',"native=$libraries",
        '-L',"native=$unwind",'-C',"link-arg=$begin",'-C',"link-arg=$end",
        '-C','link-arg=-z','-C','link-arg=max-page-size=16384'
    ) -join [char]31
    CARGO_PROFILE_RELEASE_LTO = 'thin'
}
$priorEnvironment = @{}
Push-Location -LiteralPath $server
try {
    foreach ($name in $buildEnvironment.Keys) {
        $priorEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, $buildEnvironment[$name], 'Process')
    }
    $buildArgs = @('build','--locked','-p','server','--lib','--release','--target','aarch64-linux-android','--jobs','3')
    if ($Offline) { $buildArgs += '--offline' }
    & cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "Kompilacja serwera Androida zakonczyla sie kodem $LASTEXITCODE" }
    $library = Join-Path $server 'target/aarch64-linux-android/release/libstream_server.so'
    $bytes = [IO.File]::ReadAllBytes($library)
    if ($bytes.Length -lt 64 -or [BitConverter]::ToUInt32($bytes, 0) -ne 0x464c457f -or
        $bytes[4] -ne 2 -or $bytes[5] -ne 1 -or [BitConverter]::ToUInt16($bytes, 18) -ne 183) {
        throw 'Biblioteka nie jest plikiem ELF dla ARM64'
    }
    # The release build is stripped, so exported JNI names are retained in .dynstr.
    $symbols = [Text.Encoding]::ASCII.GetString($bytes)
    foreach ($method in @('startSourcePreviewNative', 'takeSourcePreviewNative', 'cancelSourcePreviewNative', 'startupRangeFlagsNative', 'startupRangeDiagnosticsNative', 'recentStorageFailureNative')) {
        if (!$symbols.Contains("Java_com_stremio_mobile_server_JniStreamingServerController_$method" + [char]0)) {
            throw "Brak metody JNI: $method"
        }
    }
    $jniDirectory = Join-Path $project 'app/src/main/jniLibs/arm64-v8a'
    [IO.Directory]::CreateDirectory($jniDirectory) | Out-Null
    $destination = Join-Path $jniDirectory 'libstream_server.so'
    Copy-Item -LiteralPath $library -Destination $destination -Force
    Copy-Item -LiteralPath (Join-Path $libraries 'libc++_shared.so') -Destination $jniDirectory -Force
    Write-Output $destination
} finally {
    foreach ($name in $priorEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($name, $priorEnvironment[$name], 'Process')
    }
    Pop-Location
}
