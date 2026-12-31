# Keeping the question card on the GPU

Blood skipped **8 of 660** pictures on the 1080p question card after the cache change, down from **265 of 660**. Each of the ten comparisons improved. The eight remaining skips were the first two positions of the incoming shot, 151 and 152, on four Smear plays.

The scheduler can request the new shot before the cut if it gives both video layers the same number of future frames. We tested that change in a separate build. The experimental build showed all 660 pictures in the short trials. Commit `5f9c2919` changed only the cache. See [paired scheduling](paired-scheduling.md) for the follow-up.

## Five rounds at 1080p

Each row covers five plays of pictures 137–202, or 330 opportunities to submit a picture. At 25 fps, consecutive pictures are 40 ms apart. Skipped pictures never reached Blood. Late pictures reached it after the sampled audio clock advanced past them.

| Decoder | Build | Skipped | Late | Gap across the cut in ms, median (range) |
| --- | --- | ---: | ---: | ---: |
| FFmpeg | Original | 136 | 4 | 93.1 (58.1–109.1) |
| FFmpeg | Cache | 0 | 3 | 64.3 (36.3–66.1) |
| FFmpeg | Cache and paired requests | 0 | 0 | 46.9 (40.4–53.6) |
| Smear | Original | 129 | 2 | 150.7 (83.3–154.6) |
| Smear | Cache | 8 | 3 | 113.2 (75.5–147.3) |
| Smear | Cache and paired requests | 0 | 0 | 45.3 (42.2–46.4) |

On all five Smear plays with the cache change, the first reply for the incoming keyframe followed submission of picture 150. With paired requests, it followed 146 or 147. That left time to decode the nine frames after keyframe 1038 before showing source frame 1047. The paired build still had one 63.3 ms gap on the card, away from the cut.

FFmpeg logged one reader seek on each launch in all three builds. Across the five Smear launches per build, the totals were nine, six and five. The benefit at this cut comes partly from *when* the decoder seeks. A seek count alone would miss the difference.

At the default **720p** preview limit, each build already had space for seven pairs of future frames. The eight control plays across both decoders showed every card frame on time, with gaps across the cut of 37.9–44.3 ms. We saw no clear advantage at this size.

## One full 1080p play per build and decoder

We ran the 65.68-second edit through all 130 caption changes. Each run covered 1,641 new pictures after the opening frame. These four plays check the rest of the edit. A single play per combination cannot establish a typical result.

| Decoder | Build | Skipped | Late | Cut gap | p95 gap | Longest gap |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| FFmpeg | Cache | 0 | 1 | 43.0 ms | 47.9 ms | 58.6 ms |
| FFmpeg | Cache and paired requests | 0 | 0 | 28.6 ms | 47.6 ms | 54.1 ms |
| Smear | Cache | 6 | 1 | 227.3 ms | 48.8 ms | 227.3 ms |
| Smear | Cache and paired requests | 0 | 0 | 53.7 ms | 48.5 ms | 58.8 ms |

