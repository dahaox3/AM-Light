[CmdletBinding()]
param(
    [ValidateRange(1, 1000)][int]$Repeat = 1,
    [string]$TargetDir
)

$ErrorActionPreference = 'Stop'
$crate = Split-Path -Parent $PSScriptRoot
$root = Split-Path -Parent $crate
$src = Join-Path $root 'src'
$audio = Join-Path $src 'audio_v2'
if (!$TargetDir) {
    $TargetDir = Join-Path ([IO.Path]::GetTempPath()) ('am-light-audio-' + [guid]::NewGuid().ToString('N'))
}
$target = [IO.Path]::GetFullPath($TargetDir)
$cpp = Join-Path $target 'mock_tests'
[void][IO.Directory]::CreateDirectory($cpp)

function Invoke-AmLightOfflineAudioCommand {
    param([string]$Tool, [string[]]$Arguments = @())
    & $Tool @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Tool exited with $LASTEXITCODE" }
}

# An independent staticlib manifest and synthetic endpoints only. Keep objects
# out of the checkout, including cl.exe's implicit per-source .obj files.
Push-Location -LiteralPath $cpp
try {
    $cargoFlags = @('--manifest-path', (Join-Path $crate 'Cargo.toml'),
                    '--offline', '--locked', '--target-dir', $target)
    Invoke-AmLightOfflineAudioCommand 'cargo.exe' (@('test') + $cargoFlags)
    Invoke-AmLightOfflineAudioCommand 'cargo.exe' (@('test', '--release') + $cargoFlags)
    Invoke-AmLightOfflineAudioCommand 'cargo.exe' (@('build', '--release') + $cargoFlags)
    $flags = @('/nologo', '/std:c++20', '/EHsc', '/utf-8', '/MT', '/O2', '/W4', '/WX',
               '/wd4324', '/DUNICODE', '/D_UNICODE', '/DWIN32_LEAN_AND_MEAN', '/DNOMINMAX',
               '/D_WIN32_WINNT=0x0A00', '/DNTDDI_VERSION=0x0A000000',
               "/I$src", "/I$root/third_party/rigtorp-SPSCQueue/include")

    Invoke-AmLightOfflineAudioCommand 'cl.exe' ($flags + @("$PSScriptRoot/abi_smoke.cpp",
        '/link', "$target/release/aml_asio.lib", 'ole32.lib', 'user32.lib', 'kernel32.lib'))
    Invoke-AmLightOfflineAudioCommand "$cpp/abi_smoke.exe"

    Invoke-AmLightOfflineAudioCommand 'cl.exe' ($flags + @("$PSScriptRoot/playback_sink.cpp",
        "$audio/AudioCoreCoordinator.cpp", "$audio/ResampledPcmSource.cpp",
        "$audio/AudioCoreRuntime.cpp", '/link', 'ole32.lib'))
    for ($i = 0; $i -lt $Repeat; ++$i) {
        Invoke-AmLightOfflineAudioCommand "$cpp/playback_sink.exe"
    }

    Invoke-AmLightOfflineAudioCommand 'cl.exe' ($flags + @("$PSScriptRoot/wasapi_pause.cpp",
        '/link', 'ole32.lib', 'avrt.lib', 'uuid.lib', 'ksuser.lib'))
    Invoke-AmLightOfflineAudioCommand "$cpp/wasapi_pause.exe"
    Write-Output "Offline audio tests passed. Runtime and queue runs = $Repeat. Artifacts in $target"
} finally {
    Pop-Location
}
