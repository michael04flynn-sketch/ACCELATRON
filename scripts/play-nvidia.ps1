# Perfil para PCs com placa NVIDIA de 8 GB (RTX 5060 / 4060 / 3060 Ti), 6 nucleos
# (Ryzen 5 3600) e 32 GB de RAM. Mesmo uso do scripts\play.ps1:
#   scripts\play-nvidia.ps1 -Exe <executavel da sua copia>
#
# O que muda em relacao ao play.ps1 (e por que):
#  * Perfil Series S (1080p, ~7.6 GB de memoria do titulo em vez de ~13.5 GB):
#    no perfil Series X o jogo pede mais memoria de video do que os ~6.7 GB que o
#    Windows da a um processo numa placa de 8 GB. O excedente vai para a RAM pela
#    PCIe: texturas somem e cada frame leva centenas de ms (o log de 1.7 fps).
#  * Os 5 patches do renderizador (PORT_*), que o README mede como a melhor
#    configuracao: tiram do thread que envia trabalho a placa a espera de ~90 ms
#    por frame no heap de constantes e a varredura de ~180.000 slots de descritores.
#  * Limites de memoria para PCs de 32 GB (VICTORY_RESIDENCY) e menos blocos de
#    textura feitos antes da hora (VICTORY_RIPE_BLOCKS).
#  * Menos threads: o 3600 tem 12; o padrao foi feito para um i9 de 24.
#  * O log vai para %LOCALAPPDATA%\victory\logs (fora do repositorio) e no fim
#    um resumo mostra fps, memoria de video e pipelines recusados.
#
# -SeriesX      perfil Series X (precisa de mais de 8 GB de video; so para comparar)
# -Texturas     media (padrao: lado maximo 512), alta (1024), baixa (256). Com alta a
#               placa de 8 GB passou de 100% e 3.064 passes de textura ficaram sem
#               espaco (texturas faltando, sessao de 26/11 19:27)
# -Fps60        deixa o titulo passar de 30 fps (VICTORY_FRAME_INTERVAL_MS=16.667)
# -Resolucao    tamanho de saida do jogo (VICTORY_OUTPUT): 1664x936 ou 1280x720 tiram
#               trabalho da placa e memoria de video (o jogo renderiza a 2/3 disso e
#               aumenta). No perfil Series S o FSR do jogo so aceita 1920x1080 (com
#               1664x936 ele dividiu por zero e fechou, sessao de 26/11 19:14), entao
#               -Resolucao usa o upscaler proprio do jogo. Experimental.
# -Upscaler     proprio: o upscaler do proprio jogo em vez do FSR (VICTORY_UPSCALER=6);
#               pode custar menos a placa. fsr: o padrao do Series S.
# -SemPatches   sem os patches do renderizador (se algo quebrar, teste com isto)
# -SamplersFixos  ultimo heap de samplers do jogo fica ligado (experimental)
# -Onda64       programas de onda 64 em ondas de 32, duas lanes por lane (experimental)
# -Teclado      teclado e mouse no estilo GTA V PC (VICTORY_KBM_GTA): F2 ou ` liga o
#               mouse-look; botoes esq/dir = RT/LT, Shift = A, Espaco = X, R = B, F = Y.
#               Sensibilidade: -More @{VICTORY_MOUSE_SENS='1.5'}
# -ComPatchDescritores  liga o patch 2 (descritores): um pouco menos de CPU, mas o
#               jogo escreve descritores em lugares que ele nao ve e aparecem
#               artefatos ao andar pelo mapa (desligado por padrao, ver abaixo)
# -SemBuffersNaPlaca  deixa os buffers do jogo na RAM, como antes (ver abaixo)
# -Safe         igual ao play.ps1 -Safe (sem os caminhos mais novos), e sem os patches
# -RayTracing   luz indireta com ray tracing (um terco mais lento; nao recomendado em 8 GB)
# -NoConsole    o log so na janela, sem arquivo nem resumo (como o play.ps1)
# -Build        diag (padrao) ou release
# -More         outros ajustes: -More @{VICTORY_THIN_THREADS='4'}
# -Timeline     grava 3 frames aos 150 s e 3 aos 210 s de jogo (trace do Chrome + resumo
#               .txt em %LOCALAPPDATA%\victory\logs): mostra onde cada frame espera.
#               Use -TimelineEm '300+400' para outros momentos (segundos desde o inicio).
# -Preparar <pasta>  so traduz os shaders da pasta (a do jogo) e faz os pipelines ja
#               usados, com estes mesmos ajustes (os patches mudam a traducao), e sai.
#               Faca uma vez depois de compilar ou trocar de driver.
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Preparar,
    [switch]$Timeline,
    [string]$TimelineEm = '150+210',
    [switch]$SeriesX,
    [ValidateSet('baixa', 'media', 'alta')][string]$Texturas = 'media',
    [switch]$Fps60,
    [ValidateSet('1280x720', '1664x936', '1920x1080')][string]$Resolucao,
    [ValidateSet('fsr', 'proprio')][string]$Upscaler,
    [switch]$SemPatches,
    [switch]$ComPatchDescritores,
    [switch]$SamplersFixos,
    [switch]$Onda64,
    [switch]$Teclado,
    [switch]$SemBuffersNaPlaca,
    [switch]$Safe,
    [switch]$RayTracing,
    [switch]$NoConsole,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [hashtable]$More = @{}
)
$ErrorActionPreference = 'Stop'

