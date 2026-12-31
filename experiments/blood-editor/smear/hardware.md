# Hardware frame pacing in the Blood editor

**On Intel UHD, pacing reduced average timing error by 58% on the original cut.** At 25 fps, a picture should arrive every 40 ms. The short fourth interval in each cycle rose from 32.35 to 38.85 ms. Both builds submitted every picture across five short trials each. The median time from Play to the first new picture rose by 13.9 ms.

## Five trials per workload

Each trial covers 14 seconds. Timing columns show medians across runs. The error column measures how far each gap was from 40 ms in either direction. The final columns count pictures across all five trials, with 1,745 expected per row.

| Project | Texture | Build | Error, ms | P95 gap, ms | Offset, ms | New | Late | Missing |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Original | 960 × 640 | Before | 4.80 | 47.46 | 15.62 | 1,745 | 0 | 0 |
| Original | 960 × 640 | Paced | 2.01 | 43.54 | 20.98 | 1,745 | 0 | 0 |
| HD | 1920 × 1080 | Before | 6.20 | 52.75 | 12.71 | 1,745 | 0 | 0 |
| HD | 1920 × 1080 | Paced | 3.39 | 46.33 | 29.84 | 1,741 | 2 | 2 |
| HD | 1280 × 720 | Paced | 2.10 | 44.31 | 19.80 | 1,745 | 0 | 0 |
| HD with inset | 1920 × 1080 | Before | 7.15 | 55.20 | 16.69 | 1,727 | 0 | 18 |
| HD with inset | 1920 × 1080 | Paced | 5.26 | 50.59 | 23.34 | 1,727 | 1 | 17 |
| HD with inset | 1280 × 720 | Paced | 3.91 | 47.95 | 21.99 | 1,739 | 0 | 6 |

For the HD project without an inset, the paced build delivered all 349 new pictures in each trial at the normal preview limit. Two runs had an 81 ms gap between positions 230 and 231, during the guest title. Both gaps also appeared in the window updates.

