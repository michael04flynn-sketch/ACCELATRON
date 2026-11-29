# Runs the Intel launcher once per setting, unattended, and says which settings the game survives.
#   scripts\intel-sweep.ps1 -Exe <path of your own copy's executable>
# Each run gets -Seconds (default 180: the world starts about 85 s in, and every device removal so
# far came 10 to 35 s after that); a run still alive then is closed by the sweep and counts as
# "survived" when the game had got into the world (frames of 100 ms and more), else "no world":
# that run says nothing, run it again. A run that ends sooner is reported with how it ended. Every run writes its own log
# and memory timeline in logs\ (play-intel-lowmem.ps1 does that); the table is saved there too.
# Table columns from the run's last statistics: MedianMs (world frames), Waiting (texture slots waiting for room),
# Unmapped (passed over: the title had unmapped their memory), LateS (mean seconds a texture waited for memory),
# MinFreeGB / PeakGB (the PC's lowest free RAM and the game's peak working set, from the .mem.csv).
#   -Only base,skip-fsr4   run just those
#   -Repeat n              run each of them n times (three runs of one setting in a row)
#   -Hold                  wait for a game run that is on to end, then keep a placeholder process named victory.exe
#                          alive for the whole sweep, so that no other launcher starts a game run on the card between
#                          two of these runs
#   -List                  show the settings and stop
# Close big programs first: the launcher refuses to start under its free-RAM floor, and the sweep
# then stops. Each run may reset the GPU (a device removal): the screen can go black for a second.
param(
    [Parameter(Mandatory)][string]$Exe,
    [int]$Seconds = 180,
    # With a value: each run ends that many seconds after the world's first frame (a frame of 100 ms
    # and more). The title's wait on the front end varies a lot between runs (85 s to over 200 s), so
    # with a fixed -Seconds one run had 140 s of world and the next 20 s; this gives every run the same
    # stretch. -Seconds is then only the longest a run may take (use 400 and more).
    [int]$WorldSeconds = 0,
    [int]$PauseSeconds = 20,
    # Passed to the launcher as -MinFreeGB when given (its default is 23).
    [double]$MinFreeGB,
    [string[]]$Only,
    [int]$Repeat = 1,
    [switch]$Hold,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [string]$Launcher,
    # Each run saves PNG frames of the world (and the frames' op lists) to logs\frames-<time>\<setting>\
    # (VICTORY_CAPTURE, VICTORY_CAPTURE_WORLD; the launcher's -Capture does the same for one run).
    [switch]$Capture,
    [switch]$List
)

if (-not $Launcher) { $Launcher = Join-Path $PSScriptRoot 'play-intel-lowmem.ps1' }   # (not in the param block: $PSScriptRoot is empty there in Windows PowerShell 5.1)

