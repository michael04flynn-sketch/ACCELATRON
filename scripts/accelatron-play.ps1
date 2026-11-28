# ACCELATRON: start the game. Run  .\scripts\accelatron-setup.ps1  once before this.
#
#   .\scripts\accelatron-play.ps1
#
# It checks that the preload is up to date (a few seconds when it is; it does what is missing when it is not),
# then starts the game through the Intel launcher with the ACCELATRON settings:
#   - the title's mesh draws run as compute twins drawn by a vertex shader (the driver's own mesh pipeline
#     stops this GPU; the twins did not in 4 of 4 runs of 140 to 300 s in the world)
#   - the indirect-light stand-in is OFF by default (-Ambient 1 turns it on): in the shots compared it showed no clear gain
#   - the Balanced memory profile (-Profile Lean|Balanced|Fast)
# The log and a memory timeline go to logs\. Close the game window to end the run.
#
#   -Exe <path>      the game (default: the one setup.ps1 remembered)
#   -Profile         Lean (least RAM, slowest), Balanced (default), Fast (most RAM)
#   -Ambient <x>     the light stand-in's share of its estimate: 1, 0.8; 'off' (default) is the title's own light
#   -NoTwin          do not draw the meshes at all (the old, stable-but-empty mode)
#   -NoXess          the title's own upscaler even if setup was given -XessDir (Intel XeSS)
#   -RayTracing <l>  the console's ray-tracing structure builder: low (default: one frame in 4), medium (1 in 2), high
#                    (every frame), off. It rests anyway while free RAM is under 1.5 GB.
#   -FrameGen <f>    XeSS frame generation (needs -XessDir at setup): 3x (default: 2 interpolated frames), max or 4x (3 interpolated
#                    frames), 2x (1), off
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
    [string]$Ambient = 'off',
    [switch]$NoTwin,
    [switch]$NoXess,
    [string]$RayTracing = 'low',
    [string]$FrameGen = '3x',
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
    & (Join-Path $PSScriptRoot 'preload-intel.ps1') -Exe $Exe -Build $Build | Out-Host
    if ($LASTEXITCODE -ne 0) { Write-Host 'The preload did not finish; starting anyway (the game does the rest itself).' -ForegroundColor Yellow }
}

$settings = @{}
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
if ($NoTwin) { $settings['VICTORY_MESH_TWIN'] = '0' }
if ($RayTracing -eq 'off') { $settings['VICTORY_BVH_BUILDER'] = '0' } elseif (-not $settings.ContainsKey('VICTORY_RT_LEVEL')) { $settings['VICTORY_RT_LEVEL'] = $RayTracing }
switch ($FrameGen) {
    'off' { $settings['VICTORY_FRAMEGEN'] = '0' }
    '2x'  { $settings['VICTORY_FRAMEGEN_FRAMES'] = '1' }
    { $_ -in 'max', '4x' } { $settings['VICTORY_FRAMEGEN_FRAMES'] = '3' }
    default { $settings['VICTORY_FRAMEGEN_FRAMES'] = '2' }
}
if ($cfg -and $cfg.xess -and -not $NoXess -and -not $settings.ContainsKey('VICTORY_XESS_DIR')) {
    if (Test-Path (Join-Path $cfg.xess 'libxess.dll')) { $settings['VICTORY_XESS_DIR'] = $cfg.xess } else { Write-Host "XeSS folder $($cfg.xess) is gone; using the title's own upscaler." -ForegroundColor Yellow }
}
if ($Ambient -and $Ambient -ne 'off' -and -not $settings.ContainsKey('VICTORY_AMBIENT')) { $settings['VICTORY_AMBIENT'] = $Ambient }

$arguments = @{ Exe = $Exe; Build = $Build; Profile = $Profile; MinFreeGB = $MinFreeGB; More = $settings }
if ($Capture) { $arguments['Capture'] = $true }
Write-Host ''
Write-Host "Starting the game ($Profile profile, lighting stand-in $(if ($settings.ContainsKey('VICTORY_AMBIENT')) { $settings['VICTORY_AMBIENT'] } else { 'off' }), meshes $(if ($NoTwin) { 'skipped' } else { 'as compute twins' }))." -ForegroundColor Green
Write-Host 'If it waits on "ACCOUNT PICKER / PLAYER", press Enter.'
& (Join-Path $PSScriptRoot 'play-intel-lowmem.ps1') @arguments