# --- Verificacoes antes de comecar -------------------------------------------
$gb = 1GB
$cs = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$ramGb = [math]::Round($cs.TotalPhysicalMemory / $gb, 1)
# TotalVirtualMemorySize = RAM + arquivo de paginacao (o limite de "commit"), em KB.
$commitGb = [math]::Round($os.TotalVirtualMemorySize * 1KB / $gb, 1)
$gpus = @(Get-CimInstance Win32_VideoController | Where-Object { $_.Name -match 'NVIDIA|AMD|Radeon|Intel' })
Write-Host "RAM: $ramGb GB, limite de commit (RAM + paginacao): $commitGb GB"
foreach ($g in $gpus) { Write-Host "Placa: $($g.Name), driver $($g.DriverVersion)" }
if ($commitGb -lt 64) {
    Write-Host "AVISO: o limite de commit e $commitGb GB. O layer usa ~26-30 GB privados; com o" -ForegroundColor Yellow
    Write-Host "       limite baixo o Windows fica sem memoria e tudo trava. Ponha o arquivo de" -ForegroundColor Yellow
    Write-Host "       paginacao num SSD com tamanho fixo de 32768-49152 MB (sysdm.cpl > Avancado >" -ForegroundColor Yellow
    Write-Host "       Desempenho > Avancado > Memoria virtual) e reinicie." -ForegroundColor Yellow
}
$freeGb = [math]::Round($os.FreePhysicalMemory * 1KB / $gb, 1)
if ($freeGb -lt 20) {
    Write-Host "AVISO: so $freeGb GB de RAM livres agora. Feche navegador, Discord, overlays (GeForce" -ForegroundColor Yellow
    Write-Host "       Experience/NVIDIA App, Steam) antes: cada GB conta, inclusive de video." -ForegroundColor Yellow
}

# --- Ajustes ------------------------------------------------------------------
# Os do play.ps1:
$settings = @{
    VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'
    VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'
    VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'
    VICTORY_SHOW_AFTER = '1'; VICTORY_AMBIENT = '0.8'
}
# Como o play.ps1 novo: DRED leve so no build diag (precisa de --features diagnostics).
if ($Build -eq 'diag') { $settings.VICTORY_D3D12_DRED = 'light' }
if ($Safe) {
    $settings.VICTORY_UNDER_WIDE = '0'; $settings.VICTORY_LAND_ECHO = '0'
} else {
    $settings.VICTORY_THIN = '1'; $settings.VICTORY_JOIN_PARTS = '8'; $settings.VICTORY_UPLOAD_AHEAD = '1'
}
if ($RayTracing) { $settings.VICTORY_BVH_BUILDER = '1' }