# name -> what is passed to the launcher on top of -Exe and -Build. In the order of how much each
# tells: what stays when a setting is taken away says what it was.
$experiments = [ordered]@{
    # the launcher as it is: on an Intel GPU the host skips the title's mesh draws (the others below draw them)
    'default'      = @{ MeshTest = '' }
    'base'         = @{}
    # the FidelityFX FSR4 compute passes (created at world entry before every hang so far)
    'skip-fsr4'    = @{ SkipFsr4 = $true }
    # every submission waited for: no copy-back thread, nothing sent ahead
    'no-relay'     = @{ More = @{ VICTORY_RELAY = '0' } }
    # mesh draws run their shaders but rasterise one pixel / are not issued at all
    'mesh-scissor' = @{ MeshTest = 'scissor' }
    'mesh-skip'    = @{ MeshTest = 'skip' }
    # the six mesh shaders whose hashes end in 40 (scripts\intel-mesh-bisect.ps1: that bucket hung
    # alone, run of 2026-11-27 11:08), skipped: if this survives they are the cause
    'skip-40'      = @{ SkipPipelines = '0384efa1b7bcd540,0d9d1c59733d6340,15ac5676f1960a40,4332a100adad3d40,70c4f59493d78540,a56a584996afb040' }
    # only the four depth-only cascade shadow mesh shaders (MS_VS_CascadeShadows_draw, a straight-line
    # program of 628 lines that stopped the card with one group), and everything but them
    'mesh-shadows-only' = @{ MeshTest = 'only:05393503e72397a3,45ace4127ac61cfd,d42a640660651285,f507ff49d4aadd4b' }
    'mesh-no-shadows'   = @{ SkipPipelines = '05393503e72397a3,45ace4127ac61cfd,d42a640660651285,f507ff49d4aadd4b' }
    # the shadow shaders alone, with a barrier on all work after each dispatch (a hang that goes is a race
    # between draws), and with no groups in the dispatch (a hang that stays is in the pipeline's state)
    'shadows-fence'     = @{ MeshTest = 'only:05393503e72397a3,45ace4127ac61cfd,d42a640660651285,f507ff49d4aadd4b'; More = @{ VICTORY_MESH_FENCE = '1' } }
    'shadows-zero'      = @{ MeshTest = 'only:05393503e72397a3,45ace4127ac61cfd,d42a640660651285,f507ff49d4aadd4b'; More = @{ VICTORY_MESH_ZERO = '1' } }
    # the mesh programs as compute twins (VICTORY_MESH_TWIN, docs/intel-arc.md, "A compute twin"): stage A runs
    # each mesh draw's program as compute, storing its vertices and indices in an arena, and draws nothing (a run
    # that still hangs says the hang is in what the programs do and read, not in the mesh pipeline); stage B draws
    # the arena with a vertex shader and the title's pixel shader; the third is stage B for the four shadow
    # cascade programs alone
    'twin'         = @{ MeshTest = 'skip'; More = @{ VICTORY_MESH_TWIN = 'all' } }
    'twin-draw'    = @{ MeshTest = 'skip'; More = @{ VICTORY_MESH_TWIN = 'all'; VICTORY_MESH_TWIN_DRAW = '1' } }
    'twin-shadows' = @{ MeshTest = 'skip'; More = @{ VICTORY_MESH_TWIN = '05393503e72397a3,45ace4127ac61cfd,d42a640660651285,f507ff49d4aadd4b'; VICTORY_MESH_TWIN_DRAW = '1' } }
    # Lighting with the compute twin drawing the meshes. Without the structure builder the title's screen
    # probes find no rays (blocks of stale light on the ground, black indoors); VICTORY_AMBIENT is the
    # stand-in for that light (ambient.rs): a share of an estimate worked out from the frame.
    # _AIR bounds what the air scatters (a brown veil indoors at sunset), _SHADE the creases.
    'twin-amb'     = @{ MeshTest = 'skip'; More = @{ VICTORY_MESH_TWIN = 'all'; VICTORY_MESH_TWIN_DRAW = '1'; VICTORY_AMBIENT = '1' } }
    'twin-amb08'   = @{ MeshTest = 'skip'; More = @{ VICTORY_MESH_TWIN = 'all'; VICTORY_MESH_TWIN_DRAW = '1'; VICTORY_AMBIENT = '0.8' } }
    'twin-amb-air' = @{ MeshTest = 'skip'; More = @{ VICTORY_MESH_TWIN = 'all'; VICTORY_MESH_TWIN_DRAW = '1'; VICTORY_AMBIENT = '1'; VICTORY_AMBIENT_AIR = '2' } }
    # Ray tracing: the console's structure builder run on the host (off unless VICTORY_BVH_BUILDER=1: it needs
    # every one of its programs to have a host pipeline, and its stages run all or none), with the compute twin
    # drawing the meshes. The log says 'the ray-tracing structure builder runs' or 'stays off ... missing=N'.
    # With it running the indirect-light stand-in switches itself off. _quarantine: what its stages store is
    # kept in the host's copies and not written into title memory (the first thing to try after a crash).
    # Where the process's time goes (victory-loader profile.rs): the stacks of its busiest threads sampled every
    # 10 ms between second 300 and 360 of the run (the world starts 50 to 280 s in: run with -Seconds 380),
    # counted into logs\profile-world.txt ({logs} stands for the logs folder).
    'profile'        = @{ MeshTest = ''; More = @{ VICTORY_PROFILE = '300,360,10,{logs}\profile-world.txt' } }
    # Where the card's time goes, by pipeline (diagnostics build): each list is timed on its own and the commands noted
    # (VICTORY_D3D12_DRED=1), the log's `the card's time by command (timing run)` lines name the costliest pipelines.
    'gputime'        = @{ More = @{ VICTORY_GPU_TIMING = '1'; VICTORY_D3D12_DRED = '1' } }
    # The runtime switches of real69xaros/victory-lowend-guide and vix0e0e/VIctory-LITE (measured on 4 GB NVIDIA cards, 16 GB RAM) that
    # exist here and are off: the CPU side (lists recorded on threads of ours, submissions prepared on one), the copy-back and relay
    # copies, and the barriers and indirect batches; and the card's clocks kept up. On the Arc B390 none moved the median (2026-11-29).
    'lowend-cpu'     = @{ More = @{ VICTORY_THIN = '1'; VICTORY_ASYNC_SUBMIT = '1'; VICTORY_JOIN_PARTS = '8' } }
    'lowend-copy'    = @{ More = @{ VICTORY_WIDE_MERGE = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_CARD_STEPS = '2' } }
    'lowend-gpu'     = @{ More = @{ VICTORY_JOIN_BARRIERS = '1'; VICTORY_INDIRECT_BATCH = '2'; VICTORY_INDIRECT_WINDOW = '1' } }
    'awake'          = @{ More = @{ VICTORY_CARD_AWAKE = '1' } }
    # The one compute dispatch that took 11.3 ms of the card a frame in the timing run of 2026-11-29 (a title shader of an archive
    # `victory shader-info` does not read, DXIL 18,040 bytes): what does the picture lose without it? (202 ms median against 210.)
    'skip8e61'       = @{ SkipPipelines = '8e614708143ef917' }
    # Intel XeSS super resolution as the upscaler of the title's FidelityFX calls (set XESS_DIR to the SDK's bin folder)
    'xess'           = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}' } }
    # The texture size cap on this GPU: unset, the host caps a texture made while the card is at 97 % of its budget
    # (always, here) at 256 pixels; these set it outright, with XeSS (XESS_DIR) as the upscaler
    # XeSS super resolution without frame generation (the plain swap chain)
    'xess-nofg'      = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_FRAMEGEN = '0' } }
    # Smaller windows of title memory on the PC's side (shadow.rs): root views read from their address to the end of
    # their 4 MiB cell, so a window held what lies below the lowest address ever asked for too (1.9 GB of 2.6 GB in the world).
    # xess-tails (both settings) ran once: a page fault in a freed 1 MiB window 60 s into the world (docs/intel-arc.md);
    # xess-kb1024 is the grid alone, to tell which of the two it was.
    'xess-tails'     = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_WINDOW_TAILS = '1'; VICTORY_WINDOW_KB = '1024' } }
    'xess-kb1024'    = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_WINDOW_KB = '1024' } }
    # Memory diet (2026-11-28): where the card stands in the world is 97 to 99 % of its budget (the runs that ended with
    # 0x8007000E were all there), so each of these takes something off the card's use or the PC's. One step at a time:
    # a = the grid of windows and the largest texture side, b = a + less card room for textures and title buffers,
    # c = b + the cap on windows nothing holds and the smaller texture upload rate.
    # Lighting without ray tracing (2026-11-28), with -Capture to look at the frames: base is the launcher's default (the
    # stand-in for the indirect light on, reflections too); light-off is what every earlier Intel run had (the title's own
    # light, which without rays is black where the sun does not reach); light-nospec leaves out the reflections' estimate;
    # light-rt runs the title's rays through the structure builder (every frame: slow, rooms get their light, noise from
    # structures that overlap, docs\intel-arc.md).
    # Still dark (2026-11-28, after VIctory-AMD-UM and VIctory-NV-2026-11-28 were read), with -Capture: neutral paints the stand-in
    # for textures not there yet magenta (what is magenta is a texture that waited, not a dark one); amb10 and amb14 raise the
    # stand-in's share; rtres0 leaves out the programs that shade the hits of rays that find nothing (VIctory-NVIDIA's default,
    # VIctory-AMD-UM's test); reach0 is the root views' windows as they were before the reach fix.
    'dk-neutral'     = @{ MeshTest = ''; More = @{ VICTORY_NEUTRAL = 'ff00ffff' } }
    # The launcher's texture rates are the low-memory ones (64 MB a frame of uploads, 6 ms of early ones, 8 MB of picked views
    # checked; the layer's own are 192, 12 and 32): texfast is the layer's, with the magenta stand-in to count what waits.
    'dk-texfast'     = @{ MeshTest = ''; More = @{ VICTORY_NEUTRAL = 'ff00ffff'; VICTORY_TEXTURE_STAGE_MB = '192'; VICTORY_EARLY_TEXTURES_MS = '12'; VICTORY_PICKED_MB = '32' } }
    # A slot shows a new texture only once its upload has run (VICTORY_SHOW_AFTER=1: off in the layer and not set by this
    # launcher; VIctory-NVIDIA's, VIctory-AMD-UM's and scripts\play.ps1 set it): shown at once, a texture is seen half
    # uploaded, as blocks of black on a shirt, and read by the lists on the card while it is made.
    'dk-showafter'   = @{ MeshTest = ''; More = @{ VICTORY_SHOW_AFTER = '1' } }
    'dk-showafter-tf' = @{ MeshTest = ''; More = @{ VICTORY_SHOW_AFTER = '1'; VICTORY_TEXTURE_STAGE_MB = '192'; VICTORY_EARLY_TEXTURES_MS = '12'; VICTORY_PICKED_MB = '32' } }
    'dk-amb10'       = @{ MeshTest = ''; More = @{ VICTORY_AMBIENT = '1.0' } }
    'dk-amb14'       = @{ MeshTest = ''; More = @{ VICTORY_AMBIENT = '1.4' } }
    'dk-rtres0'      = @{ MeshTest = ''; More = @{ VICTORY_RT_RESOLVE = '0'; VICTORY_ACTIVATE_RAYS = '0' } }
    'dk-reach0'      = @{ MeshTest = ''; More = @{ VICTORY_ROOT_REACH_KB = '0' } }
    'light-off'      = @{ MeshTest = ''; More = @{ VICTORY_AMBIENT = '0'; VICTORY_AMBIENT_AIR = '0'; VICTORY_AMBIENT_SPECULAR = '0' } }
    'light-nospec'   = @{ MeshTest = ''; More = @{ VICTORY_AMBIENT_SPECULAR = '0' } }
    'light-once'     = @{ MeshTest = ''; More = @{ VICTORY_AMBIENT_ONCE = '1' } }
    'light-rt'       = @{ MeshTest = ''; More = @{ VICTORY_RT_TRACE = '1'; VICTORY_BVH_BUILDER = '1'; VICTORY_AMBIENT = '0' } }
    'diet-a'         = @{ MeshTest = ''; More = @{ VICTORY_WINDOW_KB = '1024'; VICTORY_TEXTURE_MAX = '512' } }
    'diet-b'         = @{ MeshTest = ''; More = @{ VICTORY_WINDOW_KB = '1024'; VICTORY_TEXTURE_MAX = '512'; VICTORY_TEXTURE_ROOM_PERCENT = '78'; VICTORY_CARD_BUFFERS_MB = '256' } }
    'diet-c'         = @{ MeshTest = ''; More = @{ VICTORY_WINDOW_KB = '1024'; VICTORY_TEXTURE_MAX = '512'; VICTORY_TEXTURE_ROOM_PERCENT = '78'; VICTORY_CARD_BUFFERS_MB = '256'; VICTORY_WINDOW_BUDGET_MB = '1024'; VICTORY_TEXTURE_STAGE_MB = '32' } }
    # Where the time goes with XeSS and frame generation on: the stacks of the busiest threads every 20 ms between second
    # 240 and 300 (the world starts 45 to 110 s in: run with -Seconds 320), counted into logs\profile-xess.txt; read it with
    # scripts\profile-report.py (it names the host's functions from the build's .pdb)
    'xess-profile'   = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_PROFILE = '240,300,20,{logs}\profile-xess.txt' } }
    # The chain of work and waits behind 4 presents from second 200 on (victory-gpu timeline.rs: a Chrome trace and a .txt
    # summary in logs\; wraps the title's waits for the whole run, so it slows it a little)
    'xess-timeline'  = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_TIMELINE = '200,4,{logs}\timeline-xess.json' } }
    # Switches the host's code documents as measured on other machines and leaves off (host.rs, list/thin.rs, cores.rs):
    # a small fill of upload memory goes on without waiting for flights that cannot have written it (mode 2: no shader wrote
    # that page in the last 600 frames); the relay's fetches over the card's copy queue; list calls only written down and
    # translated by threads of ours; the submitting thread alone on a fast core; no thread asked onto the fast cores
    # VIctory-NVIDIA's launcher settings (scripts/play.ps1 there, README "26-30 fps on an RTX 5070"; same as nv-all)
    # with XeSS; the second without keeping the card's clocks up (VICTORY_CARD_AWAKE)
    'xess-nv'        = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'; VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'; VICTORY_SHOW_AFTER = '1'; VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '8'; VICTORY_UPLOAD_AHEAD = '1' } }
    'xess-nv-noawake' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'; VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_SHOW_AFTER = '1'; VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '8'; VICTORY_UPLOAD_AHEAD = '1' } }
    # The title's page mappings (victory-hle xmem.rs; the streaming log's M lines: per second what its mapping calls cost):
    # in the world a map or an unmap system call took 1 to 2 ms (the process's one address-space lock, shared with the
    # write guards' protection changes) and 8 threads map a group of pages side by side by default; the NVIDIA
    # launcher has one. 'auto' is 1 while mapping takes little of the time, 16 while it is what streaming waits for.
    'xess-map1'      = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = '1' } }
    # page-mapping copies that map a run of consecutive pages in one view (after one mapping thread: the runs are
    # taken where the copies are mapped by the caller), with the copies' pages and runs counted in the streaming log
    'xess-maprun'    = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = '1'; VICTORY_MAP_RUNS = '1' } }
    # the GPU's time by pipeline and kind of command (a timing run: every list waited for on its own, no relay), to see
    # what the card spends a frame on
    'xess-gputiming' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_GPU_TIMING = '1' } }
    # the title's renderer patches (README "Renderer patches"), each alone and all five
    'xess-portguard' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_PORT_GUARD = '1' } }
    'xess-ports'     = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_PORT_CONSTANTS = '1'; VICTORY_PORT_DESCRIPTORS = '1'; VICTORY_PORT_CBV = '1'; VICTORY_PORT_GUARD = '1'; VICTORY_PORT_JOURNAL = '1' } }
    # the six ray-tracing and light-probe compute passes that cost most in the per-command timing run (66 of the 158 ms of
    # noted card time a frame; names from the title's shader archive: Primary_GatherVBuffer, IrradianceCache_GatherVBuffer,
    # ScreenProbes_TraceRays_RayBinning_BVH, sr_tracing RaytraceVBuffer, IrradianceCache_ShadowTrace, GatherAlphaVBuffer) are
    # dropped, on top of one mapping thread and runs of pages: the frame's gain and what the picture loses
    'xess-maprun-skiprt'         = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = '1'; VICTORY_MAP_RUNS = '1'; VICTORY_SKIP_PIPELINES = '3592426e3e9142d8,f22a76fcb967ee59,b58eb3ca6ee46427,6d7fe7745ab9c6d8,f607780aa8e502d0,36f04a4ed0ad1d9b' } }
    # the same with the stand-in for the indirect light (`VICTORY_AMBIENT=1`, ambient.rs)
    'xess-maprun-skiprt-ambient' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = '1'; VICTORY_MAP_RUNS = '1'; VICTORY_AMBIENT = '1'; VICTORY_SKIP_PIPELINES = '3592426e3e9142d8,f22a76fcb967ee59,b58eb3ca6ee46427,6d7fe7745ab9c6d8,f607780aa8e502d0,36f04a4ed0ad1d9b' } }
    # the launcher's mapping settings since 2026-11-28 are one thread and runs of pages (play-intel-lowmem.ps1); this is the
    # way before it, eight threads and a view a page, for comparisons with the runs of that morning
    'xess-map8'      = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = '8'; VICTORY_MAP_RUNS = '0' } }
    # the same six passes through their own switch (VICTORY_RT_TRACE, any build): every 4th frame, and never (what
    # xess-maprun-skiprt did through the diagnostics build's list of hashes: the control for the switch)
    'xess-maprun-rt4' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = '1'; VICTORY_MAP_RUNS = '1'; VICTORY_RT_TRACE = '4' } }
    'xess-maprun-rt0' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = '1'; VICTORY_MAP_RUNS = '1'; VICTORY_RT_TRACE = '0' } }
    # every buffer of ours is kept alive for 20 s after it was made (VICTORY_GRAVEYARD): the page-fault stops of
    # 2026-11-28 came 3.5 to 9 s after the buffer at the address went; a stop with this on names the buffer as alive
    'xess-graveyard' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_GRAVEYARD = '20' } }
    # the dispatch of compute shader b0fc38d36f25b863 (512 groups, 17 ms a frame on average in the per-command timing run,
    # 57 to 67 ms in single lists) is dropped: what the frame gains, and whether the title goes on (a test, not a fix:
    # what the shader does for the title is not known)
    'xess-skipb0fc'  = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_SKIP_PIPELINES = 'b0fc38d36f25b863' } }
    # as xess-gputiming, with a text and a timestamp for every command (device-removed data on full): the log's "the card's
    # time by command (timing run)" lines say which pipelines and kinds of command the card spends a frame on
    'xess-gputiming-full' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_GPU_TIMING = '1'; VICTORY_D3D12_DRED = 'full' } }
    # one run that measures both sides in the same scene: every 25 s the guard port goes on or off, and the log's "A/B phase"
    # lines say each phase's mean, median and p90 frame (crate::ab)
    'xess-ab-guard'  = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_AB = '25,VICTORY_PORT_GUARD' } }
    # no once-a-second sweeps of host copies (to see whether they have to do with the mapping calls' slow stretches or the page faults)
    'xess-nosweep'   = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_SWEEP = '0' } }
    # the host keeps 5 GB of RAM free instead of 2.5 when it works out the card's budget: the world runs with 1.3 to 1.9 GB
    # free and Windows compressing memory (a "Memory Compression" process of 0.7 to 1 GB), and the mapping calls have stretches
    # of 1 to 5 ms a call; does less paging end them?
    'xess-reserve5g' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_UMA_RESERVE_MB = '5120' } }
    # the profile of the late stretch (seconds 140 to 220 of the run), where those stretches begin in most runs
    'xess-profile-late' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_PROFILE = '140,220,20,{logs}\profile-xess-late.txt' } }
    'xess-mapauto'   = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_MAP_THREADS = 'auto' } }
    'xess-fill2'     = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_FILL_TITLE = '2' } }
    'xess-relaycopy' = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_RELAY_COPY = '1' } }
    'xess-thin'      = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_THIN = '1' } }
    'xess-lane'      = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_LANE_CORE = '1' } }
    'xess-cores0'    = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_FAST_CORES = '0'; VICTORY_FAST_WIDE = '0' } }
    'xess-tex512'    = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_TEXTURE_MAX = '512' } }
    'xess-tex1024'   = @{ MeshTest = ''; More = @{ VICTORY_XESS_DIR = '{xess}'; VICTORY_TEXTURE_MAX = '1024' } }
    # (the launcher's default is no ray tracing, VICTORY_RT_TRACE=0 and the builder off; these run the builder with the title's passes)
    'bvh'            = @{ MeshTest = ''; RtTrace = 'every'; More = @{ VICTORY_BVH_BUILDER = '1' } }
    'bvh-quarantine' = @{ MeshTest = ''; RtTrace = 'every'; More = @{ VICTORY_BVH_BUILDER = '1'; VICTORY_BVH_QUARANTINE = '1' } }
    # nothing is ever let go (host copies of title buffers and textures stay): if the hang goes, a view in
    # the heap that a shader picks by an index reads memory the host had given back
    'no-sweep'     = @{ More = @{ VICTORY_SWEEP = '0'; VICTORY_TEXTURE_SWEEP = '0' } }
    # the debug layer with GPU-based validation (descriptor kinds and ranges of what shaders pick
    # from the heap by an index; very slow, so give it -Seconds 420 or more)
    'gbv'          = @{ D3dDebug = $true; Profile = 'Lean'; More = @{ VICTORY_D3D12_GBV = '1' } }
    # every title buffer's copy in the PC's memory (the card's own copies are copied into with
    # COPY_DEST states that the debug layer found read as shader resources without a barrier)
    'card-off'     = @{ More = @{ VICTORY_CARD_BUFFERS = '0' } }
    # a host heap of one slot bound for the sampler / view heap the title did not set (the debug
    # layer: SetComputeRootSignature before a sampler heap, 114 times in a run)
    'fallback-heaps' = @{ More = @{ VICTORY_FALLBACK_HEAPS = '1' } }
    # descriptor reads as data by plain loads instead of getDimensions on a picked handle
    'no-getdims'   = @{ More = @{ VICTORY_NO_GETDIMS = '1' } }
    # mesh draws on and the device-removed data (D3D12's auto breadcrumbs, which the launcher turns on to light by default and
    # which put a marker write after every command of every list) off
    'dred-off'     = @{ Dred = 'off' }
    # the same with the full device-removed data (a text for every command: the report names the copy or draw that
    # does not finish; slower)
    'base-dred'    = @{ Dred = 'full' }
    # the title's own counts of vertices and primitives in the mesh programs instead of the declared maxima
    # (VICTORY_MESH_COUNTS=exact: docs\intel-arc.md), mesh draws on
    'exact'        = @{ More = @{ VICTORY_MESH_COUNTS = 'exact' } }
    'exact-dred'   = @{ Dred = 'full'; More = @{ VICTORY_MESH_COUNTS = 'exact' } }
    # the one mesh program (MS_VS_Transform_4dbafe93, with its pixel shader 3711fdad456538a1) whose ExecuteIndirect was
    # the first command not finished in two runs (command 107 of a list of 160, 14 s after its pipeline's first bind):
    # its draws alone, and every draw but its own
    'only-ea2e'    = @{ MeshTest = 'only:ea2eadde55090b27' }
    'skip-ea2e'    = @{ SkipPipelines = 'ea2eadde55090b27' }
    # indirect mesh executions (most of the title's mesh draws), each issued with a count of 0 (the clamp and all state
    # as before: nothing runs), and with a barrier on all work after each / every 8th one
    'ind-zero'     = @{ More = @{ VICTORY_MESH_INDIRECT = 'zero' } }
    'ind-fence'    = @{ More = @{ VICTORY_MESH_INDIRECT = 'fence:1' } }
    'ind-fence8'   = @{ More = @{ VICTORY_MESH_INDIRECT = 'fence:8' } }
    # every mesh draw, direct and indirect, issued empty (zero groups, a count of 0): all the state of a draw and no work
    'all-zero'     = @{ More = @{ VICTORY_MESH_ZERO = '1'; VICTORY_MESH_INDIRECT = 'zero' } }
    # the three above together (if this one hangs too, none of them is the cause alone)
    'all-three'    = @{ More = @{ VICTORY_CARD_BUFFERS = '0'; VICTORY_FALLBACK_HEAPS = '1'; VICTORY_NO_GETDIMS = '1' } }
    # memory against CPU time, with the host's default (no mesh draws: the settings that stay stable); compare
    # the frame times in the logs (scripts do not average them: `ms/frame` lines of the world)
    # the settings VIctory-NVIDIA's launcher plays with (scripts/play.ps1 there: relay 2, copy queue,
    # card steps, indirect batch, thin lists, joined copies...), with the host default for meshes
    'nv-all'       = @{ MeshTest = ''; More = @{ VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'; VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'; VICTORY_SHOW_AFTER = '1'; VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '8'; VICTORY_UPLOAD_AHEAD = '1' } }
    # the same without keeping the card's clocks up (a compute queue spinning between submissions: on an
    # iGPU that shares the CPU's power budget it may cost more than it gives)
    'nv-noawake'   = @{ MeshTest = ''; More = @{ VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'; VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_SHOW_AFTER = '1'; VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '8'; VICTORY_UPLOAD_AHEAD = '1' } }
    # Textures (the host caps a streamed texture's side at 1024, 512 from 92 % of the card's budget, 256
    # from 97 %: on this GPU the budget is what is in use plus the free RAM less the reserve, so in the
    # world it stands at 100 % and every texture made then is 256 pixels at most) and what limits how many
    # are made (the card's room is the PC's free RAM)
    'tex-512'      = @{ MeshTest = ''; More = @{ VICTORY_TEXTURE_MAX = '512' } }
    'tex-1024'     = @{ MeshTest = ''; More = @{ VICTORY_TEXTURE_MAX = '1024' } }
    'inplace'      = @{ MeshTest = ''; InPlace = $true }
    'reserve-2g'   = @{ MeshTest = ''; More = @{ VICTORY_UMA_RESERVE_MB = '2048' } }
    # the indirect light stand-in the NVIDIA launcher turns on (80 %)
    'ambient'      = @{ MeshTest = ''; More = @{ VICTORY_AMBIENT = '0.8' } }
    'lean'         = @{ Profile = 'Lean'; MeshTest = '' }
    'fast'         = @{ Profile = 'Fast'; MeshTest = '' }
    # the card's budget as the system gives it
    'uma-off'      = @{ More = @{ VICTORY_UMA_HEADROOM = '0' } }
}
function Format-Setting($value) {
    if ($value -is [bool]) { return '' }
    if ($value -is [hashtable]) { return '@{' + (($value.Keys | ForEach-Object { "$_='$($value[$_])'" }) -join '; ') + '}' }
    "$value"
}
if ($List) {
    foreach ($name in $experiments.Keys) {
        $shown = ($experiments[$name].Keys | ForEach-Object { ("-$_ " + (Format-Setting $experiments[$name][$_])).Trim() }) -join ' '
        "{0,-13} {1}" -f $name, $(if ($shown) { $shown } else { '(as the launcher is)' })
    }
    return
}
$names = @($experiments.Keys)
if ($Only) {
    $Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })   # (-File passes a comma list as one string)
    $unknown = @($Only | Where-Object { $_ -notin $names })
    if ($unknown) { Write-Host "Unknown: $($unknown -join ', '). Known: $($names -join ', ')"; exit 1 }
    $names = @($Only)   # in the order given, repeats too (-Only base-dred,exact,exact)
}
# Each setting $Repeat times, in the order given.
$seen = @{}
$plan = @(foreach ($name in $names) {
    foreach ($k in 1..$Repeat) {
        $seen[$name] = 1 + [int]$seen[$name]
        [pscustomobject]@{ Name = $name; Label = $(if ($seen[$name] -gt 1 -or $Repeat -gt 1) { "$name#$($seen[$name])" } else { $name }) }
    }
})
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$logs = Join-Path $repo 'logs'
New-Item -ItemType Directory -Force -Path $logs | Out-Null

