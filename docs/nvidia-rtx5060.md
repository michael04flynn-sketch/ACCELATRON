# Rodando numa RTX 5060 (8 GB), Ryzen 5 3600 e 32 GB de RAM

Este fork foi medido só numa RX 7900 XTX (24 GB) com i9-12900K e 64 GB. Numa placa de
8 GB com 32 GB de RAM ele roda a cerca de 1,7 fps com falhas de textura. Este documento
diz por quê, o que foi mudado e como rodar.

## O que o log de 1,7 fps mostrava (2026-11-26)

| Linha do log | Valor | O que quer dizer |
|---|---|---|
| `video memory ... the card's own` | orçamento 6.695 MB, em uso 7.516 MB | A placa passou do que o Windows dá ao processo. O excedente vai para a RAM e é lido pela PCIe |
| `memory of textures` | 30.072 texturas sem cópia; 1.266 passes sem espaço | Texturas que faltam ou chegam tarde: boa parte das falhas gráficas |
| `memory: ... private` | 26 GB privados, 1,2 GB de RAM livre, 0,8 GB de commit sobrando | A RAM acabou: o Windows pagina, e um pouco mais derruba o processo |
| `new memory waited for` | 120.000 esperas, 56 s no total | Memória nova da placa demorando a ficar pronta (paginação) |
| `waited for flights` | ~90 ms por frame no heap de constantes `0x34110000` | O que o patch 1 (`VICTORY_PORT_CONSTANTS`) elimina |
| `the pass over the heap's views` | 140 ms por frame olhando slots | O que o patch 2 (`VICTORY_PORT_DESCRIPTORS`) reduz |
| `list calls translated` | 41.000 chamadas, 3,6 s de CPU por frame | 87 µs por chamada, contra 6 µs no i9: CPU disputada e memória paginando |
| `the card's clock` | placa ~45% ocupada | A placa não é o limite: ela fica esperando |

O log foi rodado no perfil Series X, sem os patches do renderizador. Os dois maiores
problemas são de memória (de vídeo e de RAM), não de código de AMD. O tradutor de shaders já
tratava NVIDIA: ondas de 32 lanes, limite de 1.000.000 de views, arredondamento de `f32tof16`.

## O que foi mudado

**`scripts/play-nvidia.ps1`**: um perfil para esta máquina, com as mesmas opções do `play.ps1`.

- **Perfil Series S** (`--console series-s`). Com ele o jogo aloca ~7,6 GB de memória em vez
  de ~13,5 GB e renderiza em 1080p. É o que mais reduz o uso de memória de vídeo e de RAM.
  Também evita o corte de dispatches indiretos em 65.535 grupos que a NVIDIA aplica: em
  1440p uma lista de tiles passa disso e perde a parte de baixo da imagem; em 1080p não passa.
- **Os cinco patches do renderizador** (`VICTORY_PORT_CONSTANTS`, `VICTORY_PORT_DESCRIPTORS`,
  `VICTORY_PORT_CBV`, `VICTORY_PORT_GUARD`, `VICTORY_PORT_JOURNAL`), a melhor configuração do README.
- **Memória para PC de 32 GB**: `VICTORY_RESIDENCY=1`, `VICTORY_KEEP_FREED=0` (não guarda
  até 4 GB de blocos vazios na placa), `VICTORY_RIPE_BLOCKS=4` e menos espaço reservado
  para render targets em 1080p.
- **Threads para 6 núcleos e 12 threads** (os padrões foram pensados para 24).
- **Log em arquivo** (`%LOCALAPPDATA%\victory\logs`), com um resumo no fim: fps, memória de
  vídeo e pipelines que o driver recusou.
- **Verificação antes de abrir o jogo**: avisa se o limite de commit (RAM + paginação) ou a
  RAM livre estão baixos.

**No código** (só valem depois de recompilar):

- `host.rs`: `small_card()` detecta uma placa com orçamento abaixo de 10 GB
  (`VICTORY_SMALL_CARD=1`/`0` força). Se a placa for pequena e o perfil for Series X, o log
  avisa logo no início.
- `resource.rs`: numa placa pequena o limite de lado das texturas transmitidas cai mais cedo
  (512 a partir de 80% do orçamento, 256 a partir de 90%, em vez de 92% e 97%).
  Assim a placa não passa do orçamento.
- `list/thin.rs`: sem `VICTORY_THIN_THREADS`, o número de threads que traduzem listas é
  metade dos threads da CPU, entre 2 e 8. No 3600 isso dá 6; continua 8 em CPUs de 16 ou mais.
- (Já estava aplicado: `nvidia-rtx5060.patch`, que não mexe em bits de descritores de AMD
  numa placa de outro fabricante.)

## Como rodar

1. **Arquivo de paginação**: num SSD, tamanho fixo de 32.768 a 49.152 MB
   (`sysdm.cpl` > Avançado > Desempenho > Configurações > Avançado > Memória virtual).
   Reinicie. Com 32 GB de RAM isso não é opcional: o layer usa 26 a 30 GB privados.
2. **Painel de controle NVIDIA**: em "Tamanho do cache de shader", escolha 10 GB ou
   Ilimitado. Em "Modo de gerenciamento de energia", escolha "Preferir desempenho máximo"
   para o `victory.exe`. Use um driver recente: a RTX 5060 pede a série 576 ou mais nova.
3. **BIOS**: se a placa-mãe permitir, ligue "Above 4G Decoding" e "Re-Size BAR". Muitas
   placas B450/X570 têm isso para o Ryzen 3000 depois de atualizar a BIOS. A RTX 5060 usa
   PCIe x8, e num B450 isso é PCIe 3.0 x8. Por isso tudo que passa pelo barramento custa caro.
