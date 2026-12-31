# Blood playback with faster guest compositing and cached panels

**Both Smear and FFmpeg delivered every frame of the Helen Hill title on two software rendering threads.** Each missed 50 of those 100 frames when we reran the [previous build](steady.md). The shorter shader accounts for most of the improvement. Reusing the editor background helped the renderer keep up through the whole title.

## Full 65.68-second cut

With two threads, both decoders submitted 1,640 new pictures on the first optimized run and all 1,641 on the repeat. Excluding the opening still puts the ceiling at 1,641 / 65.68 ≈ 24.98 new pictures/s. The experiment shows no advantage for either decoder on this cut. FFmpeg remains the default.

We ran the original build once per decoder at two threads. We reversed decoder order for the first optimized pair, tried four threads, then repeated the two-thread runs after the short tests. All 26 [timed launches](panels.csv) recorded one reader seek, zero synchronous fallback frames and zero program texture readbacks or uploads.

| Decoder | Threads | Build | Pictures | Pictures/s | Guest misses | p95 gap (ms) | Gaps >60 ms from frame 25 |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| Smear | 2 | Original | 961 | 14.63 | 50 | 110.8 | 610 |
| Smear | 2 | Optimized | 1,640 | 24.97 | 0 | 59.2 | 67 |
| Smear | 2 | Optimized | 1,641 | 24.98 | 0 | 58.1 | 60 |
| FFmpeg | 2 | Original | 1,004 | 15.29 | 50 | 107.7 | 568 |
| FFmpeg | 2 | Optimized | 1,640 | 24.97 | 0 | 58.9 | 62 |
| FFmpeg | 2 | Optimized | 1,641 | 24.98 | 0 | 56.8 | 44 |
| Smear | 4 | Optimized | 1,640 | 24.97 | 0 | 65.9 | 192 |
| FFmpeg | 4 | Optimized | 1,640 | 24.97 | 0 | 64.7 | 161 |

## Frame pacing

See [the timing traces](pacing.md) for where the window waits between consecutive pictures.

At 25 fps a picture is due every 40 ms. In the first optimized Smear run the only missing position was frame 1. From frame 25 on, all 67 gaps longer than 60 ms fell between consecutive pictures. A gap under 25 ms followed 44 of them. The editor kept up over the full cut but still submitted some pictures close together after a delay.

Four rendering threads gave each decoder the same picture count as the first two-thread run. Gaps over 60 ms after the first second rose from 67 to 192 with Smear and from 62 to 161 with FFmpeg. The four-thread Smear run submitted the last frame after the timed window. The default stays at two threads.

These times measure window submissions on software Vulkan. We did not measure physical scan-out or a hardware GPU. Only the last column excludes the first second of playback.

## The moving guest title

**Smear submitted 500 of 500 guest frames across five short runs, up from 245.** The gap at the entrance shrank in all five pairs. We alternated which release ran first and kept two rendering threads. Each cell gives the median and range across runs. Each p95 is the 95th percentile of intervals between new pictures in one run.

| First 14 seconds | Original | Optimized |
| --- | ---: | ---: |
| New pictures/s | 13.43 (12.93–13.86) | 24.93 (24.79–24.93) |
| Guest frames missed out of 100 | 51 (50–52) | 0 in all five |
| p95 gap (ms) | 123.2 (122.0–124.1) | 57.0 (56.4–58.6) |
| p95 gap ending in guest section (ms) | 125.2 (123.4–130.5) | 55.5 (55.0–57.8) |
| Gap across frame 222 (ms) | 84.7 (61.5–124.6) | 45.2 (38.3–51.2) |

## Separating the shader and panel changes

The title takes five draws when a caption is visible. Kinewright draws the bar and the name into a transparent shot, then composites the video, shot and caption.

We timed the first 14 seconds from Play using Smear and two lavapipe threads. We ran the four builds in table order and then in reverse, with the entire editor visible. Each cell lists results in launch order for that build.

| Build | New pictures/s | Missing guest frames out of 100 |
| --- | ---: | ---: |
| Original | 13.64, 13.29 | 50, 51 |
| Shorter shader | 24.07, 22.50 | 5, 22 |
| Panel cache | 17.29, 18.07 | 50, 51 |
| Both | 24.86, 24.79 | 0, 0 |

