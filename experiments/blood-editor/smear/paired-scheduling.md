# Paired decoder requests at a cut

We raised `PREVIEW_MAX_WIDTH` from 1280 to 1920 in both release builds to test 1080p playback. The default 720p preview already fits seven complete pairs on this card, so its plan stays the same.

With paired requests, Blood submitted all 660 pictures on time across ten plays of the 66-frame question card. In the ten baseline plays at `5f9c2919`, it skipped 11 pictures and submitted three late. All 14 affected pictures fell between positions 151 and 154, where the main shot changes while the inset continues. The [earlier cache experiment](caption-residency.md) recorded eight skips in a separate set of runs.

Each row covers five runs of pictures 137 through 202. At 25 fps the target gap is 40 ms.

| Decoder | Build | Skipped | Late | Median gap across the cut (range) |
| --- | --- | ---: | ---: | ---: |
| Smear | Before | 8 | 0 | 106.5 ms (60.3–128.8) |
| Smear | Paired | 0 | 0 | 41.9 ms (37.4–54.4) |
| FFmpeg | Before | 3 | 3 | 65.7 ms (43.8–134.9) |
| FFmpeg | Paired | 0 | 0 | 40.7 ms (32.0–50.5) |

The gap narrowed in nine of ten comparisons. In FFmpeg round three it grew from 43.8 to 50.0 ms. The one gap over 60 ms with paired requests came as the card appeared, from 136 to 137 in FFmpeg round four (61.5 ms).

Smear's first reply for the incoming keyframe followed submission of picture 148 in all five paired runs and 150 in all five baseline runs. The logs show completion order. They don't give the exact time of the seek request.

## Full timeline

With paired scheduling we played the 65.68-second edit once per decoder. Both submitted all 1,641 new pictures, including all 130 caption changes. No picture trailed the sampled audio position. The last Smear submission came 2.878 ms after the nominal window ended, before the final seek. The scorer counts it in `after_window`.

| Decoder | Gap at the cut | p95 gap | Longest gap |
| --- | ---: | ---: | ---: |
| Smear | 40.7 ms | 48.3 ms | 54.6 ms |
| FFmpeg | 45.9 ms | 48.2 ms | 56.5 ms |

We excluded a separate Smear launch because its supervising shell exited and a compile overlapped playback. The private display finished that play with no skips. The table uses the isolated rerun.

## Why leaving one slot empty helps

At picture 147, the main shot shows source frame 410 and the inset shows 1947 from the same file. The [frame cache](../../../crates/kinewright-media/src/render.rs#L55) has room for nine more video frames after reserving space for the background, question and caption.

| Timeline picture | 148 | 149 | 150 | 151 | 152 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Main shot | 411 | 412 | 413 | **1047** | 1048 |
| Inset | 1948 | 1949 | 1950 | 1951 | 1952 |

The old window included 1048 but had no space for 1952. That gave the main shot one more request than the inset. The [reader assignment](../../../crates/kinewright-media/src/sched.rs#L716) needs evidence that the inset continues through the requested main frames. Otherwise a backward cut on the inset could send the main reader to the wrong part of the file. With five requests against four, it discarded the incoming shot.

The [planner](../../../crates/kinewright-media/src/render.rs#L911) now ends this window at 1951. Each reader gets four future requests, so the main reader can keep 1047 four timeline frames before the cut. At 25 fps that gives it up to 160 ms to seek to keyframe 1038 and decode forward. The same two readers and 224 MiB budget apply.

This early start on the main reader depends on the new shot landing between the two source positions. We checked two other destinations in the planner alone. A backward jump to 100 got no early request on either build. A jump past the inset to 2500 went to the inset reader one picture later with pairing, at 147 instead of 146. We did not measure playback for those two jumps.

## Controls

The planner only trims a full odd window of at least three future requests. Two separated source positions must be required now. Including the first request outside the window, the requests must form consecutive pairs starting at the next timeline picture. A single clip blending adjacent frames keeps the last slot. So does a sparse sequence where a layer repeats a source frame.

We played each of three variations once per build and decoder at 1080p. These runs check which cuts still stall. They cannot establish a typical speedup.

- [**Backward inset cut.**](inset-seek.md) Run the main shot continuously from source 263 through 933. At position 151 switch the inset from source 1950 to 1047. Smear skipped 151 and 152 on both builds. FFmpeg showed both on time.
- **Half-speed main.** From position 137, play source frames 400–406 at half speed, then 1047–1306 at half speed from 151. Both decoders showed the whole card on time on both builds.
- **Half-speed inset.** From position 138, play source frames 1938–2118 at half speed. Smear skipped 151 and 152 on both builds. FFmpeg skipped none, but 151 was late in the paired run.

At the default 720p preview limit, the same card has room for seven complete pairs. One play per build and decoder showed every card picture on time, with cut gaps of 38.2–41.0 ms.

We also checked pictures 136–156 of all four edits with both decoders on software Vulkan. For each build, we compared the scheduled render with a fresh seek using the same decoder. All 336 comparisons matched byte for byte at 1080p. We used the [preview harness](../../../crates/kinewright-media/src/preview.rs#L3015) with a 60-second playback deadline and cleared the reference renderer before each frame.

In the same probe, both decoders kept 1047 in the main reader's plan at 147–150 on the original edit with pairing. Neither kept it before the cut on the baseline. Both builds kept it at 145–150 with the half-speed main shot. Neither scheduled it early on the other two edits.

## Reproduction

Use the [dense caption project](dense-captions.md#reproduce-the-stress-test) and the [isolated Intel display](intel.md#isolated-display) with virtual audio. Compare the release editor at `5f9c2919` with the paired planner. For 1080p, raise `PREVIEW_MAX_WIDTH` from 1280 to 1920 in both builds. Keep the launcher, helper binaries and input file fixed. The [trial data](paired-scheduling.csv) lists the 38 scored launches in order. Each short launch plays ten seconds. The [scorer](frame_pacing.py) uses the first nine. In the first round, run FFmpeg before and after the change, then Smear in the opposite order. Reverse the launch sequence within each decoder and switch which decoder runs first each round.

A skipped picture never reached Blood. A late one reached it after the sampled audio clock passed its position. The cut gap spans the last submission before 151 through the first at or after it. Card gaps include the two boundaries. The first picture is already on screen at Play. Full-play gap statistics exclude the first second. Reader seeks cover the entire launch. `key_after` records the last submitted picture before Smear's first logged reply for PTS 531456. FFmpeg lacks that event.

These are submissions to Blood on the Intel laptop. All 38 scored launches advanced the Intel render counters, with zero synchronous fallback frames and zero readbacks or uploads at the final handoff. These counters exclude compositor uploads. Physical display timing and the RTX 3090 remain untested.
