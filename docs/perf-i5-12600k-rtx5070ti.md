# Performance target: i5-12600K + RTX 5070 Ti, stable 30 fps

Working notes for the `pre-dev` branch. The goal is a stable 30 fps (33.3 ms
frames, 95th percentile close to the median) on a 6P/12T + 4E CPU with a
16 GB Blackwell card. Nothing here has been measured on that PC yet: every
row in the table below is a comparison still to be run.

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

Keep a change only if the 95th and 99th percentile frame times fall on
repeated runs without new stutter, audio dropouts or late textures.