The panel cache alone recovered pictures outside the guest section. With both changes the editor submitted all 100 guest frames in each trial. These two runs per prototype give a rough comparison.

## What changed

The [compositor](../../../crates/kinewright-media/src/compositor.rs) chooses a [shorter fragment shader](../../../crates/kinewright-media/src/compositor.wgsl) for linear SDR pictures with normal blending and at most transform and opacity effects. This includes the layers inside the guest graphic, the resulting transparent shot, ordinary video and captions. Sampling, conversion from premultiplied colour, validity checks and blending follow the same rules. HDR, grading, keying, shapes, masks, wipes and other draws requiring more work keep the general path.

The [Blood painter](../painter.rs) keeps a single texture for the rectangles drawn before the first image or text in the first drawing band. The first 16 rectangles covered panel backgrounds, including the monitor surround. In an 87-frame sample, their bytes and the clip table matched on 84 of 86 consecutive frame pairs. A change in either, the viewport, scale or pixel dimensions forces a redraw. Later bands, text and the current program image always draw in their original order.

Each frame copies the cached background on the GPU. The texture uses about 3.9 MiB at 1,240 × 820 and at most 33.75 MiB. Larger surfaces and surfaces that cannot receive a texture copy use the original drawing path. Blood still samples the program texture directly. Smear still copies decoded YUV over a local socket.

## Pixel checks

In a separate test we paused the private window, clicked the timeline and stepped through frames 219–324 with the Right key. We compared hashes of the displayed monitor area and the entire window at each position, plus the window after toggling Mute and Loop twice each. All 106 pairs of pictures and 110 pairs of windows matched the baseline.

A second check replayed captured Blood draw commands with a changing test colour for the program texture. The original and cached painters produced identical bytes in 230 comparisons across BGRA and RGBA sRGB targets, including scale changes to 1.25× and 1.5× and a target without copy support. These pixel checks ran outside the timed launches.

## Repeating the measurement

We used the local [Helen Hill practice edit](playback.md#timeline-results) on an i7-13620H with an eight-core quota. Its 29 clips span six tracks. The native Blood window ran at 1,240 × 820 on private Xvfb with a virtual audio sink and a 960 × 640 program image. Both the compositor and the editor used Mesa lavapipe (LLVM 23.1.4). The thread count belongs to the software renderer. Smear used 16 decoder threads.

Rebuild the [release binaries](playback.md#run-it) at `840c7f20` and `b5587597`. For the full cut, run this at each revision with the same media. Change the thread count to four to repeat the extra runs.

```sh
KINEWRIGHT_LAVAPIPE_THREADS=2 python3 experiments/blood-editor/smear/playback.py --release --full --pairs 1 --gap-at 222
```

The command includes short warm-ups. For the [recorded runs](panels.csv) we called [record](../record) directly with `--release --measure 67` for the full cut and `--release --measure 15` for the short tests, using `KINEWRIGHT_DECODER=smear` or `ffmpeg`. Each launch mounted the selected release binaries read-only. We checked the loaded library path and the hashes of all five files. Only `libblood_editor.so` differed. The project SHA-256 was `beb3ea94d6399f2900fc8edf8288d584b95178aa87d9667cc91831f278b2d053`.

The [scorer](playback.py) counts the first submission of each distinct position after frame zero, starting at Play. We used the first 65.68 or 14 seconds of each trace. A guest miss is an absent position in frames 222–321. A gap belongs to the section where it ends. The gap at 222 spans the last position before the title and the first at or after its start. Gaps from frame 25 use only pairs where both positions are at least 25.

The CSV lists timed launches in order. `library` gives the first 12 digits of the library SHA-256. `cpu_cores` covers the entire quota group, including startup, shutdown and any other work. `throttled` counts quota periods with throttling. Launches 17 and 25 finished after their controllers stopped. Both frame traces and binary checks were complete. We left the missing CPU counters blank.

The first eight launches tested the original and three prototypes. We then capped the panel texture size, refined shader selection and added regression coverage. The remaining launches compare the original with the final release build.
