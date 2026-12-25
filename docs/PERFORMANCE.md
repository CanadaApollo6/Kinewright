# Performance work

Kinewright performance is measured in three lanes, with shared desktop startup
and idle measurements. Use optimized release binaries, fixed workloads, and the
same machine for comparisons. Correct output, atomic edits, and undo/redo remain
acceptance requirements.

| Lane | Initial repeatable workload | Measures |
| --- | --- | --- |
| Typical editing | Two generated 1080p30 H.264/AAC sources, 3 tracks, 24 clips | Exact preview seek request to frame receipt; resident memory; preview cache residency |
| Heavy editing | Two generated 4K30 H.264/AAC sources, 4 tracks, 200 clips | The same seek and memory measurements at higher source resolution |
| Agent editing | 1,200 clips across 4 tracks, repeated 20-operation plans, 4,320 mapped transcript words | Core batch/undo/redo round trips, cached transcript mapping, resident memory |
| Shared desktop | Fresh empty project with installed harness discovery enabled | First UI callback, first preview upload, UI callback durations, RSS, CPU and OS threads |

The first pass and its evidence are in
[the September 16 report](reports/performance-2026-09-16/README.md).

## Reproduce

From the repository root on Linux with the native build dependencies installed:

```bash
source scripts/setup-ffmpeg.sh
cargo build --release -p kinewright-app
python3 scripts/measure-desktop.py --runs 5 --seconds 8 --output /tmp/desktop.json
cargo build --release -p kinewright-project --example performance_workloads
# Use separate processes so one lane does not inherit another lane's memory.
target/release/examples/performance_workloads --lane typical --seeks 30 --plans 100 --out /tmp/typical.json
target/release/examples/performance_workloads --lane heavy --seeks 30 --plans 100 --out /tmp/heavy.json
target/release/examples/performance_workloads --lane agent --seeks 30 --plans 100 --out /tmp/agent.json
```

Repeat each lane three or more times. Compare medians of run medians and report
p95 alongside the median. Keep the baseline binary before rebuilding; alternate
baseline and candidate runs when a difference is close to ordinary run variance.
Do not run builds or tests concurrently with timed workloads.

The workload example generates synthetic media with pinned FFmpeg arguments; it
requires no footage download, model, provider session or API key. Setup/generation
and probing are excluded from seek/edit timings. Generated `.kinewright` projects
remain alongside the media under `--workdir` (default `/tmp/kinewright-perf/workloads`).
The optional `--lane all` uses a shared engine: its memory figures are cumulative;
use separate processes for independent memory comparisons.

The desktop sampler opens real windows and closes them after the requested
interval. Do not edit these measurement instances. It isolates XDG data and cache
paths, leaves HOME and installed harness discovery intact, and cleans up its own
process group. It does not modify existing projects or app data. On other
platforms, `KINEWRIGHT_PERF_REPORT=/path/report.json` and
`KINEWRIGHT_PERF_SECONDS=8` enable the in-app timings; the Python process sampler
currently requires Linux `/proc`.

Run focused release microbenchmarks to isolate a hot path:

```bash
cargo test --release -p kinewright-core performance_batch_workloads -- --ignored --nocapture
cargo test --release -p kinewright-app is_dirty_memoized_poll_release_perf -- --ignored --nocapture
cargo test --release -p kinewright-agent served_tools_direct_vs_legacy_filtered_microbench -- --ignored --nocapture
```

These ignored tests report timings and compare behavior against the prior
algorithm. Correctness tests run normally. Wall-clock performance thresholds are
not part of ordinary CI: noisy shared runners would make them unreliable.

## Measurement boundaries

- First UI is elapsed time from `app::run` to completion of the first egui UI
  callback. It excludes dynamic-loader time and does not measure compositor
  presentation. First preview means the first texture has reached the UI.
- UI durations measure callback wall time, excluding GPU presentation, after a
  two-second warmup. They are not input-to-photon latency. No forced frame loop
  is added; the sampler schedules only its exit deadline.
- RSS includes process CPU memory and mapped native/driver allocations, but is
  not VRAM accounting. `/proc` high-water RSS spans the entire process, including
  initialization. Desktop CPU is percent of one CPU core and excludes child CLIs.
  Installed harness probes may still be running after the warmup.
