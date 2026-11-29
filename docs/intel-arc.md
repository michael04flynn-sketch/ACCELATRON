# Running on an Intel Arc iGPU (shared memory)

Measured on one machine only: Intel Arc B390 (driver 32.0.101.8724), 31 GB RAM, Windows 11,
title dump 1.0.2.1, `--console series-s`, `diag` build. One run so far; treat every number as a
single data point.

## What the host reports

| Query | Value |
|---|---|
| Wave lanes (`WaveLaneCountMin` / `Max`) | 16 / 32 |
| `DedicatedVideoMemory` | 128 MB (a carve-out, not the card's memory) |
| Memory architecture | UMA true, cache-coherent UMA false, isolated MMU true |
| Local memory budget (DXGI) | about 9.2 GB at start; it follows free RAM and fell to 7.6 GB |
| Shared (non-local) budget | 0 |
| View heap | refused above 1,008,571 views; settles at 1,000,000 (`raw_twins=false`) |

The card's memory is the PC's memory. Free RAM is the real limit, not the VRAM figure.

## How to run

```powershell
cargo build --locked --profile diag -p victory --features diagnostics
target\diag\victory.exe shaders <the shader archives>
scripts\play-intel-lowmem.ps1 -Exe <path of your copy's executable> -Build diag -More @{VICTORY_PANEL='1'}
scripts\intel-sweep.ps1 -Exe <path of your copy's executable>     # the settings below, one run each, unattended
```

`-InPlace` and `-Probe` are no longer in the example: in place covered 350 MB of 6.8 GB of the
title's memory (the rest is page-pool view memory the host cannot open), and the probe only
reported that.

Close browsers, remote-desktop tools and anything large first. The launcher refuses to start
under 20 GB free RAM or 20 GB free commit (`-MinFreeGB`, `-MinCommitGB`, `-Force` overrides).

Each run writes `logs\victory-<time>.log` and `logs\victory-<time>.mem.csv` (free RAM, free
commit, `victory.exe` working set and private bytes, once a second). The newest 20 are kept.

## Known result (2026-11-27)

The run reached the first world frame (frame 1217, 54 s in) and ended there. Inside that
frame free RAM fell from 17.9 GB to 2.9 GB: about 3.2 GB of shared buffer copies (4,183
buffers), a 2 GB title-filled texture, and GPU memory use rising from 5.1 to 8.1 GB of an 8.2 GB
budget. A host command list then failed to close with E_OUTOFMEMORY (0x8007000E) and the
device was removed (exit code 0x887A0005).

- `-InPlace` placed 352 MB and turned down 237 windows (page-pool view memory, which the host
  cannot open as a heap). It did not reduce the burst.
- The FSR4 passes fall back (`DeserializeComputePipelineStateX FAILED`) and the host policy
  refuses `amd_fidelityfx_upscaler_xbox.dll`. Expected on this hardware; not a cause.
- 198 shaders do not translate: 195 containers with no vertex, pixel, compute or mesh program,
  and 3 with a lane mask exchanged where not every lane runs (cause on Intel not established).

## Second run (2026-11-27, with `-Probe` and the memory timeline)

Same end, 45 s in, frame 1034: command list failed to close with E_OUTOFMEMORY, device removed.

- `victory.exe` private bytes grew from 7.3 to 14.1 GB (working set 6 to 17.9 GB) in the last
  10 s. Free RAM at the end was still 4.6 GB and free commit about 30 GB: not a RAM or pagefile
  limit. The limit is the GPU's local memory budget, which was 9,208 MB and moved between 8,092
  and 8,599 MB as free RAM fell.
- Card use went from 5.4 GB to 8.1 GB in about 2 s: shared buffer copies from 0.35 to 3.1 GB
  (the pass that makes buffer views ready for shaders that pick them by index: 77,216 views,
  4,010 copies, 1,930 MB), on top of 2.9 GB of texture blocks and 2.1 GB of title-filled textures.
- Census of title memory (`-Probe`): 42,632 views of physical pages (6,826 MB), 42,626 of them one
  64 KiB page; four reserved sections (220, 297, 185 and 3,977 MB) that the host refuses as heaps.
  Only 2 of 12 MB of private committed memory could be opened. So `-InPlace` cannot cover the
  title's memory here (77 windows, 368 MB placed, 488 turned down).

Change made for it: on a UMA GPU the always-allowed texture host copies start at 1 GiB instead of
2 GiB (`VICTORY_TEXTURE_FLOOR_MB` sets it). That is about 1 GB less before the burst; not
measured yet.

## Third run (2026-11-27, with the 1 GiB texture floor)

Ended at 36 s, frame 734, before the first world frame, so the floor change is still untested.
Cause: a panic in the performance panel (`VICTORY_PANEL=1`), `clamp(0, -156250)` in the per-core
CPU meter: a core's counters went backwards between two looks (a parked core on a hybrid CPU).
A panic there cannot unwind and aborted the process (exit 0xC0000409). Fixed: such a look counts
as an idle core, and a panel failure is caught and logged instead of ending the run.

## Fourth run (2026-11-27, panel fixed, 1 GiB texture floor)

Reached the first world frame (frame 1001, 53 s) and ended with the device removed (0x887A0005,
after 0x887A0006: a 3.4 s stall preparing one submission, with free RAM at 1.2 GB).

- This time the GPU's local budget was 14,978 MB, not 9,208 MB: on a UMA GPU it follows free
  RAM, so it is no limit worth going by. The card's own use peaked at 9.0 GB, well under it.
- The limit was physical RAM. `victory.exe` working set went from 6.4 GB to 19.8 GB (private
  bytes 7.5 to 15.6 GB) in about 15 s; free RAM from 13.6 GB to 1.2 GB, with Memory Compression
  active. Before the run there were 20.8 GB free.
- Of that growth the card's accounting explains about 3.4 GB; the rest is title memory touched
  as the world loads, which the host does not control.
- The 1 GiB floor did not hold the title-filled texture copies down (2,451 MB were made): the
  layer's rule beyond the floor goes by the budget, which was large.

Changes for it, in the launcher: `-TextureCapMB` (default 1024, sets `VICTORY_TEXTURE_BUDGET_MB`)
and `-MinFreeGB` 23. Not measured. With 31 GB of RAM this machine is at the edge: the title needs
about 20 GB of working set by the first world frame.

## Fifth run (2026-11-27, texture cap 1024 MB, 25.9 GB free before)

Reached frame ~1000 (53 s) and ended again, but this time not for memory: working set 18.3 GB,
free RAM never under 6.9 GB, no E_OUTOFMEMORY. The device was removed as HUNG (0x887A0006, then
0x887A0005) after the submitting thread spent 3.3 s preparing one submission, with 13 submissions
sent ahead. Windows' default timeout (`TdrDelay` 2 s, default here) resets a GPU that works that
long on one piece of work; whether the world's first frame is that slow on this iGPU is not
established. The log said "no breadcrumbs" because the Intel launcher did not set
`VICTORY_D3D12_DRED` (scripts\play.ps1 does).

Changes: the launcher sets `VICTORY_D3D12_DRED=light` by default (`-Dred off|light|faults`), has
`-D3dDebug`, and after a run reads its log: on 0x887A0006 it prints the `TdrDelay` registry
command (to run elevated by hand; the launcher changes no system setting) and on 0x8007000E it
points at the memory timeline. Pipeline-library notes: 40 of 61,293 pages of the 251 MB library
read as zeros and some pipelines were remade ("The parameter is incorrect", 0x80070057); not
shown to matter.

## Sixth run (2026-11-27, device-removed data on)

Ended at 64 s, frame 1252, hung device (0x887A0006) again; RAM was fine (free never under 6.2 GB
until the process died, working set 18.6 GB). `TdrDelay` is not set on this machine (2 s).

- DRED names the list: list 448 of 689 had finished 53 of its 86 commands. The commands around
  the stop are indirect mesh executions (kind 10, max 1), for example
  `[mesh 3c067b199b10fea2, pixel 3ec62ecabb36f1d2]`, `[mesh 85eaffa59a3a6ecf, pixel b352dd911b665364]`,
  `[mesh 53a2a19cf91c6088, pixel 8b901a7fb38c169b]`. The device-removed report gives the page of
  each command's view slots; those slots are placed buffers in title memory.
- Frames at that point took 0.35 to 3.1 s (frame 1244: 3.1 s); the removal came 3.6 s after frame
  1252 began, with the submitting thread 3.3 s into one list. So a single list running past the
  2 s timeout is the likeliest reading, but a bad command is not excluded: the data does not say
  which. The test that tells them apart is a larger `TdrDelay` (30): if the run then goes on, it
  was slowness.

The launcher now notes a low `TdrDelay` before the run (read-only) and prints the first command
the device-removed data names after a hang.

## Seventh run (2026-11-27, `TdrDelay` 30 read by the host)

Ended at 58 s, frame 1142, hung device (0x887A0006) again. Both runs with device-removed data
(the sixth and this one) name the same draw as the first command that did not finish:

| Run | List | Done / recorded | First unfinished command |
|---|---|---|---|
| sixth | 448 of 689 | 53 / 86 | 53: `[mesh 85eaffa59a3a6ecf, pixel b352dd911b665364]` |
| seventh | 485 of 735 | 48 / 90 | 48: `[mesh 85eaffa59a3a6ecf, pixel b352dd911b665364]` |

It is an indirect mesh execution (kind 10, max 1) that reads a 43 MB placed buffer (895,654
elements of 48 bytes) and a 998,400-byte one; the commands around it (`3c067b199b10fea2`,
`53a2a19cf91c6088`, `8321022826281144`) use the same views.

- The same draw in two runs points at a fault in that draw, not at load. The hang was reported
  3.2 to 3.7 s into the list in every run, including this one with `TdrDelay` 30 in the registry;
  whether that value was in force in Windows (it is read at start-up) is not known, so slowness is
  not ruled out by this alone.
- `lower.rs` marks a known gap (`mesh_prologue`): a mesh shader whose outputs pass the host's 32 KiB
  even at its lane count is emitted anyway ("drivers take them; refuse them here if one hangs").
  Whether `85eaffa59a3a6ecf` is such a shader is not established.

Experiments, both in the launcher: `-MeshStrict` is on by default (`-NoMeshStrict` turns it off;
`VICTORY_MESH_OUTPUT_STRICT=1`): such shaders are refused and their draws dropped. `-SkipPipelines
85eaffa59a3a6ecf` skips that shader's draws (diag build) to test whether it is the one. After a hang
the launcher prints the first unfinished command and its pipeline from the log.

## CPU and GPU load (from the seventh run's frame statistics)

Last statistics block before the hang (frames of roughly 0.3 s, so about 3 fps):

- The card was about 25 % busy: 241.7 ms a frame with nothing of ours queued, 163.1 ms of it while
  the submitting thread was still preparing (the card idle behind it).
- The submitting thread spent 113 ms in the lists' steps and 90.7 ms waiting for flights; texture
  refreshes took 174.5 ms across threads, 148.9 ms of it waiting for the runtime to stop remapping
  title memory.
- 2,601 MB a frame of title buffer copies were compared on the CPU (2,579 MB snapshotted), 2,567
  MB of them in copies of 1 MiB or more. The log says `VICTORY_CARD_BUFFERS_MIN_MB=1` would have the
  card look there; the real limiter is the cap the launcher set, 128 MB (`VICTORY_CARD_BUFFERS_MB`).
- The process kept its threads on 4 fast cores of 16 (`our threads' processors`); the code has an
  opt-in for exactly this part (`VICTORY_FAST_WIDE=1`: four performance cores, eight efficiency
  cores on one cache, "not measured on a title yet").

So the frame is CPU-bound and the card idles. Changes, in the launcher and not measured: 
`VICTORY_FAST_WIDE=1` by default (`-NoFastWide`) and `-CardBuffersMB` 512 instead of 128. More
buffers on the card means more system memory used (written buffers count twice), so watch
`.mem.csv`. After a run the launcher prints the last card-busy figure and the MB compared on
the CPU; those are the two numbers to compare between settings. None of this can matter until a
run gets past the hang at the mesh draw above.

## Memory against CPU time: launcher profiles

What the seventh run (128 MB card buffers, 1024 MB texture cap, no wide helpers) reached before the
hang, from its log and `.mem.csv`: lowest free RAM 6.2 GB, peak `victory.exe` working set 18.0 GB,
card use 8.3 GB at frame 1132 (budget 14,978 MB, which follows free RAM on this GPU). Of that
8.3 GB: 3.2 GB shared buffer copies (4,622 buffers), 1.8 GB texture blocks, 2.1 GB host copies
(1.0 GB of them title-filled textures, now capped), 0.7 GB upload buffers, 0.3 GB staging.
The 1024 MB cap did what it says: title-filled texture copies 2,451 MB (uncapped, fourth run)
against 1,039 MB.

CPU time and memory pull the other way. A card copy of a title buffer keeps a CPU-side copy and a
card-side copy (a third, "before", when shaders write it), all system memory on this GPU, in return
for the card comparing it instead of the CPU (2.6 GB a frame were compared on the CPU). So the
launcher has `-Profile Lean` (128 / 768 MB: least memory), `Balanced` (512 / 1024, default) and
`Fast` (1024 / 1536), setting `-CardBuffersMB` and `-TextureCapMB` unless they are passed. After a run
it prints the lowest free RAM and peak working set next to the card-busy and CPU-compare figures, so
two profiles can be compared on the same four numbers. Which profile is better on this machine is
not known: no run has lived long enough to measure frame time.

## Eighth run (2026-11-27, Balanced profile, mesh-output strict on, `TdrDelay` 10)

Ended at 65 s, hung device again, at the same draw: list 572, 48 of 88 commands done, first
unfinished command 48 = `[mesh 85eaffa59a3a6ecf, pixel b352dd911b665364]` (third run in a row).

- The wait before the reset scaled with `TdrDelay`: the submitting thread was 11.9 s into its list
  with the value at 10, against 3.3 s at the default 2 (the seventh run's 3.2 s with 30 in the
  registry was too short for the value to have been in force). So the draw does not finish at all:
  a real hang, not a slow frame.
- `VICTORY_MESH_OUTPUT_STRICT=1` changed nothing: no mesh shader was refused and the same draw ran.
  The shader is not an output-size overshoot.
- Same list, in flight around it: `3c067b199b10fea2`, `53a2a19cf91c6088`, `8321022826281144`.

What the profile did (this run against the seventh, last statistics block of each):

| | Seventh (128 MB card buffers, no wide helpers) | Eighth (512 MB, `VICTORY_FAST_WIDE=1`) |
|---|---|---|
| Card busy | 22 to 25 % | 48 to 67 % |
| Title buffers compared on the CPU | about 2,500 to 2,600 MB a frame | about 140 to 170 MB a frame |
| Threads | 4 fast cores | 4 fast, 12 wide, of 16 |
| Lowest free RAM / peak working set | 6.2 / 18.0 GB | 5.7 / 18.9 GB |

So the CPU side moved as intended and the cost was about 0.9 GB more working set. Frame time was
not measured (the log does not carry it; the panel does).

Launcher: `-MeshTest` passes the project's own search for what stops the card
(`VICTORY_MESH_TEST`, `draw.rs`): `scissor` runs the mesh shaders but rasterises one pixel (a hang
that stays is the mesh shader itself, one that goes is what its triangles cover), `skip` issues
no mesh draw, `keep:<digit>` keeps only shaders whose hash ends in that digit. After a hang the
launcher prints the three next steps for the named command.

## Ninth run (2026-11-27 01:08, Balanced, `TdrDelay` 10): into the world, textures missing

The first run that lived into the game: 125 s, 1,543 frames; about 35 s of loading screens at 30 fps,
then the world at 6.6 s and 3.7 s a frame (0.2 to 0.3 fps). Ended with the device removed again,
this time at a different draw: list 339 (the 25-list submission had been prepared for 16.4 s, the
reset came with `TdrDelay` 10), 44 of 73 commands done, the first unfinished one among eight mesh
pipelines (`[mesh a26422c01dcf5612, pixel 6a3a8d3fe52b4eab]`, `[mesh 3b408d7e675fddc5, ...]`, ... and
a vertex one). So mesh draws hang on this GPU at more than one place, not at one shader only.

Why the textures were missing, from the log:

- `VICTORY_TEXTURE_BUDGET_MB=1024` (the launcher's cap) is a hard stop. Title-filled copies reached
  1,088 MB, then "passes that made none for lack of room: 599" and "2,930 title textures have no host
  copy yet (5,632 MB of title memory)". Nothing was let go to make room, because the sweep goes by
  the card's budget (14,978 MB) and the card was at 8.5 GB. Fixed: no hard cap by default.
- Waiting on the runtime: "texture refreshes per frame, all threads: 13,519 ms, of them 13,486 ms
  waiting for title memory to hold still (the runtime remapping it)". `texture.rs` describes this
  exact case and its remedy, `VICTORY_TEXTURE_NO_WAIT=1`, which `scripts\play.ps1` sets and this
  launcher did not. Now on (`-TextureWait` restores the wait). Textures may arrive a frame later.
- Dropped draws (the frame line says 4,180 at worst, 1,466 later): 1,457 a frame are the ray-tracing
  builder, which is off. The rest are compute passes: `477b52e73ddeb6f2`, `17af85f170e66f30`,
  `8b437ab61d8008fe` do not translate ("a lane mask exchanged where not every lane runs is not
  supported", the three of the first shader run), and `02384a60fda6f2d0`, `2da4beb386509b77`,
  `369cbe906ea72764` translate but the host refuses them (`0x80070057`). Six compute passes missing
  from every frame can explain some of the see-through geometry. `-D3dDebug` (needs the Graphics Tools
  feature) names why the host refuses the three; the three lane-mask ones need translator work.

The memory limit on this GPU is the free RAM, not the card's budget (the system's figure follows
free RAM: 9,208 MB in one run, 14,978 MB in another). The host now works the budget out as the
system's or, if less, what the process uses plus the free RAM less a reserve
(`VICTORY_UMA_RESERVE_MB`, set by the profile: 4,096 / 3,072 / 2,560 MB). The texture queue and the
sweep that lets idle copies go both use it, so copies stop and idle ones go before the PC runs out.
The profiles are Lean (cap 2,048 MB, 70 %), Balanced (no cap, 85 %, the default) and Fast (92 %).
None of this has been run in game.

## Tenth run (2026-11-27 01:33): textures better, frames 4 to 6 times faster, still the same end

The ninth run's two texture causes are gone. Ended at 117 s, frame about 2,256, hung device again.

- Waiting on the runtime: "texture refreshes ... waiting for title memory to hold still" is 0.0 ms
  (13,486 ms before), with `VICTORY_TEXTURE_NO_WAIT=1`.
- Copies: 21,930 title-filled host copies alive, 2,202 MB (10,760 and 1,088 MB with the hard cap),
  "passes that made none for lack of room" 8 to 19 (599). The host's budget line shows it working:
  "the card's budget is taken as 12,182 MB, not the system's 14,978 MB (in use 9,549 MB, free RAM
  5,705 MB, reserve 3,072 MB)".
- World frames: 1.0 to 1.2 s (3.7 to 6.6 s before), the card about 23 % busy. Lowest free RAM 4.5
  GB, peak working set 20.8 GB.
- Still 5,192 to 5,610 title textures (5.9 GB of title memory) with no host copy: the queue is at
  its room again (used 9.6 GB against 85 % of 12.1 GB). The limit on this machine is RAM, and the
  rest of the 9.5 GB in use (3.0 GB shared buffer copies, 3.2 GB texture blocks, 1.3 GB upload
  buffers) is not the textures'.
- The end: list 100 stopped at command 35, direct mesh dispatches (`a mesh dispatch of 1 groups`) of
  `[mesh 45ace4127ac61cfd]` and its siblings, which are `MS_VS_CascadeShadows_draw_65459485_Wrapped`
  (mesh-only, depth-only shadow cascade draws). The earlier hangs were `MS_VS_TransformD_c5fd36bb`
  and `MS_VS_Transform_4dbafe93` (indirect, with a pixel shader). So the hang is in mesh draws
  generally, at changing places.
- A pattern in all four runs with device-removed data (7th to 10th): the title's FidelityFX FSR4
  passes were created at world entry ("FFX FSR4 ACO: DeserializeComputePipelineStateX FAILED ...
  falling back to NewBE"), 9.7, 20, 33 and 27 s before the device was removed, never after. The 17
  compute shaders they run are not in the title's files (the loader builds them at run time) and the
  same 17 hashes appear in every run; three more of them do not translate. Whether they have
  anything to do with it is not known: a stray write of one of them would corrupt memory the later
  draws read, and no page fault is reported (DRED has none for any run).

### Offline, from the title's files (shaders.rpf, `victory.exe translate` on this GPU)

None of this needs the game running. `VICTORY_TRANSLATE_ONLY=<hashes>` translates just those
shaders, `--pipelines` makes their host pipelines on this GPU, `--validate` runs dxil.dll over
them, `VICTORY_EMIT_DUMP=<dir outside the repo>` keeps the DXIL, and `dxc -dumpbin` (Windows SDK)
reads it. `victory.exe shader-info -v` lists every shader by the hash a run's log uses.

- 26,503 containers (614 duplicates), 26,084 programs: 12,056 pixel, 2,191 vertex, 8,765 mesh and
  2,682 compute shaders. All translate.
- The mesh shaders that hang are well formed: no barriers, `SetMeshOutputCounts` first and
  uniform, outputs within the limit (one position, 128 vertices and primitives), and the host's
  pipelines for them are created by this driver (checked for `45ace4127ac61cfd`, `d42a640660651285`,
  `85eaffa59a3a6ecf`, `3c067b199b10fea2`). Nothing in the DXIL points at the hang.
- `VICTORY_MESH_OUTPUT_STRICT=1` refuses 71 mesh shaders: the character families
  `MS_VS_PedTransform*` and `MSNC_VS_PedTransformSkin*` with Fire, Decals and Transmission variants.
  Without it they are emitted and the driver creates their pipelines (the validator says their
  outputs pass 32 KiB). Three runs with it on hung all the same, so it is off again in the launcher
  (`-MeshStrict` turns it on).
- 195 geometry-stage programs (`GS_VoxelizeGeneric`) do not translate; the title does not use
  them on this path.
- Of the 2,682 compute programs 1,261 are translated for waves of 32 and 28 stay pinned to a wave of
  64, which this GPU (waves 16 to 32) refuses at pipeline creation with "The parameter is
  incorrect": they are the passes dropped every frame. Families: GpuParticleEmit
  (`CS_Emit_Dynamic_Model_*`, `CS_EmitCounts_Dynamic_Edge`), GpuParticleUpdate `CS_Visibility`,
  vfx_triangleClip (`CS_CollectTriangles*`, `CS_DefragHeap_ComputeRelocations`), proj_decal_trail
  (build, pack, update, defrag), water_shading `CS_TransmissionVolumetrics*`, alphaResolve
  `CS_AlphTransmissionPrefilterMip`, hair shadow masks (`..._SampleHairScreenSpace`) and
  `CS_SpawnLiquidTrail_SampleDecalRaycastTriangleTest`. Missing: GPU particles, decal trails,
  volumetric transmission (water), hair shadows. The translator keeps 64 for them because they
  share LDS inside a console wave without barriers, read lanes (`v_readlane`, `v_mbcnt`) or use lane
  masks as data; making them run in waves of 32 is translator work, not a setting.
- The log's "host pipeline refused" line now says "wave size 64" for such a program.

### Settings to tell the causes apart

`scripts\intel-sweep.ps1` runs settings one after another (each up to `-Seconds`, default 180) and
prints which ones survive (`-List` shows them: `default`, `base`, `skip-fsr4`, `no-relay`,
`mesh-scissor`, `mesh-skip`, `card-off`, `fallback-heaps`, `no-getdims`, `all-three`, `no-sweep`,
`mesh-shadows-only`, `mesh-no-shadows`, `shadows-fence`, `shadows-zero`, `skip-40`, `gbv`, `lean`,
`uma-off`). It closes a run still alive at the limit and counts it as survived when the game had got
into the world (frames of 100 ms and more; a run that stayed at the front end at 30 fps says
`no world` and proves nothing: 4 runs of one session did), and leaves a `sweep-<time>.txt` and
one log with a memory timeline per run in `logs\`. `scripts\intel-mesh-bisect.ps1` halves the mesh
shaders by the last digits of their hashes (`VICTORY_MESH_TEST=keep:<digits>[:<digits>]`).
`VICTORY_MESH_TEST=only:<hash>,<hash>` draws just those mesh shaders.

## The session of 2026-11-27, runs 11 to 40: what stops the card, and what does not

26 of the 27 runs that issued the title's mesh draws ended in a hung device (0x887A0006; "device
removed" 0x887A0005 with the debug layer) 56 to 147 s after the process started, soon after the
world's first frames (the 27th ran a filter that kept only the shaders whose hashes end in 00, 10, 20
or 30). The three runs with `-MeshTest skip` ran on to the limit in the world (187 s, 200 s and 200 s,
frames 2835, 2577 and 1720, 17 GB private). So the launcher, and the host on an Intel adapter, skip
mesh draws unless told otherwise (`-MeshTest off`, `VICTORY_MESH_TEST=off`): the world's meshes are
missing, the run is stable.

| Setting | What it tests | Result |
|---|---|---|
| `-SkipFsr4` | the FSR4 compute passes | hung, 73 s |
| `VICTORY_RELAY=0` | submissions sent ahead, the copy-back thread | hung, 63 s |
| `-MeshTest scissor` | what the mesh triangles cover (one pixel rasterised) | hung, 68 s |
| `-MeshTest skip` (3 runs) | all mesh draws | **survived** 187 s, 200 s, 200 s |
| debug layer, full device-removed data | validation errors, the stopped command | hung, 86 s; see below |
| `VICTORY_CARD_BUFFERS=0`, `VICTORY_FALLBACK_HEAPS=1`, `VICTORY_NO_GETDIMS=1` together | the three findings of the debug layer, and `getDimensions` of a picked descriptor | hung, 123 s |
| `VICTORY_SWEEP=0`, `VICTORY_TEXTURE_SWEEP=0` | host copies given back while a view still shows them | hung, 56 s |
| `-MeshTest keep:0:4` (hash ends in 40: 6 mesh shaders) | the bisect's bucket, alone | hung, 2 runs |
| `-SkipPipelines` of those six | a single bucket as the cause | hung, 65 s |
| `-MeshTest only:` the four `MS_VS_CascadeShadows_draw` shaders | the simplest family: depth only, one position, 628 lines of DXIL | hung, 78 s |
| `-SkipPipelines` of those four | | hung, 68 s |
| shadow shaders only, a barrier on all work and memory after each dispatch (`VICTORY_MESH_FENCE=1`) | draws overlapping each other or other work | hung, 86 s |
| shadow shaders only, dispatches with zero groups (`VICTORY_MESH_ZERO=1`) | the pipeline's state and bindings alone | **survived** 200 s |

What follows from it:

- **It is the mesh shaders running, not any one shader.** Any subset of them stops the card: the four
  shadow shaders alone, everything but them, the bucket `40` alone, everything but it. The first
  unfinished command of the device-removed data is a `DispatchMesh` (1 group of `45ace4127ac61cfd` in
  two runs, with the dispatches before it done), an `ExecuteIndirect` of an indirect mesh draw
  (kind 10), or the `CopyTextureRegion` that follows the barrier after such draws (the barrier before
  it had finished, so the copy itself, or what it waits for, is what stopped); the list position is
  the same in every run that draws the same shaders (command 27 of the list with
  `MS_VS_BreakableGlassNoCrack` in five of the bisect's runs).
- **Not the load**: 1,500 to 8,400 mesh groups a frame (the largest dispatch 216 groups), no
  refusals by the indirect budget. Not rasterisation (one pixel), not the amount of overlap (a
  barrier after every dispatch), not the order of events (no relay), not the FSR4 passes, not the
  sampler heap, the card copies, the heap's `getDimensions`, nor anything let go early.
- **Not the pipeline's state alone**: with zero groups everything is bound and set, and the run lives.
  (The driver may skip an empty dispatch altogether, so this does not rule out the state changes that
  go with a draw that runs.)
- **The debug layer** (191 messages in the run) found three things, none the cause (the run with all
  three put right still hung): `SetComputeRootSignature` before any sampler heap was bound, 114
  times (id 1419; `VICTORY_FALLBACK_HEAPS=1` binds a heap of one slot); 59 root SRVs of "title buffer
  ... on the card" read while still in `COPY_DEST` after the copy that fills them (id 538;
  `VICTORY_CARD_BUFFERS=0` keeps the copies in the PC's memory); and one vertex draw whose viewport
  (1920x1080) is larger than its target (1280x720; id 1378).
  (Four compute pipelines of wave size 64 are refused by the driver, as expected.)
- **GPU-based validation does not run the title**: with `VICTORY_D3D12_GBV=1` the title crashed 80 s in
  (`victory-image-....dll+0x23cf683`, a write to address 0), before any validation message about a
  shader.
- **The standalone test** `crates\victory-gpu\tests\mesh_fuzz.rs` (`cargo test -p victory-gpu --test
  mesh_fuzz -- --ignored --nocapture`, parameters in its header) dispatches the translator's own DXIL
  of such a shader (`MESH_DXIL=<file>`, from `VICTORY_EMIT_DUMP` of `victory.exe translate
  --validate`) on this GPU with the bindings the host gives it. It did not stop the card in any of: 40,000
  lists of 40 one-group dispatches over each of garbage, small values, zeros and ones (6.4 million
  dispatches); 20,000 lists with each of nine kinds of view in the tables (the right ones, never
  written, a null texture, a null buffer, a texture, typed, structured, unordered access, kinds
  crossed); the buffers in write-back PC memory with 4 and 12 CPU threads rewriting them while the
  card reads; vertex draws between the mesh dispatches (root signature and pipeline switches, the
  input assembler root flag); lists 250 ms apart for 100 s, and 120 ms apart for 65 s with 12 more
  CPU threads busy. So the shader, its bindings, the data in them, the memory kind and the CPU's
  writes are not enough. What the title's run has on top is not known (see below).

Frame cost with the mesh draws skipped (world, 3 fps): 275 to 337 ms a frame, of which 43 to 74 ms
preparing, 85 to 122 ms on the GPU and 73 to 145 ms copying back 41 to 44 MB of what the GPU wrote;
17 GB private. The copy-back and the GPU time are where a frame goes, not the CPU's threads.

The three launcher profiles in that stable mode (one run each, 220 s, 5-second statistics of the
world's frames, 2026-11-27 14:01 to 14:13; the scene is the same, the numbers vary between runs by a
third either way):

| Profile | Card buffers | ms a frame, median (mean) | RAM free at the end |
|---|---|---|---|
| Lean | 128 MB | 545 (801); copying back 303, preparing 288 | 1.8 GB |
| Balanced (default) | 512 MB | 136 (294) | 2.1 GB |
| Fast | 1024 MB | 125 (174) | 1.0 GB |

Lean is the slow one: with fewer title buffers on the card the CPU compares and copies them instead.
Fast is a little quicker than Balanced and leaves the PC 1 GB, which a browser can take: Balanced stays
the default.

## What was taken from VIctory-NVIDIA (2026-11-27)

[VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) is another fork of the same
host with a few months of its own fixes (GPL-3.0, like this one; the commits keep their original
authors). Its history was read commit by commit; what was taken, each with the tests that came with it:

| Commit here | What it does | What its author found (on their GPUs) |
|---|---|---|
| `cb109a3` (from fxceless/victory-fork#1324) | a dynamic descriptor slot goes back only to the host heap that handed it out (every heap has an id) | when a title frees a heap before the lists using it are reset and a new heap lands at the same address, resetting the old list freed the new heap's slots; two live lists then overwrote each other's descriptors (seen on NVIDIA) |
| `85efdc9` | the buffer comparisons are submitted as their own list after the state decay | title buffers that were promoted implicitly can decay to COMMON first: fixes D3D12 error 538 |
| `c2a8e69` (from fxceless/victory-fork#1266) | raw (byte-address) views stay inside their buffer: a range past the end is shortened, sub-dword and unaligned ones are fixed (`VICTORY_RAW_VIEW_CLAMP=0` restores the old behaviour) | the run's log now counts the cuts (`raw view clamp ...`): **0 in the world on this machine so far**, so on this GPU it is a guard, not a cure |
| `0ead72a` | a pipeline with static samplers is not loaded from the pipeline library (`VICTORY_LIBRARY_STATIC_SAMPLERS=1` restores) | a stored pipeline keeps the sampler-table places of the run that stored it; loaded in a run that made its samplers in another order it samples through other ones. On their 4070 SUPER that gave posterized light (the composite pass reading its colour-grading tables unfiltered). **Lighting, so worth having here too; not yet looked for on this GPU's screen** |

None of these cured the mesh hang (a run with mesh draws on hung at 74 s, as before). They are
in because they are correct and cost nothing measurable; they are not claimed as the fix.

Not taken, deliberately:

- **Downloading runtime DLLs** and the DLSS / frame-generation paths: NVIDIA-only, and a binary
  fetched at run time is not something to add to a repository that ships no binaries.
- **The wave-32 lowering** (`4f49709`, `89cfae2`, `eeb17cc`, `854f57f`, `3bcc96f` there): it is
  what would let the 28 wave-64 compute programs run on this GPU, but it conflicts deeply with the
  translator here, and their widened water programs left dark tiles on their own screenshots.
  Porting it blind would trade missing effects for wrong ones. Still to do, with a check against
  the offline survey (`victory.exe translate --validate`) after each step.
- Their launcher's settings are not copied wholesale: `scripts\intel-sweep.ps1` has them as
  experiments (`nv-all`, `nv-noawake`, `ambient`) so they are measured here before any is a default.

## What the screen shows, from the captured frames (2026-11-27 15:35, Balanced, mesh draws skipped)

`play-intel-lowmem.ps1 -Capture` (or `intel-sweep.ps1 -Capture`) saves the frames the host presents as
PNG files in `logs\frames-<time>\` (half size: a frame at every step the log reports, and the world's 2nd,
6th, 30th, 80th and later ones; diag build). One run, 230 s, 3,190 frames, about 630 of them in the world
(it began at frame 2,556, the first of 500 draws or more):

- **Textures that are drawn are there and sharp.** The loading-screen art (the flamingo cards, the
  key art with the house and the car) comes out in full detail at 960x540 (half of 1920x1080), the title
  cards' lettering is clean, nothing is pink, black or stretched.
- **The 3D scene is the part that is missing, not its textures.** The world starts with the title's
  night-time opening scene: the distant lights and the hair strands are drawn, but no head or body can
  be seen around the hair and the ground is dark noise (the frames are dark, so read this loosely).
  The op list of one world frame (`frame-2796-ops.txt`, 4,629 lines) has
  **898 mesh draws dropped (`VICTORY_MESH_TEST=skip`) against 34 ordinary vertex draws**, and 210 stages
  of the ray-tracing structure builder dropped (RT is off). So about nine draws in ten of a world frame
  are mesh draws, and with them off there are few surfaces left to put a texture on. Until the mesh
  hang is solved, "all textures show" cannot be checked on the scene itself.
- **Textures wait for memory in the world.** In that run: the card at 100 % of the budget the host
  allows itself (10,136 MB of 10,136 MB), 32,268 texture slots uploaded (1,376 MB), 18,822 waiting for
  room, 16,006 passed over because the title had unmapped their memory, and the 3,108 that had to wait
  for memory were shown 42 s late on average. The room is the PC's RAM: free RAM was 20 GB before the run
  and fell as low as 0.2 GB (the process peaked at 21.5 GB in memory). **That run overlapped a stress
  test another session was running on the same PC (some 6.7 GB and the same GPU), so the memory and
  waiting figures here are worse than a run alone would show; the picture and the draw census are not
  affected. Repeat it alone for clean figures.** About 8 GB of the PC was the desktop's (Edge 2 GB, the
  Claude app 2 GB, Defender, Windows; measured in another moment). Closing programs before the run is
  the one thing that gives textures more room.
- **A limit worth knowing about.** With `VICTORY_TEXTURE_MAX` unset the host caps a streamed texture's
  longer side at 1024, at 512 from 92 % of the card's budget and at 256 from 97 %. Here the budget is what
  the process uses plus the free RAM less the 3 GB reserve, so once free RAM is under about 3.4 GB it is at
  100 % and every texture *made then* is 256 pixels at most (the ones made earlier keep 1024). The sweep
  has `tex-512` and `tex-1024` to set it outright; the default is unchanged, because with no meshes on
  screen there is no scene to judge the sharpness on, and more pixels is more RAM that is not there.
- **One run in eight never leaves the front end**: the title sits on "ACCOUNT PICKER (Y) / PLAYER (A)" and
  waits for a button. The keyboard is the stand-in pad: **Enter is A**, Esc is Menu, Tab is View, X and Y
  are X and Y, the arrows are the D-pad (`gameinput.rs`). Press Enter on that screen; the sweep reports
  such a run as `no world`.

Newer Intel drivers: the release notes of 32.0.101.8991 (2026-08-25) list no mesh-shader, DX12 hang or
device-removal fix for Core Ultra Series 3 (their known issues name three games only); those of
32.0.101.8974 could not be fetched (HTTP 403). So a driver newer than 8724 is not known to cure the hang,
and no run here used one.
## The stress test with the title's load added (2026-11-27, evening)

`crates\victory-gpu\tests\mesh_fuzz.rs` has a second test, `the_titles_load_around_a_mesh_shader`
(`mesh_fuzz\load.rs`, `mesh_fuzz\hlsl.rs`; the switches are tabled at the top of `load.rs`), run one setting
after another by `scripts\intel-fuzz.ps1` (`-List` shows them; every run starts a copy of the test named
`victory.exe`, and the script holds that name with a placeholder for the whole list: `intel-sweep.ps1` refuses to
start a game run next to a process of that name, so no game run starts on the card meanwhile). Reading the
shadow shader's DXIL and the first test's setup showed what that test had not been doing:

- **The root constants.** The shader reads only words 9 (the table's place in the heap) and 12 (bit 28 picks a
  typed buffer through the heap by the word's low 10 bits). The test left word 12 at 0, so that path never ran.
- **The slot it read.** The shader reads the meshlet view at the table's slot + 1; the test wrote its first view at the
  table's slot, so that slot was never written.
- **Real triangles.** Over garbage the translated shader rasterises next to nothing. The new test has a mesh
  shader of our own (`hlsl.rs`: 128 vertices, 128 triangles a group, real depth, a position, a texture
  coordinate and a normal) drawn with the title's targets.
- **Everything else on the list**: depth and stencil formats (`D32_S8`, `D24_S8`, `D32`, `D16`), four colour
  targets with a pixel shader, clears, the copy-back of the targets into write-back memory (and with
  `MESH_COPYBACK=3` the host's depth-to-colour-twin copies, a stencil plane through a buffer, both ways), lists
  in flight, a copy queue, a compute queue, textures made, copied into and released, a CPU rewriting the heap
  (also the descriptors the draws read), many pipelines (states and programs of our own, and with
  `MESH_DXIL_DIR` hundreds of the title's translated programs), `ExecuteIndirect` of mesh dispatches after the
  host's kind of clamp pass, the million views written, memory held by the test, views that claim more than their
  buffer holds, the CPU streaming memory.

What it found: **no setting that ran to its end stopped the card.** 120 s each unless noted; the totals are the last
line of each log (the test counts dispatches, 40 a list):

| Setting | Adds | Result |
|---|---|---|
| `plain` | the first test's work in this harness (translated shadow shader over garbage) | no hang, 9.9 M dispatches |
| `user` | root constants that vary by draw | no hang, 9.0 M |
| `own` | our own program with real triangles | no hang, 7.4 M |
| `targets` | `D32_S8`, 4 colour targets, a pixel shader, clears, copy-back, 3 lists in flight | no hang, 2.2 M |
| `queues` | a copy queue and a compute queue at the same time | no hang, 5.1 M |
| `heap` | textures made and copied, 141 million descriptor rewrites, all million views written | no hang, 5.0 M |
| `race` | also the descriptors the draws read, rewritten while read | no hang, 5.1 M |
| `pipes` | 780 pipelines (60 states of 13 programs) | no hang, 3.8 M |
| `copies` | `MESH_COPYBACK=3` and stencil writes: each colour target copied to a texture of its own, and the depth copied to its colour twin and back after the draws (`D32_S8`: the stencil plane through a buffer, both ways) | no hang, 3.6 M |
| `stats` (40 s) | `targets` with the card's own count of what it ran (pipeline statistics of each list) | no hang, 1.7 M dispatches; at 30 s the card had run 1.37 billion mesh invocations, as many primitives and 36 billion pixels (45 M mesh invocations a second): the dispatches do work |

The progress lines of every other setting print the same "the card ran" column; it reads 0 there because the query is off
(`MESH_STATS=1` turns it on), not because nothing ran.

Cut short or never run, so **no result**: `copies-2` (a depth-stencil array of two slices, so that two twin copies sit
between a pair of barriers as in the stuck lists) and `dred-plain` (the plainest setting with the test's own auto
breadcrumbs) were stopped from outside after 30 of 120 s and 60 of 100 s; neither log has an error or a hang report, the
log just ends. `mixed` (vertex draws between the mesh draws, indirect executions in batches, the two slices), `copies-d24`,
`copies-d32`, `batch` (60 single-record `ExecuteIndirect`s in a row), `indirect`, `shaders` (up to 300 of the title's
translated mesh programs in their own pipelines; the folder made for it had 294, from `victory.exe translate --validate
--list` with `VICTORY_EMIT_DUMP` and `VICTORY_TRANSLATE_ONLY=<hashes>`), `oversize` (views claiming 256 MB more than their
buffer holds), `pressure` (12 GB held), `memload` (the CPU streaming memory), `big` (dispatches of up to 216 groups),
`dred-mixed` and `all` have no log: they compile, pass clippy and were not run.

## The title's own runs, bisected (game, 2026-11-27 15:40 to 16:11, driver 8724, mesh draws on)

`scripts\intel-sweep.ps1 -Hold` (new: `-Hold` keeps the card against other launchers' sweeps, `-Repeat n`, `-Only` in
the order given) with the settings `base-dred`, `exact`, `only-ea2e`, `skip-ea2e`, `ind-zero`, `ind-fence`, `all-zero`
(`-List`). One run each, 220 s:

**A caveat on four of these runs.** Another session working on the same machine reported afterwards that it compiled
(`cargo check`, `test` and one 37 s `build`) at times between 15:57 and 16:08, and ran a one-group mesh unit test on the
hardware device at 16:12. The runs inside that window may have been perturbed by it (the rule on this machine is: no compile
while a run is going): `ind-fence` (15:55:58 to 15:58:09, its last minute), `ind-zero` (15:58:32), `all-zero` (16:00:20) and
`dred-off` (16:04:48), and the stress runs `stats`, `copies-2` and `dred-plain` above. The runs before it (`base-dred`,
`exact` x3, `only-ea2e`, `skip-ea2e`: 15:40 to 15:54) and the one with the twin patch (16:10) were outside it, by that
session's account. A hang in a perturbed run
does not show that what the setting left in place is the cause, so the conclusions that rest on those rows are marked below
and need the runs repeated on a quiet machine.

| Setting | What it does | Result | First unfinished command (device-removed data) |
|---|---|---|---|
| `base-dred` | mesh draws on, `-Dred full` | hung 101 s | `CopyTextureRegion` 34 of list 209 (63 commands), after a barrier |
| `exact` (3 runs) | `VICTORY_MESH_COUNTS=exact` | hung 89, 87, 72 s | `CopyTextureRegion` 31 of 46; then twice `ExecuteIndirect` 107 of 160 (`[mesh ea2eadde55090b27, pixel 3711fdad456538a1]`, 14 s after that pipeline's first bind) |
| `only-ea2e` | only that mesh program's draws | **survived 220 s** | |
| `skip-ea2e` | every mesh draw but that program's | hung 68 s | `ExecuteIndirect` 48, `[mesh 85eaffa59a3a6ecf, pixel b352dd911b665364]` |
| `ind-fence` | a barrier on all work after every indirect mesh execution | hung 131 s (its last minute in the window) | `CopyTextureRegion` 44 of 68, after a barrier |
| `ind-zero` | every indirect mesh execution issued with a count of 0 | hung 73 s (in the window) | `CopyTextureRegion` 31 of list 244 |
| `dred-off` | mesh draws on, `-Dred off` (no auto breadcrumbs at all) | hung 90 s (in the window) | none kept ("no breadcrumbs"); the device was removed after 11 submissions sent ahead |
| `base`, the depth twins made to wait for their mapping | mesh draws on; `resource.rs` waits with `host::mapped` after `resident` for the two twin textures of a depth texture (see below); not kept | hung 81 s | `CopyTextureRegion` 43 of list 290 |
| `all-zero` | every mesh draw empty: direct dispatches of 0 groups, indirect counts of 0, all state and bindings as before | **hung 68 s** (in the window) | `CopyBufferRegion` 58 of 60: the 16-byte copy of the card budget's notes into mapped memory, the last commands of a list (`card_budget_out`), between two barriers |

What it says:

- **The stop probably does not need a mesh shader to run (one run, to repeat).** With every mesh draw empty the card still
  stopped (`all-zero`, in the window above; `ind-zero` agrees, also in it), while the standalone test, which runs 45 million
  mesh invocations a second, never stopped it. If it holds, what the host does for the draws is left: pipelines, root
  signatures, descriptors, the refresh and copies of what they read.
- **The first unfinished command is, in 6 of the 9 reports of that evening (the 8 runs of the unpatched build above and
  the 14:54 run of another; the run with the twin patch also stopped on a `CopyTextureRegion`), a copy that the host records, right after a `ResourceBarrier` that did finish** (so every draw
  before it had finished): `CopyTextureRegion` (5; two between a pair of barriers each time), `CopyBufferRegion`
  (1). In the other 3 it is a mesh `ExecuteIndirect`. The copies are the host's own (a depth texture's twin
  through a buffer, a texture copied back, the card budget's notes); none is the title's (those carry a marker
  text in `-Dred full`; the report says "no marker" for these).
- **One mesh program alone does not do it; any larger set does** (`only-ea2e` lived, `skip-ea2e` died on another
  program): the program stuck in two runs is where the 59th of 109 `ExecuteIndirect`s in a row (no barrier between,
  how the host's batched clamp leaves them) fell, not a program that is wrong.
- Not the output counts (`exact`: 3 of 3 hung, before the window). Probably not the overlap of indirect draws (`ind-fence`)
  and not the device-removed data itself (`dred-off` hung with the auto breadcrumbs off), but each of those is one run, in
  the window.
- **A lead in the host's code that was tried and was not it.** `host::mapped` says new card memory is mapped into the
  card's address space after `MakeResident` returns, a GPU access before that is a page fault (two losses of 2026-11-25),
  and the host waits with a copy on a queue of its own. The 45 depth textures' twins (`resource.rs`) are made resident
  but not waited for until mapped, and the stuck copies are the host's first uses of such twins, so the twins were made
  to wait (a patch, run once, not kept): the run hung all the same. The depth twins are why mesh draws matter to the
  copies: the title's depth-only shadow draws are mesh draws, and each depth texture they write is copied into its twin
  and back at the list's end, empty draws included (`twin_use`, `twins_to_depth`); with the draws skipped no depth texture
  is written by them and, by the code, none of those copies is recorded (not measured).

## What a stopped run of the title says (the report of a run of 2026-11-27 14:54, mesh draws on, 74 s)

The log of a `-MeshTest off` run (device removed data on, `-Dred light`) names the command that did not finish:
list 169 of 63 commands, 40 done, the last of them a `ResourceBarrier` (op 15), the first not done a
**`CopyTextureRegion` (op 8)**; the list binds seven mesh pipelines with pixel shaders (the title's skinned
character and vehicle programs: `MSNC_VS_PedTransformSkinAlpha`, `MSR_VS_TransformSkin`, `MS_VS_Transform`,
`MSNC_VS_WindshieldWiperMask`), a compute pipeline and two vertex pipelines. The other lists never started. Free RAM
was 1.0 GB, but runs with the mesh draws skipped went down to 0.1 to 1.0 GB free and lived: not memory.

The host copies depth textures into colour twins and back (`record_twin_copy`, `twin_use`: the title writes
depth textures with compute, so each has a colour twin; a depth buffer with a stencil plane goes through a
buffer, `CopyTextureRegion` both ways). The same run's log made 45 such depth textures between 20:55:20 and
20:55:28, 19 s before the device went: 43 of format 53 (`R16_TYPELESS`: cube and spot shadow maps of 128 to
1536 texels), one 1280x720 of the console's format 118 and one 1920x1080 `R32_TYPELESS`. A `CopyTextureRegion` of
a depth or stencil plane after mesh and pixel shaders wrote the same buffer is the pattern `MESH_COPYBACK=3`
adds to the test (the console's 16-bit depth with stencil has no PC format: `d32s8`, `d24s8`).

## Exact output counts (`VICTORY_MESH_COUNTS=exact`)

The console's mesh programs ask for their outputs with one lane's `s_sendmsg` GS_ALLOC_REQ (m0 = vertices |
primitives << 12, made by a few scalar instructions from the meshlet's header; `(w & 127) + 1` and
`((w >> 7) & 127) + 1` in the shadow shader, 1 and 1 for an invalid meshlet). DXIL wants one
`SetMeshOutputCounts` in code every thread runs, so the translator declared the maxima (128, 128) at the start
and culled the primitives past the real count (`mesh_prologue`). With `VICTORY_MESH_COUNTS=exact` the
translator finds the one request in a block only lane 0 runs (`hoistable_alloc`), takes the instructions that make
m0 (scalar moves, logic, shifts and adds over values the block before it holds) and lowers them at the end of that
block (`hoist_counts`) for `SetMeshOutputCounts(vertices, primitives)` (never more than the maxima); the
primitives up to the count start culled as before. A program of another shape keeps the maxima.
Off by default; part of the shader cache's key. Offline, on the title's files: of 294 mesh programs (every 30th by
name, 300 hashes; `victory.exe translate --validate --list`) all 294 change, and the same 291 validate as without it
(the three that do not are the 32 KiB outputs `-MeshStrict` refuses); the shadow shader's DXIL has the counts
before the lane-0 branch. **In the game it changed nothing**: three runs with it and mesh draws on hung at 89, 87 and
72 s (table above). It stays off; it is kept as an experiment, and the offline check above shows the hoist is well
formed.

## The compute twin is the default; XeSS probe; lighting look (2026-11-27 evening)

**The meshes are on screen.** With `VICTORY_MESH_TWIN=all` and `VICTORY_MESH_TWIN_DRAW=1` (the default on an
Intel adapter since this section's commit; `VICTORY_MESH_TWIN=0` turns it off) the title's mesh programs run as
compute programs that write their vertices and indices into an arena, and a vertex shader draws them with the
title's own pixel shader and state (the design and its offline numbers are in the compute-twin study above).

| Run (log, `logs\`) | Setting | World | Result |
|---|---|---|---|
| 164223 | twin-draw | 140 s | survived, no device removal |
| 165018 | twin-draw | 300 s | survived |
| 165644 | twin-draw | 300 s | survived |
| 171401 | twin-draw + `VICTORY_AMBIENT=1` | 300 s | survived |
| 171119, 172320, 163337 | default, twin-amb-air, default | 18 to 138 s | ended by `window closed` in the log (the game window was closed): not a crash, not counted |

Before: 26 of 27 runs that issued mesh draws through the driver's mesh pipeline hung the card 56 to 147 s into the
world. Four of four twin runs lived their whole window. That is a small sample on one machine and one driver
(32.0.101.8724): it says the twin avoids the hang there, not that it never hangs.

What the captured frames show (`-Capture`; the title's opening credits sequence, the same shots in the same order
in every run): night streets with a lit building, a car and palm trees; interiors with two characters on a couch
and a warm lamp; a sunset beach with wet-sand reflections; a pool scene; a concert crowd under purple light. Characters
have faces, clothes and textures. What is wrong in them: dark stippled patches on skin and clothes and blocky tiles
of colour on dark ground (both also in the ambient run, so not fixed by the stand-in), and in the pool shot grey-purple
untextured figures, a washed-out blue ground and a smeared green foliage patch (seen once, in one run; the ambient
run's timeline did not reach the same shot, so it is not known whether the stand-in changes it).

**Comparing runs by frame number or by seconds does not line the shots up**: the opening sequence advances by frames
as well as by time, so a slower run is at an earlier shot. Compare by the content of the shot (contact sheets of
20 frames per run), and treat a single pair as an impression.

**Intel's XeSS libraries on this GPU** (`crates/victory-gpu/tests/xess_probe.rs`, `XESS_DIR=<the SDK's bin folder>
cargo test -p victory-gpu --test xess_probe -- --ignored --nocapture`; SDK 3.0.2 from github.com/intel/xess, DLLs
signed by Intel Corporation, not in this repository): on the Arc B390 with driver 32.0.101.8724 super resolution
2.0.2 makes a context (result 0) and `xessIsOptimalDriver` says 0 (the driver is the one it wants); low latency
1.3.2 makes a context; frame generation 1.3.1 makes its context (result 0: not the "old driver" warning 2) and
accepts XeLL as its latency reduction. So no driver update is needed for XeSS to start here. (At that point nothing
was drawn by it; both connections below are made now, see the next section.) How it connects: super resolution at the host's FidelityFX hook (`fidelityfx.rs` already sees the
title's upscale dispatch with colour, depth, motion vectors, jitter and the camera's field of view, near and far);
frame generation through its proxy `IDXGISwapChain4` (it needs motion vectors, depth, jitter and the view and
projection matrices per frame: the projection can be rebuilt from the field of view and the aspect, the view
matrix is not in the dispatch). **A frame is CPU-bound at 200 to 330 ms with the card about a quarter busy, so
frame generation would show more frames of the same 3 to 5 a second, with the delay of the base rate: speed comes
first.**

**What was not done at this point** (all but the last are done now, see the next section): the ray-tracing structure
builder, XeSS in the host, frame generation; the CPU-side speed work is still not done.

## XeSS, frame generation, ray tracing, memory and saves (2026-11-27, evening)

One machine: Core Ultra X9 388H, 31 GB, Arc B390, driver 32.0.101.8724. Game logs in `logs\` are named by their start
time; the sweep tables' file names (`sweep-*.txt`) are their end times, minutes after the log's.

### The runs

| Log | What it had | Total s | Result |
|---|---|---|---|
| 173334, 173803 | ray-tracing builder every frame, no RAM floor | 207, 362 | ended by the sweep's timer |
| 174439 | the same | 362 | **ran the PC out of memory 296 s into the world** (`0x8007000E` in a host state prelude, 1.6 s a frame, free RAM 0.0): the floor exists because of this run |
| 180047 | XeSS super resolution (no frame generation yet) | 171 | ended by the timer |
| 180750 | XeSS + the frame-generation swap chain with XeLL given but not in low-latency mode (enabling was refused, -15) | 251 | **page fault** 244 s in, inside freed host memory (below) |
| 181343 | XeSS, frame generation off | 356 | ended by the timer |
| 182008 | FSR (no XeSS folder) | 367 | ended by the timer |
| 182645, 183740, 190556 | XeSS + frame generation (XeLL in low-latency mode) | 414, 426, 346 | ended by the timer |
| 191918 | the same with `VICTORY_WINDOW_TAILS=1`, `VICTORY_WINDOW_KB=1024` | 110 | **page fault** 94 s in, inside freed host memory |
| 192739 | the final defaults of this section | 392 | ended by the timer, no failure line in the log |
| 193606 | the same with `VICTORY_WINDOW_KB=1024` (the grid alone) | 363 | ended by the timer, no failure line in the log |
| 194543 | the final defaults, frame generation traced (tags numbered by the presenter's count) | 352 | ended by the timer, no failure line |
| 195256 | tags numbered by the title's `Present` count | 365 | ended by the timer, no failure line |
| 200231 | the same plus the rule for lists a frame ahead (the build that is pushed) | 378 | ended by the timer, no failure line |

Two of ten runs with the frame-generation swap chain in use stopped on a GPU page fault whose address lay inside host
memory that had been freed: "list scratch" buffers and a window of title memory (a 4 MiB one in 180750, a 1 MiB one in
191918). The stuck lists held only compute pipelines (21 and 32 of them, 15 in both; among them `093c64546c55554e`, the
compute twin of a mesh program). The 1 MiB windows were therefore **not** shown to be the cause, though 191918 had
them. It is not known what holds a GPU address into freed memory; it is a new kind of stop (the earlier mesh stops
named no address). The first fault was before XeLL was in low-latency mode, so with the final frame-generation setup it
is one fault in nine runs; eight runs that ended by their timers do not say it is gone.

### Intel XeSS super resolution

`victory-hle/src/modules/fidelityfx.rs` answers the title's FidelityFX calls and `fidelityfx/xess.rs` implements the five
functions it uses on `libxess.dll` (create, destroy, configure, query, dispatch). Two things the first runs taught:
the first dispatch returned -4 because the responsive-mask flag was set with no mask (the flag is not set now), and the
title **divided by zero** (`div [rdi+0x10c]`) because the provider did not answer the queries for the jitter phase count
(0x10004) and offset (0x10005): both are answered now, and an unanswered query kind is logged. 1280x720 to 1920x1080
in quality mode; the captured frames show clean ground, legible signs and proper lens flares. The SDK is Intel's own
download (`github.com/intel/xess`, version 3.0.2, DLLs signed by Intel Corporation); it is not in the repository and
`VICTORY_XESS_DIR` names its `bin` folder.

### Frame generation

`crates/victory-gpu/src/fg.rs` loads `libxess_fg.dll` and `libxell.dll` and makes the host's swap chain through XeSS-FG's
proxy (`IDXGISwapChain4`). XeSS-FG refuses to enable (result -15) unless XeLL, Intel's low-latency library, is in
low-latency mode, and it needs XeLL's markers around every frame (simulation, render submit, present); without
them the card faulted (180750). The title's upscaler call carries the depth and motion-vector textures, which the host
tags with the id of the next present, "only now" (XeSS-FG copies them into the same command list), and the constants:
the jitter, the motion-vector scale, the field of view, near and far (the projection is rebuilt from them; the view
matrix is the identity, the call has none). A frame with no upscaler call (a menu, a cut) is presented as it is: result
-14 with one frame presented is that case, not a fault.

The default is 3x (`VICTORY_FRAMEGEN_FRAMES=2` interpolated frames), a notch below the 4x the hardware supports
(`-FrameGen 4x`; 3 frames). With 3 to 5 computed frames a second it shows more frames of them with the delay of the
computed rate.

**How often a frame is interpolated** was first sampled only at present ids that are powers of two (ten samples a run:
`frames_presented=3 result=0` once, `-14` in most, a `result=3` warning once, "too few frames"; one depth tag refused
with -9, operation in progress, in each run: it is logged once). So the status of every present is counted now and the
counts are logged every 30 s (`frame generation so far: presents, of them with interpolated frames, ok without, with a
warning, without inputs (-14), refused`). The counts of run 193606 (frame generation at its defaults, 363 s in all): the
front end made 1,041 presents with no inputs (it runs at 60 frames a second and the title's upscaler is not called
there); of the 972 presents after the world began, **707 (73 %) were shown with interpolated frames**, 148 (15 %) got
the warning `result=3` (`WARNING_TOO_FEW_FRAMES`: the present before them had no inputs, so there was nothing to
interpolate from) and 117 (12 %) had no inputs (frames in which the title called no upscaler), and none was refused. The
share rises over the run: about half of the first minute's presents, three in four after, and 90 of the last 102.
With the title's frame time at 200 to 300 ms that is, by the counts, three times 3 to 5 computed frames a second (the
rate on the screen was not measured).

**Why a quarter of the presents were not interpolated: the tags and the presents were numbered by different counters.**
The next build counted the tag calls per present and logged the first 80 presents of the world one by one (`a present
in the world`: the id, how many tag calls it got, `frames_presented`, `result`). Run 194543: of those 80 presents 14 got
no tag call and **14 got two**; every present after one with none had `result=3`; over the whole run there were 1,157
tag calls, 141 of them (12 %) repeating the id before them, and 143 world presents (12 %) with no inputs. So the title
does upscale nearly every frame; its tags were landing on the wrong id. The cause: the id of the tags (and of the
present) was the number of presents the host's presenter had finished, but the title's lists, and the upscaler call in
them, are translated ahead of the presenter, which runs behind the title's thread; when the distance between them
shrinks by a frame two frames get one id, and when it grows an id gets none. It also means the depth and motion vectors
under an id could have belonged to the frame beside the one that was shown (not measured). The first fix numbers both
by the title's own `Present` counter (`queue::frames_called()`): a tag call is for the frame that ends with the
title's next `Present` (`frames_called() + 1`), and the presenter is handed the number of the call it shows. Run
195256 with it (365 s in all): of the 1,201 presents after the world began, 945 (79 %) were interpolated, 148 (12 %)
warned and 108 (9 %) had no inputs; 109 of 1,202 tag calls (9 %) still repeated an id. What was left was the same
pair, two calls on one id and none on the next: the title's lists run a frame ahead of its `Present` calls (the
upscaler call of the next frame comes before the `Present` of the one before). With the lists a frame ahead all the
time the first fix would give every tag the id of the frame before it (one tag per id, so the counts look healthy
and the id is one too early); the pairs are only the changes between the two states. The second fix
(`next_tag_id`) gives a call that comes while the id of the next `Present` is already taken the id after it, when its
jitter differs from the last call's (a different frame; the same jitter is the same frame again and still repeats
the id), and the ids go back to the `Present` number as soon as the lists are back in step. The new counter `ahead`
says how often that was: 449 of 564 tag calls in the first 220 s of run 200231, so in the world the lists were
ahead most of the time. This makes the association exact **if the first upscaler call after the front end was
recorded after the title's `Present` before it**; a title that records two frames ahead there would leave every
id one frame early, and the counts cannot show that (the exact method, stamping the lists at the title's
`ExecuteCommandLists` and giving the `Present` the stamp of the lists run since the last one, is not built). Unit
tests pin the numbering, the per-frame tag count and the rule; the totals of run 200231 are below.

**Result, the three numberings side by side** (the share of the presents after the world began that were shown with
interpolated frames): presenter's count 72 % (194543; 73 % in 193606), title's `Present` count 79 % (195256), with
the rule for lists a frame ahead **96 %** (200231, 378 s in all, no failure line). Run 200231 in detail: of the 1,134
presents after the world began 1,086 (96 %) were interpolated, 47 (4 %) got the `result=3` warning and 1 had no
inputs; 1,135 tag calls, 910 of them (80 %) given the id after the `Present`, 1 repeating an id, 2 resource calls
refused. Of its first 80 world presents 78 got exactly one tag call. The warnings left (4 %) are not explained.
What this does not show: how the interpolated frames look (the host's capture reads the title's own frame, not the
swap chain's output, so as far as the code shows it does not see the interpolated ones), and the rate on the screen.

### Ray tracing

The console's structure builder is on by default on Intel (53 programs, all with host pipelines). Levels:
`VICTORY_RT_LEVEL=low` (the default: one frame in 4; `medium` every 2nd, `high` every frame, or a number),
`VICTORY_BVH_BUILDER=0` for none. It rests while the PC has less than `VICTORY_BVH_MIN_FREE_MB` free (default 512):
with no floor 174439 ran out of memory, and floors of 1 to 1.5 GB made it rest nearly all the time because free RAM in
the world is 0.2 to 1 GB. The log counts every 30 s what it did. In 192739, at its end: 40,666 calls ran, 112,453
rested for lack of free RAM and 129,395 were skipped by the level: it rested for about 40 % of its calls, and ran on a
quarter of the frames in between. So ray tracing is working, and it is limited by the same thing as the textures:
free RAM.

### Memory

On this kind of GPU the card's budget is `min(system, usage + free - reserve)`: with free RAM of 0.2 to 1.5 GB, under any
safe reserve (2.5 GB in the Balanced profile), the budget equals what the process already uses. So a smaller reserve gives no
more textures (1,536 MB was tried: no change), and more textures need a smaller process or more free RAM. What was changed:
the texture size floor on shared memory is 512 px (it was 256), the texture pool takes blocks of 32 MiB on shared memory
(`VICTORY_POOL_BLOCK_MB`; 64 MiB before), the Balanced room is 88 % and the reserve 2,560 MB, and the preload reads the
last run's file ranges ahead.

The last `memory:` line of a run (private memory; host copies of title memory alive, of them windows outside buffers;
textures that waited for memory):

| Log | Private | Host copies of title memory | Windows | Waited |
|---|---|---|---|---|
| 174439 (before the memory commit, 18:37) | 23,035 MB | 5,397, 5,084 MB | 731, 3,056 MB | 26,028 |
| 181343 (before) | 21,441 MB | 5,069, 4,330 MB | 705, 2,908 MB | 28,510 |
| 182645 (before) | 20,782 MB | 5,418, 4,302 MB | 765, 3,196 MB | 24,666 |
| 183740 (after) | 20,255 MB | 4,569, 4,021 MB | 633, 2,612 MB | 17,170 |
| 190556 (after) | 21,041 MB | 5,482, 4,448 MB | 748, 3,088 MB | 21,031 |
| 192739 (after) | 21,139 MB | 4,986, 4,471 MB | 730, 3,016 MB | 19,924 |

Peak working set 21.0, 22.2 and 23.6 GB before and 21.5, 21.8 and 21.6 GB after; peak private 20.9, 21.7 and 23.0 GB
before and 20.9, 21.3 and 21.2 GB after; the PC is left with 0.03 to 0.27 GB free at the lowest in all six. With three
runs each that says: no run as bad as the 23 GB ones, the best run as before, and the textures that waited for memory
fewer (17.2 to 21.0 thousand against 24.7 to 28.5 thousand). The windows and host copies did not change (the changes did
not touch them).
**The biggest piece that is mostly unread is the windows of title memory** (a window is 4 MiB however little of it is
read: 633 to 765 of them hold 2.6 to 3.2 GB, and an earlier count found about 1.9 GB of that lies below anything the
title asks for). `VICTORY_WINDOW_KB=1024` (a finer grid for asks with a length) and `VICTORY_WINDOW_TAILS=1` (root views
take only the tail of their cell) exist to cut them. The run with both (191918) faulted at 94 s (above), but the same
kind of fault had happened without them. The run with the grid alone (`xess-kb1024` in the sweep, log 193606; 363 s,
no failure line) at its last sample: 1,284 windows holding 1,786 MB (730 holding 3,016 MB in the final-defaults run),
host copies of title memory 3,355 MB (4,471), private 19,923 MB (21,139), the PC 2,024 MB free (699). Over the whole
world, though, the median private memory was 19.5 GB (19.3 to 19.4 GB in the other three runs after the memory commit),
the median free RAM 1.4 GB (0.7, 0.9 and 1.6 GB) and the peak working set higher (23.1 GB against 21.5 to 21.8), the
host's per-frame preparation the same (43 ms, copies 16 ms and 106 MB against 40 to 45 ms, 16 ms, 100 to 105 MB), the
median frame 301 ms (215, 215 and 281 ms: this title's frame time moves that much between runs, so no cost is
shown or ruled out) and fewer textures uploaded (2.2 GB against 3.1 to 3.5), which fits the fewer frames. One run:
**the finer grid does cut the windows by about 1.2 GB at the end of a run, but the totals over the world do not show a
clear gain, so 4 MiB stays the default**; `-More @{ VICTORY_WINDOW_KB = '1024' }` on the play command turns it on.

### Saves

`xgamesave.rs` already wrote each container as a new version folder (`v<N>.new`, renamed) with unchanged blobs
hard-linked. Added: a `sums` file per version (size and CRC-32 of each blob), the last 3 versions kept
(`VICTORY_SAVE_VERSIONS`, 1 to 20), reads that check the sums and fall back to the previous version when a blob is
missing or does not match (a missing *name* is still "not found", it does not roll back), the folder flushed after the
commit, and `scripts\saves.ps1` for copies outside the game's folder (the launcher takes one before and after each run;
`-List`, `-Restore latest`; the replaced folders are moved aside). 17 unit tests pass, among them a child process killed at
every step of a commit that leaves the old version or the new one, a flipped bit in the newest blob (the read gives the
version before it), a version written before the sums existed (reads, and the next commit writes sums for its blobs too),
and a test that copies this PC's real save folder (`Player` v19, `SettingsProfileSettings` v1, made by earlier runs, no
sums) to a temporary one, reads both and commits an update on the copy (`REAL_SAVES=<folder> cargo test -p victory-hle
--lib real_saves -- --ignored --nocapture`). **In a real run the title itself used it**: in 192739, 92 s in, the title
wrote its `Player` container and the host committed it as `v20` beside `v19` (the folder holds both, as the keep-3 rule
says) with a `sums` file whose two entries match an independent CRC-32 of the blob files (Python's `zlib.crc32`, not
this code). The launcher's backups also ran in real runs (`scripts\saves.ps1 -List` shows two). **No gameplay save has
been made by any run here**: the title was never past its front end and opening sequence, so how it uses these files
in play is not tested.

### The front end's account screen

The title's front end waits on "ACCOUNT PICKER / PLAYER" for the A button; a run nobody pressed it in stayed there 12
minutes (185029, "no world"). With `VICTORY_AUTO_ACCOUNT=1` (the launcher sets it) A is tapped for a tenth of a second every
3 s from the 4th second until the world's first frame (a frame with 500 or more draws; at most 6 minutes in); it
reaches the world about 40 s in.

### Tests

**Of 2026-11-28, on the working tree after the changes of that day (not committed):** `cargo clippy --workspace --all-targets
[--all-features] --locked -- -D warnings` clean (it caught one `is_multiple_of` in the RT-trace gate, fixed); `cargo test
--workspace --locked --no-fail-fast`: victory-gpu 418 passed, victory-hle 173, victory-shader 305, victory-loader 51,
victory-pe 36, xtask 9, and the same three `warm::tests` failing for the same reason as below. New tests: frame-length
bands, the 48-bit fault address, scatter by runs (it fails without the placeholder joining), a copy of consecutive pages
through one view, repeated mappings left alone, and the RT-trace switch.

Before that: `cargo clippy --workspace --all-targets [--all-features] --locked -- -D
warnings` clean; `cargo test --workspace --locked --no-fail-fast` passes (victory-gpu 414, victory-hle 170, victory-shader
305, victory-loader 51, victory-formats 41, victory-pe 36, victory-core 13, xtask 9, the rest smaller) except three
`warm::tests` in the `victory` binary that start `cmd.exe`, which the sandbox this was written in does not have
(`C:\Windows\System32\cmd.exe` is not there): they were not run to a verdict, and `warm.rs` is not touched by any of
this. The ignored real-saves test ran separately (above).

## The world frame, the freezes and the mapping calls (2026-11-28)

The same PC and build family as above (driver 8724, XeSS and frame generation at their defaults, `-WorldSeconds 200`
to 240); logs `victory-20261128-*.log`, the numbers read from them. Added to the build for this: a histogram of the
world's frames by length (the log line "the world's frames by length since it began", every 30 s; `frame.rs`), the
streaming log's mapping line gained the pages the GPU's mapping copies ask for and how many continue a run, and
`scripts\profile-report.py` turns the sampling profile (`VICTORY_PROFILE`) into per-thread tables with names.

### Where the world frame's time goes

| Run (what it had) | World frames, seconds | Mean | Share of the time by frame length |
|---|---|---|---|
| 092830, the defaults with XeSS (`xess`) | 962 in 184 s | 191 ms (5.2 fps) | 54 % in frames of 150 to 250 ms; **19 % in frames over 400 ms** (11 of 400 to 700 ms, 9 of 700 to 1,200, 7 of over 1,200: 11 % of the time in those 7) |
| 093520, `VICTORY_FILL_TITLE=2` | 827 in 185 s | 224 ms (4.5 fps) | 46 % in 150 to 250 ms; 25 % over 400 ms |

- **The card is the larger part of every frame.** A timing run (`xess-gputiming`: each list waited for on its own, 293 s)
  puts the title's lists at 143 to 155 ms of card time a frame (207 to 216 lists), the preludes that refresh the copies they read
  at 13 to 15 ms, and the least any list took at 60 us (16 ms a frame for the lists' own cost). Frames of 120 to 190 ms are
  therefore not far above what the card needs even with nothing waiting; the card was 57 to 75 % busy in the frame
  statistics of the other runs. (The timing run does not note commands at device-removed data `light`, so it says nothing
  about which pass costs most: `xess-gputiming-full` is the run for that.)
- **Frames over a second are the title's thread not starting its frame**, not work in ours. The 5.58 s frame of 092830
  (212 s in): preparing 50 ms, on the card 282 ms, copying back 46 ms, the card's clock "nothing of ours queued 5,416 ms
  (about 3 % busy)", and the frame account "after a present 2,077 ms until the first list call" (twice in that window;
  20 to 80 ms in the other frames). Something kept the title's CPU side for two seconds between a present and the next
  frame's first list call.
- **The mapping calls are slow in stretches, and the stretches line up with the long frames.** The streaming log's `M` lines
  (`victory-hle` `xmem.rs`) count the system calls of the title's page mapping per second. In 092830's first half
  (to 108 s) one unmapping of a 64 KiB view took 147 us and one mapping 29 us; in the second half 2,241 us and 1,673 us
  (15 to 58 times), single seconds with 10 to 30 ms a call. The title's threads spent 4.7 s inside mapping calls in the first
  half and 59.4 s in the second, of which 30.3 s waiting for the mapping lock. Per window of the frame meter, the frame's
  length correlates with the title's time in mapping calls at +0.41, +0.43 and +0.48 in three runs (46, 37, 36 windows) and
  with the system-call time at +0.46, +0.36, +0.62. That is a correlation, not a cause: a heavier scene streams more and
  frames longer.
- **It is not shown to be memory.** The world runs with 0.3 to 2.1 GB of available RAM and a "Memory Compression"
  process of 0.7 to 1 GB, which looks like the cause. A counter log beside run 094616 (`typeperf`, 181 seconds joined
  with the `M` lines; the log is `logs\perf-*.csv`) shows the per-call latency uncorrelated with available RAM (+0.08)
  and pagefile use (+0.19); the slow seconds (2 ms a call and more, 114 of them) had *fewer* mapping operations a second
  than the quick ones (1,245 against 4,589) and *less* paging (2,445 against 11,316 pages in a second). Whatever holds
  the calls up, it is not the paging these counters see. What was not possible here: a kernel trace (no administrator
  rights), which would name the lock's holder.
- **The GPU's page-mapping copies are the largest single item.** They (`CopyPageMappingsBatchX`, done inside the title's
  own call) took 93 s of call time, summed over the title's threads, in the 322 s of run 094617: 3,143 calls of 30 ms
  each, 134 pages a call (about 0.2 ms a page). The title's own `XMemMapPhysicalPages` is counted in the same lines.

### What the card spends the frame on

A timing run with a text and a timestamp for every command (`xess-gputiming-full`: `VICTORY_GPU_TIMING=1` with device-removed
data `full`, 297 s, 1,630 frames; each list is sent and waited for on its own, so the times are what each command takes
alone, not what overlaps) gives per frame: the title's lists 217 ms in 187 lists, of that 160 ms in their noted commands and 57
ms in what is between them (barriers, sending), plus 12 ms of preludes. By kind of command (mean of 50 blocks of 5 s):

| Kind | ms a frame | Share of the noted commands | Commands a frame |
|---|---|---|---|
| `indirect` (an `ExecuteIndirect`, with our clamp) | 83.5 | 53 % | 1,025 |
| `dispatch` | 34.4 | 22 % | 1,120 |
| `mesh` (the compute twins' draws) | 31.1 | 20 % | 1,806 |
| page-mapping copies (`alias copy`) | 5.3 | 3 % | 65 |
| `draw`, `indexed`, `twin`, `copy` | 4.3 | 3 % | 192 |

**A few single commands are the largest part**, each run less than once a frame with spikes of hundreds of ms
(per frame over the 50 blocks; the names are those the title's shader archive gives the hashes, found with
`victory.exe translate --list ...\shaders.rpf`):

| ms a frame | Longest | Shader |
|---|---|---|
| 19.0 | 705 ms | `3592426e3e9142d8` `indirect_light_probes:CS_Primary_GatherVBuffer_WithFar` |
| 15.8 | 489 ms | `f22a76fcb967ee59` `indirect_diffuse_lighting:CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar` |
| 15.3 | 386 ms | `b58eb3ca6ee46427` `indirect_light_probes:CS_IrradianceCache_GatherVBuffer_WithFar` |
| 9.1 | 135 ms | `b0fc38d36f25b863`, a 512-group dispatch, **not in the archive** (the loader builds its FidelityFX passes at run time) |
| 8.4 | 179 ms | `6d7fe7745ab9c6d8` `sr_tracing:CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar` |
| 4.1 | 46 ms | `f607780aa8e502d0` `indirect_light_probes:CS_IrradianceCache_ShadowTrace_WithFar` |
| 3.8 | 144 ms | `36f04a4ed0ad1d9b` `indirect_light_probes:CS_GatherAlphaVBuffer_WithFar` |

The six ray-tracing and light-probe passes are **66 of the 158 ms of noted card time a frame (42 %)**. They trace rays
through the structures the console's builder makes (`xboxbvhbuilder.dll`; on here at `VICTORY_RT_LEVEL=low`: one frame in
four, and resting while the PC has under 512 MB free, which in the world is most of the time), so on most frames they
walk structures that are missing or old. The title has 77 `indirect_diffuse_lighting`, 76 `indirect_light_probes`, 40
`sr_tracing`, 27 `sr_denoising` and 40 `rtdirectionalshadows` compute programs in its archive.

**Dropping them** (`xess-maprun-skiprt`: those six hashes through `VICTORY_SKIP_PIPELINES`, on top of one mapping thread and
runs of pages; the same run without it, `xess-maprun`, is the reference; frames captured in all three):

| Run | World frames, seconds | Mean | Over 400 ms | Card "busy" in the last statistics |
|---|---|---|---|---|
| 103952 `xess-maprun` (reference) | 1,449 in 244 s | 168.3 ms (5.94 fps) | 11 % | |
| 104505 `xess-maprun-skiprt` | 1,692 in 244 s | 144.2 ms (**6.94 fps**, +17 %) | 10 % | 79 to 82 % |
| 105017 `xess-maprun-skiprt-ambient` (and the ambient stand-in, `VICTORY_AMBIENT=1`) | 1,729 in 244 s | 141.1 ms (**7.09 fps**, +19 %) | 7 % | |
| 105617 `xess-maprun-rt4` (`VICTORY_RT_TRACE=4`: the passes on every 4th frame) | 1,632 in 244 s | 149.6 ms (**6.69 fps**, +13 %) | 7 % | 82 % |
| 110131 `xess-maprun-rt0` (`VICTORY_RT_TRACE=0`: never; the control for the switch) | 1,630 in 245 s | 150.2 ms (**6.66 fps**, +12 %) | 10 % | |

All five survived their windows. The switch does what the list of hashes did (6.66 against 6.94 fps: the spread between
runs), and **running the passes on every 4th frame costs nothing that shows against never running them** (6.69 against
6.66), so the quarter-rate setting keeps the tracing at a lower update rate for the same gain. The gain is smaller than the 42 %
the timing run suggests: its times are of lists run alone
(and with a marker and timestamp in front of every command), and the card is still about 80 % busy by our count with the
passes gone. **What the picture loses is not known.** The contact sheets of the captured frames (24 of the 196 to 225 world
frames captured in each run) show the title's opening sequence, mostly night streets and interiors, the same in both: no
difference to be seen at that size, but a sequence of dark cinematic shots is a poor test of indirect light, and none of these
runs got past it. So the passes are dropped only when asked for, with `VICTORY_RT_TRACE` (any build): `0` or `off` never, `4`
every 4th frame (the frames between show what the last one made), unset or `1` every frame as the title asks (the default).
`xess-maprun-rt4` and `xess-maprun-rt0` run it.

### What was tried, and what it showed

| Setting | Result |
|---|---|
| `VICTORY_FILL_TITLE=2` (`xess-fill2`: small fills into upload memory no longer wait when no shader write landed on their page in 600 frames) | the settles a frame fell from 10 to 3, but the three left waited 47 to 85 ms a frame (a shader did write those pages), and the run was slower (above). Not adopted. |
| `VICTORY_MAP_THREADS=1` (`xess-map1`) | the mapping system calls took 8.5 times less time in total earlier (nv-noawake), no frame was faster, and this run ended 117 s in on a GPU page fault (below). Not adopted. |
| `VICTORY_MAP_SKIP_SAME` (ported from Vaximous/VIctory 316b101: pages the GPU's copies ask to show what they already show are left alone) | **73 of 274,184 pages (0.03 %)** here, so the scan costs more than it saves: off by default (`=1` turns it on). |
| `VICTORY_PORT_GUARD`, toggled every 25 s in one run (`xess-ab-guard`, `VICTORY_AB`) | no effect can be read: the world's scene changes more between phases than the switch does (the world phases' means run from 153 to 484 ms with 1,200 to 4,215 draws a frame; adjacent on-minus-off pairs: +47, -12, -18, +6 ms). The mapping calls were in their slow stretch from 33 s on in that run, right after the first toggle, so toggling a guard port while the title runs is not shown to be harmless. |

Then the same without `VICTORY_MAP_THREADS=1` alone but with it **and** `VICTORY_MAP_RUNS=1` (a run of consecutive pages
of a section is shown through one view; `xess-maprun`), twice:

| Run | World frames, seconds | Mean | Over 400 ms | Over 1,200 ms | Mapping system calls | Page-mapping copies |
|---|---|---|---|---|---|---|
| 092830 `xess` (8 threads) | 962 in 184 s | 191 ms (5.23 fps) | 19 % of the time (27 frames) | 11 % (7 frames) | not kept | |
| 093520 `xess-fill2` (8 threads) | 827 in 185 s | 224 ms (4.47 fps) | 25 % (57) | 10 % (9) | 353 + 230 s of thread time | 47 s |
| 094617 `xess-ab-guard` (8 threads) | 984 in 246 s | 250 ms (4.01 fps) | 37 % (118) | 8 % (10) | 720 + 603 s | 93 s |
| 095717 `xess-maprun` | 1,340 in 244 s | 182 ms (5.49 fps) | 10 % (37) | 2 % (1) | 31 + 28 s | 27.5 s |
| 100831 `xess-maprun` (second) | 1,400 in 245 s | 175 ms (5.72 fps) | 11 % (45) | 2 % (2) | 57 + 46 s | 54 s |

(The mapping columns are unmap + map system calls, thread time summed over the threads that make them.) **One mapping
thread against eight: 59 and 103 s of system-call time in the two runs of 260 s, against 583 and 1,323 s in the two
8-thread runs whose numbers were kept (of 216 and 292 s)**; one unmapping took 120 to 170 us against 1.2 to 2.4 ms. Eight
threads that all want the process's address-space lock queue for it in the kernel, and what the title waits for is the
longest of the queue. The two `maprun` runs are the best two of the five in the table, and both survived their windows;
two runs are not many, and the plain baseline of the next batch (102421) stopped 93 s in on a fault. How many of the GPU
copies' pages continue a run of consecutive pages of a section was 56 % in the first run and **0 % in the second**, so
what helps is the single thread, not the runs; `VICTORY_MAP_RUNS=1` only matters where the title's pages are allocated
in order, which it did not do in every run.

**What the title's own mapping calls are** (new counters in the streaming log, `the title's ... mappings` lines, at the
256th, 512th, ... call): 262,144 `XMemMapPhysicalPages` calls in a run, 222,487 pages asked to show a page, **none of them
showing that page there already**, and 106,243 pages asked to be unmapped, none with nothing there (so there is nothing to
skip: `VICTORY_MAP_SKIP_SAME`'s 0.03 % on the GPU copies' side is the same). Most of those calls are one page: they are
the title's `XMemMapPhysicalPagesScatter` calls, made one entry at a time by the single mapping thread. **In the scatter
calls, 175,406 of 201,207 addresses (87 %) are the page after the one before.** A call for each such run is now made
(`VICTORY_MAP_SCATTER_RUNS=0` for a page a call); the first version of that **broke the title at startup**: a view over
three addresses that single-page views had just left as three placeholders is refused ("not a placeholder", error 487), the title
stops on the assertion that follows (exception 0x80000003, 5 to 6 s into the run: all three runs of that batch), because it
had no fallback and did not join the placeholders. It now joins them first (`MEM_COALESCE_PLACEHOLDERS`, in `map_as`
for every run, the title's own multi-page calls too) and goes a page at a time if a call for a run still fails; a unit test
(`a_scatter_by_runs_of_addresses_is_what_one_call_an_entry_is`) maps single pages, then the run over them, and fails without
the joining.

### Six stops on a GPU page fault, and why the report could not say more

Runs 180750 (244 s), 191918 (94 s), 093300 (`xess-map1`, 104 s), 100232 (`xess-nosweep`, 130 s; with
`VICTORY_SWEEP=0`, so the once-a-second sweep of host copies is **not** what frees what the card then reads), 102421 (`xess`,
the plain defaults, 85 s) and 102618 (`xess-reserve5g`, about 245 s: free RAM kept at 5 GB did not prevent it) ended with
`DXGI_ERROR_DEVICE_REMOVED` and a page fault inside memory that had been freed ("list scratch", "indirect batches", "list
upload", "title view" and "title buffer" buffers, and a 1 or 4 MiB window of title memory in the first two). The one thing
they have in common that the earlier notes did not say: **in all six the first command that did not finish is an
`ExecuteIndirect` (op 5) of a mesh draw (indirect kind 10, a `[mesh ..., pixel ...]` pair), right after a resource barrier
(op 15)**, 424 to 1,252 commands into a list of 827 to 3,245. In four of them the draw's user data holds the same
shape of values (`a00000`, two title addresses a little apart, `0`, `0`, `0`, a larger one). The reports named nothing
that was freed there ("gone there, newest first:" was empty in the first three) because of a bug in the report, not
because nothing was in the book: the card tells the fault address in 48 bits (`0xb8052da85000`) and on the Arc every
buffer's address is sign-extended (`0xffffb802...`), so every look-up of the address, in the book, in the title memory
copies ("no title memory copy below it" was always printed) and in the commands' source ranges, found nothing.
`shadow::as_ours` now extends the address the way the buffers' are written (where none of ours is, as on AMD, it stays as
told), and the stops since say what it could not before. The fourth (100232):

- Nothing alive holds the address (the nearest live buffers are a 256-byte shared buffer 0x31000 below and a 64 KiB title
  buffer 0x1f000 above), so it is a read of memory that is gone or was never there.
- What had held it, newest first: a 80 KiB "list upload" made at 123.329 s and gone at 123.553 s, another of the same size
  made at 122.982 s, a 32 KiB one, two tiny "title buffer" copies (164 and 72 bytes: each a 64 KiB placement in the card's
  address space), and "indirect batches" of 256 KiB; the fault came at 130.316 s. **The newest of them went 6.8 s, about
  1,700 submissions, before the fault** (the book now notes the submissions begun and finished when each went: 24,783 and
  24,782 then, 26,480 and 26,457 at the stop). So the stopped list was not still using something freed under it, which
  the 16 submissions of `VICTORY_BURY_LAG` would cover; something that lives longer than a list still names the address.
- None of the six slots of the stopped draw's own descriptor table (their host copies lie at `0xffffb802...` to
  `0xffffb804...`; the fault is at `0xffffb8054f291000`) reaches it.

The fifth (102421, 85 s) and sixth (102618) say the same: a fault at an address inside a freed 256 KiB buffer, "indirect
batches" in the fifth (made at 81.196 s, gone at 81.516 s, 866 submissions before the fault), "list scratch" in the sixth
(gone at 235.3 s, the fault about 9 s later) after a dozen other 256 KiB and 4 MiB buffers had lived at the same address; in the
fifth **no descriptor slot has a word inside what is gone there** (the report scans the view heap for that now: the slot
decoder reads AMD's descriptors, so "0 slots reach it" says nothing on this card). So it is not a view the title's heap still
names, and not something the stopped list's own table names; what still holds an address of ours for seconds is not
found. The faulting address lies 0x29000 and 0x3a000 bytes into a 256 KiB buffer in the two cases that can be placed.

`VICTORY_GRAVEYARD=<seconds>` (diagnostics) keeps every buffer of ours alive that long after it was made. A stop with it on
names the buffer among the ones alive at the address if it was not freed (evicted, not resident, or read past its end),
and a run that no longer stops says it was a stale address into freed memory (`xess-graveyard` runs 20 s). Four of the
12 runs of 2026-11-28 up to 10:30 stopped this way (`xess-map1`, `xess-nosweep`, the plain `xess` and `xess-reserve5g`: eight
mapping threads in three of them, one in the other), so about one in three on this build; the two `xess-maprun` runs
survived, which two runs do not make a cure.

**The graveyard has not given its answer yet**: both runs with it were ended by the game window being closed (after 23 s, and
at 131 s with 64 s of world and no fault), and the stops came 85 to 245 s in, so they say nothing. What they do show is the
cost: 20 s of kept buffers took the peak working set to 21.6 GB, the same as the runs without it (21 to 22.6 GB). It
needs a run left alone for 5 minutes, a few times over.

### Settings for this PC, and the NVIDIA package's `victory.toml` (2026-11-28)

A `victory.toml` from the "VIctory for NVIDIA" package (build of 2026-11-28) was handed over to be set up for this PC. This
fork reads only a `[paths]` table from `victory.toml` (`crates/victory-core/src/config.rs`, `deny_unknown_fields`), so that
file's 100-odd `[settings]` lines cannot be put in it: it would not load. What was done instead:

- `victory.toml` (git-ignored) holds `game_dir` and `xess_dir` of this PC; `victory.exe config` reads it. A run through the
  launcher's new defaults without `XESS_DIR` set (111753, the final build) took XeSS from it ("upscaler Intel XeSS
  (the XeSS SDK's bin folder)"), had `VICTORY_MAP_THREADS=1` and `VICTORY_MAP_RUNS=1` in its environment, and ran 214.6 s
  of world at 6.31 fps (1,354 frames, mean 158.5 ms, 7 % of the time over 400 ms) with no fault until the game window was
  closed at 268 s: ended by the user, not by a crash.
- The tuning is the launcher's (`scripts\play-intel-lowmem.ps1`), which now also sets `VICTORY_MAP_THREADS=1` and
  `VICTORY_MAP_RUNS=1` (measured above; the NVIDIA file sets `VICTORY_MAP_THREADS=1` too) and takes `-RtTrace <n>`.
- Of the 100 `VICTORY_*` names in that file, **52 are switches of this fork and 48 are not** (`VICTORY_CARD_OWNED`,
  `VICTORY_VIEW_MAP`, `VICTORY_LEAVE_OUT`, `VICTORY_WC_NO_BACK`, `VICTORY_GUARD_RUN`, `VICTORY_PRELOAD`, ...: they come from
  other forks, and setting them here does nothing). Those that are ours were tuned there for an RTX 5060 (Ti) and a Ryzen,
  and were not taken over: the NVIDIA launcher's set was run on this PC as `xess-nv` and `xess-nv-noawake` and gave no
  frame-time gain (median 266 ms, 90 % at 650 ms in the second). The ones measured here are in the tables above.
  `VICTORY_LEAVE_OUT=02384a60...` (the decal heap's defragmentation, 11.85 ms of the card a frame on that card) is not
  among the commands that cost most in this PC's per-command timing run.

## Lighting without ray tracing, the low preset, the memory diet and the second NVIDIA package (2026-11-28, afternoon)

### The lighting: what was missing, what was ported

With ray tracing off (`VICTORY_RT_TRACE=0`, and the structure builder off with it) the title's indirect light has no
rays to read, and `docs/fork-ray-tracing.md` of VIctory-NVIDIA says what that looks like: anything the sun does not hit is
black, and the screen probes leave stale blocks. The stand-in for that light (`VICTORY_AMBIENT`, `ambient.rs`) existed
here, but **the Intel launcher never set it**, so every Intel run without the builder had the title's own broken light.
`scripts\play-intel-lowmem.ps1` now sets it with ray tracing off: `VICTORY_AMBIENT=0.8`, `VICTORY_AMBIENT_AIR=1.5`,
`VICTORY_AMBIENT_SPECULAR=1` (VIctory-NVIDIA's own launcher values; `-Ambient off`, `-AmbientAir 0` and `-NoReflections`
undo them).

Taken from the package `VIctory-NVIDIA.zip` (2026-11-28; GPL-3.0 like this fork; its text files were read, its `victory.exe`
was **not run**, only its headers and strings were read):

| What | Where | Why |
|---|---|---|
| a stand-in for reflections whose rays found nothing (`VICTORY_AMBIENT_SPECULAR=<share>[,<sky>]`) | `ambient.rs` (`Role::Miss`, the `REFLECT` pass), `draw.rs` (`ambient()` and a call after the indirect dispatch of `CS_RayMiss`) | those rays take the sky's light otherwise: bright eyes and glass in dark rooms. In a run here it followed 36 to 57 frames per 10 s (72 to 116 dispatches), surfaces opaque and alpha |
| `VICTORY_AMBIENT_ONCE=1`: one bounce of the title's own light instead of the stand-in's coming back to itself | `ambient.rs` (one more root constant, the shares in the cells' buffer) | rooms that settle at 1.9 times one bounce (the overexposed ones). Off by default; not run here |
| the violet filter widened (blue over 2.5x green and over red is dropped from the probes' leftover) | `ambient.rs` | a purple-blue glow on a lit sheet of paper on an RTX 5080 |
| BC7 rotation only for modes 4 and 5, console formats 189, 190, 191, no multisampled block-compressed layouts | `victory-formats` `bcpack.rs`, `texture.rs`, with their tests | the decoder applied the rotation bits of every mode, which swaps channels in a texture; the formats had no layout |
| heat haze and decal defragmentation left out (`VICTORY_SKIP_PIPELINES=02384a60fda6f2d0,731a39171b568298`; `-KeepHazeAndDefrag` runs them) | launcher | smears the picture on their card; both hashes are in this PC's pipeline lists, but the per-command timing run here did not show them among the costly ones |

What this fork's `ambient.rs` has that theirs does not stays (`VICTORY_AMBIENT_SETTLE`, the light probe); the two files had
grown apart, so the merge is by hand (their features added to ours, 16 root constants where ours had 15).
Unit tests: 46 in `victory-formats`, 5 in `ambient` (the specular setting, the roles by name including `CS_RayMiss_<hash>`
and not the volumetric or screen-probe ones, the one-bounce model); clippy and `cargo xtask policy` clean.

### What the captured frames show (three runs of 133 to 157 s, `-Capture`, the opening sequence)

`base` is the new default, `light-off` is `VICTORY_AMBIENT=0`/`_AIR=0`/`_SPECULAR=0` (what every earlier Intel run had),
`light-rt` is the title's rays through the builder every frame (`VICTORY_RT_TRACE=1`, `VICTORY_BVH_BUILDER=1`).
Mean luma of the world frames (sampled every 16th pixel; the scenes are not frame for frame the same, the runs differ in
timing): base 48.6, light-off 44.5, light-rt 54.0; near black (under 20 of 255) 26 of 53, 34 of 60 and 24 of 55; over 200
(white-out) 1, 3 and 2 (the opening has real glare moments: the builder run has two too). So the stand-in moves the picture
about half way from the old look to the ray-traced one, and **does not make it like it**. Seen in the frames:

- the window scene at the end of the sequence is nearly the same in `base` and `light-rt`; `light-off` had a pure white frame
  there (#1801) and a grey haze over the cell door (#1449);
- faces in the dark van are black with eye glints in all three: the title's own light there is dim, and the ray-traced run
  does not show more of them;
- **still wrong in `base`**: a hard diagonal seam across a whole frame with another tint on each side (#1202; the jumpsuit in
  `light-off` #1449 has it too, `light-rt` does not): not the stand-in's, probably a light volume or a quad of a mesh draw
  cut short; pink 8x8 blocks on a shirt and a curtain (#1330, #1386, #1434; `light-off` has a pink strip too; in
  `light-rt` the shirt is blue); one near-white hazy frame (#1210). The builder run has its own speckle (dark stipple on
  walls, #1287) and moire on the door's mesh. None of these is chased yet.

The frames are not in the repository (they are the title's pictures; `logs\` is ignored).

### The low preset

The title's own settings (`settings.xml` in its storage) were already at `graphicsQualityPreset` 0 with most shadow and
quality values at their lowest; five were not: `rtDynamicShadows` true, `shadowParticleShadows` true, `motionBlur` true,
`waterReflectionSSR` true and `manualMipBias` -1.5. `scripts\low-settings.ps1` sets those (and checks the rest), keeps the
file as `settings.xml.before-low` and puts it back with `-Restore`; `-Show` changes nothing. The mip bias is set to -0.6,
which is log2(1280/1920), what an upscaler from 720p to 1080p needs; -1.5 asks for levels sharper than the upscaled picture
can show. The launcher now defaults to no ray tracing (`-RtTrace 0`, which also sets `VICTORY_BVH_BUILDER=0`) and frame
generation Low (`-FrameGen Low` is `VICTORY_FRAMEGEN_FRAMES=1`: one frame between two of the title's; High is 2, the layer's
own default; Off).

### The memory diet (sweep experiments `diet-a`, `-b`, `-c`)

The runs that ended with 0x8007000E were all at 97 to 99 % of the card's budget, so what was measured was card use.
Low preset, 185 s of world each (`base`, then `diet-c` = `VICTORY_WINDOW_KB=1024`, `VICTORY_TEXTURE_MAX=512`,
`VICTORY_TEXTURE_ROOM_PERCENT=78`, `VICTORY_CARD_BUFFERS_MB=256`, `VICTORY_WINDOW_BUDGET_MB=1024`,
`VICTORY_TEXTURE_STAGE_MB=32`):

| | private at the end | card in use of its budget | texture blocks | shared buffers alive | peak working set | frames |
|---|---|---|---|---|---|---|
| base | 20.1 GB | 12.4 of 13.7 GB (91 %) | 3.3 GB | 4.7 GB | 22.0 GB | 5.85 fps |
| diet-c | 18.8 GB | 10.3 of 13.6 GB (76 %) | 2.5 GB | 3.7 GB | 20.4 GB | 4.22 fps (a compile ran in the same minutes: not a measure) |

The windows of title memory did not shrink (3.0 GB against 3.2 GB: the finer grid only cuts asks with a length, and most
are root views). **Not shown: what the diet costs in frames and in texture detail.** It is a set of switches, not yet a
default: `-More @{...}` with the values above, or `-Only diet-c` in the sweep.

### The first VIctory-NV merge, not pushed

The `VIctory-NV.zip` patch (an RTX 5060 branch, its base newer than this fork's) was merged into this tree file by file, on
the branch `merge-nv` of the author's own checkout. It compiles after the conflicts were resolved and passes its tests, but
run here it held 34,343 host textures and 22 GB private when it ran out of memory (75 s into the world) with its defaults on;
with all 23 of its default-on switches off it ran 4.44 fps and 22.0 GB over 335 s, against 5.5 to 5.9 fps and 20 to 21 GB
for this launcher's default of that day (the same settings). The memory growth was bisected to a mix: neither half of
`FLIP_REQUEUE` and `STALE_APART` against `QUICK_LOOKUPS`, `COPY_APART` and `READY_AFTER_STAGING` was enough alone. What is
left slow is in its base code, not in a switch. It is parked, not part of this branch.

## Still dark: VIctory-AMD-UM, VIctory-NV-2026-11-28 and a tester's report read, what was ported, what was measured (2026-11-28, evening)

Four files were handed over: `VIctory-AMD-UM.zip` (an RX 9070 XT fork; 1.3 GB with its `target\`, of which the 284 text
files were read), `VIctory-NV-2026-11-28 (1).zip` (the NVIDIA package of the day, its source), a tester's report zip
(RTX 5060 Ti, 13 fps in the game; logs and a report) and a `victory.exe` (**not run, not opened**).
Capture runs below are of the title's opening sequence, 53 to 71 world frames each, brightness sampled on every 16th
pixel; the runs differ in timing, so the scenes are not frame for frame the same.

### Ported

| What | From | Where here |
|---|---|---|
| root views near a 4 MiB cell's line get a window that runs on over it (`VICTORY_ROOT_REACH_KB`, 256; `0` as before) | AMD-UM: vehicle paint programs bind root views 560 B to 51 KB before the line and read zeros past it: black or missing bodies and panels | `shadow.rs` (`find_root`, `ask_window`, `lookup_reaching`), `draw.rs` (`root_view` and the root table's find) |
| the probes' leftover: green under a quarter of the greater of red and blue goes whole, and no colour may pass `bound` times the estimate | AMD-UM: purple blotches on paving in shade | `ambient.rs` pixel stage |
| `VICTORY_NEUTRAL=<rrggbbaa>`: the stand-in for textures not there yet in a colour of its own | AMD-UM | `descriptor/host.rs` |
| `VICTORY_RT_RESOLVE=0` and `VICTORY_ACTIVATE_RAYS=0`: with the builder off, leave out the pipelines `CS_RaytracingResolve` (shade the hits of rays that find nothing: some 1,000 draws a frame in the tester's report) and `CS_ScreenProbes_ActivateRays` | NV package (default there) and AMD-UM (test there); both run unless asked here | `pipeline/make.rs` |

Not ported: AMD-UM's `VICTORY_LIST_TWINS_MOVE` (it moves an AMD raw-buffer descriptor; on this GPU it changes nothing),
`VICTORY_SECTION_MB` (AMD's mapping workers), the band for the title's own light with rays (`VICTORY_AMBIENT_RT`, only
with the builder on). Tests: 420 `victory-gpu`, 46 `victory-formats`.

### What was measured (mean luma of 255; frames under 20; magenta-ish pixels)

| run | mean luma | near black | magenta-ish pixels |
|---|---|---|---|
| launcher as it was (stand-in 0.8, texture rates 64/6/8, no show-after) | 45.8 | 36 of 68 | 0.13 % |
| the same with `VICTORY_NEUTRAL=ff00ffff` | 65.7 | 17 of 53 | **0.52 %** |
| the same with the layer's texture rates (192 MB, 12 ms, 32 MB) and the magenta stand-in | 47.5 | 35 of 68 | **0.10 %** |
| stand-in 1.4 | 50.0 | 31 of 56 | 0.13 % |
| `VICTORY_RT_RESOLVE=0`, `_ACTIVATE_RAYS=0` | 46.7 | 36 of 57 | 0.15 % |
| the new launcher defaults (show-after, the layer's rates, stand-in 1.0) | 46.3 | 38 of 71 | 0.11 % |

- **Textures that had not arrived were a large part of the dark and flat faces and clothes.** With the stand-in magenta the
  picture's mean luma rose by 20 and the share of near-black frames fell from 53 % to 32 %; at the layer's own rates
  (the launcher had cut them to 64 MB, 6 ms and 8 MB of picked views a frame) the magenta was gone again. Peak working set
  21.0 GB against 20.7 GB, median frame 170 ms against 163 ms. The launcher now leaves the rates alone, except in `-Profile Lean`.
- **`VICTORY_SHOW_AFTER=1`** (off in the layer, and not set by this launcher; the NVIDIA and AMD-UM launchers and
  `scripts\play.ps1` set it): a slot shows a new texture only once its upload has run. The blocks of black on a shirt
  (a texture seen half uploaded) were smooth in the frames of the two runs with it; 3 of 3 runs survived. Now set by the launcher.
- **The stand-in's share is not what is dark.** 0.8, 1.0 and 1.4 move the mean luma by 4 and the near-black frames by 5 of
  60: the dark faces do not come from missing light. Default 1.0, `-Ambient 1.4` for more.
- **Leaving the ray-hit passes out** changed nothing measurable in the picture here (46.7 against 45.8; the title card's haze
  looked whiter with it) and dropped 1,000 draws a frame. Not made a default.
- **The title's own `rtDynamicShadows=true` hung the card (0x887A0006) 77 s into the run**, after two world frames; the low
  preset's `false` (the settings script) stays. One run.

### Not found: why skin is black

In every run, with and without the builder, the faces of people in the dark van are black with lit eyes and hair, while
the jumpsuit and shirt are lit. The magenta stand-in does not show on them (so it is not a texture waiting), the stand-in's
share does not light them, and the ray-traced run has them black too. NV's notes name one cause on a host whose view heap
is capped at 1,000,000 views, as this GPU's is: the title's heap has 1,245,184 slots, slots past the part kept in place are
made afresh in the dynamic slots, and a view a shader picks there by a computed index reads null (`people, cables,
shadows`: 60,149 reads in one of their runs, `descriptor/viewmap.rs`, `VICTORY_VIEW_MAP`). It is the lead that fits
(people, black). It was tried on the merged build (`merge-nv`, `VICTORY_VIEW_MAP=1` with its switches off): the title ended
with an access violation in its own code (0xC0000005) 98 s in, before the world's frames, and no picture came of it. It is
not in this branch.

## Why faces are black: slots past the capped view heap (2026-11-28, night)

**Cause confirmed by a run.** The host's shader-visible view heap is capped at 1,000,000 views on this GPU. The title's
heap has 1,245,184 slots, and 262,144 of the host's are the dynamic slots (tables made afresh for a draw), so only title
slots 0 to 738,304 have a host slot in place. A shader that picks a view by an index it computes (people's textures, as
VIctory-NV's notes say: "people, cables, shadows") reads the null slot past that: black skin with lit eyes and hair.

The test: `VICTORY_DYNAMIC_CAPPED=65536` (an experiment knob, no longer in the code) kept 934,000 title slots in place. In
the same opening scene where the launcher's default shows a black face, that run showed a face with its skin texture, lit
and detailed (a few blocks of it still missing). But the dynamic slots are needed: tables refused for want of them (each a
dropped draw) were 0 of 12,016 a frame at 262,144 slots, 2,291 of 11,298 (20 %) at 65,536 and 5,806 of 10,493 (55 %) at 32,768.
So the slot count cannot simply be cut; the fix has to be a map of title slots to host slots.

**VIctory-NV's view map (`VICTORY_VIEW_MAP`) does not work here yet.** It was ported by hand onto this tree (about 2,000
lines: `descriptor/viewmap.rs`, the heap and draw code, the shader lowering that reads picked slots through the map); it compiled
and its own tests passed (425 `victory-gpu`, 305 `victory-shader`). Run with `VICTORY_VIEW_MAP=1` and `=200000`:
the title ended with an access violation in its own code (0xC0000005) 84 to 108 s in, before the world's frames, both times, as
it had on the merged `merge-nv` build earlier (that crash at +0x23cf683, these at +0x23cf683 and +0x4e9b54a: no one place).
The pool of 64 pages was used up at once (62 pages given to draws, none to textures, 132 to 180 pages refused). **And with
the map off the port made the default slower**: median frame 605 and 627 ms in two runs against 172 ms before it, so it was
taken out again and is not in the repository. VIctory-NV's own version is on the branch `merge-nv`.

Next, in this order: find what the title's crash reads or writes (the title's descriptor memory and the host's `map`
page table are the places the port touches), take the pool size from the pages the title really picks in (the log's
`insight textures: viewmap` line says), and measure the per-frame cost of the picked-slot clamp in the translated shaders
(`view_pick_limit`) before anything is made a default.

## Why every run was slow on 2026-11-29: pipelines with static samplers were compiled in every run

**Symptom.** Median world frame 583-623 ms (runs of the pre-port `main`, the port with the view map off, and the port with it
on), against 140-205 ms on 2026-11-28 with the same code. The log's recording line said `500.4 ms waiting for pipelines` a
frame (the era of 172 ms: `0.0 ms`), the frame line `dropped 339 without a host pipeline (743 being made)`, and the
pipeline library's line `made=1866 loaded=1705` of some 3,570 pipelines a run. A second run of the same build did not get
faster, and the library's file grew by only 8 MB between them.

**Not the cause.** The view map (a port of VIctory-NV's on a local branch, not in `main`: run with the map off it was as slow),
that port itself (the pre-port `main`, built in another worktree, was as slow), the card (the same parts of the frame as in the fast era: CPU prepare 36-60 ms, card 60-150 ms,
copy-back 60-110 ms).

**Cause.** `library::with_static_samplers` keeps the pipelines that have static samplers out of the pipeline library, made
in every run, "the driver's own cache on disk makes that quick". That rule came from NVIDIA's driver, which keeps static
samplers in a table of its own and puts their places in it into a compiled pipeline (VIctory-NVIDIA's measurement: a
pipeline stored in one process and loaded in another read a 3D table through the wrong sampler). On this card 1,866 of
the run's 3,570 pipelines have static samplers. The Intel driver keeps compiled pipelines in one file of 512 MiB per
program (`<user profile>\AppData\LocalLow\Intel\ShaderCache\<one file per program>`: the game's was
536,869,928 bytes, full, on 2026-11-29), and 5,000
pipelines of 170 KB each and the translations of the experiments of 2026-11-28 do not fit. So most of the ones with
static samplers were compiled afresh in every run, 1,133 of them recorded as slow (`slow-pipelines.txt`: 69 over 10 s,
217 over 5 s, the slowest 21.7 s). The host waits for a pipeline it needs up to `VICTORY_PIPELINE_WAIT_MS` (500) a
frame, and with some 740 queued behind six workers it used all of it in every frame of the first minutes of the world.
`victory warm --used` only filled the driver's file, which was full, so it said "0 to make" and changed nothing.

**What was measured to find it.** Counters in the library's save line (`load_differs`, `load_not_found`, `load_other`,
`store_refused`): 9 refused loads and no refused stores in a whole run, so the library works for what it is allowed to hold
and the 1,866 were not refusals; they never reached it (`MADE` counts a pipeline made past the library as well).

**Fix.** VIctory-NV's fixed order of static samplers (`pipeline/samplers.rs`, from its `merge-nv` tree, with its four
tests): every process makes the samplers of a list kept beside the library (`static-samplers.txt`) in the list's order
right after its device is made, and a sampler new to the list is added at its end. A sampler's place in the driver's table
is then its line in the list, in every process, whichever pipeline asks first, so a pipeline stored under the list's name
keeps its samplers when another process loads it. The pipelines with static samplers are now loaded from and stored in the
library (named `<name>.s<list>`); `VICTORY_LIBRARY_ORDERED_SAMPLERS=0` makes them in every run again, and
`VICTORY_SAMPLER_ORDER=0` does not use the list. (VIctory-NV has the library part off by default, for lack of a game check
of `PS_CompositeNMB`; here it is on, since the file of the driver is full.) The fingerprint of the known pipelines takes the
list's name in, so `victory warm` starts again once.

| run (same build, same scene) | median frame | made / loaded | waiting for pipelines |
|---|---|---|---|
| before, three runs | 583, 600, 623 ms | about 1,850 made | 500 ms a frame |
| 1 after: stores them | 218 ms | 1,939 made, 2,105 loaded | 0.0 ms in the late frames |
| 2 after: loads them | **212 ms** | **35 made, 4,057 loaded**, none being made | 0.0 ms |

The same two steps on the clean `intel-pipeline-samplers` branch (the old translations, so the library did not hold them):
a first run of 556 ms median (1,358 made and stored, the library's file 1.126 to 1.43 GB), a second that loaded them
(140 made, 3,873 loaded, 0.0 ms waiting, 130-215 ms frames) and ended at 151 s in a device removal: `page fault ... inside
freed ["list scratch (type 34)", ... "indirect ba..."]`, the fault of the section "Six stops on a GPU page fault", not
touched by this change (one run in about twelve that day; the earlier long runs had it at 114 s and 313 s).

The library's file grew from 711 MB to 1.126 GB. The world still begins 50-60 s into a run (the front end, not the pipelines).

**Not checked.** Whether a pipeline loaded with the list's places samples exactly as one made in the run: the world frames
of run 2 show smooth gradients and no posterization, but the scene of a frame number differs between runs, so no frame was
compared pixel by pixel. A frame of the opening cutscene from a run with `VICTORY_LIBRARY_ORDERED_SAMPLERS=0` and one
with the library, at the same shot, would settle it.

**Where the card's time goes now** (`intel-sweep.ps1 -Only gputime`: `VICTORY_GPU_TIMING=1`, `VICTORY_D3D12_DRED=1`; lists
are timed on their own, so the sums are shares, not a cost alone): 168 ms a frame in 1,293 kinds of command, spread thin:
compute dispatches 70 ms, mesh draws (the twins) 68 ms, indirect 22 ms. The heaviest are people: `MS_VS_PedTransformPreSkinD`
with `PS_DeferredPedTexturedNC` 15.7 ms (157 draws), `CS_PedStandardSkinning_8` 4.8 ms, the hair strands
(`smh_gen_*:CS_InterpolateStrands`, `smh_sim_1:CS_SolvePerVertConstraint`) 5.4 ms and `compute_graph_ops:CS_MatMul*` 7.8 ms
(about a quarter of the card in a cutscene of faces); then one title dispatch of 11.3 ms (DXIL hash `8e614708143ef917`, one
a frame, 12.7 ms at its longest, 18,040 bytes, no samplers; it is in none of the archives `victory shader-info` reads, which
skips the 16 files over 2 GB, so its name is not known) and 2.4 ms for `6a6c7b7fde59134f`.

**The switch sets of the two low-end repositories did nothing here.** The runtime switches of
real69xaros/victory-lowend-guide and vix0e0e/VIctory-LITE (measured on 4 GB NVIDIA cards) that exist in this tree and are
off (`intel-sweep.ps1 -Only base,lowend-cpu,lowend-copy,lowend-gpu`, 90 s of world each, library warm): `base` 210 ms median,
`lowend-cpu` (`VICTORY_THIN`, `ASYNC_SUBMIT`, `JOIN_PARTS=8`) 218, `lowend-copy` (`WIDE_MERGE`, `RELAY_COPY`, `JOIN_COPIES`,
`CARD_REHASH_RUNS`, `CARD_STEPS=2`) 211, `lowend-gpu` (`JOIN_BARRIERS`, `INDIRECT_BATCH=2`, `INDIRECT_WINDOW`) 212: all
survived, none different from noise. The world frame here is held by the card (89-92 % busy, 130-155 ms of the 200), those
switches take CPU time off. What those repositories have that this tree lacks (`VICTORY_TEXTURE_DROP_MIPS`,
`VICTORY_PLACED_NORMAL`, the memory trims of `Play-4GB-VRAM.cmd`) is about memory, which the Arc's frame does not wait on
(the texture cap `VICTORY_TEXTURE_MAX` already stands at 512 on a card that shares the PC's memory).

**Skipping the 11 ms dispatch** (`-Only skip8e61`, i.e. `-SkipPipelines 8e614708143ef917`): median 202 ms against 210, the
card's part of a frame 132-154 ms against 140-155; the opening cutscene's prison-window shot looked the same in the captured
frames (lit hair and top, the window, the same colours). What the pass does is not known, so it is not skipped by default:
a scene that needs it (water, fog, the world outdoors) was not looked at.

**Trap.** A comparison of builds is only worth anything if the library and the driver's file are in the same state: run
each build twice and take the second. (`scripts\preload-intel.ps1` removes every `VICTORY_*` variable but the path ones, so a
translation switch set in the shell does not reach it: warm with the switch in the script, not the shell.)

## Not known yet

- **What the card stops on.** Not the output counts (3 of 3 runs, unperturbed) and not one program. Probably not the mesh
  shaders' work (empty draws stop it), not DRED and not the overlap of indirect draws, but each of those three is one run made
  while another session compiled (`all-zero`, `dred-off`, `ind-fence`). What the reports show is a copy the host records at
  the end of a list, right after a barrier, that does not finish, once mesh draws have been prepared in the list (or a mesh
  `ExecuteIndirect` in a long run of them).
  Next steps: first repeat `all-zero`, `dred-off` and `ind-fence` three times each on a quiet machine
  (`scripts\intel-sweep.ps1 -Only all-zero,dred-off,ind-fence -Repeat 3 -Seconds 220 -MinFreeGB 16.5 -Hold`, about half an
  hour of the card); then `-Dred full` markers on every host copy (twin, copy-back, card budget; `host.rs` has them for the first two now)
  to name the stuck one and its resources; a run with the depth twins switched off (`VICTORY_DEPTH_TWINS=nodepth` removes
  only the depth plane's); an Intel driver newer than 8724 (Intel's download page lists newer 32.0.101 builds, 8991 WHQL and 8992 non-WHQL;
  none is installed here); a report to Intel naming the copy once it is known.
- What the title's run has that the standalone test has not. Run to the end, one setting at a time and 120 s each
  (`scripts\intel-fuzz.ps1 -List`): a copy queue and a compute queue, the title's targets with a pixel shader, 780
  pipelines, a heap rewritten while read, the twins' copies of a `D32_S8` depth; none stops the card, so the hang does
  not need those. Written but not run (or run only 20 s, `smoke`): indirect executions, memory held near 17 GB, views
  past the end of their buffers, vertex draws between the mesh draws, the title's own translated programs, a
  two-slice depth-stencil twin, and everything together (`all`). Not in the test at all: the host's copies of title memory
  into card buffers while the draws read them, and real meshlet data (the stuck lists can be captured with
  `docs/replay.md` only below 17 GB).
- Whether a newer Intel graphics driver (8724 is from 2026-04) changes it; the device-removed data names no
  page-fault address on this vendor.
- `MS` programs wrote the declared maxima of vertices and primitives every time; with
  `VICTORY_MESH_COUNTS=exact` they pass the console's own counts, and the card stopped all the same (see above).
- Whether the process itself or other programs took the RAM (the `.mem.csv` of the next run).
- Which title memory kinds block `-InPlace` (`-Probe` logs a census 30 s and 150 s in).
- Whether any change to the buffer-copy pass is needed or safe.

## A compute twin for the mesh draws: the study (2026-11-27)

Question: can the title's mesh draws be drawn on this card without the driver's mesh pipeline, which stops
the card (26 of 27 runs that issued them), so that the nine draws in ten of a world frame that are missing
come back? The idea: the same translated mesh program, built as a **compute twin** that writes its vertices
and primitive indices into a buffer, then a vertex shader that reads that buffer (`SV_VertexID`) with the
title's own pixel shader, one non-indexed draw per mesh draw. Everything below is offline: the title's files,
the translator, and the logs of runs that did issue mesh draws; no game run was made for it.

### What the world frame needs

- Frame 2796 of the capture of 15:35 (`frames-20261127-153511\frame-2796-ops.txt` in `intel-overlord`, 4,629
  op lines): 898 `DROPPED indirect kind 10` (`VICTORY_MESH_TEST=skip`). The title's indirect executions are
  all **one record, no count buffer** (`indirect kind N max 1`: 173 kind 2 and 9 kind 1 in that frame, 87 and
  77 in frame 3056): a mesh draw is one `DispatchMesh(x, y, z)` whose `x` a GPU pass wrote, and nothing the
  title declares bounds `x`. The op list does not say which mesh shader a dropped draw had, nor its groups.
- Groups, from the "indirect mesh dispatches" statistic of the runs that did issue them (13 one-second lines
  in two runs, world frames: `victory-20261127-154020.log` and `intel-overlord`'s `145435`): **1,967 to
  10,461 groups a frame** (median 6,154), the largest single record **449 groups** (median of the per-second
  largest 228). That is about 7 groups a draw over 898 draws. The host's clamp runs a record of more than
  65,535 groups empty, and a list's budget is 2^27 threads, 2^20 mesh groups.
- Per group, from the 489 mesh programs the logs show the title creating pipelines for (564 pipelines,
  470 with a pixel shader, 94 depth-only; translated offline with `VICTORY_TRANSLATE_ONLY=<those hashes>`
  and `VICTORY_EMIT_DUMP`, read with `scripts\mesh-census.py`): **all 489 are 128 threads, 128 vertices, 128
  primitives**, no per-primitive outputs. A lane writes its own vertex and its own primitive and the
  translator always declares the maxima (`mesh_prologue`), so a group's output is a fixed block. Vertex
  scalars per vertex: 4 to 68, median 25; 84 programs (17 %) write a position alone; 27 write a clip distance.

| What one thread group writes (128 vertices as 4-byte scalars + 128 triangles as 3 x u32) | Bytes |
|---|---|
| smallest (position only) | 3,584 |
| median | 14,336 |
| mean | 13,972 |
| 90th percentile | 27,648 |
| largest (68 scalars) | 36,352 |

### The buffer

| | smallest shader | mean (13,972 B) | largest shader for every group (36,352 B) |
|---|---|---|---|
| a frame of 1,967 groups | 7 MB | 27 MB | 72 MB |
| the median frame, 6,154 groups | 22 MB | 86 MB | 224 MB |
| the largest frame seen, 10,461 groups | 38 MB | 146 MB | 380 MB |
| the largest record seen, 449 groups | 1.6 MB | 6.3 MB | 16.3 MB |
| a record at the clamp's limit, 65,535 groups | 0.23 GB | 0.92 GB | 2.4 GB |
| a list's budget, 2^20 groups | 3.8 GB | 14.7 GB | 38 GB |

- **A worst case sized from what the title declares does not exist**: no count buffer, no maximum; the
  groups are whatever a GPU pass wrote, up to the clamp. A static buffer for the clamp's limit is 0.9 to
  2.4 GB a draw, for the list's budget 15 to 38 GB. No-go as a design: the buffer has to be sized by us.
- **The memory is the PC's**: the process is 17.5 to 19.5 GB private in the world, and the free RAM of the 3
  world runs with a timeline went down to 0.2, 0.3 and 1.0 GB of 31.4 GB. A buffer for a whole frame (146 MB
  for the largest frame seen, 380 MB at the ceiling) would be a sixth to all of that floor, and the card's
  texture budget comes from the same free RAM. A buffer **reused by each draw** (the twin's dispatch, a UAV
  barrier, the draw that reads it, a UAV barrier, the next draw) needs only the largest single record: 16.3 MB
  at the largest shader, so a **32 MB arena** (923 groups at the largest shader, 2,401 at the mean; a draw
  that does not fit is left out and counted) is 3 to 16 % of that floor. The vertex shader can read the arena
  through a root UAV, so it stays in the unordered-access state and only UAV barriers are needed.
- **Allocation is on the GPU**: the group count is in GPU memory, so the host's clamp pass (which already
  reads that record) would also write the twin's two argument records (`Dispatch(x, 1, 1)` and
  `DrawInstanced(x * 384, 1, 0, 0)`) into the scratch buffer the executions read, with no extra pass or state.
  No compaction is needed: a draw owns the arena from offset 0, and a primitive a lane culls is three zero
  indices (degenerate, no pixels).
- **Traffic** at the median frame: 86 MB written by the twin and 236 MB read by the vertex shader (6,154 x 384
  corners, about 100 bytes each, no post-transform reuse), against the 275 to 337 ms the world frame takes
  without mesh draws: a few ms of memory bandwidth. The cost is the commands: about 5 more per mesh draw
  (clamp, dispatch, draw, two barriers), about 4,500 a frame.

### Attributes against the title's pixel shaders

- Every one of the **470 pipelines with a pixel shader** the logs show links: each pixel input that is not a
  rasteriser value is an output of the same mesh program with the same semantic, index, register and mask
  (`scripts\mesh-census.py`: 0 not covered). A vertex shader that declares the mesh program's own output
  signature and passes the values through links the same way; the pixel shader is the title's, unchanged.
- The pixel shaders' system-value inputs are all the rasteriser's, as in a mesh pipeline: position (442 of 442
  programs), barycentrics (224), front face (105), clip distance (30). None reads `SV_PrimitiveID`.
- Winding and provoking vertex are the draw's: the indices are the mesh program's own triples, and the
  rasteriser state is the pipeline's.

### What the translator and host have to do

- Translator (`victory-shader`, `emit/lower.rs`): lower the same program as compute (`numthreads(128,1,1)`,
  the lane and group ids it already has) with the export writing into a raw UAV block of the arena instead of
  `storeVertexOutput`/`emitIndices` (vertex `v` of group `g` at `g*128+v`, 4 bytes a scalar in `OSG1` element
  order; the indices as arena vertex numbers; a culled primitive as zeros), and a vertex shader built from
  the same element list (`stub_vs` in `emit/host.rs` and `rect.rs` already build shaders from nothing). About
  35 places read `s.mesh.is_some()` and mean "lanes are the console's, exports are per lane".
- Host (`victory-gpu`): a compute pipeline and a vertex+pixel pipeline made beside the mesh pipeline from the
  title's graphics state (`pipeline/host.rs` makes both kinds already), the arena, the clamp writing the two
  records, and the bind of the mesh stage's resources as compute: `bind(list, p, compute)` takes the title's
  state from `self.compute` or `self.graphics` by the same flag that picks the `SetCompute*` call, so the twin
  can run with the graphics roots copied over the compute roots for its dispatch.

### Verdict

**Go, as a staged prototype**: the memory (with an arena a draw reuses), the matching and the command count
do not stop it; the translator and host changes are about a thousand lines in two crates. One thing the
figures cannot say, and it decides whether the drawing is worth finishing:

1. **Does the twin avoid the hang?** Stage A: the compute twin of a few shaders runs for every mesh draw of
   those shaders and writes the arena, nothing is drawn. If the card still stops, it is the shaders' code or
   what they read, not the driver's mesh pipeline, and stages B and C are not worth building (that is a
   finding for the session hunting the cause too). If it lives for 200 s in the world, the mesh pipeline is
   the suspect.
2. Stage B: the vertex shader and the draw for the same shaders; the first captured frames are compared with
   the current ones (`intel-sweep.ps1 -Capture`).
3. Stage C: all shaders, and direct dispatches (`x` known on the CPU).

Not known: whether stage A lives (the whole point); how the groups divide between shaders in a world frame
(the op list does not name the shader of a dropped draw: it takes a run that issues them); whether some mesh
programs use group-shared memory or barriers in a way a compute lowering breaks (all 489 are 128 lanes, and
`mesh_prologue` already refuses cross-lane operations); the cost of the barriers per draw.