# Os patches do renderizador (README, "Renderer patches"): 1, 2, 5, 6 e 7.
if (-not $SemPatches -and -not $Safe) {
    $settings.VICTORY_PORT_CONSTANTS = '1'
    # O patch 2 nao ve todo lugar em que o jogo escreve descritores: 4.068 a 6.346
    # achados por sessao so pela verificacao de seguranca (26/11). Sem ele (sessao de
    # 19:46) o fps foi o mesmo, com menos artefatos e luz melhor: desligado por padrao.
    if ($ComPatchDescritores) {
        $settings.VICTORY_PORT_DESCRIPTORS = '1'
        $settings.VICTORY_PORT_DESCRIPTORS_EVERY = '1'
        $settings.VICTORY_PORT_DESCRIPTORS_CHECK = '128'
    }
    $settings.VICTORY_PORT_CBV = '1'
    $settings.VICTORY_PORT_GUARD = '1'
    $settings.VICTORY_PORT_JOURNAL = '1'
}

# Memoria: placa de 8 GB, PC de 32 GB.
$settings.VICTORY_SMALL_CARD = '1'              # degraus de textura mais cedo (builds com essa mudanca)
$settings.VICTORY_RESIDENCY = '1'               # freia texturas antecipadas quando a RAM aperta
$settings.VICTORY_RESIDENCY_LIMITED = '1'
# (VICTORY_KEEP_FREED=0 foi tirado: com a memoria ja dentro do limite, devolver e pedir
# blocos de novo so somava falhas de pagina: 20-45 mil por frame na sessao de 26/11.)
$settings.VICTORY_RIPE_BLOCKS = '4'             # 256 MB de blocos feitos antes, nao 768
$settings.VICTORY_KEEP_SNAPSHOTS_MB = '128'
# Espaco guardado para render targets (3072 MB no padrao, medido em 1440p+): em 1080p
# menos basta, e o resto fica para texturas.
if (-not $SeriesX) { $settings.VICTORY_CARD_ROOM_FOR_TARGETS_MB = '2048' }
# Texturas: lado maximo fixo (sem descer sozinho a 256 quando a placa enche).
switch ($Texturas) {
    'baixa' { $settings.VICTORY_TEXTURE_MAX = '256' }
    'media' { $settings.VICTORY_TEXTURE_MAX = '512' }
    'alta' { $settings.VICTORY_TEXTURE_MAX = '1024' }
}

# Buffers do jogo na memoria da placa. Numa placa de ate 12 GB o padrao so poe la os
# de 16 MB ou mais, ate 512 MB (na 7900 XTX: a partir de 1 MB, ate 6 GB). O resto,
# ~4 GB em milhares de buffers pequenos, ficava na RAM: cada leitura de shader
# atravessava a PCIe (x8 na RTX 5060; 3.0 x8 numa placa-mae B450). Com a CPU
# destravada a placa passou a ficar ~90% ocupada a 350-450 ms por frame.
if (-not $SemBuffersNaPlaca) {
    $settings.VICTORY_CARD_BUFFERS_MIN_KB = '64'    # todo buffer do jogo de 64 KB ou mais
    $settings.VICTORY_CARD_BUFFERS_MB = '1024'      # ate 1 GB deles (o resto da placa fica as texturas)
    $settings.VICTORY_CARD_WINDOWS_MB = '768'       # vertices/indices/constantes do alocador do jogo
}

# CPU de 6 nucleos (timeline de 26/11): os "D3D Background Thread" do runtime ficavam
# com ~2,5 nucleos o tempo todo, recompilando shaders, e os threads que traduzem as
# listas rodavam so 110 de cada 650 ms. O README ja media isto no i9 (1.000-1.200 ms
# por frame com eles, 830-950 sem).
$settings.VICTORY_D3D12_BACKGROUND = '0'
# Mantem a placa "acordada" com um loop de compute: nada a ganhar quando o limite e a
# CPU, e custa CPU e tempo de placa.
$settings.VICTORY_CARD_AWAKE = '0'
# Mais texturas enviadas por frame: a 1-2 fps a fila de 128 MB/frame demora a esvaziar
# (cutscene sem texturas).
$settings.VICTORY_TEXTURE_STAGE_MB = '256'