# What a log says about how the run ended.
function Get-Outcome([string]$path) {
    $text = [IO.File]::ReadAllText($path)
    $how = 'ended'
    if ($text -match '0x887A0006') { $how = 'hung (0x887A0006)' }
    elseif ($text -match '0x8007000E') { $how = 'out of memory (0x8007000E)' }
    elseif ($text -match '0x887A0005') { $how = 'device removed (0x887A0005)' }
    elseif ($text -match 'panicked at') { $how = 'panic' }
    elseif ($text -match 'window closed: suspending the title') { $how = 'window closed (by the user)' }
    $frames = [regex]::Matches($text, 'frame=(\d+)') | ForEach-Object { [int]$_.Groups[1].Value }
    $last = if ($frames) { ($frames | Measure-Object -Maximum).Maximum } else { 0 }
    $secs = $null
    if ($text -match '# Exit code (-?\d+)[^\r\n]*? after (\d+) s') { $secs = [int]$Matches[2] }
    # Whether the game got into the world: its frames take 300 ms and more, the front end's 33 ms.
    # (A run that stays at the front end for the whole time proves nothing about the hang; 3 of 9
    # runs of one session did.)
    $slowest = 0.0
    foreach ($m in [regex]::Matches($text, '([0-9.]+) fps, ([0-9.]+) ms/frame')) {
        $slowest = [math]::Max($slowest, [double]::Parse($m.Groups[2].Value, [Globalization.CultureInfo]::InvariantCulture))
    }
    [pscustomobject]@{ How = $how; LastFrame = $last; Seconds = $secs; World = ($slowest -ge 100) }
}

