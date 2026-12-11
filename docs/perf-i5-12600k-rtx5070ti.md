# Performance target: i5-12600K + RTX 5070 Ti, stable 30 fps

Working notes for the `pre-dev` branch. The goal is a stable 30 fps (33.3 ms
frames, 95th percentile close to the median) on a 6P/12T + 4E CPU with a
16 GB Blackwell card. The first instrumented Series X capture is recorded in [the dated profile report](perf-i5-12600k-rtx5070ti-profile-2026-12-11.md).
It is diagnostic data only: there was no repeatable route or uninstrumented benchmark,
so the A-G comparisons below remain to be run.

## What this branch changes for that CPU

| Thread | Before | Now (default) |
|---|---|---|
| Title threads, the layer's frame threads | P-cores (processors 0-11) | unchanged |
| `dstorage` decompression | 4 workers, any processor | 2 workers on the E-cores (12-15) |
| XMA decoder | 1 thread, any processor | 2 threads on the E-cores, voices split between them |
| Pipeline compiles, driver threads, the rest | any processor | unchanged |

Four E-cores are the least that is isolated, so the 12600K is the smallest
CPU this applies to. The storage workers lose the most: two E-core workers
decompress less than four unbound ones, which shows as later textures while
driving fast, not as frame time.

## Upstream performance work brought over

These are merged in upstream `main` and were missing from this line. For
all but #4477 and #2100 the files they change were the same here as upstream
before the change, so the result is upstream's file. #4477 and #2100 were
merged by hand beside this line's own code. All of it type-checks on a Linux harness with the Windows crates stubbed,
and the unit tests that need no Windows call pass there (`larp-gpu` 237,
`larp-hle` 189, among them the two-decoder XMA comparison, the placement
and storage-worker plans, the lock-free lookups and the pipeline queue).
None of it has run on Windows or in the game.

| Change | What it does | Switch |
|---|---|---|
| #1526, #1537, #1566 | The region, buffer-object and final-range lookups every draw makes read without taking a lock | none |
| #2338, #2226, #2159, #2158, frame interval | Per-frame scratch vectors are reused instead of allocated | none |
| #4477 | The title's fence wait spins 64 times and then sleeps on the value, instead of spinning for as long as it waits | `LARP_OPT_FENCE_WAIT=0` |
| #2100 | mimalloc is the binary's allocator, so the recording threads stop queueing on the system heap's lock | none (build without the commit to compare) |
| #1716 | Texture tiling and detiling by whole macro-tiles | none |
| #4434 | A compile worker passes over a pipeline whose shader another worker is compiling, so the driver compiles it once (hand-ported to this line's queue) | none |

Four upstream fixes came with them, for code the ports lean on: the
read-back seqlock's ordering race (#1774), a fence wait with no event that
now blocks until the value is reached (#2215), realtime storage requests
keeping their priority (#4014), and the diagnostics build's counting
allocator across a reallocation (#2537).

#1716 is the one measured here, with `detile_bench` on a 2-core cloud VM
(Xeon, 2.1 GHz), median microseconds a pass, before and after:

| Case | Detile | Tile |
|---|---|---|
| 4K BC7 mip 0 | 2371 to 1649 | 2881 to 1493 |
| 4K BC1 mip 0 | 1127 to 822 | 1349 to 745 |
| 2K RGBA8 mip 0 | 2145 to 1738 | 3047 to 1719 |
| 2K RGBA8, all 12 mips | 3298 to 2495 | 4832 to 2585 |
| 1K BC7 4 KB mip 0 | 79 to 86 | 134 to 54 |

Fewer spinning or lock-waiting threads matters most on this CPU: ten or so
hot title threads share six P-cores, and a thread that spins takes half a
core from the one beside it.

## Check that it took effect

In `play.log` (or the launcher's log), near the start, three lines and their fields:

- `thread placement: the title's threads and the layer's frame threads are bound ...` with `bound` 0-11, `bg` 12-15 and `free` 0-15
- `dstorage: workers` with `workers=2`, `pin_bg=true` and `bg_cpus=Some(4)`
- `XMA decoder: threads (LARP_XMA_PRIORITY)` with `workers=2`

## Settings for every run

- `series-x` launcher (16 GB card), `larp.exe nv-profile --mb 2048` once.
- `LARP_FRAME_RATE=30`, frame generation off, the upscaler as you play it.
- `LARP_CARD_TIMES=1` so the log says whether the card or the CPU sets the frame time.
- Second launch or later (pipelines compiled, `drawn-pipelines.txt` written),
  the same route and time of day in game, at least two minutes each.

The frame lines (`times between presents over N frames: ... median, 95th
percentile, 99th ...`) are written at info level; `tools/frame-report`
turns a time window of them into one row.

## Comparisons, one change at a time against the default

| Run | Set | Asks |
|---|---|---|
| A | nothing | the new default |
| B | `LARP_BG_CORES=free` | is the isolation a gain at all (this is the old behaviour, with two XMA threads) |
| C | `LARP_DSTORAGE_WORKERS=4` | four unbound storage workers, XMA still on the E-cores: do textures arrive sooner, at what cost in frame time |
| D | `LARP_CORES=hybrid` | Opus and DSP workers on the E-cores as well |
| E | `LARP_SUBRENDER_WORKERS=6` | eight recording threads on six P-cores, or six |
| F | `LARP_PRELOAD_THREADS=medium` | eight compile workers instead of twelve while playing |
| G | `LARP_OPT_FENCE_WAIT=0` | the title's own spinning fence wait: does the sleeping one cost latency or gain frame time |

## One profiling run

After the comparisons, one run with the built-in sampler on gives what the
next round of work needs: where the CPU time goes on this CPU, by thread and
function, and what the frame's threads wait on.

- `LARP_REA_PROFILE=<file>`: samples of the title, the layer and the driver by thread, and the wait chains of the frame's threads.
- `LARP_PHASE_LOG=<file>`: the time of each of the title's phases in a frame.

Both cost frame time while on, so do not compare this run's frame times with
the others. Two minutes on the same route is enough.

Keep a change only if the 95th and 99th percentile frame times fall on
repeated runs without new stutter, audio dropouts or late textures.