With the limit raised to 1920, the pacing change reduced average error by 45% and the number of gaps over 60 ms fell from four to one. However, the worst gap increased from 76 to 119 ms. In run `new4`, the player jumped from 136 to 139. Smear logged a 67 ms keyframe response after picture 136. Runs `old2`, `old3` and `new1` logged similar responses (65 to 67 ms) at the same position without skipping anything. The [15-frame lookahead](seeks.md#how-the-readers-start-alternating) reaches the cut at 151 here. The response time alone does not explain the skip.

Our goal was lower timing error, all pictures submitted and no more than 12 ms of extra median offset. The original cut met it. The raised-limit test missed it. Median offset increased by 17.1 ms and the two missing positions were both in that single run. The two late pictures arrived after the 14-second cutoff. Offset includes the time to start playback and does not measure audio sync.

## Two simultaneous video layers

Adding a second position from the same source exposed the biggest remaining hitch. In five runs with full HD textures, the old build missed 18 pictures and the paced build missed 17. Both delivered 1,727 pictures during the timed windows. The paced build submitted one more after the cutoff. These batches ran separately, so a one-picture difference carries little weight.

The paced build missed eight pictures during startup and nine around the cut at 151. The longest gap across that cut was 225 ms, compared with 244 ms on the old build. With the normal 720p preview, the paced build missed six pictures, all at 151 and 152. Its longest gap was 151 ms.

In all 15 inset traces the next Smear keyframe response appeared between submission of picture 150 and the next picture. The main video jumps from source frame 413 to 1,047 while the inset continues playing. The [two-layer scheduling traces](layers.md) show why the main reader waits and what happens when it starts the next shot earlier.

## Full 65.68-second cut

| Project | Texture | Build | Error, ms | P95 gap, ms | Offset, ms | New | Late | Missing |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Original | 960 × 640 | Paced | 1.99 | 43.59 | 17.27 | 1,641 | 0 | 0 |
| HD | 1280 × 720 | Paced | 1.98 | 44.24 | 20.07 | 1,641 | 0 | 0 |
| HD | 1920 × 1080 | Before | 5.80 | 52.04 | 14.91 | 1,641 | 0 | 0 |
| HD | 1920 × 1080 | Paced | 3.51 | 45.97 | 23.32 | 1,641 | 0 | 0 |

We ran each configuration once. All four submitted all 1,641 new pictures. With the normal preview limit the longest gap was 46 ms on the original cut and 57 ms on the HD project. The audio clock never led a measured submission by a whole picture in either run.

At full HD the mean error fell from 5.80 to 3.51 ms. Play to first new picture rose from 49 to 84 ms. The worst gap grew from 61 to 73 ms. Both were at the same boundary, 136 to 137. In the paced run picture 137 was one frame behind the audio clock. Picture 138 caught up. The median offset was 22.7 ms over both the first and last 100 measured pictures. This run showed no sustained drift.

## What changed

The [earlier traces](pacing.md#how-presentation-amplifies-the-four-frame-rhythm) showed audio advancing 512 samples at a time. At 48 kHz, a 25 fps picture spans 3.75 audio callbacks. The clock therefore advances one picture after four, four, four and three callbacks in succession.

The [Blood bridge](../bridge.rs#L36) now uses the existing presentation clock on hardware too. Audio chooses the picture. The clock can delay a single step to keep successive submissions one frame period apart. Hardware waits at most 12 ms or a third of a frame, whichever is shorter. The software limit stays at 24 ms. Both reserve 16 ms for drawing. When the frame period is shorter than that, there is no wait.

The deadline stays fixed while a frame repeats. A late poll can proceed immediately. The [update loop](../bridge.rs#L256) skips the wait for jumps and the last picture. Restarting audio resets the schedule. The [input loop](../dock/lib.blood#L125) still polls with a 5 ms timeout, so a limit on waiting does not guarantee a maximum submission delay.

## What we measured

All runs used the release editor, Smear on the CPU and the [isolated Intel UHD setup](intel.md#isolated-display) on the i7-13620H laptop. The private 1240 × 820 window displayed the HD texture at a smaller size. We measured submissions and checked Weston redraws separately. Neither tells us the precise scanout time on a physical screen.

The source for the [Helen Hill cut](deadlines.md#how-to-reproduce) was 960 × 640. To exercise 1080p decode we scaled it to 1620 × 1080, padded the sides to 1920 × 1080 and encoded H.264 High with x264, CRF 17, the veryfast preset, a maximum GOP of 50 and no B-frames. We copied the audio. Smear matched FFmpeg on all 3,100 decoded frames and three seek checks. The encode exercises larger frames but lacks the fine detail of native 1080p footage.

For the 1080p project we changed the project resolution and the source path, name, fingerprint and dimensions. The timings, titles, composites, cuts and captions stayed the same. For the inset test we added a picture-only track above the main video. It plays the same file from source frame 1,800 at 35% scale, offset by −28% on each axis, for the first 500 frames.

The normal [preview limit](../../../crates/kinewright-media/src/render.rs#L50) gives a 1280 × 720 program texture for a 16:9 project. To measure the cost of compositing at full resolution, we also built both revisions in a temporary source tree with only `PREVIEW_MAX_WIDTH` raised from 1280 to 1920. We checked the actual slot dimensions on every submission. The shared media crate retains its normal limit.

## Reading the measurements

The [run table](hardware.csv) lists launches in order. For the original project we alternated which build ran first in each pair. For the 1080p project we reversed the four workloads in each successive round. The two extra inset controls ran in a separate batch after the full cuts. Each launch used a fresh playback cache. We checked the library, player, decoder and media helper hashes inside the sandbox, the adapter, texture size, and increasing i915 render time. We excluded setup runs and pilot trials.

* **Picture count** includes startup. Frame zero was already on screen. We kept the first submission of each new position in the first 14 seconds or the full 65.68 seconds from Play. At 25 fps that leaves 349 or 1,641 positions. `after_window` counts expected positions first submitted after the cutoff. `missing` counts positions absent from the entire trace. `early_missed` counts missing positions 1 through 24.
* **Gaps** start with pairs of new pictures whose first position was at least 25. They include jumps over missing positions. `error_ms` averages the absolute difference between each gap and 40 ms. P95 uses nearest rank. `gap_from` and `gap_to` bound the longest gap. The phase columns group single steps by the ending position modulo four.
* **Offset** is elapsed time since Play minus the position times 40 ms. It includes audio startup. `audio_ahead` counts new pictures from position 25 onward whose sampled audio clock was at least one frame ahead.
* **Window gaps** use distinct buffers observed by Weston, starting a second after its second buffer. A controls update can leave the same picture on screen. **CPU** is the player process average since launch in percent of one core. It excludes Smear workers, the media helpers and Weston.
* **Release libraries** use SHA-256 prefixes `74e37f2cef80` (base at `37d53939`), `974214bca64a` (paced), `a7472c0f1226` (base with the higher ceiling) and `2d5c337e3e0a` (paced with the higher ceiling). The other binaries were identical. `trace_sha256` identifies each local player log.

## Score a trace from another machine

Use the [release build](../README.md#release-build) and a standalone project with [compatible media](playback.md#what-changes). Build with `KINEWRIGHT_DECODER=smear` to include the worker. Set `KINEWRIGHT_TRACE=1` and `KINEWRIGHT_DECODER=smear` for the player and save stderr to a fresh log. Run once from the start without interacting or looping, then close the window after playback ends. Keep the project file unchanged.

From the repository root, pass the project and its logs to the offline scorer. It does not open a window.

```sh
python3 experiments/blood-editor/smear/frame_pacing.py cut.kinewright run1.log run2.log
```

For a short trial, close the window after at least 16 seconds but before the end of the cut and pass `--seconds 14`. Use the same project frame rate and compare the reported texture size before comparing results across machines. Check the adapter name in each log. The measurements here cover Intel integrated graphics only.