# The game of this repository (target\<build>\victory.exe): only that is waited for and closed. Another
# victory.exe, e.g. a test binary somebody else is running from a copy elsewhere, is left alone (it can
# still change the timings: run when it is gone if the numbers matter).
function Get-OurGame {
    Get-Process -Name victory -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith((Join-Path $repo 'target'), [StringComparison]::OrdinalIgnoreCase) }
}

# What a run's log says about textures and memory, from its last statistics (the sweep's table columns).
function Get-RunStats([string]$path) {
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $text = [IO.File]::ReadAllText($path)
    $last = { param($rx) $m = [regex]::Matches($text, $rx); if ($m.Count) { $m[$m.Count - 1] } else { $null } }
    $r = [ordered]@{ Waiting = ''; Unmapped = ''; LateS = ''; MedianMs = ''; MinFreeGB = ''; PeakGB = '' }
    $m = & $last 'textures picked by index: (\d+) uploaded so far \((\d+) MB\), (\d+) waiting, (\d+) passed over unmapped'
    if ($m) { $r.Waiting = [int]$m.Groups[3].Value; $r.Unmapped = [int]$m.Groups[4].Value }
    $m = & $last 'the same after waiting for memory: (\d+), mean (\d+) ms'
    if ($m) { $r.LateS = [math]::Round([double]$m.Groups[2].Value / 1000, 0) }
    # world frames only (the front end's are 33 ms): the median of the logged ms a frame
    $ms = @([regex]::Matches($text, '([0-9.]+) fps, ([0-9.]+) ms/frame') |
        ForEach-Object { [double]::Parse($_.Groups[2].Value, $inv) } | Where-Object { $_ -ge 100 } | Sort-Object)
    if ($ms.Count) { $r.MedianMs = [math]::Round($ms[[int][math]::Floor(($ms.Count - 1) / 2)], 0) }
    $csv = [IO.Path]::ChangeExtension($path, '.mem.csv')
    if (Test-Path $csv) {
        $free = @(); $ws = @()
        foreach ($row in Import-Csv $csv) {
            $w = 0.0
            if ([double]::TryParse($row.victory_private_mb, [ref]$w) -and $w -ge 1000) {
                $free += [double]$row.free_ram_mb; $ws += [double]$row.victory_ws_mb
            }
        }
        if ($free.Count) {
            $r.MinFreeGB = [math]::Round(($free | Measure-Object -Minimum).Minimum / 1024, 1)
            $r.PeakGB = [math]::Round(($ws | Measure-Object -Maximum).Maximum / 1024, 1)
        }
    }
    [pscustomobject]$r
}

