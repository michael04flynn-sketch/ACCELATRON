# Por que os programas de compute que a NVIDIA recusa (ondas de 64) e os que nao
# traduzem ficam assim: traduz so esses shaders, num cache novo, com as ondas de 32
# da placa, e escreve o motivo de cada um (VICTORY_WAVE_WHY) em
# %LOCALAPPDATA%\victory\logs\wave-why-<data>.txt.
#   scripts\nvidia-diagnose-shaders.ps1                  (jogo em D:\victory-data\game)
#   scripts\nvidia-diagnose-shaders.ps1 -Jogo <pasta do jogo>
param(
    [string]$Jogo = 'D:\victory-data\game',
    [switch]$Pareado,
    [ValidateSet('diag', 'release')][string]$Build = 'diag'
)
$ErrorActionPreference = 'Stop'
$root = Join-Path $PSScriptRoot '..'
$victory = Join-Path $root "target\$Build\victory.exe"
if (-not (Test-Path $victory)) { Write-Host "Nao achei $victory. Compile antes (README.md)."; exit 1 }
if (-not (Test-Path $Jogo)) { Write-Host "Nao achei $Jogo."; exit 1 }

# Os da sessao de 26/11 20:17: recusados pelo driver (WaveSize 64) e os que nao traduzem.
$hashes = @(
    '02384a60fda6f2d0', '2da4beb386509b77', '369cbe906ea72764',
    '5dc3b25986622949', '6f225b641c5b0708', '926c46bab3b86bd6',
    '17af85f170e66f30', '477b52e73ddeb6f2', '8b437ab61d8008fe'
)
$logs = Join-Path $env:LOCALAPPDATA 'victory\logs'
New-Item -ItemType Directory -Force -Path $logs | Out-Null
$stamp = '{0:yyyyMMdd-HHmmss}' -f (Get-Date)
$list = Join-Path $logs "wave-hashes-$stamp.txt"
$out = Join-Path $logs "wave-why-$stamp.txt"
$cache = Join-Path $logs "wave-cache-$stamp"
$hashes | Set-Content -Path $list -Encoding ascii

# Guarda o ambiente desta janela para devolver no fim: sem isso o VICTORY_CACHE_DIR
# (apagado no fim) ficava valendo e o jogo seguinte rodava com cache vazio (tela preta
# de 26/11 21:20).
$saved = @(Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue | ForEach-Object { [pscustomobject]@{ Name = $_.Name; Value = $_.Value } })
$savedNoColor = $env:NO_COLOR
$keep = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_DATA_DIR', 'VICTORY_FIDELITYFX_DIR'
Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notin $keep } |
    ForEach-Object { Remove-Item "Env:$($_.Name)" }
$env:VICTORY_CACHE_DIR = $cache        # cache novo: nada vem traduzido de antes
$env:VICTORY_HOST_WAVE = '32'          # as ondas da RTX 5060
$env:VICTORY_PORT_CBV = '1'            # como o play-nvidia.ps1 traduz
$env:VICTORY_WAVE_WHY = '1'
if ($Pareado) { $env:VICTORY_WAVE64_PAIRED = '1' }   # testa a traducao com duas lanes por lane
$env:NO_COLOR = '1'

Write-Host "Traduzindo $($hashes.Count) shaders de $Jogo (pode levar alguns minutos: o jogo todo e lido)..."
Push-Location $root
try {
    $p = Start-Process -FilePath $victory -NoNewWindow -Wait -PassThru `
        -ArgumentList @('translate', "`"$Jogo`"", '--warm', "`"$list`"", '--jobs', '1') `
        -RedirectStandardError $out -RedirectStandardOutput "$out.stdout"
} finally {
    Pop-Location
    Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" }
    foreach ($e in $saved) { Set-Item "Env:$($e.Name)" $e.Value }
    if ($null -eq $savedNoColor) { Remove-Item Env:NO_COLOR -ErrorAction SilentlyContinue } else { $env:NO_COLOR = $savedNoColor }
}
Write-Host "Saiu com codigo $($p.ExitCode). Resultado: $out"
Select-String -Path $out -Pattern '^shader |WAVE64-WHY|paired' | ForEach-Object { Write-Host "  $($_.Line)" }
Remove-Item -Recurse -Force $cache -ErrorAction SilentlyContinue
