# Builds the Feedback Bridge plugins and lays them out as plugin bundles in target\bundled:
#   Feedback Bridge.vst3\Contents\x86_64-win\Feedback Bridge.vst3   (VST3, for Live)
#   Feedback Bridge.clap                                            (CLAP, for Bitwig, Reaper...)
# One library holds both plugins (Feedback Bridge and Feedback Bridge MIDI).
#
#   .\plugin\bundle.ps1             release build
#   .\plugin\bundle.ps1 -Dev        debug build (aborts if the audio thread allocates)
#   .\plugin\bundle.ps1 -Install    also copies them into the system plugin folders
#                                   (C:\Program Files\Common Files\VST3 and \CLAP; run as admin)
param([switch]$Dev, [switch]$Install)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if ($Dev) {
        cargo build -p feedback-plugin
        $dll = 'target\debug\feedback_bridge_plugin.dll'
    } else {
        cargo build -p feedback-plugin --release
        $dll = 'target\release\feedback_bridge_plugin.dll'
    }
    if ($LASTEXITCODE -ne 0) { throw 'build failed' }
    $out = 'target\bundled'
    $vst = Join-Path $out 'Feedback Bridge.vst3\Contents\x86_64-win'
    New-Item -ItemType Directory -Force $vst | Out-Null
    Copy-Item $dll (Join-Path $vst 'Feedback Bridge.vst3') -Force
    Copy-Item $dll (Join-Path $out 'Feedback Bridge.clap') -Force
    Write-Host "Bundled into $root\$out"
    if ($Install) {
        $vstDir = Join-Path $env:CommonProgramFiles 'VST3'
        $clapDir = Join-Path $env:CommonProgramFiles 'CLAP'
        New-Item -ItemType Directory -Force $vstDir, $clapDir | Out-Null
        Copy-Item (Join-Path $out 'Feedback Bridge.vst3') $vstDir -Recurse -Force
        Copy-Item (Join-Path $out 'Feedback Bridge.clap') $clapDir -Force
        Write-Host "Installed into $vstDir and $clapDir"
    }
} finally {
    Pop-Location
}