# Whether the log written so far has a frame of 100 ms or more (the world: the front end's are 33 ms).
function Test-InWorld([string]$path) {
    try {
        $fs = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
        try {
            $len = $fs.Length
            $take = [int][math]::Min($len, 400000)
            [void]$fs.Seek($len - $take, 'Begin')
            $buf = New-Object byte[] $take
            $got = $fs.Read($buf, 0, $take)
            $text = [Text.Encoding]::UTF8.GetString($buf, 0, $got)
        } finally { $fs.Dispose() }
    } catch { return $false }
    foreach ($m in [regex]::Matches($text, '([0-9.]+) fps, ([0-9.]+) ms/frame')) {
        if ([double]::Parse($m.Groups[2].Value, [Globalization.CultureInfo]::InvariantCulture) -ge 100) { return $true }
    }
    return $false
}
$holder = $null
if ($Hold) {
    $waited = 0
    while (Get-Process -Name victory -ErrorAction SilentlyContinue | Where-Object { $_.Path -notlike '*victory-fuzz*hold*' }) {
        if ($waited -ge 900) { Write-Host 'A victory.exe is still running after 15 minutes: stopping.'; exit 1 }
        if ($waited -eq 0) { Write-Host 'A victory.exe is running; waiting for it to end.' }
        Start-Sleep -Seconds 2
        $waited += 2
    }
    $holdDir = Join-Path $env:TEMP 'victory-fuzz\hold'
    New-Item -ItemType Directory -Force -Path $holdDir | Out-Null
    Copy-Item -Force (Join-Path $env:SystemRoot 'System32\ping.exe') (Join-Path $holdDir 'victory.exe')
    $holder = Start-Process -FilePath (Join-Path $holdDir 'victory.exe') -ArgumentList @('-n', '3600', '127.0.0.1') -WindowStyle Hidden -PassThru
    Write-Host "Holding the card (placeholder process $($holder.Id), at most an hour)."
}
$foreign = { Get-Process -Name victory -ErrorAction SilentlyContinue | Where-Object { $_.Path -notlike '*victory-fuzz*hold*' } | Where-Object { -not $holder -or $_.Id -ne $holder.Id } }

