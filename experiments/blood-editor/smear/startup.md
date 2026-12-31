# Why the 1080p preview jumps from picture 0 to 3

At 25 fps, the editor has 40 ms per picture. On the Intel laptop, a single Vulkan queue call while rendering picture 1 took a median 44.2 ms. During that call, the driver reported an extra 256.5 MiB of resident graphics memory. Using smaller allocation blocks brought the call down to 9.5 ms and restored both opening pictures in all six traced pairs.

The logs from the [earlier release trials](early.csv) show the same jump before and after the change to fetch across cuts. At 1080p it happened in 12 of 12 Smear runs and 6 of 8 FFmpeg runs. All 12 Smear runs at 720p submitted both pictures.

## One late render costs two pictures

Picture 0 is already visible when Play starts. In the original build, the worker started audio before requesting playback from 0. The preview rendered 0 again for the new playback session. Here is the first [traced start](startup.csv) (`d1`), timed from the Play request.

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

The [preview](../../../crates/kinewright-media/src/preview.rs#L2747) discards a completed picture when the clock has passed it. Then the [scheduler](../../../crates/kinewright-media/src/preview.rs#L2657) takes the later of the next sequential picture and the clock plus its lead. In all six baseline traces, the clock was 2 and the lead was one picture. The scheduler went straight to 3. Blood never received 1, and the preview never tried to render 2.

## Where the time went

With normal scheduling, getting the inputs for 1 took a median 5.4 ms. Submitting the commands took 39.5 ms, followed by 9.0 ms [waiting for GPU completion and mapping the validity flags](../../../crates/kinewright-media/src/display.rs#L585). The next render spent just 0.16 ms submitting commands. These medians come from a separate build with compositor timestamps.

In six alternating pairs, we also enabled [lookahead while paused](../../../crates/kinewright-media/src/preview.rs#L1771). The input wait fell to 0.14 ms. Render completion moved from a median 10.3 ms late to 10.6 ms early relative to the audio clock reaching 2. All six published 1, but Blood still submitted it after the clock reached 2 in four runs. This experiment moved some work before Play and also changed submission time.

We then restored normal scheduling and measured the Vulkan call inside `wgpu-core` 29.0.4, in `Queue::submit`. We read the Intel driver's total and resident memory counters immediately before and after `self.raw().submit`, outside the timed interval. The baseline used the default `MemoryHints::Performance`. In the paired runs we changed only that hint to `MemoryUsage`.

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

There was still a visible timing risk. In three of the six Smear starts with smaller blocks, the clock already read 2 when the editor submitted 1. The gap from 1 to 2 was only 13.7–20.9 ms across the six starts. We next [prepared picture 1 before starting audio](#preparing-picture-1-before-audio-starts) and measured both the delay after Play and the opening gap.

## Reproducing the comparison

We used `eb0a1183`, the [two-layer cut and scaled H.264 source](hardware.md#what-we-measured), and the [isolated Intel display](intel.md#isolated-display) with virtual audio. Each trial ran in a fresh process for two seconds after the first submission. We alternated which side ran first in each pair. For the release comparison, raise `PREVIEW_MAX_WIDTH` in [render.rs](../../../crates/kinewright-media/src/render.rs#L50) from 1280 to 1920 in a disposable build. Select the [device descriptor](../surface.rs#L62) memory hint at launch, leaving the rest of the release build unchanged. Record the first three `Submitted` lines with epoch 2 after `Play 0`. Check for a 1920 × 1080 texture, the requested decoder, Intel Vulkan, zero synchronous fallbacks and zero full-frame transfers to the editor.

* [Startup timings](startup.csv) use one monotonic timer with zero immediately before the playback request. Times are microseconds. The last cost column is a duration. `clock2_us` marks the first callback to cross 3,840 samples. `hold` records the preview decision. `next_target` is the next render attempt. `next_submit` is the first nonzero picture submitted by the editor. Build `detail` used library hash prefix `a1ec2ca04fa1`.
* [Allocation and release trials](startup-memory.csv) give the time of the editor's Play log relative to opening and subsequent submission times relative to that log. `memory` (`3728b0b5b9b2`) includes the driver counters and preview decision. Memory columns use KiB. The previous total comes from the end of the preceding queue call. The 720p control has no attributed queue sample. `cleanlib` (`c057366bcbcb`) uses the ordinary release logs. Empty cells are unmeasured. Both tables include the SHA-256 of each local player log.

These trials measure [editor submissions](../bridge.rs#L307). They do not measure scanout, sustained playback, physical audio latency or the RTX 3090.

## Smaller allocations in Blood

Blood now requests `wgpu::MemoryHints::MemoryUsage` when it opens the [shared Vulkan device](../surface.rs#L65). This asks wgpu to group allocations into smaller blocks for the editor panels and compositor. It imposes no memory cap. The preview dimensions, clock and decoder scheduling stay the same.

We repeated the comparison in [48 release runs](allocation.csv) on the same two-layer project and isolated Intel display. Each decoder and preview size had six pairs of fresh processes, alternating which hint ran first. We used the ordinary release logs from `c94761b9` with only the hint changed within each pair. The normal preview is 720p. Only the 1080p stress builds raised the width limit. The launcher reported eight available CPUs. The one-minute host load average ranged from 1.95 to 6.03 at launch.

Times are medians in milliseconds. Open starts inside [the player](../bridge.rs#L98). First change measures from the Play log to the first submission past picture 0, with the full range in brackets. The two counts show how often Blood submitted both opening pictures and how often the clock still read 1 at submission of picture 1. Resident memory is the median Intel driver reading for the editor just before closing. Peak usage was unmeasured.

| Preview | Decoder | Hint | Open to Play | First change | Both 1 and 2 | 1 on time | Resident MiB |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1080p | Smear | Default | 1430.6 | 150.7 [138.4, 172.9] | 0/6 | 0/6 | 553.5 |
| 1080p | Smear | Smaller | 1463.6 | 87.2 [72.6, 101.1] | 6/6 | 3/6 | 331.7 |
| 1080p | FFmpeg | Default | 1430.2 | 146.2 [90.1, 166.1] | 2/6 | 1/6 | 551.5 |
| 1080p | FFmpeg | Smaller | 1420.1 | 77.6 [57.7, 85.0] | 6/6 | 6/6 | 330.7 |
| 720p | Smear | Default | 1404.6 | 64.4 [59.4, 65.4] | 6/6 | 6/6 | 553.5 |
| 720p | Smear | Smaller | 1419.7 | 72.0 [62.3, 100.5] | 6/6 | 4/6 | 244.9 |
| 720p | FFmpeg | Default | 1424.9 | 64.5 [59.5, 87.6] | 6/6 | 6/6 | 295.0 |
| 720p | FFmpeg | Smaller | 1427.8 | 65.5 [59.4, 69.3] | 6/6 | 6/6 | 242.9 |

At 1080p the first change came sooner in every pair. For Smear the median time from opening the player through that change fell from 1581.3 to 1551.7 ms. The opening pictures still came close together. With smaller blocks, the gap from 1 to 2 was 14.7–30.9 ms against a 40 ms target.

At 720p both settings kept both pictures. Smear took longer after Play in five of six pairs with smaller blocks, and picture 1 arrived late twice. The clearest benefit here was the lower resident memory.

We scored eight seconds for Smear and two for FFmpeg, with one extra second to catch late submissions. Six runs each submitted one expected picture after the cutoff (`after_window`). No run skipped a position after picture 2 within the tested range. All 24 Smear runs crossed the cut at 151. All 48 runs used shared textures with zero full-frame readbacks or uploads. These short tests leave sustained playback and other GPUs, including the RTX 3090, unmeasured.

## Preparing picture 1 before audio starts

When Blood starts from rest at picture 0, the [worker](../../../crates/kinewright-media/src/engine.rs#L4131) opens the audio stream and fills its buffer. It then posts one playback request. The [preview](../../../crates/kinewright-media/src/preview.rs#L2659) renders 0 again for the new playback session and targets picture 1 while the clock still reads 0 or 1. Once the clock passes 1, the scheduler can skip ahead again. The [clock check](../../../crates/kinewright-media/src/preview.rs#L2747) still keeps 1 off screen until the audio clock reaches it.

The [worker waits](../../../crates/kinewright-media/src/engine.rs#L4198) for that render attempt to finish before it starts audio. The wait has a 60 ms limit. A pending control, a newer request or a failed renderer can end it sooner. The worker still handles controls in issue order. A Pause during the wait can therefore follow a brief audio start. Audio setup takes additional time before this wait begins. The ordinary editor build, starts away from zero and one-picture projects skip this step.

We tried rendering while the audio buffer filled. In four 1080p diagnostic runs, the buffer took 55–93 ms to fill including opening the stream. Filling it first took 25–41 ms, followed by 37–44 ms to prepare the picture. Two of those renders exceeded the original 40 ms budget. These short trials helped choose the order and wait limit.

In six separate 1080p timing runs, three per decoder, we logged the render signal just before calling Play on the audio stream. In all six the signal arrived with the clock at 0, and Blood submitted picture 1 at clock 1. The interval from filling the audio buffer to calling Play ranged from 31.9 to 40.3 ms. None reached the timeout.

For the [paired release runs](preroll.csv), we kept the smaller allocations on both builds. We compared `dbdfde17` with the new startup order on the same [two-layer 25 fps cut](hardware.md#what-we-measured) and [isolated Intel display](intel.md#isolated-display) with virtual audio. Each pair used fresh processes and the same decoder, resolution and helper binaries. We alternated which build went first. Only the 1080p stress builds raised the normal 720p preview limit.

Blood submitted picture 1 while the audio clock still read 1 in 19 of 24 starts before the change and 24 of 24 with it. Both builds submitted pictures 1 and 2 in every run. Preparing the picture delayed audio startup. Measured from Play, picture 1 arrived later in 19 pairs and picture 2 arrived later in all 24. The median increases across the paired differences were 21.3 ms and 27.0 ms respectively. At 1080p, the median delay for picture 2 reached 47.4 ms with Smear and 49.9 ms with FFmpeg.

Each row compares six runs before and six after. Times are medians of editor submissions. The final column measures each gap's absolute distance from the 40 ms target before taking the median.

| Preview | Decoder | 1 on time | Play to 1 (ms) | 1 to 2 (ms) | Absolute error (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| 1080p | Smear | 4/6 → 6/6 | 84.9 → 109.6 | 27.0 → 42.8 | 13.0 → 2.8 |
| 1080p | FFmpeg | 6/6 → 6/6 | 74.4 → 113.5 | 30.8 → 47.5 | 9.2 → 7.5 |
| 720p | Smear | 5/6 → 6/6 | 65.7 → 90.7 | 38.7 → 38.9 | 2.4 → 6.6 |
| 720p | FFmpeg | 4/6 → 6/6 | 79.8 → 74.3 | 29.4 → 40.2 | 10.6 → 3.7 |

The clearest gain was at 1080p with Smear. Five of six opening gaps moved closer to 40 ms, though the longest gap between pictures 1 and 2 reached 57.8 ms. At 720p with Smear, the median gap barely changed and individual gaps varied more. At 1080p with FFmpeg, waiting cost time in all six pairs with no improvement in the on-time count.

We scored eight seconds after Play for Smear and two for FFmpeg, then checked one extra second. With the later start, 32 expected pictures in 23 runs arrived beyond the cutoff, up from three pictures in three runs. Every position appeared in the extended logs. All 24 Smear runs crossed the cut at picture 151. From picture 25 onward, the median of per-run 95th-percentile gaps was 48.3 ms before and 48.0 ms after. These trials show no clear change in sustained pacing.

All 48 runs used shared textures without full-frame readbacks or uploads. We used editor submission timestamps on the Intel laptop. The engine starts measuring clock stalls when it opens the stream, and it can count the time picture 0 stays visible before audio starts. Both counters can therefore include startup time. Physical display timing, audible output and the RTX 3090 remain untested.

### Reading the trial logs

Pair the rows in [preroll.csv](preroll.csv) by the trial name before the final `-before` or `-after`. Subtract the timestamp of `Play 0` from the first `Submitted` timestamp for each of pictures 1 and 2 in epoch 2. The CSV records those intervals in microseconds and the audio clock in picture numbers. Subtract `first_us` from `second_us` for the opening gap. Use [frame_pacing.py](frame_pacing.py) with `--seconds 8` for Smear or `--seconds 2` for FFmpeg to score the rest of each log. Each row includes the SHA-256 of its player log.

The release libraries had SHA-256 prefixes `fd6bea84d665` and `3281f7dfca5d` before and after at 1080p, and `c768ec3a50a8` and `557229f9190b` at 720p.

## Preparing picture 1 while paused

Blood can prepare the first moving picture while the viewer looks at picture 0. In [96 release starts](paused.csv) on the Intel laptop, picture 1 appeared in the submission log sooner after Play in 45 of 48 pairs. Both builds submitted pictures 1 and 2 on their own audio ticks in every run.

* After a 250 ms pause, median time from Play to picture 1 fell from 108.8 to 85.6 ms. The new build was faster in 21 of 24 pairs. The median saving within a pair was 21.7 ms.
* With immediate Play, that time fell from 86.7 to 66.1 ms. All 24 pairs improved, with a median saving of 15.9 ms. From project open to picture 1, the medians were nearly identical at 1,488.2 and 1,488.5 ms. The first still took longer to arrive in 16 of these 24 pairs.

Each row shows six runs with preparation at Play → six with preparation while paused. Times are medians in milliseconds. Error measures the absolute difference between the gap from picture 1 to 2 and the 40 ms target.

| Play | Preview | Decoder | Play to 1 | Play to 2 | 1 to 2 | Error | Open to 0 |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 250 ms | 1080p | Smear | 107.2 → 84.9 | 152.0 → 126.4 | 43.6 → 43.1 | 5.5 → 7.1 | 1440.4 → 1437.4 |
| 250 ms | 1080p | FFmpeg | 116.2 → 92.3 | 165.5 → 141.2 | 46.5 → 46.4 | 7.7 → 6.4 | 1413.1 → 1393.8 |
| 250 ms | 720p | Smear | 104.5 → 84.1 | 145.8 → 132.8 | 41.6 → 43.7 | 2.3 → 3.7 | 1419.8 → 1393.2 |
| 250 ms | 720p | FFmpeg | 109.2 → 74.6 | 150.0 → 118.2 | 41.9 → 42.9 | 2.6 → 2.9 | 1387.0 → 1412.9 |
| Immediate | 1080p | Smear | 112.7 → 70.9 | 155.0 → 108.9 | 42.4 → 39.6 | 3.8 → 4.3 | 1429.6 → 1444.4 |
| Immediate | 1080p | FFmpeg | 92.6 → 76.7 | 138.3 → 121.2 | 43.0 → 43.9 | 3.0 → 3.9 | 1433.4 → 1423.5 |
| Immediate | 720p | Smear | 78.7 → 64.7 | 127.6 → 105.5 | 44.5 → 41.0 | 4.5 → 1.1 | 1385.3 → 1424.4 |
| Immediate | 720p | FFmpeg | 75.6 → 64.3 | 119.0 → 105.3 | 42.1 → 41.0 | 2.1 → 2.0 | 1377.8 → 1398.1 |

In every trial the new build used slot 2 for paused picture 0, slot 0 for its playback redraw and slot 1 for picture 1. The [reuse test](../../../crates/kinewright-media/src/preview.rs#L3320) checks that picture 1 reaches the display without rendering again.

The time from the repeat submission of 0 to the first moving picture shrank in 47 pairs. The repeat submission itself took longer after Play in 27 pairs. Across all 48 pairs the median savings from Play were 17.5 ms for picture 1 and 24.3 ms for picture 2. The gap between those pictures moved closer to 40 ms in exactly half the pairs.

We scored eight seconds after Play for Smear and two for FFmpeg. An extra second caught 65 expected pictures beyond the cutoff before the change and 29 after. Every expected position appeared. Each Smear run crossed the cut at picture 151 with one reader seek. Each FFmpeg run recorded zero seeks in its shorter window. All 96 runs used shared GPU textures with zero full-frame readbacks or uploads.

From picture 25 onward, the median of Smear’s per-run 95th-percentile gaps went from 48.8 to 48.6 ms. FFmpeg’s went from 47.3 to 48.3 ms. Gaps over 60 ms rose from 2 in 4,687 intervals to 10 in 4,723. All twelve occurred between pictures 46 and 47, where the second caption starts. The longest gap was 75.1 ms, followed by a 7.1 ms gap.

### The gap at picture 47

In [24 more starts](caption-timing.csv) we changed just the start of the second caption (track 10, clip 15) from picture 47 to 57 in a copy of the project. The first caption ends at the boundary before picture 45. This left twelve pictures between captions instead of two. Each build ran six pairs at 1080p with FFmpeg and immediate Play. We alternated the order of the projects and builds. Each run covered four seconds. The CSV gives the gaps leading into each picture and the audio clock at submission.

Moving the caption shortened the gap into 47 in 11 of 12 pairs. Its median fell from 60.2 to 38.2 ms. Five submissions of picture 47 missed their audio tick in the original project and none missed it in the copy. At 57 the median gap changed from 41.4 to 40.3 ms. No gap into 57 exceeded 60 ms.

With the original caption timing the earlier build had four gaps over 60 ms at 47 and the new build had two. That reverses the direction seen in the startup trials. The results implicate the caption timing at 47. The [caption traces](captions.md) measure the cost of preparing the new layer and the shorter audio tick at 47. Whether preparing picture 1 changes the odds remains open.

### What the preview keeps during a pause

After publishing picture 0, the [preview](../../../crates/kinewright-media/src/preview.rs#L2526) can render picture 1 into an unused texture from the same three-slot pool. Blood still sees only 0. On Play, the preview renders 0 for the new playback session and [checks the prepared picture](../../../crates/kinewright-media/src/preview.rs#L2585) against the request, document, color lookup table, media access and display. The [display pool](../../../crates/kinewright-media/src/display.rs#L807) numbers pictures when it publishes them. This keeps a delayed submission of 0 from replacing 1 just because 0 rendered later. The audio clock still decides when 1 can appear. If the picture is missing or stale, the [existing startup wait](#preparing-picture-1-before-audio-starts) applies.

An early version threw away the decoded inputs for picture 0 as it prepared 1. All four 1080p pilot starts added four decoder seeks, and three skipped picture 2. The [reader plan](../../../crates/kinewright-media/src/preview.rs#L2043) now reserves both sets of inputs. If the combined set would exceed the budget, the preview skips the extra work. A new paused request or closing the display releases the spare picture. Projects that use certified playback inputs skip this optimization. Even if the viewer never presses Play, the preview spends one render and holds one extra texture until the request changes or the display closes.

### How to repeat the comparison

Use the [same project and Intel setup](hardware.md#what-we-measured), with the 1280-pixel preview limit and a separate release build at 1920. Compare against `c00ff505`. Use both decoders and alternate the first build in each pair. Immediate trials use the usual autoplay launcher. For the paused trials only, call a C wrapper that sleeps 250 ms with `nanosleep` before calling `kw_play` from the [autoplay path](../dock/lib.blood#L150). Use the same wrapper on both builds. This simulates time to prepare the picture while the UI thread sleeps. It does not measure UI responsiveness during a pause.

Pair rows in [paused.csv](paused.csv) by `condition` and the trial name before the final suffix. `open_to_still_us` measures from [opening the project](../bridge.rs#L98) to the first submission of picture 0. `still_to_play_us` measures the interval from there to [the Play log](../bridge.rs#L208), just after the request. `play_to_zero_us` records the repeat submission of 0 relative to Play. `slots` gives the texture slot numbers for paused 0, playback 0, 1 and 2, in that order. Use the [same scoring rules](#reading-the-trial-logs) for all later submissions. The clocks and times describe editor submissions on a private Weston display with virtual audio. Physical scanout, audible output and the desktop RTX 3090 remain unmeasured.

The release library hashes start with `3281f7dfca5d` → `02f0bb348daa` at 1080p and `557229f9190b` → `664b4e93be73` at 720p.
The Blood compiler warned about loop vectorization in Clang 23.1.4 when building the delayed launcher. Both builds used that same launcher (`870c690568ea`). We checked the recorded delay in each trace.
