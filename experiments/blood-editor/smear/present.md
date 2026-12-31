# Why the same window draw takes 9 ms or 14 ms

**The two software raster threads run at different speeds depending on when Blood submits the frame.** The [audio clock](pacing.md#how-presentation-amplifies-the-four-frame-rhythm) gives the window three roughly 43 ms intervals and one 32 ms interval. The workers run faster after the short interval. The next draw takes longer. Moving the short interval moves the fast frame. Evening out the intervals nearly removes the pattern.

This explains the variation left when the window gets the queue first. [Contention with the next composite](pacing.md#one-long-gap-and-a-short-one) can still delay the window before submission in normal playback. All measurements here use the 25 fps Helen Hill cut, Smear, software Vulkan, Xvfb and virtual audio. They measure progress inside the application. Physical refresh and hardware GPU performance remain unmeasured.

## What the presentation call waits for

Blood [submits the window](../painter.rs#L468) and [presents it](../surface.rs#L117). Under normal scheduling (`s6`), `present()` averaged 9.72 ms. To isolate the current window draw, all three trials below suppressed clock-only redraws and held the next render until Blood acknowledged the picture or 28 ms elapsed (`waitimage`).

In `s1`, the calling thread used just 0.042 ms of CPU during a 12.07 ms call. In `s2`, we used `device.poll` to wait for that window submission to finish. In `s5`, the calling thread slept for 6 ms between the return of `queue.submit()` and the call to `frame.present()`.

| One 18 s run each | Before present | Inside present | Total from submit return |
| --- | ---: | ---: | ---: |
| Present immediately after submission (`s1`) | 0.003 ms | 12.07 ms | 12.08 ms |
| Wait for the window (`s2`) | 12.26 ms | 0.04 ms | 12.29 ms |
| Sleep for 6 ms (`s5`) | 6.08 ms | 6.82 ms | 12.90 ms |

The phase pattern moved to the explicit wait. Its mean was 14.60 ms in phase 1 and 8.94 ms in phase 0. The raster workers could also draw during the sleep in `s5`, leaving less time to wait inside `present()`. Neither experiment saved time overall.

## Move the short interval

Phase is the incoming frame number modulo four. Phase 0 ends the short interval in ordinary playback. These three 18-second trials used the same `waitimage` handoff. In `r2` we delayed the start of window work on phase 0 by 10.67 ms. This lengthens the interval **into** phase 0 and shortens the interval **into** phase 1. In `r3` we delayed phases 1, 2, 3 and 0 by 5.33, 2.67, 0 and 8 ms respectively.

| Mean by phase, in order 1, 2, 3, 0 | Queue interval (ms) | Inside present (ms) | Effective worker GHz |
| --- | --- | --- | --- |
| Original timing (`r1`) | 42.43 / 42.28 / 42.84 / 32.44 | 14.37 / 12.02 / 13.70 / 8.84 | 2.14 / 2.53 / 2.21 / 3.36 |
| Short step moved (`r2`) | 31.93 / 41.93 / 42.64 / 43.50 | 8.78 / 15.33 / 12.30 / 14.40 | 3.42 / 2.01 / 2.46 / 2.12 |
| Even target (`r3`) | 40.08 / 39.82 / 39.89 / 40.41 | 12.00 / 12.48 / 11.93 / 12.76 | 2.51 / 2.40 / 2.52 / 2.39 |

All 12 phase means rounded to 76.35 million retired user instructions per worker per frame. Individual workers split the drawing unevenly. Mean user cycles ranged from 26.65 to 27.14 million. In `r1`, the time from finishing the composite to submitting the window averaged 21.68 ms for phase 1 and 6.66 ms for phase 0. Worker CPU time averaged 12.66 and 7.93 ms respectively. Pinning the workers to separate performance cores (`r6`) preserved the swing, 14.12 vs 8.79 ms in present. The results fit a CPU clock response to the spacing between jobs. The counters cannot distinguish which power management decision set the clock.

The 28 ms limit expired 8 times in the full trace of `r1`, 71 times in `r2` and 26 times in `r3`. In `r2`, 57 of the 106 measured phase 0 intervals reached the limit. In `r3`, the jump from frame 56 to 58 left 422 adjacent intervals after warm-up, compared with 424 in each of the other runs.

## Does this still happen when the next render can start earlier?

Yes. To rule out handoff timeouts, we released the renderer at queue return and ran five pairs of 12-second trials (original then shifted, reversing order each pair). No handoff timed out. All ten runs put the shortest mean present call on the shortest queue interval.

For each run we subtracted the phase 0 mean time in `present()` from the phase 1 mean. The table gives the median and range of those five differences for each timing.

| Queue timing | Phase 1 relative to phase 0, median of five runs | Range |
| --- | ---: | ---: |
| Original | 5.68 ms slower | 4.47–7.62 ms slower |
| Short step moved | 4.29 ms faster | 3.92–4.86 ms faster |

The separate 18-second even-spacing trial (`q11`) reduced the spread between phase means to 1.19 ms. It reported 445 of 449 possible new positions. We used these delays only to test the explanation.

In a 65.68-second run with the original cadence and the same queue handoff (`f1`), Blood reported 1,637 of 1,641 new positions. Across 1,610 adjacent intervals, mean present times were 15.50 / 12.65 / 14.14 / 9.09 ms and effective rates were 1.99 / 2.39 / 2.16 / 3.28 GHz, again in phase order 1, 2, 3, 0. There were 34 gaps over 60 ms between consecutive positions.

## The two stalls that cost four pictures

Across the [34 long intervals](present-gaps.csv) in `f1`, the queue interval averaged 45.35 ms and the time inside present grew by 18.96 ms from the preceding call. Together these account for almost all of the 64.40 ms mean gap. The raster workers averaged 76.35 million instructions each, the same as on shorter intervals, but executed them at an effective 1.15 GHz versus 2.43 GHz.

| Picture | Inside present | Worker rate | Next render past its last usable clock step | Next target |
| ---: | ---: | ---: | ---: | ---: |
| 654 | 29.84 ms | 1.09 GHz | 0.624 ms | 657 |
| 1511 | 36.99 ms | 0.83 GHz | 0.556 ms | 1514 |

Picture 655 finished just after audio reached 656. The [scheduler](../../../crates/kinewright-media/src/preview.rs#L2488) targeted 657 next. The same sequence skipped 1512 and 1513. Including those two jumps brings the count of long gaps to 36. For a row ending at frame `n`, `next_render_late_by_ms` measures completion of `n+1` relative to the audio crossing for `n+2`. A positive value means that the clock had already passed the picture.

## Follow-up

The [deadline and panel cache experiment](deadlines.md) tests both proposals below on the same cut.

Keep the audio clock authoritative and test scheduling the window against evenly spaced frame deadlines. Track end-to-end latency and skipped positions alongside gap percentiles. The added sleeps were diagnostic. A smoother rhythm that drops frames or drifts from audio would fail the test.

The [draws after the panel copy](../painter.rs#L439) are another target. Skipping the remaining rectangular UI draws cut the mean instruction count per raster worker from 76.35 million to 24.53 million (`r5`). Omitting glyphs left 74.43 million (`r4`). Omitting the program image left 53.77 million (`r8`) and the phase pattern persisted. Skipping all draw bands after copying the panels left 1.29 ms in present (`s3`). These controls produced incomplete windows. Test caching the static rectangles in the transport and timeline with a pixel comparison before assuming the work can be removed.

## Reading the measurements

- [CSV](present.csv) rows group consecutive positions by ending phase. Both positions must be at least 25. All 26 launches recorded one reader seek, zero synchronous fallback frames and zero program texture readbacks or uploads. `positions` counts distinct new pictures reported from Play, including startup. `gt60` counts adjacent pairs over 60 ms in the phase. `trace_timeouts` counts the 28 ms handoff expirations in the entire trace. Positions, timeouts and log hashes repeat across a run’s four rows.
- Step columns measure differences between successive audio crossings, queue returns and [Submitted reports](../bridge.rs#L305). `render_to_submit_ms` runs from completing that picture’s render to entering window submission. `before_present_ms` starts at queue return. `max_gap_error_us` compares the in-memory Submitted interval with the player log.
- Temporary release builds used the Rust sources at `1e905780` and the [previous trace setup](pacing.md#measurement-notes). Probe 5 (`31e6d0881ddc`) added submission controls and caller CPU time. Probe 6 (`92f7e64e4b93`) sampled both llvmpipe workers from immediately before drawing until immediately after present. Per-worker means use both threads. The cycle and instruction counters exclude kernel and hypervisor activity. Effective GHz divides total user cycles by total thread CPU nanoseconds. This measures the rate during work. Linux perf counters covered both core types on an i7-13620H with intel_pstate in powersave mode. We left the power settings alone.
- `base` uses normal scheduling. Other modes suppress clock-only redraws. `wait` holds the next render until presentation and `queue` until window submission returns, both with the timeout above. `rotate` and `even` apply the timing changes in the table. Probes ran in the order shown. The probes change how much work can overlap. In particular, worker counts under normal scheduling may include composite work.
