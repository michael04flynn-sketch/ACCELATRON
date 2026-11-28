# Backups of the game's saves and settings. The host already writes a save all or nothing and keeps the last three
# versions of each one (VICTORY_SAVE_VERSIONS); this is the copy outside it, for a disk that fails, a deleted folder
# or a bad run. The launcher takes one before every start and one after the game ends.
#
#   .\scripts\saves.ps1                   back up now (nothing is copied when nothing changed since the last backup)
#   .\scripts\saves.ps1 -List             what is backed up, newest first
#   .\scripts\saves.ps1 -Restore latest   put the newest backup back (or -Restore <stamp> from -List); the saves
#                                         that were there are moved aside, not deleted
#   -Keep <n>      backups kept per title (default 8)
#   -DataDir <p>   the host's data folder (default VICTORY_DATA_DIR, else %LOCALAPPDATA%\victory\data)
#   -Quiet         say nothing unless something was copied or went wrong
#
# What is copied: <data>\<title>\saves (the game's saves) and <data>\<title>\storage (its settings and local
# storage). Not temp\ and not crashes.log. Backups go to %LOCALAPPDATA%\victory\backups\<title>\<time>\.
param(
    [switch]$List,
    [string]$Restore,
    [int]$Keep = 8,
    [string]$DataDir,
    [switch]$Quiet
)

if (-not $DataDir) { $DataDir = if ($env:VICTORY_DATA_DIR) { $env:VICTORY_DATA_DIR } else { Join-Path $env:LOCALAPPDATA 'victory\data' } }
$backupRoot = Join-Path (Split-Path $DataDir -Parent) 'backups'
$parts = 'saves', 'storage'

function Say([string]$text) { if (-not $Quiet) { Write-Host $text } }

# What the files are, by name, size and time: the same signature means nothing changed.
function Get-Signature([string]$title) {
    $lines = foreach ($part in $parts) {
        $root = Join-Path $title $part
        if (Test-Path $root) {
            Get-ChildItem $root -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
                '{0}|{1}|{2}' -f $_.FullName.Substring($title.Length), $_.Length, $_.LastWriteTimeUtc.Ticks
            }
        }
    }
    $text = ($lines | Sort-Object) -join "`n"
    $sha = [Security.Cryptography.SHA256]::Create()
    ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)))).Replace('-', '')
}

function Copy-Tree([string]$from, [string]$to) {
    New-Item -ItemType Directory -Force -Path $to | Out-Null
    & robocopy $from $to /E /NFL /NDL /NJH /NJS /NP /R:1 /W:1 | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy failed ($LASTEXITCODE) copying $from" }
    $global:LASTEXITCODE = 0
}

if (-not (Test-Path $DataDir)) { Say "No data folder at $DataDir yet: nothing to do."; exit 0 }
$titles = @(Get-ChildItem $DataDir -Directory -ErrorAction SilentlyContinue | Where-Object { Test-Path (Join-Path $_.FullName 'saves') })

if ($List) {
    foreach ($t in $titles) {
        $dir = Join-Path $backupRoot $t.Name
        Write-Host "title $($t.Name)"
        $all = @(Get-ChildItem $dir -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending)
        if (-not $all) { Write-Host '   (no backups)' }
        foreach ($b in $all) {
            $size = (Get-ChildItem $b.FullName -Recurse -File -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum
            Write-Host ('   {0}   {1:N0} KB' -f $b.Name, ($size / 1KB))
        }
    }
    exit 0
}

if ($Restore) {
    $running = Get-Process -Name victory -ErrorAction SilentlyContinue
    if ($running) { Write-Host 'A victory.exe is running: close the game first.'; exit 1 }
    foreach ($t in $titles) {
        $dir = Join-Path $backupRoot $t.Name
        $all = @(Get-ChildItem $dir -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending)
        $pick = if ($Restore -eq 'latest') { $all | Select-Object -First 1 } else { $all | Where-Object { $_.Name -eq $Restore } }
        if (-not $pick) { Write-Host "title $($t.Name): no backup '$Restore' (see -List)"; continue }
        $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
        foreach ($part in $parts) {
            $live = Join-Path $t.FullName $part
            $saved = Join-Path $pick.FullName $part
            if (-not (Test-Path $saved)) { continue }
            if (Test-Path $live) { Move-Item $live ("$live.replaced-$stamp") }
            Copy-Tree $saved $live
        }
        Write-Host "title $($t.Name): restored $($pick.Name); what was there is in <part>.replaced-$stamp beside it"
    }
    exit 0
}

# --- back up ------------------------------------------------------------------------------------------------------
foreach ($t in $titles) {
    $dir = Join-Path $backupRoot $t.Name
    $now = Get-Signature $t.FullName
    $last = Get-ChildItem $dir -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending | Select-Object -First 1
    $before = if ($last -and (Test-Path (Join-Path $last.FullName 'signature.txt'))) { (Get-Content (Join-Path $last.FullName 'signature.txt') -Raw).Trim() } else { '' }
    if ($before -eq $now) { Say "title $($t.Name): unchanged since $($last.Name); no new backup"; continue }
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $to = Join-Path $dir $stamp
    foreach ($part in $parts) {
        $from = Join-Path $t.FullName $part
        if (Test-Path $from) { Copy-Tree $from (Join-Path $to $part) }
    }
    Set-Content -Path (Join-Path $to 'signature.txt') -Value $now -Encoding ascii
    Write-Host "title $($t.Name): backed up to $to"
    Get-ChildItem $dir -Directory | Sort-Object Name -Descending | Select-Object -Skip $Keep | ForEach-Object { Remove-Item $_.FullName -Recurse -Force }
}