- Seek tests use 1280x720 preview output from real 1080p/4K sources. They exercise
  decoding, compositing and channel delivery, not audio-clock playback or export
  throughput. The current fixtures are SDR H.264; HEVC, VFR, alpha, HDR and many
  distinct source files need separate performance lanes before generalizing.
- The agent lane measures local editing and cached transcript mapping. Model
  inference, network transport, MCP protocol round trips and Whisper execution
  are excluded. It does not time a complete autonomous edit session.

## Next measurements

Continue each lane with representative real projects. Add continuous playback
and dropped-frame counts, mouse/keyboard-to-preview latency, repeated open/close
cycles, long undo histories, many distinct source files, and export throughput.
Measure Windows independently. Investigate source verification concurrency and
thumbnail LRU updates only with a workload that exposes their actual cost.

## JA-1 S6 G20 host measurement

`docs/reports/ja1-s6/g20.md` measures the JA-1 §12 targets that a scripted host
workflow and a `/proc` sampler can reach. The workflow is queue, encode,
check, seal, save, comments, detach, exit and reopen, with a scripted
Reviewer. It ran on lavapipe and the RTX 3090, through `scripts/measure-g20.py`
and the `g20-measure` test.

- **Durable comment.** It passes the 250 ms target: the host round-trip p95
  was 191 ms on lavapipe and 199 ms on the 3090. A 300 ms delayed-write
  mutation raised it to 505 ms.
- **GUI targets.** Every GUI-side target stays OPEN: callbacks, gesture to
  frame, version presentation and Pause/Stop UI. So do the bounded-storage
  counters, guardian and provider RSS, and the Windows lanes.
- **Memory.** The RSS and VRAM figures cover a host running inside the test
  process, with no GUI. They are not whole-Studio figures.


## Switching the working edit during a decode (2026-12-25)

Switching Studio to another saved edit of the project does not wait for a frame that
is still decoding. The tests
`te14_fix1_decode_switch` and
`te14_fix1_retained_certificate_switch_after_memo_eviction` hold the decode and
switch at the same time. Until now they failed if the switch took more than two
seconds, which measured the machine and not the app.

| Switch while a frame decodes | Unoptimised test build | Host and project code optimised |
|---|---|---|
| Media already certified, as in normal use | 0.90 to 0.94 s | 0.40 to 0.44 s |
| Whole certificate cache cleared by the test | 1.54 to 1.75 s | 1.08 to 1.13 s |

These are four or five runs each on one laptop. The optimised build also carried
temporary timing marks, since removed. On one crowded core both tests
failed every time, although nothing was stuck.

The tests now count how long every working host thread is asleep at once, and fail
at two seconds of that. The switch must also finish within 20 seconds, whatever
the load. The second test certifies its media again before it starts watching,
because only the test clears the whole cache.

A switch that sleeps, waits for the decode or loops without end still fails. A
switch that only becomes slower through more work no longer does, up to 20 seconds.
Measure that with an optimised build.

## PF1 S4c qualified evidence (R91/R92/R93)