# Heap de samplers: o debug layer acusou 2.287 vezes (26/11 20:17) uma root signature
# que indexa samplers sem heap de samplers ligado. VICTORY_FALLBACK_HEAPS=1 (um heap
# de 1 slot) deixou a tela preta (26/11 20:38). -SamplersFixos usa o ultimo heap de
# samplers do jogo, como o console faz (experimental).
if ($SamplersFixos) { $settings.VICTORY_STICKY_SAMPLERS = '1' }
if ($Teclado) { $settings.VICTORY_KBM_GTA = '1' }
# Programas de compute de onda 64 que a NVIDIA recusa (6): -Onda64 traduz cada um com
# duas lanes do console por lane da placa (de Kelvaroq/XCL; experimental, refaz o cache
# de shaders: rode -Preparar antes).
if ($Onda64) { $settings.VICTORY_WAVE64_PAIRED = '1' }

# Threads para 6 nucleos / 12 threads.
$settings.VICTORY_THIN_THREADS = '6'
$settings.VICTORY_VIEW_THREADS = '3'
$settings.VICTORY_UNDER_THREADS = '4'
$settings.VICTORY_LAND_THREADS = '2'
$settings.VICTORY_PIPELINE_WORKERS = '6'

# Anota os pipelines que o titulo cria, para o -Preparar (warm --used) faze-los antes.
$settings.VICTORY_PIPELINE_BOOK = '1'

if ($Timeline) {
    $tl = Join-Path $env:LOCALAPPDATA 'victory\logs'
    New-Item -ItemType Directory -Force -Path $tl | Out-Null
    $settings.VICTORY_TIMELINE = "$TimelineEm,3," + (Join-Path $tl ("timeline-{0:yyyyMMdd-HHmmss}.json" -f (Get-Date)))
}

if ($Resolucao -and $Resolucao -ne '1920x1080') {
    $settings.VICTORY_OUTPUT = $Resolucao
    if (-not $SeriesX -and $Upscaler -ne 'fsr') { $Upscaler = 'proprio' }
    if (-not $SeriesX -and $Upscaler -eq 'fsr') {
        Write-Host "AVISO: FSR no Series S so aceita 1920x1080; com $Resolucao o jogo fecha." -ForegroundColor Yellow
    }
}
if ($Upscaler -eq 'proprio') { $settings.VICTORY_UPSCALER = '6' }
if ($Fps60) { $settings.VICTORY_FRAME_INTERVAL_MS = '16.667' }
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }

# O debug layer do Direct3D (VICTORY_D3D12_DEBUG=1) so existe com o recurso opcional
# "Ferramentas de Graficos" do Windows instalado.
if ($settings.VICTORY_D3D12_DEBUG -eq '1' -and -not (Test-Path "$env:WINDIR\System32\d3d12SDKLayers.dll")) {
    Write-Host "AVISO: debug layer nao instalado (falta d3d12SDKLayers.dll). Instale 'Ferramentas de Graficos'" -ForegroundColor Yellow
    Write-Host "       em Configuracoes > Sistema > Recursos opcionais e reinicie, senao o diagnostico nao roda." -ForegroundColor Yellow
}

