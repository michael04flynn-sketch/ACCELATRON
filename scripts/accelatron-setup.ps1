# ACCELATRON setup: run this ONCE (and again after a git pull, a driver update or a new game version).
# It builds victory.exe, then preloads and warms everything the game would otherwise do in its first minutes
# (shaders translated, pipelines compiled by the driver, the compute twins of the mesh programs and the
# lighting passes among them, the game's small archives read), and remembers where your game is.
# Afterwards start the game with  .\scripts\accelatron-play.ps1
#
#   .\scripts\accelatron-setup.ps1 -Exe 'C:\path\to\game_scarlett_master.exe'
#
#   -Build diag|release   diag (default) is the build every measurement here was made with; release is smaller
#   -Jobs <n>             pipeline compiler processes at once (default 6; each uses 1 to 2 GB)
#   -SkipBuild            do not run cargo (victory.exe is already built)
#   -SkipPreload          build only
#   -Force                redo the preload even if it says it is up to date
#   -XessDir <folder>     the bin folder of Intel's XeSS SDK (libxess.dll): the game's upscaler becomes Intel XeSS.
#                         Download XeSS_SDK_*.zip yourself from https://github.com/intel/xess/releases and extract it;
#                         the DLL must carry Intel's valid signature (checked here). Nothing of it is in this repository.
#
# Needs: Windows 11, the Rust toolchain from https://rustup.rs (the pinned version installs itself on the first
# cargo call) with the "Desktop development with C++" Build Tools (MSVC linker), Git, and your own copy of the
# game. About 5 GB of disk for the build, 10 minutes for the first build and 5 for the first preload.
# This repository contains no game files, code or assets.
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [int]$Jobs = 6,
    [switch]$SkipBuild,
    [switch]$SkipPreload,
    [switch]$Force,
    [string]$XessDir
)

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
function Step([string]$text) { Write-Host ''; Write-Host "== $text" -ForegroundColor Cyan }
function Fail([string]$text) { Write-Host "STOP: $text" -ForegroundColor Red; exit 1 }

Step '1/4  checking what is needed'
if (-not (Test-Path $Exe)) { Fail "No game at $Exe. Pass the path of game_scarlett_master.exe with -Exe." }
$Exe = (Resolve-Path $Exe).Path
$gameDir = Split-Path $Exe -Parent
if (-not (Test-Path (Join-Path $gameDir 'shaders.rpf'))) { Fail "shaders.rpf is not beside the game ($gameDir): the shaders are read from it." }
Write-Host "game      $Exe"
$os = Get-CimInstance Win32_OperatingSystem
Write-Host ("RAM       {0:N1} GB free of {1:N1} GB" -f ($os.FreePhysicalMemory / 1MB), ($os.TotalVisibleMemorySize / 1MB))
$gpu = (Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name) (driver $($_.DriverVersion))" }) -join '; '
Write-Host "GPU       $gpu"
if ($gpu -notmatch 'Intel') { Write-Host 'Note: ACCELATRON is tuned for Intel Arc GPUs that share the PC''s memory; other GPUs run, but the defaults here are not tuned for them.' -ForegroundColor Yellow }
if (-not $SkipBuild) {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Fail 'cargo is not installed. Install Rust from https://rustup.rs (choose the default MSVC toolchain), open a NEW PowerShell and run this again.'
    }
    Write-Host ('cargo     ' + (& cargo --version))
}

Step '2/4  building victory.exe'
$victory = Join-Path $repo "target\$Build\victory.exe"
if ($SkipBuild) {
    if (-not (Test-Path $victory)) { Fail "-SkipBuild, but $victory does not exist." }
    Write-Host "skipped; using $victory"
} else {
    Push-Location $repo
    try {
        if ($Build -eq 'diag') { & cargo build --profile diag -p victory --features diagnostics --locked }
        else { & cargo build --release -p victory --locked }
        if ($LASTEXITCODE -ne 0) { Fail 'the build failed (the messages above say why). If it is the linker, install the Visual Studio Build Tools with "Desktop development with C++".' }
    } finally { Pop-Location }
    if (-not (Test-Path $victory)) { Fail "the build ended but $victory is not there." }
    Write-Host ("built     {0} ({1:N0} MB)" -f $victory, ((Get-Item $victory).Length / 1MB))
}

Step '3/4  preloading and warming: shaders, pipelines (meshes, lighting), archives'
if ($SkipPreload) { Write-Host 'skipped (-SkipPreload)' }
else {
    $arguments = @{ Exe = $Exe; Build = $Build; Jobs = $Jobs }
    if ($Force) { $arguments['Force'] = $true }
    $global:LASTEXITCODE = $null   # (the preload script sets it only when it fails)
    & (Join-Path $PSScriptRoot 'preload-intel.ps1') @arguments
    if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { Write-Host 'The preload did not finish (see above). The game still runs; it will do the rest itself, slower. Run this again to go on.' -ForegroundColor Yellow }
}

$xess = $null
if ($XessDir) {
    $dll = Join-Path $XessDir 'libxess.dll'
    if (-not (Test-Path $dll)) { Fail "No libxess.dll in $XessDir (pass the SDK's bin folder)." }
    $sig = Get-AuthenticodeSignature $dll
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'Intel') { Fail "libxess.dll is not validly signed by Intel ($($sig.Status)); not using it." }
    $xess = (Resolve-Path $XessDir).Path
    Write-Host "XeSS      $xess (signed by Intel)"
}

Step '4/4  remembering the game'
$cfgDir = Join-Path $env:LOCALAPPDATA 'victory'
New-Item -ItemType Directory -Force -Path $cfgDir | Out-Null
[ordered]@{ exe = $Exe; build = $Build; xess = $xess; setup = (Get-Date -Format o) } | ConvertTo-Json | Set-Content -Path (Join-Path $cfgDir 'accelatron.json') -Encoding UTF8
Write-Host "saved to $cfgDir\accelatron.json"

Write-Host ''
Write-Host 'Setup done. Start the game with:' -ForegroundColor Green
Write-Host '    .\scripts\accelatron-play.ps1' -ForegroundColor Green
Write-Host 'Close big programs (browsers) first: on this kind of GPU the game''s memory is the PC''s free RAM, and the more of it there is, the sooner textures show.'
