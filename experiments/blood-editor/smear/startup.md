# Why the 1080p preview jumps from picture 0 to 3

At 25 fps, the editor has 40 ms per picture. On the Intel laptop, a single Vulkan queue call while rendering picture 1 took a median 44.2 ms. During that call, the driver reported an extra 256.5 MiB of resident graphics memory. Using smaller allocation blocks brought the call down to 9.5 ms and restored both opening pictures in all six traced pairs.

The logs from the [earlier release trials](early.csv) show the same jump before and after the change to fetch across cuts. At 1080p it happened in 12 of 12 Smear runs and 6 of 8 FFmpeg runs. All 12 Smear runs at 720p submitted both pictures.

## One late render costs two pictures

Picture 0 is already visible when Play starts. The [worker](../../../crates/kinewright-media/src/engine.rs#L4124) starts audio, then requests playback from 0. The preview renders 0 again for the new playback epoch. Here is the first [traced start](startup.csv) (`d1`), timed from the Play request.

| Time | Event |
| ---: | --- |
| 24.0 ms | The worker calls Play on the audio stream. |
| 31.5 ms | The preview publishes 0 and requests 1. |
| 36.1 ms | Both video inputs for 1 are ready. |
| 40.5 ms | The compositor finishes encoding the GPU commands. |
| 76.6 ms | The [submission](../../../crates/kinewright-media/src/compositor.rs#L2078) returns. |
| 85.4 ms | The audio clock advances to 2. |
| 86.0 ms | The render returns after the validity check. The preview discards 1 and picks 3. |
| 130.3 ms | Blood submits 3. |

The [audio callback](../../../crates/kinewright-media/src/audio.rs#L5879) counts samples handed to the output. At 48 kHz, [picture 2 begins](../../../crates/kinewright-media/src/clock.rs#L8) at 3,840 samples. The virtual device took two 512-sample chunks almost immediately and crossed the boundary on the eighth callback at 4,096. That left about 60 ms from audio startup. These timestamps cannot tell us when a listener heard the sound.

The [preview](../../../crates/kinewright-media/src/preview.rs#L2549) discards a completed picture when the clock has passed it. Then the [scheduler](../../../crates/kinewright-media/src/preview.rs#L2488) takes the later of the next sequential picture and the clock plus its lead. In all six baseline traces, the clock was 2 and the lead was one picture. The scheduler went straight to 3. Blood never received 1, and the preview never tried to render 2.

## Where the time went

With normal scheduling, getting the inputs for 1 took a median 5.4 ms. Submitting the commands took 39.5 ms, followed by 9.0 ms [waiting for GPU completion and mapping the validity flags](../../../crates/kinewright-media/src/display.rs#L585). The next render spent just 0.16 ms submitting commands. These medians come from a separate build with compositor timestamps.

In six alternating pairs, we also enabled [lookahead while paused](../../../crates/kinewright-media/src/preview.rs#L1731). The input wait fell to 0.14 ms. Render completion moved from a median 10.3 ms late to 10.6 ms early relative to the audio clock reaching 2. All six published 1, but Blood still submitted it after the clock reached 2 in four runs. This experiment moved some work before Play and also changed submission time.

We then restored normal scheduling and measured the Vulkan call inside `wgpu-core` 29.0.4, in `Queue::submit`. We read the Intel driver's total and resident memory counters immediately before and after `self.raw().submit`, outside the timed interval. The [shared device](../surface.rs#L62) normally uses `MemoryHints::Performance`. In the paired runs we changed only that hint to `MemoryUsage`.

| Smear at 1080p, six runs per hint | Performance | MemoryUsage |
| --- | ---: | ---: |
| Growth in total memory between the previous submission and this call | 256 MiB | 64 MiB |
| Growth in resident memory during the call | 256.5 MiB | 64.125 MiB |
| Median time inside the backend call | 44.2 ms | 9.5 ms |
| Submitted both 1 and 2 | 0/6 | 6/6 |
| Submitted 1 while the clock still read 1 | 0/6 | 5/6 |

The large allocation already existed when the call began. The stall coincided with making it resident. Two single runs support that explanation. Fixing the device block size at 128 MiB produced a 128.25 MiB rise and a 28.4 ms call. Starting with 256 MiB blocks made the memory resident earlier. The call for 1 then took 0.18 ms with no rise. The timer measures host time in the backend, including any driver waits. It cannot separate individual kernel operations or measure GPU execution time.

## Release check without the probes

We ran another six alternating pairs with Smear. With default allocation, the first new picture was 3 in all six runs, a median 143.7 ms after Play. With smaller blocks it was 1 in all six, a median 90.2 ms after Play. Both FFmpeg pairs showed the same change in picture order.

There was still a visible timing risk. In three of the six Smear starts with smaller blocks, the clock already read 2 when the editor submitted 1. The gap from 1 to 2 was only 13.7–20.9 ms across the six starts. The next test should prepare the first changing picture before starting audio, then check both the time from Play and the spacing of the first few submissions. Moving a stall into the Play button would still cost the viewer time.

## Reproducing the comparison

We used `eb0a1183`, the [two-layer cut and scaled H.264 source](hardware.md#what-we-measured), and the [isolated Intel display](intel.md#isolated-display) with virtual audio. Each trial ran in a fresh process for two seconds after the first submission. We alternated which side ran first in each pair. For the release comparison, raise `PREVIEW_MAX_WIDTH` in [render.rs](../../../crates/kinewright-media/src/render.rs#L50) from 1280 to 1920 in a disposable build. Select the [device descriptor](../surface.rs#L62) memory hint at launch, leaving the rest of the release build unchanged. Record the first three `Submitted` lines with epoch 2 after `Play 0`. Check for a 1920 × 1080 texture, the requested decoder, Intel Vulkan, zero synchronous fallbacks and zero full-frame transfers to the editor.

* [Startup timings](startup.csv) use one monotonic timer with zero immediately before the playback request. Times are microseconds. The last cost column is a duration. `clock2_us` marks the first callback to cross 3,840 samples. `hold` records the preview decision. `next_target` is the next render attempt. `next_submit` is the first nonzero picture submitted by the editor. Build `detail` used library hash prefix `a1ec2ca04fa1`.
* [Allocation and release trials](startup-memory.csv) give the time of the editor's Play log relative to opening and subsequent submission times relative to that log. `memory` (`3728b0b5b9b2`) includes the driver counters and preview decision. Memory columns use KiB. The previous total comes from the end of the preceding queue call. The 720p control has no attributed queue sample. `cleanlib` (`c057366bcbcb`) uses the ordinary release logs. Empty cells are unmeasured. Both tables include the SHA-256 of each local player log.

These trials measure [editor submissions](../bridge.rs#L307). They do not measure scanout, sustained playback, physical audio latency or the RTX 3090. The allocator setting affects the entire shared device. We have left the production settings unchanged.