The cache-only Smear play jumped from 150 to 156, then to 158. We saw two [seek replies](../../../crates/kinewright-media/src/decode/smear.rs#L78) for PTS 531456 between 150 and 156. The decoder logged waits of 85.0 and 16.6 ms for those replies. The log records completion order but cannot tell us which reader requested each seek or whether the waits overlapped.

In the paired Smear play, the sole reply for that keyframe came after picture 146. All four plays showed the first picture of every caption change on time by the sampled audio clock.

## What the compositor keeps

The card draws two moving video layers, a background, a question, and a caption. Each 1920 × 1080 layer takes 15.82 MiB. The [resident texture cache](../../../crates/kinewright-media/src/compositor.rs#L1168) holds four. The fifth layer used to evict textures that the current frame still held. Those textures continued to count against the limit while they retired. The next frame had to upload the unchanged graphics again.

The [compositor](../../../crates/kinewright-media/src/compositor.rs#L1229) chooses what to keep after the GPU submission. It now considers graphics first and keeps video in the remaining space. The draw order stays the same. When looking for space, it skips textures that the submitted frame samples. An advance caption upload prefers to replace video and backs off if it cannot recycle the selected texture yet. Textures awaiting completion still count toward the 64 MiB limit.

The three graphics leave room for one video texture. The compositor considers the videos in layer order, so a half-speed inset can still need an upload on every draw. Preparing the next caption can also displace a held video while an older caption remains in the cache.

## Uploads and memory

We checked [25 draws per decoder and build](caption-residency-uploads.csv) with software Vulkan in a separate debug build at 1080p. The preview used two readers. We included caption boundaries, the main cut, a repeated position, a backward jump, and the start of the Guest composite. We compared all 8,294,400 RGBA bytes after each draw against a separate renderer that cleared its caches and sought to that position. The original and revised builds matched on every check with both decoders.

On each decoder, the 20 draws inside the card required 100 layer uploads on the original build and 52 on the revised build. The repeated draw of 163 went from five uploads to one. The compositor tests check that repeating [the five-layer card](../../../crates/kinewright-media/src/s3b_tests.rs#L928) needs one upload and repeating [two videos and one graphic](../../../crates/kinewright-media/src/s3b_tests.rs#L842) needs none.

| Largest sample across the 25 draws | Original | Cache change |
| --- | ---: | ---: |
| Resident and retiring textures | 63.28 MiB | 63.28 MiB |
| Textures available for recycling | 83.79 MiB | 99.61 MiB |
| Both pools at the same instant | 140.62 MiB | 156.45 MiB |
| Live bytes in the GPU ledger | 205.67 MiB | 221.49 MiB |

The extra 15.82 MiB in the [256 MiB recycling pool](../../../crates/kinewright-media/src/compositor.rs#L1050) equals one full-size texture. We sampled after each draw. These samples exclude peaks between draws and do not measure physical GPU memory.

To repeat this debug probe, remove the top-level `format_version` field from the saved fixture before parsing it as a raw document. Follow the positions in the CSV in order, including repeats. Use the [preview test fixture](../../../crates/kinewright-media/src/preview.rs#L3015) with `Lane::with_budget(20, FRAME_CACHE_BYTE_BUDGET)`, a paused job and a playback deadline 60 seconds ahead. Wrap each `render_monitor` call in `uploaded_bytes`. Read `TexturePool.resident_bytes`, `TexturePool.bytes`, and `GpuLedger::live_bytes` before the reference draw. Clear the reference renderer before each comparison and use `FrameRenderer::render_live` with `DecodeStrategy::Seek` for the reference. This check exercises the compositor. It does not drive the advance caption worker or measure playback speed.

## Why the decoder waits until the cut

Two budgets affect the same 66 pictures. The [GPU residency limit](../../../crates/kinewright-media/src/compositor.rs#L1168) controls which textures the next draw can reuse. The [224 MiB frame cache](../../../crates/kinewright-media/src/render.rs#L55) also reserves space for the generated layers when it plans future video frames. A GPU cache hit leaves that reservation in place.

At 1080p, the planner can ask for 11 source frames while the caption, question, and background are visible. The main shot and inset need two now. The [planner](../../../crates/kinewright-media/src/render.rs#L900) fills the nine remaining slots in layer order. It asks for five future main frames and four inset frames. The main shot jumps from 413 to 1047 at picture 151. The inset continues from 1950 to 1951 in the same file.

The [two-reader rule](../../../crates/kinewright-media/src/sched.rs#L717) checks whether the inset continues at least as far as the main shot. A cut back on the inset can otherwise send the main reader to the wrong shot. Five and four fail that check. The planner requests 1047 at picture 146, then drops it from the reader assignments on every plan through 150.

For the third build, we kept that check. We tried stopping after the last complete pair of requests. Four pairs let the main reader keep 1047 in its plan from picture 147, four frames or 160 ms before the cut. The 720p default already has room for seven pairs.

To reproduce the prototype, start at `5f9c2919`. In the source loop in `render.rs`, collect one additional candidate before `backwards::whole_runs`. Remove it when it exceeds `room`. Leave the last slot empty only when all of these hold.

- There are two required entries and the number of available future slots is odd and at least three.
- The last candidate that fits shares its timeline position with the extra candidate.
- The candidates through the last slot follow the sequence of timeline offsets 1, 1, 2, 2, 3, 3 and so on.

The last condition matters at half speed. We replayed 14 window sizes from 3 through 16 with both layer orders and cuts one through eight frames ahead. Dropping split pairs without that condition lost three previously scheduled requests for 1047 across 224 half-speed main-shot cases. Requiring consecutive pairs preserved all three. At normal speed it added 1047 to 21 of 224 plans and kept all 77 that already included it. These counts cover planner decisions. The [follow-up tests](paired-scheduling.md#controls) cover backward inset cuts, speed changes and single-layer blending.

## How to read the measurements

We used the [dense caption edit](dense-captions.md#reproduce-the-stress-test) and [isolated Intel display](intel.md#isolated-display). Each release launch ran Blood on a private Weston display with virtual audio. The two video layers read different positions in one source file. We checked that the Intel render counters advanced, the preview recorded zero synchronous fallback frames and Blood recorded zero readbacks or uploads. We timed submissions to the editor window on this Intel laptop. Physical display timing and the RTX 3090 desktop remain untested.

In the [trial data](caption-residency.csv), `base` uses the code at `dd8ec748`, `cache` adds the compositor change and `paired` adds the temporary scheduler experiment. The 1080p builds raise the preview limit from 1280 to 1920. The `normal-` builds keep 1280. The original 1080p build reuses the release binary tested for `03673fab`. Only experiment notes and data changed between that commit and `dd8ec748`. The launcher, decoder binaries and project were the same across builds.

We rotated build order over five rounds per decoder at 1080p. At 720p we played both orders once per decoder. Each short launch played for ten seconds. The [frame pacing scorer](frame_pacing.py) used the first nine so every trial extended beyond the scoring window. We scored the 66 positions from 137 through 202 separately. The score excludes picture zero, already on screen at Play. Card gaps include both boundaries. The cut gap runs from the last position before 151 to the first one at or after it. A skip can make this gap span multiple positions.

For Smear, `key_after` gives the last submitted position before the first [logged reply](../../../crates/kinewright-media/src/decode/smear.rs#L176) for keyframe 1038, which precedes source frame 1047. This records log order. The planner can already be working on a picture that Blood has yet to submit. FFmpeg lacks that log entry. Reader seek counts cover the whole launch. Full plays cover 65.68 seconds. Window gap statistics exclude the first second. The host counters cover the final handoff to Blood. They exclude the layer uploads inside the compositor.
