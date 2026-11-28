# ACCELATRON: start the game. Run  .\scripts\accelatron-setup.ps1  once before this.
#
#   .\scripts\accelatron-play.ps1
#
# It checks that the preload is up to date (a few seconds when it is; it does what is missing when it is not),
# then starts the game through the Intel launcher with the ACCELATRON settings:
#   - the title's mesh draws run as compute twins drawn by a vertex shader (the driver's own mesh pipeline
#     stops this GPU; the twins did not in 4 of 4 runs of 140 to 300 s in the world)
#   - the low preset: no ray tracing, XeSS frame generation on Low (2x), the indirect-light stand-in ON (1.0, with the
#     air capped and an estimate for reflections: without rays the title's own light is black or white, docs\intel-arc.md,
#     2026-11-28). Put the title's own settings on the low preset too with  .\scripts\low-settings.ps1
#   - the Balanced memory profile (-Profile Lean|Balanced|Fast)
# The log and a memory timeline go to logs\. Close the game window to end the run.
#
#   -Exe <path>      the game (default: the one setup.ps1 remembered)
#   -Profile         Lean (least RAM, slowest), Balanced (default), Fast (most RAM)
#   -Ambient <x>     the light stand-in's share of its estimate: 1.0 (default), 0.8, 1.4; 'off' is the title's own light
#   -NoTwin          do not draw the meshes at all (the old, stable-but-empty mode)
#   -NoXess          the title's own upscaler even if setup was given -XessDir (Intel XeSS)
#   -RayTracing <l>  the console's ray tracing: off (default: its passes never run and the structure builder is off), or
#                    low (the builder one frame in 4), medium (1 in 2), high (every frame), all with the passes every frame.
#                    The builder rests anyway while free RAM is under 1.5 GB; with it on the light stand-in is off.
#   -FrameGen <f>    XeSS frame generation (needs -XessDir at setup): 2x (default, Low: 1 interpolated frame), 3x (2),
#                    max or 4x (3), off
#   -NoPreload       do not check the preload
#   -Capture         also save frames of the run as PNG files in logs\frames-<time>\
#   -MinFreeGB <n>   free RAM under which the game is not started (default 16)
#   -More @{ VICTORY_PANEL = '1' }   any other VICTORY_* setting
#
# If the title sits on "ACCOUNT PICKER / PLAYER" press Enter (the keyboard is the pad: Enter = A, Esc = Menu,
# arrows = D-pad, WASD = left stick, IJKL = right stick). It takes 1 to 4 minutes to reach the world.
param(
    [string]$Exe,
    [ValidateSet('Lean', 'Balanced', 'Fast')][string]$Profile = 'Balanced',
    [string]$Ambient = '1.0',
    [switch]$NoTwin,
    [switch]$NoXess,
    [ValidateSet('off', 'low', 'medium', 'high')][string]$RayTracing = 'off',
    [ValidateSet('off', '2x', '3x', '4x', 'max')][string]$FrameGen = '2x',
    [switch]$NoPreload,
    [switch]$Capture,
    [double]$MinFreeGB = 16,
    [string]$Build,
    [hashtable]$More = @{}
)

$cfgPath = Join-Path $env:LOCALAPPDATA 'victory\accelatron.json'
$cfg = $null
if (Test-Path $cfgPath) { try { $cfg = Get-Content $cfgPath -Raw | ConvertFrom-Json } catch { $cfg = $null } }
if (-not $Exe) { if ($cfg -and $cfg.exe) { $Exe = $cfg.exe } }
if (-not $Exe) { Write-Host 'No game known yet. Run  .\scripts\accelatron-setup.ps1 -Exe <path of game_scarlett_master.exe>  first, or pass -Exe.'; exit 1 }
if (-not (Test-Path $Exe)) { Write-Host "No game at $Exe. Pass -Exe or run the setup again."; exit 1 }
if (-not $Build) { $Build = if ($cfg -and $cfg.build) { $cfg.build } else { 'diag' } }
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not (Test-Path (Join-Path $repo "target\$Build\victory.exe"))) {
    Write-Host "victory.exe ($Build) is not built. Run  .\scripts\accelatron-setup.ps1  first."
    exit 1
}

if (-not $NoPreload) {
    $global:LASTEXITCODE = $null   # (the preload script sets it only when it fails)
    & (Join-Path $PSScriptRoot 'preload-intel.ps1') -Exe $Exe -Build $Build | Out-Host
    if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { Write-Host 'The preload did not finish; starting anyway (the game does the rest itself).' -ForegroundColor Yellow }
}

$settings = @{}
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
if ($NoTwin) { $settings['VICTORY_MESH_TWIN'] = '0' }
$launcher = @{}
if ($RayTracing -eq 'off') {
    # (the launcher's default: VICTORY_RT_TRACE=0 and VICTORY_BVH_BUILDER=0)
    if (-not $settings.ContainsKey('VICTORY_BVH_BUILDER')) { $settings['VICTORY_BVH_BUILDER'] = '0' }
} else {
    # The title's passes run every frame, and the builder at the level asked for (they are the ones that read its structures).
    $launcher['RtTrace'] = 'every'
    if (-not $settings.ContainsKey('VICTORY_RT_LEVEL')) { $settings['VICTORY_RT_LEVEL'] = $RayTracing }
}
# (-More wins, as in the launcher.)
$frames = switch ($FrameGen) { 'off' { $null } '2x' { '1' } { $_ -in 'max', '4x' } { '3' } default { '2' } }
if ($FrameGen -eq 'off') { if (-not $settings.ContainsKey('VICTORY_FRAMEGEN')) { $settings['VICTORY_FRAMEGEN'] = '0' } }
elseif (-not $settings.ContainsKey('VICTORY_FRAMEGEN_FRAMES')) { $settings['VICTORY_FRAMEGEN_FRAMES'] = $frames }
if ($cfg -and $cfg.xess -and -not $NoXess -and -not $settings.ContainsKey('VICTORY_XESS_DIR')) {
    if (Test-Path (Join-Path $cfg.xess 'libxess.dll')) { $settings['VICTORY_XESS_DIR'] = $cfg.xess } else { Write-Host "XeSS folder $($cfg.xess) is gone; using the title's own upscaler." -ForegroundColor Yellow }
}
$arguments = @{ Exe = $Exe; Build = $Build; Profile = $Profile; MinFreeGB = $MinFreeGB; More = $settings; Ambient = $Ambient }
foreach ($k in $launcher.Keys) { $arguments[$k] = $launcher[$k] }
if ($Capture) { $arguments['Capture'] = $true }
Write-Host ''
Write-Host "Starting the game ($Profile profile, ray tracing $RayTracing, frame generation $FrameGen, lighting stand-in $(if ($settings.ContainsKey('VICTORY_AMBIENT')) { $settings['VICTORY_AMBIENT'] } elseif ($Ambient -and $Ambient -ne 'off') { "$Ambient$(if ($RayTracing -ne 'off') { ' (only in frames the builder does not run)' })" } else { 'off' }), meshes $(if ($NoTwin) { 'skipped' } else { 'as compute twins' }))." -ForegroundColor Green
Write-Host 'If it waits on "ACCOUNT PICKER / PLAYER", press Enter.'
& (Join-Path $PSScriptRoot 'play-intel-lowmem.ps1') @arguments