Fresh S4c collection is limited to desktop LL G4/G15/D13 on lavapipe, with frozen
documents/media, source-bound release binaries and native child receipts. It is
source-bound at `4783d5f` (1,190 counted lines): R92's single fresh G4 series
passes all 24 valid rows with zero missed callbacks and both arms above every
floor; G15 and D13 native contracts pass. The original invalid G4 series and
finding are explicitly superseded, with their bytes unchanged. Full workspace
fast plus strict Linux log verification passed on this source in round 3. E16 in
[PF1-EVIDENCE.md](PF1-EVIDENCE.md#e16--s4c-r91-c-plus-frozen-inputs) and the main-checkout
`target/review/pf/s4c-report.md` carry the exact outcomes, raw evidence and source
identity. The standing report-only PERFORMANCE lanes above are deferred; these
LL checks do not replace those measurements. G4 uses the accepted S3b shipping
state with a common test overlay and makes no speedup claim. S0 cleanup uses
successful process exit and parent reap; the candidate also checks its engine's
bounded teardown. Whole-process active RSS remains report-only pending a separate
allowance; G15's 4 MiB limit is only for settled idle.

The six-row G4 fps ranges are blend 29.526–29.959 (floor 15), explainer
29.859–29.959 (24), reel 29.826–29.926 (15), and typical 29.776–29.959 (24).
Aggregate validation and cached figures exit 0. R92-2 diagnostics for both
attempts are under `target/review/pf/s4/s4c/round-4/`: native nice 10 is observed;
new media/pacer-group threads are observed at nice 10, Linux priority 30,
SCHED_OTHER. Original per-thread priority is source-derived, not observed.
All 360 new five-second load samples contain contamination annotations;
one-minute load ranges from 6.22 to 20.59 and does not gate. Other projects'
processes were untouched; no worker build or test overlapped timing.

R93 changes only Python checkers/runners/tests: **1,260/1,260** retained counted lines, including the 31-line S0 overlay; no Rust, native, shipping, unsafe or lint-policy change. Fixed cached validation returns 0 for G4 round 4 (24 rows), G15 round 3 final (42 rows), and D13 round 3 final (3 rows), including successful wrapper-receipt agreement, D13 identity bounds/order and the lean frozen-media guard. No lane was re-measured. Collection used the pre-fix runner archive `8dab58af55029abcfea54e2c5188c3fbcd9f1037cbf737ad2bd2b34289115916`; this is not evidence collected by the fixed runner. The measured runners remain at the pinned `target/review/pf/s4/work/` paths. The separate fixed runner is archived at `target/review/pf/s4/archives/d3f9851547ee46439f670791a3a71f709d71950c6f8f6caf7284e83457da2c51.tar` (SHA-256 `d3f9851547ee46439f670791a3a71f709d71950c6f8f6caf7284e83457da2c51`) and extracted under `s4/s4c/fix-r93/fixed-runners/` for PF1-LH; `target/review/pf/s4c-fix-report.md` records both archives and the initial fingerprint mismatch.

The consumed-input record proves the frozen bytes at import and at the later checks. It does not prove the bytes the decoder opened. Substitution and restoration during a run, and resources referenced from inside a container, are not detected. R94 moves the full decoder-bound input snapshot to the unscheduled PF1-H slice.

Proposed qualified closure (pending the narrow re-check and both-OS/both-tier CI): **PF1 closes qualified on this desktop's recorded lavapipe stack: LL G4 passes all 24 fresh valid rows, G15 passes all 42 fresh-child settled-idle checks, and D13 passes its three-child/30-cycle retained-plane oracle and cleanup checks; whole-process active RSS remains unresolved/report-only, no RTX 3090 or supported-hardware playback claim is made, and every named deferral in E16 remains deferred, not passed; the consumed-input record proves frozen bytes at import and later checks, but does not prove decoder-opened bytes or detect substitution and restoration during a run or resources referenced from inside a container.**

D13 cleanup failure can emit one late `D13 sample` line within the same already-failed test binary (RR-2, R88).

- AVBuffer padding beyond the plane spans is not observed;
- FFmpeg-internal buffer-pool lifetimes are not observed;
- identity means plane address plus a lifetime generation, and a generation is recorded at each registration so that a reused pooled address is a new identity.

The historical 8,250 ms hold remains unexplained.

The R91 qualified scope carries these named deferrals, each **deferred, not passed**:

- I4, the LH part of I5, I8's lane-based L6, G3, G6, G7b, G8/L1–L6 and L4b, G11, G16, G17, both G18 decisions, R65 historical/intervening/cumulative, the standing PERFORMANCE reports, D6/the manual-VM WARP floor, and the RTX 4050 rerun;
- automatic journal-only sealing (B3). Until it exists, an interrupted unsealed series blocks: preserve every byte, stop, and return for a ruling (critic §2);
- the numerical whole-process RSS allowance, which stays unresolved;
- the D13 witness-body refactor (R86 B-7).

G3 and LH L4a remain unresolved under driver defaults. A failed in-scope LL gate remains a finding for lead disposition.


**Superseded by R94:** PF1-LH entry items under R93 (these do not defer PF1 gates): the full decoder-bound input snapshot (A-1); G4 floors in the pins schema (B-3); renaming G15's legacy protocol field (B-4); and a Linux CI job restoring the runner archive and running `test_lane.py` with `PF1_RUNNERS` (B-5).


## PF1-LH R97 checkpoint (2026-10-17)

R97 records qualified PF1-LH closure from the post-lane evidence check of source `9236f0e` and the fresh `fix2/fresh/` series. All 70 frozen invocations completed. Main-checkout `target/review/pf/pflh-review/evidence.md` retains the accepted evidence check; `target/review/pf/r97-rulings.md` records the disposition. The results retain the following workload and A-1 limits.

**G1 passed** the frozen `typical_1080p` P-play workload/protocol in all three candidate runs on this RTX 3090 under the recorded default driver policy (validator exit 0; Q3 slowdown sensitivity checked). **A-1:** consumed-input receipts check frozen bytes at import and later checks, not bytes opened by the decoder; substitution/restoration and container-internal resources are not detected. This is not a speedup, supported-hardware real-time or overall PF1-completion claim.

**G2 passed** the frozen `explainer_16x9`, `feed_4x5`, `reel_9x16` and full 240 s `talk_recut` native-display workload/protocols in all three candidate runs per workload on this RTX 3090 under the recorded default driver policy (validator exit 0; missed outcomes ≤1% and presentation p95 ≤50 ms). **A-1:** consumed-input receipts check frozen bytes at import and later checks, not bytes opened by the decoder; substitution/restoration and container-internal resources are not detected. This is not a speedup, supported-hardware real-time or overall PF1-completion claim, nor a held-age bound.

**G14 remains pending/report-only, exit 75, never a pass.** Under the frozen P-play protocols on this RTX 3090 under the recorded default driver policy, `talk_recut` has two R50 shared candidate/reference misses of the 100 ms held-age bound. Neither candidate miss exceeds its reference by more than the frozen 1259.274580 ms reference full range. The other five workloads meet the bound in these rows; the overall G14 result remains pending. Hold-event timestamps were not retained, so coincidence with monitor activity, GPU state or foreign load is unknown. **A-1:** consumed-input receipts check frozen bytes at import and later checks, not bytes opened by the decoder; substitution/restoration and container-internal resources are not detected. No cause, speedup, supported-hardware real-time or overall PF1-completion claim follows.

Q3 slowdown and freeze sensitivity are both confirmed. **A-1:** consumed-input receipts check frozen bytes at import and later checks, not bytes opened by the decoder; substitution/restoration and container-internal resources are not detected. These controls establish sensitivity, not normal playback acceptance.

R95-2 supersession of E12.18.4 and E13.4.9 is limited to these newly measured workloads and protocols on this RTX 3090 under recorded defaults. It does not establish historical upper bounds or change old logs. Five-second GPU readbacks remain sampled states, with no residency or cause claim.

**H-T, "LH talk holds" (PF1-H, unscheduled).** On the full 240 s talk, P-play's G14 consumer records 0.2–1.6 s holds in both arms. The separate native engine counter records 315–1,365 ms holds. Retained evidence has maxima only, without hold-event timestamps, so correlation and cause are unknown. When scheduled, H-T will capture hold start/end in a clock aligned with sampler and rehash events (test-only), collect fresh frozen evidence, rerun G14 talk, and describe correlation with monitor ticks and rehash, pstate, decoder/render/consumer phase, and foreign load. H-T links to the standing "~1 s holds" finding and the unexplained 8,250 ms hold; neither is asserted to share a cause.

**Separate unresolved items and deferrals.** G3/LH L4a remain unresolved under driver defaults. The historical 8,250 ms hold remains unexplained. Active whole-process RSS remains report-only, with no numerical allowance. PF1-H is unscheduled: A-1's full decoder-bound snapshot, B-3's G4 floors in pins, B-4's G15 field rename, and H-T. Every other unclosed R89/R91 deferral remains deferred, not passed.

## PF1-LH historical R94 checkpoint (2026-10-17)

**Historical checkpoint.** This section records the R94 status before the completed fresh series and R97 disposition above. Pending evidence, CI and resumption statements below describe that earlier checkpoint.

Implementation is committed at `a229df0`, **767/950 retained counted lines**, zero shipping lines, no unsafe additions and no lint-policy change. The G14 held-age calculation accounts for completed intervals and both measurement boundaries. Its deterministic 150 ms gap was reported as 95 ms by the removed calculation; the witness is a literal runtime red and restored green. Collector, policy, cached-publication, workload/control and CI archive guards also have runtime assertion reds followed by restored greens. Per-commit verification passes, including **65 portable tests and 16 Linux wrapper tests**. Full workspace fast tier passed (3622 passed, 0 failed, 100 expected ignores, 36 summaries), and strict Linux `verify-fast --os linux` exited 0. Raw logs and summary hashes are under `target/review/pf/s4/pflh/final/fast.json` and `s4/pflh/logs/`.

**LH evidence is pending, not passed.** All five program specifications validated, the two release binaries and source/harness/input/pins hashes were frozen, and the first G1 invocation ran its R74a preflight. It returned `75: pending_gpu_busy`: utilization **99%, 98%, 98%**, foreign pure-C processes, and an allocation of **3,422,552,064 bytes**. No playback child launched, no workload metric or Q3 result exists, and the other 69 invocations were not attempted. This is not an R50 shared timing miss, a candidate-specific miss or a Q2-invalid playback row. Other projects' processes were untouched; no GPU setting or clock-warming load was changed.

Any eventual LH pass is limited to the named workload and protocol **on this RTX 3090 under the recorded default driver policy**. Five-second readbacks are sampled state, not proof of residency or cause. No speedup or supported-hardware real-time claim is made. The consumed-input record proves frozen bytes at import and later checks, not bytes opened by the decoder; substitution and restoration during a run and resources referenced inside a container are not detected. No LH native import occurred in this stopped attempt.

The complete failure receipt is sealed by the existing `series.collect` owner; cached validation still exits 75, without launching a child. Evidence is under main-checkout `target/review/pf/s4/pflh/`, especially `frozen-series.json`, `runs/G1/status-0.json`, `runs/G1/0-0-receipt.json`, `runs/G1/0-0-preflight-raw.jsonl` and `failed-attempt-sealing.json`. The report is `target/review/pf/pflh-report.md`. R95-1 supplies the availability disposition; resumption remains ordered after the R96 fixes, narrow re-check and CI. No failed result is converted to an accepted deferral or pass.

R94 assigns A-1's full decoder-bound snapshot, B-3's G4 floors in pins, and B-4's G15 field rename to **PF1-H**, not yet scheduled. The existing G4/G15 glosses and sealed evidence stay intact. B-5 is implemented: Linux CI restores the checked-in, hash-verified runner archive and runs the wrapper suite without workstation paths, GPU or FFmpeg. Hosted CI, both-OS/both-tier confirmation and R94's reviews remain outstanding; nothing was pushed. The former R91 items assigned specifically to PF1-LH are now in-scope implementation/pending evidence; all other R89/R91 deferrals remain deferred, not passed. G3/LH L4a remain unresolved, active whole-process RSS remains report-only, and the 8,250 ms hold remains unexplained.

Proposed current closure qualification, pending the R96 re-check, CI and R95-1 availability:

> PF1 remains qualified to its recorded LL G4/G15/D13 evidence; PF1-LH implements the collector and contracts and verifies them on synthetic fixtures and a metadata-only hardware session, while RTX 3090 G1/G2/G14 and Q3 evidence remains pending after an R74a busy/75 preflight with no playback child, every unchanged named deferral remains deferred, not passed, and consumed-input assurance remains limited to import/later checks rather than decoder-opened bytes.


### PF1-LH historical R96 fix checkpoint (2026-10-17)

Code commit `701177eab05bdf581fd48c8b20141193b1674ed7` fixes the LH loader guard, UTC-anchored preflight spacing, the single-run native collection assertion, Q3 exit classification, and B-5 hosted priority/timeout. The retained total is **785/950**, forecast **785**, zero shipping lines. The fixed CI bundle is SHA-256 `2511139e716da7025cabbc8a619ebed06e529021244715a8eadfa2a3b6b01ea2`; the complete runner archive is `9d0e95601c73eea597f503db0a2b2b1a9f367cee251d4c138e6add6f753a76d6`. Synthetic loader, delayed-query spacing, and Q3 witnesses have runtime reds and restored greens under `target/review/pf/s4/pflh/fix/`. They establish no RTX 3090 playback or hardware-control result.

The separate fresh-series plan is prepared and unrun. R96 requires the narrow Astra re-check and both-OS/both-tier CI, including B-5, before R95-1 availability polling or GPU collection. The sealed busy attempt and old pins/archives remain unchanged. Any future LH pass is scoped to the named workload/protocol on this RTX 3090 under recorded default policy; input assurance covers frozen bytes at import/later checks, not decoder-opened bytes. G3/LH L4a, active RSS and the unexplained 8,250 ms hold retain their standing dispositions. The implementation report and reproduction README carry hashes, supersession, resumption and gate details.
