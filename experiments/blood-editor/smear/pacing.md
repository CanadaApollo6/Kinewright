# Why the Blood window pauses at 25 fps

**The window often waits behind the next composite on the shared Vulkan device.** With normal scheduling on a 65.68-second Smear run, Blood reported all 1,641 new pictures, yet 65 intervals exceeded 60 ms. All 65 pictures were ready before audio reached them. The extra time accumulated between publication and the window's presentation report.

These measurements cover the 960×640 Helen Hill cut on software Vulkan in a private 1240×820 Xvfb session with virtual audio. Blood logs [Submitted](../bridge.rs#L244) after [present and a device poll](../surface.rs#L117). The times describe application progress. Physical display timing and hardware GPUs remain unmeasured.

## Full cut with Smear

In normal playback (`v8`), the pictures ending long gaps finished rendering a median 24.0 ms early, with at least 7.1 ms to spare. In 63 of the 65 cases, the time from pickup to Submitted overlapped the next composite's completion wait by more than 5 ms. Blood reported the following picture in under 25 ms on 43 occasions.

Queue gaps measure the time between returns from [window queue submission](../painter.rs#L362). Submitted gaps measure the time between Blood reports. Both use consecutive timeline positions after the first second, as does the 95th percentile. Including skips counts all long gaps between reports after that point. The picture count includes startup.

| 65.68 seconds, one run per setting | New pictures of 1,641 | Queue gaps >60 ms | Submitted gaps >60 ms | Including skips | Submitted p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Normal (`v8`) | 1,641 | 93 | 65 | 65 | 58.6 ms |
| Follow picture position (`v9`) | 1,638 | 62 | 52 | 53 | 57.4 ms |
| Also wait for queue submission (`v10`) | 1,638 | 0 | 24 | 25 | 56.3 ms |
| Instead wait for presentation (`v7`) | 1,637 | 3 | 21 | 22 | 56.0 ms |

Following the picture suppresses clock-only redraws. Both wait experiments also do this. In `v10`, the window queued each job before the renderer started on the next picture. The largest contribution to all 24 remaining long consecutive intervals was the change in time inside `present()`, averaging +17.8 ms. In the one skipped interval, picture 1230 finished after audio reached 1231. The next target was 1232.

Waiting for presentation gave up too much rendering time. In `v7`, Blood acknowledged pictures 75, 840 and 1599 after audio had already reached the next picture. When the worker resumed, its [clock plus lead calculation](../../../crates/kinewright-media/src/preview.rs#L2488) targeted 77, 842 and 1601. The renderer skipped those three pictures. In that run 26 waits reached the 28 ms limit. None did in the queue-only handoff in `v10`. The run also missed frame 1 during startup.

**Next experiment.** Let the renderer prepare the next picture while Blood queues the current one. Prioritize the window at the shared queue and bound any wait by the next frame deadline. Measure present time separately and require all 1,641 pictures. The four full runs are diagnostic samples, one per condition in the order `v7` to `v10`. No control shipped.

## One long gap and a short one

In trace `t1`, start the stopwatch when Blood reports picture 197.

| Elapsed (ms) | Event |
| ---: | --- |
| 10.26 | Picture 198 finishes rendering, 20.60 ms early. |
| 30.85 | Audio reaches 198. The preview publishes it at 31.54. |
| 34.59 | The renderer is already waiting for the composite of 199 to finish. |
| 36.06 | Blood picks up 198 and starts creating its sRGB texture view. |
| 58.36 | View creation returns after 22.30 ms. The wait for 199 ends within 0.01 ms. |
| 67.93 | Blood reports 198 after a 9.02 ms present call. |
| 84.06 | Blood reports 199 just 16.13 ms later. |

[Preview](../../../crates/kinewright-media/src/preview.rs#L2462) can start the next render as soon as it publishes a held picture. [Blood polls for updates](../dock/lib.blood#L128), [reserves the picture](../bridge.rs#L231) and [creates a view](../picture.rs#L16) on the shared device. That can put window work behind [the next composite and its validation flags](../../../crates/kinewright-media/src/compositor.rs#L2077). Reading those flags does not copy the program image.

## Where the time goes in the short traces

The four normal 18-second runs (`t1`, `u1`, `v1`, `v4`) yielded 1,695 intervals between consecutive timeline positions from frame 25. Of the 51 pictures ending a gap over 60 ms, 50 were ready on time. The mean long gap was 65.59 ms. Each delay below is the change in latency since the previous picture. A constant 15 ms of work every frame would add zero to the interval.

| Contribution | Mean (ms) |
| --- | ---: |
| Time between audio clock advances | 42.71 |
| Change in time from clock advance to publication | +0.64 |
| Change in time from publication to Blood pickup | +6.72 |
| Change in time from pickup to Submitted | +15.52 |

Across all 1,695 intervals, the 985 texture-view calls longer than 5 ms ended within 1 ms of the next composite's completion wait returning. A separate diagnostic launch (`u0`) logged the 307 program views taking over 3 ms inside wgpu’s device code across the entire capture. Every one spent over 3 ms in the Vulkan backend’s view creation call alone. This locates a wait without identifying a particular driver lock.

Queue order changed from picture to picture. For each picture we checked whether the next composite’s submission had returned when Blood began submitting the window job. When that answer changed from no to yes, 32 of 341 intervals exceeded 60 ms. The reverse transition had 4 long gaps in 342 intervals. Excluding intervals with a repeat draw of the previous picture at the new clock position left 23 of 305 and 4 of 298 respectively. Queue order still tracked long gaps even without those redraws.

## What the controls changed

The four normal short runs had 9 to 18 long gaps each. We ran each timing control below once and the sRGB cache twice. The counts locate waits and give little precision about the size of a performance change.

- **Reuse the sRGB views.** In two runs (`v2`, `v3`) the cache hit on all 848 measured positions. View calls over 5 ms vanished. Replacing the previous picture now took over 5 ms on 517 occasions, 516 ending within 1 ms of the next composite wait. The cache runs had 31 long gaps, compared with 29 in the surrounding normal runs. Each [picture still held a frame lease](../picture.rs#L31) with its own [uncached default view](../../../crates/kinewright-media/src/display.rs#L782). Dropping that view could account for the wait. The timer covered the [entire replacement](../bridge.rs#L234), so it cannot isolate that cost.
- **Change the polling strategy.** Using nonblocking device polls while still waiting for completion (`t2`) left 19 long gaps. Sleeping 6 ms after publication (`t3`) left 25.
- **Give the window first use of the queue.** In `u3`, the renderer waited until the window submitted that picture and the displayed position followed the picture during playback. No interval between window queue returns exceeded 60 ms, yet nine did by the return from present. The presentation call can still vary even with orderly submissions.

## How presentation amplifies the four-frame rhythm

[Audio output](../../../crates/kinewright-media/src/audio.rs#L5879) advanced in 512-sample steps at 48 kHz throughout the four short normal runs. Each video frame spans 1,920 samples. [Rounding down to a frame](../../../crates/kinewright-media/src/clock.rs#L8) gives intervals of four, four, four and three callbacks. That produces about 42.7, 42.7, 42.7 and 32.0 ms before window work. No clock interval in the four normal short traces exceeded 60 ms.

The first three clock intervals are nearly equal. Their window intervals differ substantially. In the short queue-first run (`u3`), the time spent in `present()` varied with the ending frame number modulo four. Each phase covers 106 intervals. All values below are means in milliseconds.

| Phase | Audio interval | Window queue interval | Time in `present()` | Change from prior call | Submitted interval |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 42.65 | 42.20 | 14.74 | +5.91 | 48.12 |
| 2 | 42.64 | 42.55 | 12.26 | −2.49 | 40.06 |
| 3 | 42.71 | 42.82 | 13.80 | +1.54 | 44.36 |
| 0 | 32.00 | 32.44 | 8.83 | −4.98 | 27.47 |

The change in present time accounts for nearly all the difference between the queue and Submitted intervals in this control. [Moving the short interval](present.md) moved the fastest draw with it. The software raster workers executed almost identical instruction counts at different effective CPU speeds.

The six optimized, uninstrumented [full runs](panels.md) with Smear and FFmpeg show a similar pattern in Submitted intervals. Those logs lack internal presentation timings. Each thread group excludes one interval spanning a skipped position.

| Rendering threads | Adjacent intervals | Mean gap by phase 1, 2, 3, 0 (ms) | Gaps over 60 ms by phase |
| ---: | ---: | --- | --- |
| 2 | 6,462 | 48.7, 39.9, 44.3, 27.1 | 139, 33, 59, 1 |
| 4 | 3,229 | 51.7, 39.0, 43.2, 26.1 | 198, 57, 92, 5 |

## Measurement notes

The [trace summary](pacing.csv) uses temporary release builds from `1e905780`, two lavapipe threads, Smear and the same project, launcher and helper binaries as the [panel tests](panels.md). P2 adds in-memory microsecond timestamps. P3 adds the handoff controls and timers inside wgpu-core 29.0.4. P4 adds the view cache switch. Only `inside` prints extra timing lines. All 21 runs recorded one reader seek, zero synchronous fallback frames and zero program readbacks or uploads. The library SHA-256 prefixes are `0818d624ae64`, `7642f65092fe` and `c7d961c58513` for P2, P3 and P4 respectively. The instruments ran only in temporary copies. The [panel test recipe](panels.md#repeating-the-measurement) reproduces the window logs without the internal timings.

- `base` uses normal playback. `soft` polls every 200 µs until completion. `early` and `delay` sleep for 3.2 and 6 ms respectively after publication.
- `image` reports picture position to the dock during playback to suppress clock-only redraws. `queue` and `wait` defer the next render until the current window submission returns or Blood acknowledges presentation respectively, with a 28 ms timeout. `now` selects immediate presentation. Combined names combine switches.
- `pictures` counts distinct new positions in the timed window from Play. The remaining interval statistics start with both positions at or above 25. `gap_gt60_all` includes skipped positions. Stage counts, percentiles and means compare consecutive positions only. Each stage uses its own endpoints. Counts at different stages need not describe the same intervals.
- The in-memory trace paired each picture with the first audio callback to reach its position. A late picture finished rendering after that callback. In the long-gap means, `d_` denotes the change since the previous picture. `aligned` counts calls over 5 ms ending within 1 ms of the next composite's validation wait ending. `max_delta_us` compares in-memory gaps with the [player log](playback.py). Long-gap overlap measures the intersection of pickup to Submitted with the next composite’s validation wait. Lead is positive when rendering finishes before the clock reaches the picture. Each row includes both trace hashes.
