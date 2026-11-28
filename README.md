# ACCELATRON: VIctory for Intel Arc

A fork of [VIctory](https://github.com/Marvisak/VIctory) (through VIctory-Belobug-AMD and its relatives), a
compatibility layer that runs an Xbox Series title natively on Windows from files you supply, **tuned for Intel
Arc iGPU laptops that share the PC's memory**. GPL-3.0, like its parents. **This repository contains no game
files, code or assets.** You need your own copy of the game; this is not affiliated with or endorsed by the
game's developer or publisher.

## Quick start (PowerShell, in this folder)

```powershell
# once (10 minutes the first time): builds victory.exe, then preloads and warms shaders, pipelines and archives
.\scripts\accelatron-setup.ps1 -Exe 'C:\path\to\game_scarlett_master.exe'

# add -XessDir 'C:\path\to\XeSS_SDK\bin' (Intel's SDK, your own download) for XeSS super resolution and frame generation
# every time: preloads what is stale, backs up the saves, starts the game
.\scripts\accelatron-play.ps1
#   -RayTracing low|medium|high|off   the console's ray-tracing structure builder (default low: one frame in 4)
#   -FrameGen   3x|4x|2x|off          XeSS frame generation (default 3x: two interpolated frames; 4x is the most)
#   -Profile    Lean|Balanced|Fast    how much of the PC's RAM the card may take (default Balanced)
```

You need Windows 11, [Rust](https://rustup.rs) with the MSVC Build Tools ("Desktop development with C++"),
and about 5 GB of disk. Close big programs (browsers) before playing: on this kind of GPU the card's memory is
the PC's free RAM (the title and the host take about 21 GB of a 31 GB PC in the world, and a browser's 3 to 4 GB
is what the textures would have had). The title's front end waits on "ACCOUNT PICKER / PLAYER" for the A button:
the launcher taps it for you until the world starts (`VICTORY_AUTO_ACCOUNT=1`); by hand the keyboard is the pad
(Enter = A, Esc = Menu, arrows, WASD and IJKL for the sticks). Reaching the world takes 1 to 4 minutes. Do not
close the game window: closing it ends the run.

What the setup does: `cargo build` (the `diag` profile, the one every measurement here was made with), then
`scripts\preload-intel.ps1`: every shader of the game translated into the host's cache (about 2 minutes), the
host pipelines of what earlier runs drew with compiled by the driver (about 1 minute for 2,500, including the
compute twins of the mesh programs and the lighting passes), the ranges of the game's files that the last run read
(textures, models, world data: up to 4 GB, 3.3 GB in 18 s here) read ahead into the PC's file cache, and the
game's small archives. The shader and pipeline steps skip what is up to date; the read-ahead is repeated, as the
PC's file cache forgets (about 20 s). `accelatron-play.ps1` runs the preload before each start. The textures
themselves are made on the card from the game's own memory while it runs: the preload warms their source data,
not the card, so what decides how many are sharp is free RAM.

Saves and settings (`%LOCALAPPDATA%\victory\data\<title>\saves`): each is written all or nothing (a new version
folder, renamed into place), the last 3 versions of each are kept with sizes and CRC-32s, and a read that finds
a damaged or missing file gives the version before it (`VICTORY_SAVE_VERSIONS`, 1 to 20). The launcher also copies
saves and settings to `%LOCALAPPDATA%\victory\backups\` before and after each run; `scripts\saves.ps1 -List` shows
them and `scripts\saves.ps1 -Restore latest` puts the newest back (the ones it replaces are moved aside).

## Where it stands (2026-11-27, one machine)

Tested on: Windows 11, Core Ultra X9 388H, 31 GB RAM, Arc B390, driver 32.0.101.8724. Nothing here was measured
on any other part.

| | |
|---|---|
| **The world's meshes** | **On screen.** The driver's mesh pipeline stops this GPU (26 of 27 runs that issued mesh draws hung it within 56 to 147 s of the world). The title's mesh programs now run as **compute twins** drawn by a vertex shader (`VICTORY_MESH_TWIN`, the default on Intel; `=0` turns it off): 4 of 4 runs lived their whole 140 to 300 s of world with no device removal. Captured frames show streets, interiors, beaches, characters, cars |
| Speed | 3 to 5 fps in the world (median 200 to 330 ms a frame). The frame is CPU-bound: the card is about a quarter busy. This is the main thing still to fix |
| Textures | Sharp where drawn. They wait for RAM: free RAM falls to 0.1 to 0.3 GB in the world and thousands of slots wait for room (shown 27 to 57 s late on average). On shared memory the texture size floor is 512 px and the pool takes blocks of 32 MiB. |
| Memory | The process holds 20 to 21 GB in the world: the title's own 7.7 GB and the host's side, which is the larger part (copies of title memory 4.0 to 5.5 GB, of which 2.6 to 3.2 GB are windows of memory outside buffers; 2.7 GB of textures; buffers; the driver's). Last samples of the 300 s runs: 23.0, 21.4 and 20.8 GB private before the memory changes, 20.3, 21.0 and 21.1 GB after; peak working set 21.0 to 23.6 GB before, 21.5 to 21.8 GB after; the textures that waited for memory fell from 24.7 to 28.5 thousand to 17.2 to 21.0 thousand. The PC is still left with 0.03 to 0.3 GB free at the lowest. The card's budget on this kind of GPU is what the PC has free, so more textures need a smaller process or closed programs. Smaller windows of title memory (`-More @{ VICTORY_WINDOW_KB = '1024' }`) hold about 1.2 GB less at the end of a run, but in the one run made the totals over the world showed no clear gain, so 4 MiB stays the default; with `VICTORY_WINDOW_TAILS=1` as well one run stopped on a GPU page fault in freed host memory (a kind of stop that also happened once without it, see the runs table in `docs/intel-arc.md`) |
| Saves | Atomic versions, the last 3 kept with CRC-32s, rollback on a damaged read, backups outside the game's folder (`scripts\saves.ps1`). 17 tests, one of them kills the process at every step of a commit; the saves this PC's earlier runs left (`Player`, `SettingsProfileSettings`) read back and take an update; and in a real run the title wrote its `Player` save through it (`v20` beside `v19`, checksums matching an independent CRC-32). The title has not reached a gameplay save in any run here (the front end and the opening sequence only), so no save made by playing has been through it |
| Lighting | Not yet like the title's console shots. The ray-tracing builder removes the speckle on dark ground, but the title's screen-probe light still shows stale blocks and dark stipple on some surfaces, and the pool scene had grey-purple untextured figures and a smeared green patch in one run. `VICTORY_AMBIENT=1` (a stand-in estimated from the frame; switched off whenever the builder runs) is opt-in: no clear gain in the shots compared |
| Shaders | all 26,084 programs translate; 28 compute programs that need waves of 64 are refused by this GPU (about 2 dispatches a frame: some particles, decal trails, volumetric water, hair shadows) |
| Preload | `scripts\preload-intel.ps1`: 134 s for the shaders and 47 s for 2,526 pipelines the first time, about 5 s after |
| Intel XeSS super resolution | **Works in the game** (`VICTORY_XESS_DIR`, or `-XessDir` in the setup): the host answers the title's FidelityFX calls with XeSS 2.0.2 on the Arc B390 (1280x720 to 1920x1080, quality mode); frames show clean ground, legible signs, proper lens flares. Intel's SDK is its own download (not in this repository) |
| Intel XeSS frame generation | **Works in the game, 3x by default** (`-FrameGen 4x` for the most this GPU supports, `2x`, `off`; `VICTORY_FRAMEGEN`, `VICTORY_FRAMEGEN_FRAMES`). The XeSS-FG proxy swap chain is fed the title's depth, motion vectors and camera from the upscaler call, with XeLL in low-latency mode (without it XeSS-FG refuses to enable, result -15, and the card faulted). The host counts every present's status and logs it every 30 s: in the last run **96 % of the presents after the world began (1,086 of 1,134) were shown with interpolated frames**, 4 % got a XeSS-FG `too few frames` warning, 1 had no inputs (an earlier build, whose tags landed on the wrong present, did 72 %: the fix numbers tags and presents by the title's own `Present` count). Eight of the ten runs with it ended by the sweep's timer; two stopped on a GPU page fault (see Where things go next). It shows more frames of the same 3 to 5 computed a second, with the delay of the computed rate. The title's call carries no view matrix, so the camera's is the identity: the interpolation rests on depth and motion vectors, and how it looks in fast motion has not been judged |
| Ray tracing | **On by default on Intel, level low** (`-RayTracing medium` runs the console's structure builder every 2nd frame, `high` every frame, `off` or `VICTORY_BVH_BUILDER=0` never): the builder runs on this GPU (all 53 of its programs have host pipelines) and the speckle noise the missing rays leave on dark ground is gone in the matching shots. It rests while the PC has less than 512 MB of free RAM (`VICTORY_BVH_MIN_FREE_MB`): a run with no floor ran the PC out of memory 296 s in, and a floor of 1 to 1.5 GB made it rest nearly always. The log counts what it did every 30 s (`calls that ran, rested ..., skipped by the level`). Memory is the limit |

### Where things go next

XeSS super resolution, XeSS frame generation and the ray-tracing builder are in and on by default. What is left,
in the order it matters:

1. **Speed.** Frame generation multiplies the frames shown, not the frames computed: from 4 computed fps it shows
   about 12 with the input delay of 4. The CPU cost of a frame (the title's own work, the host's copies and waits)
   has to come down before the game is playable; `scripts\intel-sweep.ps1 -Only profile` samples where the
   process's time goes (not run yet).
2. **RAM.** The process is 20 to 21 GB and the card's budget is what is left free. The biggest known piece that is
   mostly unread is the host's windows of title memory (633 to 765 of them hold 2.6 to 3.2 GB; an earlier count
   found about 1.9 GB of that below anything the title reads). 1 MiB windows cut them by 1.2 GB without a clear gain
   over the world in one run; the tails variant faulted once. Cutting the 2.7 GB of textures or the 4 to 5 GB of host
   copies for real (not just the windows) is not started.
3. **Stability.** Two of ten runs with frame generation in use stopped on a GPU page fault inside host memory that had
   been freed (the faulting list held only compute programs, 15 of them the same in both). The cause is not known;
   it is the first thing to chase after speed.
4. **Lighting** that looks like the title's console shots: the stale probe blocks and dark stipple are not understood.
5. **Frame generation's camera**: the view matrix is the identity because the title's upscaler call does not carry
   one; rebuilding it from the title's own constants would make the interpolation follow camera moves.

`docs/intel-arc.md` has the experiments behind every line above, including what was ruled out.

## Launchers and tools

| Script | What |
|---|---|
| `scripts\accelatron-setup.ps1` | build + preload, once |
| `scripts\accelatron-play.ps1` | preload, then start the game (`-RayTracing low/medium/high/off`, `-FrameGen 3x/4x/2x/off`, `-Profile Lean/Balanced/Fast`, `-Ambient`, `-NoTwin`, `-NoXess`, `-Capture`) |
| `scripts\preload-intel.ps1` | the preload by itself (`-SkipTextures`, `-TextureGB`) |
| `scripts\saves.ps1` | back up, `-List` or `-Restore latest` the game's saves and settings |
| `scripts\play-intel-lowmem.ps1` | the Intel launcher the above call (log, memory timeline and the files read to `logs\`) |
| `scripts\intel-sweep.ps1` | unattended experiments with a table of what survived, textures waiting, free RAM, with `-WorldSeconds` and `-Capture` |
| `scripts\intel-mesh-bisect.ps1`, `intel-fuzz.ps1`, `mesh-census.py` | the tools of the mesh-hang investigation |

Credits: VIctory by Marvisak and its forks (VIctory-Belobug-AMD, fxceless/victory-fork, VIctory-NVIDIA and others:
commits keep their authors), Intel's XeSS SDK (not included).

---

## Upstream notes: VIctory on an RX 7900 XTX

The rest of this file is the AMD fork's own README, kept as it was.

### The goal

**A stable 30 fps or more without ray tracing, then as high a frame rate and as
low frame times as the PC allows**, on an AMD RX 7900 XTX first and on PCs with
32 GB (later 16 GB) of RAM.

The way there is **porting, not emulating**: patching the title's renderer so it
behaves the way a PC renderer does, rather than having the layer watch and copy
the console's shared memory every frame. Shaders are translated ahead of time
into a versioned store that is kept between builds. Ray tracing stays optional
and off by default. The picture comes after the frame rate: texture pop-in and
lighting that is too bright or too dark when walking indoors are next in line.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher.

## Where it stands (2026-11-26)

Tested on one machine only: Windows 11, Intel i9-12900K, 64 GB RAM, Radeon
RX 7900 XTX, ray tracing off.

| | |
|---|---|
| City street, Series S profile, renderer patches 1, 2, 5, 6 and 7 on | about 45 ms a frame (about 22 fps, 44.9 ms in run merge-5) |
| Same, patches 1, 2, 5 and 6 | 45.6 ms, p95 47 ms |
| Same, patches 1, 2 and 5 | 47.3 ms (about 21 fps), p95 49 ms |
| Series X profile, patches 1+2 | about 53 ms (about 19 fps) |
| Same scene before the patches | 57-75 ms (13-17 fps) |
| Shaders the title uses that translate | all of them (25,790 of 25,985; the rest are unused geometry shaders) |
| Memory | about 30 GB of private memory, 10.5 GB of VRAM: **64 GB of RAM recommended** for now |

It started at 280 ms a frame in the same scenes three days earlier. What sets
the frame now is the one thread that submits the title's work to the card
(about 40 ms); the card itself needs about 36 ms and now waits about 7 ms a frame with nothing queued.

### Reports from other GPUs

| GPU and build | What the contributor observed |
|---|---|
| Radeon RX 9060 XT (16 GB), `cd8dfc0` with local changes | In the same Series X interior at 1080p, the game averaged 19.8 fps with ray tracing off and 15.6 fps with it on. Indirect lighting showed white patches and dark smears. [Run settings and results](https://github.com/Belobug/VIctory-Belobug-AMD/issues/313) |
| GeForce RTX 3090 (24 GB), `a-publier@cd8dfc0` | The prison rendered. Two warm Series S runs averaged 545 and 532 ms per frame. The contributor reported 10.0 and 10.2 GB of VRAM in those runs. [Run settings and results](https://github.com/Belobug/VIctory-Belobug-AMD/issues/333) |
| Intel Arc B580 (12 GB), revision unreported | Startup and initial menu navigation worked. Further menu interaction slowed to about 0.7 fps before D3D12 device removal. [Crash report](https://github.com/Belobug/VIctory-Belobug-AMD/issues/98) |

The 10.5 GB of VRAM in the RX 7900 XTX table is the usage reported for that run.
Memory use and frame time depend on the scene and settings. The [ray-tracing notes](docs/fork-ray-tracing.md)
describe which lighting paths run and the remaining rendering issues.

### Renderer patches (off by default while they are tested)

| Switch | What it does |
|---|---|
| `VICTORY_PORT_CONSTANTS=1` | The title's 174 MB constants heap is read by the card where the title writes it: no uploads, no fills |
| `VICTORY_PORT_DESCRIPTORS=1` | The title's descriptor-table stores are patched (byte-checked) to report the slots they write, instead of a scan of ~600,000 slots a frame |
| `VICTORY_PORT_CBV=1` | Translated shaders read constant buffers in place as raw bytes (~22,000 fills a frame to none; -4.7 ms) |
| `VICTORY_PORT_GUARD=1` | The write guards' lock is shared by faults and refreshes, with a claim per 64 KiB block; the submission's planning runs beside it (title threads' waits 29 ms to ~2 ms a frame; -2 ms) |
| `VICTORY_PORT_JOURNAL=1` | The heaps' records are asked for at the title's submit, and the journal's notes are split into 64 parts with locks of their own (the submit thread's waits ~5 ms + 1 ms to ~0.3 ms; -1 to -3 ms) |

### Other switches

| Switch | What it does |
|---|---|
| `--console series-s` | The Series S profile: 1080p output, about 5 ms faster, a softer picture |
| `VICTORY_OUTPUT=1920x1080` | The title renders to that output size itself (Series X profile; about 16 ms less card time) |
| `VICTORY_FRAME_INTERVAL_MS=16.667` | Lets the title go above 30 fps (menus and videos reach 60; the game's clock stays right) |
| `VICTORY_AMBIENT_SETTLE` | How fast light settles after walking indoors (on by default, `250,3`; `0` turns it off) |
| `VICTORY_TEXTURE_STORE=1` | Converted textures kept between runs (about 8 ms a frame for now: off) |
| `VICTORY_KBM_GTA=1` | Optional GTA V PC-style keyboard and mouse mapping on the stand-in pad: `F2` or `` ` `` (`~`) toggles mouse-look and auto-hides the cursor while locked (`Esc`/`P`/focus loss unlocks and restores it), LMB/RMB = RT/LT, MMB/`C` = R3, `Shift` = A, `Space` = X, `R` = B, `F` = Y, `Tab` = LB, `Q` = RB, `Ctrl` = L3, `E` = D-pad Right, `V` = View. Tune with `VICTORY_MOUSE_SENS` (default `1.0`) and `VICTORY_MOUSE_INVERT_Y=1` (or pass via `scripts\play.ps1 -More @{VICTORY_KBM_GTA='1'}`) |

What is known to be wrong:

- Trees, signs and far objects flicker in the distance in some places.
- Lighting is too bright or too dark after walking indoors, until the title has
  run for a while; rooms with little direct light are too dark without `-RayTracing`.
- Textures of what just came into view appear late while the title streams.
- The first run of a new build stutters while the driver makes pipelines
  (`victory warm` makes them ahead).
- Recording a frame in the world makes the title's own watchdog end it.

## How to run it

You need Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with shader
model 6.6 and mesh shaders, Rust (the toolchain is pinned), the MSVC build
tools, and your own dump of the title.

```powershell
git clone https://github.com/avatarmanz/VIctory-7900XTX
cd VIctory-7900XTX
copy victory.example.toml victory.toml      # then set your paths, outside this folder
cargo build --locked --profile diag -p victory --features diagnostics
scripts\play.ps1 -Exe <path of your copy's executable>
```

The launcher requests light device removal diagnostics (DRED) by default with
`-Build diag`. DRED requires `--features diagnostics`. For a release binary
built with that feature, request DRED with
`-Build release -More @{VICTORY_D3D12_DRED='light'}`.

`scripts\play.ps1 -Safe` leaves out the newest, faster ways; try it first when
something is wrong. `-RayTracing` turns the title's ray-traced indirect light on.

On an 8 GB card with 32 GB of RAM (an RTX 5060 with a Ryzen 5 3600, say) use
`scripts\play-nvidia.ps1` instead: Series S profile, the renderer patches, memory
limits and thread counts for that PC. Why and how, in Portuguese:
[docs/nvidia-rtx5060.md](docs/nvidia-rtx5060.md).

For PC FSR 4.1.2, set `[paths].fidelityfx_dir` in `victory.toml` or
`VICTORY_FIDELITYFX_DIR` to the folder containing AMD's signed
`amd_fidelityfx_upscaler_dx12.dll`. Use the DirectX 12 upscaler in
`Kits/FidelityFX/signedbin`. [AMD FSR SDK 2.4.0](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/signedbin)

`scripts\play.ps1 -Exe <path> -Fsr4K quality` selects 2560×1440 input for
the retail 1.0.2.1 Series X 4K SDR profile. `balanced` selects 2258×1270
and `performance` selects 1920×1080. All three output 3840×2160. With
`victory run` directly, set `VICTORY_FSR_4K` to the preset name.
AMD's SDK offers FSR 4.1.2 for some cards only. Where it does not, the
newest FSR 3.1 it offers is used in its place and the log says so; its
picture differs from FSR 4's. Where it offers neither, the run stops
before the title starts and names the versions that were offered.
The log reports the provider at context creation and the actual input and
output sizes at the first successful temporal dispatch. The title profile
and PC FidelityFX bridge were ported from [DexNom/VIctory](https://github.com/DexNom/VIctory/commit/ab34a8b21477c94da2a6cf07249138e8bc84602e).

On a hybrid-graphics PC, the runtime and offline pipeline checks prefer a
high-performance adapter with Shader Model 6.6. The runtime logs its adapter
name, PCI vendor and device IDs, and dedicated VRAM. Set
`VICTORY_D3D12_ADAPTER` to a zero-based DXGI index or part of the adapter's
name to select it explicitly. With the launcher, pass
`-More @{VICTORY_D3D12_ADAPTER='NVIDIA'}`.

Before the first run, ahead of time (both can be stopped and go on later):

```powershell
target\diag\victory.exe shaders <the shader archives>   # every shader translated, minutes
target\diag\victory.exe warm --used                     # pipelines earlier runs drew with, for a new driver or build
```

Intel Arc / shared-memory GPUs: [docs/intel-arc.md](docs/intel-arc.md).

Commands, debugging switches and upstream's own description:
[docs/README-fxceless.md](docs/README-fxceless.md). Every `VICTORY_...` switch is
described in a comment where it is read.

## What is different here

In short; the reasons and the measurements are in [docs/findings.md](docs/findings.md).

- **List calls are written down, not carried out, on the title's threads**
  (`VICTORY_THIN`): eight threads of ours translate them.
- **Submissions are prepared by a thread of ours and joined**
  (`VICTORY_ASYNC_SUBMIT`, `VICTORY_JOIN_PARTS`), with what can be spread over
  threads spread: refreshes, compares (AVX2), descriptor records, landings.
- **What shaders wrote comes back beside the write guards**, by the dwords that
  changed, on a thread of its own (`VICTORY_RELAY`, `VICTORY_LAND`).
- **Buffer fills that need bytes still on the card are done on the card**
  (`VICTORY_CARD_STEPS`) instead of waiting for it.
- **The title's writes are caught more cheaply**: one view opened at a fault,
  blocks that rest, places in the title's code that look before they write.
- **Textures go up on a copy queue of their own** and a slot shows one only after
  its upload ran, which also ended a device loss that came every 15 minutes or so.
- **Boats float**: textures that shaders write and the title's CPU reads go back
  to title memory (from fxceless and Geckomacabre, on by default here).
- **Frame record and replay** with per-pass times and shader variants compared
  turn by turn ([docs/replay.md](docs/replay.md)).

## Credits

This is a tree of other people's work with more on top. The history is kept, and
commits taken from elsewhere name the commit and its author.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork
  this one started from, and the people whose pull requests it carries.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes,
  cube gradients, sparse textures.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**:
  the ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over
  every view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's
  reads into title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **[XCL](https://github.com/ivall/xcl)** (GPL-2.0-only) was read for how the same
  title behaves under another layer; no code of it is here.
- This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not
covered is named in [docs/asset-policy.md](docs/asset-policy.md).