# --- Execucao (como o play.ps1) ------------------------------------------------
$root = Join-Path $PSScriptRoot '..'
$victory = Join-Path $root "target\$Build\victory.exe"
if (-not (Test-Path $victory)) { Write-Host "Nao achei $victory. Compile antes (README.md)."; exit 1 }
if (-not (Test-Path $Exe)) { Write-Host "Nao achei $Exe."; exit 1 }
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_FIDELITYFX_DIR'
# Um cache de diagnostico (logs\wave-cache-*) que ficou nesta janela nao serve para jogar:
# esta vazio, entao todo shader e pipeline seria feito durante o jogo (tela preta de 26/11 21:20).
if ($env:VICTORY_CACHE_DIR -and $env:VICTORY_CACHE_DIR -match 'wave-cache-' -and -not $More.ContainsKey('VICTORY_CACHE_DIR')) {
    Write-Host "AVISO: ignorando VICTORY_CACHE_DIR=$env:VICTORY_CACHE_DIR (cache do diagnostico); uso o cache normal." -ForegroundColor Yellow
    Remove-Item Env:VICTORY_CACHE_DIR
}
$inherited = @(Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notin $paths })
foreach ($entry in $inherited) { Remove-Item "Env:$($entry.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$env:NO_COLOR = '1'   # log em arquivo sem codigos de cor
$Exe = (Resolve-Path $Exe).Path
$model = if ($SeriesX) { 'series-x' } else { 'series-s' }
Write-Host "Console: $model; texturas: $Texturas; patches: $(-not ($SemPatches -or $Safe))"

Push-Location $root   # victory.toml e procurado aqui
try {
    if ($Preparar) {
        & $victory shaders $Preparar
        # Os pipelines que sessoes anteriores usaram (anotados com VICTORY_PIPELINE_BOOK):
        # sem nenhum anotado ainda o warm nao acha o arquivo e para; nada de grave.
        & $victory warm --used
        if ($LASTEXITCODE -ne 0) {
            Write-Host "(warm: ainda nao ha pipelines anotados; jogue uma sessao e rode -Preparar de novo)"
        }
    } elseif ($NoConsole) {
        & $victory run $Exe --execute --console $model
    } else {
        $logs = Join-Path $env:LOCALAPPDATA 'victory\logs'
        New-Item -ItemType Directory -Force -Path $logs | Out-Null
        $log = Join-Path $logs ("run-{0:yyyyMMdd-HHmmss}.log" -f (Get-Date))
        Write-Host "Log: $log"
        # O log aparece na janela, como antes, e vai tambem para o arquivo. (O PowerShell 5
        # entrega cada linha de stderr como um erro: aqui vira texto de novo.)
        $writer = [System.IO.StreamWriter]::new($log, $false, [System.Text.UTF8Encoding]::new($false))
        $writer.AutoFlush = $true
        $ErrorActionPreference = 'Continue'
        try {
            & $victory run $Exe --execute --console $model 2>&1 | ForEach-Object {
                $line = if ($_ -is [System.Management.Automation.ErrorRecord]) { $_.Exception.Message } else { "$_" }
                Write-Host $line
                $writer.WriteLine($line)
            }
            $code = $LASTEXITCODE
        } finally {
            $writer.Close()
            $ErrorActionPreference = 'Stop'
        }
        Write-Host "Saiu com codigo $code."
        # Resumo do log.
        $fps = @(Select-String -Path $log -Pattern ' fps, [0-9.]+ ms/frame' | ForEach-Object { $_.Line })
        if ($fps.Count -gt 0) {
            Write-Host "`nUltimas linhas de fps:"
            foreach ($l in ($fps | Select-Object -Last 3)) {
                $t = $l -replace '^.*INFO victory_gpu::host: ', ''
                Write-Host ('  ' + $t.Substring(0, [math]::Min(160, $t.Length)))
            }
        }
        $vram = Select-String -Path $log -Pattern 'video memory as the system counts it' | Select-Object -Last 1
        if ($vram) { Write-Host "`nMemoria de video (ultima):`n  $($vram.Line -replace '^.*with the memory line: ', '')" }
        $refused = @(Select-String -Path $log -Pattern 'host pipeline refused|host mesh pipeline refused|root signature refused')
        $warns = @(Select-String -Path $log -Pattern 'WARN|ERROR' -CaseSensitive)
        Write-Host "`nPipelines recusados pelo driver: $($refused.Count); avisos/erros no log: $($warns.Count)"
        foreach ($r in ($refused | Select-Object -First 3)) { Write-Host "  $($r.Line)" }
    }
} finally { Pop-Location }