4. **Feche** navegador, Discord e overlays (NVIDIA App, Steam). Eles usam memória de vídeo
   que aqui faz falta.
5. Compile e prepare os shaders com os mesmos ajustes. O patch 5 muda a tradução, então o
   cache antigo não serve:
   ```powershell
   cargo build --locked --profile diag -p victory --features diagnostics
   scripts\play-nvidia.ps1 -Exe <executável> -Preparar <pasta do jogo>
   ```
6. Jogue:
   ```powershell
   scripts\play-nvidia.ps1 -Exe <executável>
   ```
   Se algo quebrar, rode de novo com `-SemPatches` e depois com `-Safe`, nesta ordem. Se as
   texturas ainda faltarem, use `-Texturas baixa`. Depois da primeira sessão, rode
   `-Preparar` de novo: o `warm --used` faz antes os pipelines que a sessão usou e reduz os
   travamentos.

## O que esperar

- O limite do fork é o thread que envia trabalho à placa, e ele depende de um núcleo rápido.
  No i9-12900K com a 7900 XTX o melhor resultado medido é ~22 fps na cidade.
  O Ryzen 5 3600 é bem mais lento por núcleo. Com a memória dentro do orçamento, o esperado
  nesta máquina é por volta de 12 a 20 fps na cidade, mais em menus e interiores.
  **30 fps estáveis ainda não são alcançáveis em nenhuma máquina com este fork.**
- As falhas causadas por falta de memória devem sumir ou diminuir muito: texturas que
  faltam, texturas borradas por muito tempo e travamentos longos.
- Continuam os problemas conhecidos em qualquer placa (README, "What is known to be wrong"):
  objetos distantes piscando, luz errada ao entrar em interiores e texturas chegando tarde
  enquanto o jogo carrega.

## Correções para a NVIDIA (o que a AMD lê de um jeito e a NVIDIA de outro)

O debug layer do Direct3D, numa sessão de 26/11 às 20:17, mostrou o que a NVIDIA
lê diferente da AMD:

| O que o debug layer disse | Vezes | Na AMD | Na NVIDIA | Correção |
|---|---|---|---|---|
| Root signature que indexa samplers direto do heap, sem heap de samplers ligado | 2.287 | lê os samplers mesmo assim | indefinido: samplers errados | `VICTORY_FALLBACK_HEAPS=1` (heap de 1 slot) deixou a tela preta; `VICTORY_STICKY_SAMPLERS=1` (`-SamplersFixos`) mantém o último heap de samplers do jogo, como o console, experimental |
| View de acesso não ordenado (UAV) num slot que o shader lê como shader resource (SRV) | 373 | o console e a AMD têm um formato só de descritor | descritor lido como outro tipo: texels errados | `draw::read_view`: a tabela do draw recebe uma SRV do mesmo subrecurso (`descriptor::host::uav_words_as_srv`); `VICTORY_SRV_FROM_UAV=0` desliga |
| Buffer na memória da placa lido como root view ainda em `COPY_DEST` | 10.008 | estado de buffer não muda nada | leitura fora das regras, dado possivelmente velho | `host/place.rs` devolve o buffer ao estado comum depois da cópia |
| `WaveSize(64)` num programa de compute | 6 | a AMD roda ondas de 64 | só ondas de 32: pipeline recusado, passe some | `VICTORY_WAVE64_PAIRED=1` (`-Onda64`): duas lanes do console por lane da placa, portado de Kelvaroq (`native/patches/0052-wave64.patch`, que vem do XCL); experimental |

## Problemas que podem ser só da NVIDIA (precisam de log)

- **Três programas de compute recusados pelo driver** (`refused [compute 02384a60fda6f2d0]`,
  `2da4beb386509b77`, `369cbe906ea72764`). Os shaders traduzem, mas o driver não cria o
  pipeline, e o passe que eles fazem some do frame. O motivo está numa linha
  `host pipeline refused` do começo do log, que não estava no trecho analisado. O resumo do
  `play-nvidia.ps1` mostra essas linhas. Para ver a mensagem do driver, rode uma sessão curta
  com `-More @{VICTORY_D3D12_DEBUG='1'}`: o debug layer deixa tudo muito mais lento.
- **Views raw que não começam em múltiplo de 16 bytes** (~7 por frame). Numa AMD o layer
  move os bits do descritor. Em outra placa isso não é possível, e a view fica nula: o shader
  lê zeros ali. A linha `raw twins of buffer views` do log mostra quantas são.
- **Dispatches indiretos acima de 65.535 grupos em X**: são cortados na NVIDIA. Não acontece
  em 1080p (perfil Series S). `VICTORY_INDIRECT_WIDE=1` é o experimento para tentar mais,
  mas pode travar o driver.

## Atualização com o repositório a-publier (2026-11-26)

O fork recebeu as correções do `VIctory-Belobug-AMD-a-publier`: o warm guarda
os pipelines que derrubam o compilador em `warm-bad.txt` e não tenta de novo até
mudar o driver ou o tradutor (`VICTORY_WARM_BAD=0` ignora a lista), `--jobs 0`
é recusado, o painel lê a memória de vídeo de outro jeito, o log diz logo no
início se o runtime do D3D12 recusa heaps indexados diretamente (shader model
6.6), mais caminhos do crash report e do perfil do título, FSR 3.1 quando o SDK
não oferece FSR 4 para a placa, e o teclado e mouse no estilo GTA V
(`VICTORY_KBM_GTA`, ou `-Teclado` no `play-nvidia.ps1`).

Duas mudanças do a-publier foram mantidas como estavam aqui, porque são para
AMD: o `move_raw` continua só para AMD (numa NVIDIA os bits do descritor são
outros) e `VICTORY_INDIRECT_WIDE=1` continua a ligar os dispatches largos em
qualquer placa, para teste.