$rows = @()
$n = 0
try {
foreach ($item in $plan) {
    $n++
    $name = $item.Name
    if (Get-OurGame) {
        Write-Host 'A victory.exe of this repository is still running; close it first.'
        break
    }
    $others = @(& $foreign)
    if ($others) { Write-Host ("  (note: {0} other victory.exe running, not ours: PID {1}; it may change the timings)" -f $others.Count, (($others | ForEach-Object { $_.Id }) -join ', ')) }
    Write-Host ("[{0}/{1}] {2}: up to {3} s" -f $n, $plan.Count, $item.Label, $Seconds)
    # Mesh draws on, unless the setting says otherwise: the host skips them on an Intel GPU by default.
    $splat = @{ Exe = $Exe; Build = $Build; MeshTest = 'off' }
    if ($PSBoundParameters.ContainsKey('MinFreeGB')) { $splat['MinFreeGB'] = $MinFreeGB }
    foreach ($k in $experiments[$name].Keys) { $splat[$k] = $experiments[$name][$k] }
    if ($Capture) {
        if (-not $frames) { $frames = Join-Path $logs ('frames-' + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
        $more = @{}
        if ($splat['More']) { foreach ($k in $splat['More'].Keys) { $more[$k] = $splat['More'][$k] } }
        $more['VICTORY_CAPTURE'] = Join-Path $frames ($item.Label -replace '[^\w.#-]', '_')
        $more['VICTORY_CAPTURE_WORLD'] = '1'
        $more['VICTORY_CAPTURE_WORLD_ALSO'] = '60,120,180,240,300,400,500'
        New-Item -ItemType Directory -Force -Path $more['VICTORY_CAPTURE'] | Out-Null
        $splat['More'] = $more
    }
    if ($splat['More'] -and -not $env:XESS_DIR -and ($splat['More'].Values -contains '{xess}')) { Write-Host '  XESS_DIR is not set: this run has no XeSS although its name says so.' -ForegroundColor Yellow }
    if ($splat['More']) { $m2 = @{}; foreach ($k in $splat['More'].Keys) { $m2[$k] = ([string]$splat['More'][$k]).Replace('{logs}', $logs).Replace('{xess}', [string]$env:XESS_DIR) }; $splat['More'] = $m2 }
    $started = Get-Date
    $job = Start-Job -ScriptBlock { param($launcher, $splat) & $launcher @splat } -ArgumentList $Launcher, $splat
    $cap = $started.AddSeconds($Seconds)
    $limit = $cap
    $worldAt = $null
    while ($true) {
        $finished = Wait-Job $job -Timeout 5
        if ($finished -or (Get-Date) -ge $limit) { break }
        if ($WorldSeconds -gt 0 -and -not $worldAt) {
            $cur = Get-ChildItem $logs -Filter 'victory-*.log' -ErrorAction SilentlyContinue |
                Where-Object { $_.LastWriteTime -ge $started.AddSeconds(-2) } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
            if ($cur -and (Test-InWorld $cur.FullName)) {
                $worldAt = Get-Date
                $due = $worldAt.AddSeconds($WorldSeconds)
                if ($due -lt $cap) { $limit = $due }
                Write-Host ("  the world began {0:N0} s in; ends the run {1} s later" -f ($worldAt - $started).TotalSeconds, $WorldSeconds)
            }
        }
    }
    $closed = $false
    if (-not $finished) {
        $closed = $true
        Get-OurGame | Stop-Process -Force
        [void](Wait-Job $job -Timeout 90)
    }
    $null = Receive-Job $job -ErrorAction SilentlyContinue
    Remove-Job $job -Force
    $log = Get-ChildItem $logs -Filter 'victory-*.log' -ErrorAction SilentlyContinue |
        Where-Object { $_.LastWriteTime -ge $started.AddSeconds(-2) } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $log) {
        Write-Host '  No log: the launcher did not start the game (probably the free-RAM floor). Stopping.'
        $rows += [pscustomobject]@{ Setting = $item.Label; Result = 'not started'; Seconds = ''; LastFrame = ''; Log = '' }
        break
    }
    $o = Get-Outcome $log.FullName
    # (A run the sweep closed counts as survived only if its log has no device removal, out of memory or panic:
    # a run that died a few seconds before the sweep closed it used to be reported as survived.)
    $failed = $o.How -match 'hung|out of memory|device removed|panic'
    $result = if ($closed -and -not $o.World) { 'no world' } elseif ($closed -and $failed) { $o.How } elseif ($closed) { 'survived' } else { $o.How }
    $secs = if ($closed) { [int]((Get-Date) - $started).TotalSeconds } else { $o.Seconds }
    Write-Host ("  {0}, {1} s, last frame {2}" -f $result, $secs, $o.LastFrame)
    $st = Get-RunStats $log.FullName
    $rows += [pscustomobject]@{ Setting = $item.Label; Result = $result; Seconds = $secs; LastFrame = $o.LastFrame; MedianMs = $st.MedianMs; Waiting = $st.Waiting; Unmapped = $st.Unmapped; LateS = $st.LateS; MinFreeGB = $st.MinFreeGB; PeakGB = $st.PeakGB; Log = $log.Name }
    if ($n -lt $plan.Count) { Start-Sleep -Seconds $PauseSeconds }
}
} finally {
    if ($holder -and -not $holder.HasExited) { $holder.Kill() }
}

Write-Host ''
$table = $rows | Format-Table -AutoSize | Out-String
Write-Host $table
$survivors = @($rows | Where-Object { $_.Result -eq 'survived' })
$base = $rows | Where-Object { $_.Setting -eq 'base' -or $_.Setting -like 'base#*' }
if ($survivors.Count -eq 0) {
    Write-Host 'No setting survived. The hang does not depend on any of them; the logs name the command it stops at.'
} elseif ($base -and $base.Result -eq 'survived') {
    Write-Host 'The base setting survived: nothing to bisect (try a longer -Seconds).'
} else {
    Write-Host ("Survived: {0}. What those settings take away is where to look." -f (($survivors | ForEach-Object { $_.Setting }) -join ', '))
}
$saved = Join-Path $logs ("sweep-{0:yyyyMMdd-HHmmss}.txt" -f (Get-Date))
$table | Out-File -FilePath $saved -Encoding utf8
Write-Host "Saved: $saved"
