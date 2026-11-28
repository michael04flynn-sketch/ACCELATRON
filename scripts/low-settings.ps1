# Puts the title's own graphics settings (settings.xml in its storage) on the low preset the Intel profile is made for:
# ray-traced shadows off, particle shadows off, motion blur off, screen-space water reflections off, and the texture mip
# bias the title adds for an upscaler set to what 1280x720 -> 1920x1080 needs (log2(1280/1920) = -0.585; the file had
# -1.5, which asks for sharper levels than the upscaled picture can show and so for more texture memory).
# The other low-preset values are checked and, if the title wrote something else, set too. Everything else in the file
# stays as it is.
#   scripts\low-settings.ps1            apply (the first time, settings.xml is copied to settings.xml.before-low)
#   scripts\low-settings.ps1 -Show      print what each value is now, change nothing
#   scripts\low-settings.ps1 -Restore   put the copy back
# Run it with the game closed: the title writes the file itself when it leaves a menu.
param(
    [switch]$Show,
    [switch]$Restore,
    # The folder of the title's storage; by default the one under %LOCALAPPDATA%\victory\data that has a settings.xml.
    [string]$Settings
)

$wanted = [ordered]@{
    # ray tracing
    rtDynamicShadows                  = 'false'
    rtLODLightShadows                 = 'false'
    # lighting
    shadowParticleShadows             = 'false'
    shadowAlphaTintedShadows          = 'false'
    shadowLongShadows                 = 'false'
    directionalScreenSpaceShadowQuality = '0.000000'
    worldHeightShadowQuality          = '0.000000'
    waterReflectionSSR                = 'false'
    motionBlur                        = 'false'
    treeTessellationEnabled           = 'false'
    # textures
    anisotropicFiltering              = '0'
    manualMipBias                     = '-0.600000'
    # the preset itself
    graphicsQualityPreset             = '0.000000'
}

if (-not $Settings) {
    $dataRoot = Join-Path $env:LOCALAPPDATA 'victory\data'
    $found = Get-ChildItem $dataRoot -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName 'storage\settings\settings.xml' } | Where-Object { Test-Path $_ }
    if (-not $found) { Write-Host "No settings.xml under $dataRoot (run the game once first)."; exit 1 }
    $Settings = @($found)[0]
}
if (-not (Test-Path $Settings)) { Write-Host "No ${Settings}."; exit 1 }
$copy = "$Settings.before-low"

if ($Restore) {
    if (-not (Test-Path $copy)) { Write-Host "No ${copy}: nothing to put back."; exit 1 }
    Copy-Item $copy $Settings -Force
    Write-Host "Restored ${Settings} from ${copy}."
    exit 0
}

$text = [System.IO.File]::ReadAllText($Settings)
$changes = @()
foreach ($key in $wanted.Keys) {
    $pattern = '(<' + [regex]::Escape($key) + '\s+value=")([^"]*)(")'
    $m = [regex]::Match($text, $pattern)
    if (-not $m.Success) { Write-Host ("  {0,-36} not in the file" -f $key); continue }
    $now = $m.Groups[2].Value
    $want = $wanted[$key]
    if ($now -eq $want) { Write-Host ("  {0,-36} {1} (already)" -f $key, $now); continue }
    Write-Host ("  {0,-36} {1} -> {2}" -f $key, $now, $want)
    $changes += $key
    if (-not $Show) { $g = $m.Groups[2]; $text = $text.Substring(0, $g.Index) + $want + $text.Substring($g.Index + $g.Length) }
}
if ($Show) { exit 0 }
if ($changes.Count -eq 0) { Write-Host 'Already on the low preset: nothing written.'; exit 0 }
if (-not (Test-Path $copy)) { Copy-Item $Settings $copy }
[System.IO.File]::WriteAllText($Settings, $text, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "Wrote $($changes.Count) values to $Settings (the file as it was: $copy)."
