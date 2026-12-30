# Blood playback with optimized graphic conversion

**The pause at the start of the Helen Hill title shortened in nine of ten comparisons.** At frame 222, the median gap between pictures fell 42.5% with FFmpeg and 34.5% with Smear. Each decoder showed a median of 15 distinct pictures during the first 30 frames of the animation, up from 13.

**Whole-cut throughput barely changed.** FFmpeg remained faster on this machine. The before and after ranges overlap for each decoder. Both decoders fell short of the timeline's 25 fps. The [920 ms gap](stall.md) came from a development build. Both sides of this comparison used release builds.

## Timeline results

Each cell gives the median and range of five full runs. The title interval in this table covers frames 222–251. Its longest gap can occur after the bar enters, as the words appear.

| Measure | Decoder | Before | After |
| --- | --- | ---: | ---: |
| Gap across frame 222, ms | FFmpeg | 151.6 (136–214) | 87.1 (86–187) |
| | Smear | 190.6 (99–211) | 124.8 (43–130) |
| Longest gap ending in the title interval, ms | FFmpeg | 165.3 (152–214) | 125.9 (125–190) |
| | Smear | 211.5 (135–238) | 130.0 (124–143) |
| Distinct pictures per second, full cut | FFmpeg | 14.97 (14.52–15.21) | 15.09 (14.83–15.62) |
| | Smear | 13.66 (13.52–14.74) | 13.60 (13.55–13.86) |

The frame 222 gap shrank in four FFmpeg pairs and all five Smear pairs. In FFmpeg round four it grew from 161 to 187 ms as the optimized player jumped from frame 221 to 225. The longest gap in the title interval shrank in seven of ten pairs.

Reader scheduling varied. The first Smear baseline started four workers and recorded three reader seeks. The other nine Smear runs started three workers and recorded 793–828 seeks. FFmpeg also had one three-seek run. The other nine recorded 877–936 seeks. The [reader traces](seeks.md) explain how the two readers can start alternating at the first cut. We kept every run. These numbers describe the editor as a whole. They cannot isolate decoder speed.

All 20 launches submitted frame 1641, used three display slots and reported zero synchronous fallback frames, full-frame monitor readbacks or monitor uploads. The [decoder handoff](playback.md#what-changes) still copies YUV.

## What changed

[Generated graphics](../../../crates/kinewright-media/src/render.rs#L2346) arrive as straight RGBA8. On a cache miss, the [conversion loop](../../../crates/kinewright-media/src/frame.rs#L125) now converts each run of identical pixels once and fills the output with that value. Adjacent pixels must agree on all four bytes, including the color behind zero alpha. The loop looks up the 256 sRGB channel values in a table of 32-bit floats. It still applies the project's SDR or HDR transform before rounding to half precision.

We timed both conversion functions in one optimized Rust executable with 960 × 640 SDR images, alternating which ran first. Here are medians and ranges in milliseconds over 12 calls per version. The timer includes allocating and filling the output. It excludes drawing, caching, compositing and dropping the result.

| Input | Before (ms) | After (ms) |
| --- | ---: | ---: |
| Solid color | 16.272 (16.255–17.270) | 0.294 (0.291–0.303) |
| Transparent black | 7.958 (7.938–8.463) | 0.300 (0.298–0.302) |
| 13 random pixels per 1,024, the rest transparent | 8.096 (8.078–8.609) | 0.402 (0.399–0.421) |
| Random RGBA | 21.448 (21.401–22.686) | 7.733 (7.718–7.740) |

A solid and a blank title together saved about 24 ms in isolation, or 60% of one 40 ms frame interval. Only a cache miss incurs that cost. Both versions produced identical half-float bits on all four images and 514 additional SDR and HDR inputs. At frames 137, 221, 222, 228, 231, 236, 244 and 252, the paused 710 × 474 monitor images matched pixel for pixel across both builds and both decoders.

## How to repeat the comparison

Run the [release commands](playback.md#run-it) at `64d07471` and `e94ec55a` with the same local [Helen Hill cut](playback.md#timeline-results). Rebuild at each revision. The release launcher is present at both commits. The first uses the original conversion from `74a5192d`.

We saved both sets of release binaries, mounted one set read-only per launch and checked the active library path and file hashes. Only the Rust library changed. Blood, Smear, the media helper and the supervisor were byte-identical. We warmed up all four combinations, then rotated build and decoder order over five rounds. The [CSV](release.csv) preserves launch order. Each new process ran for 67 seconds after the first picture. We counted each distinct timeline position after frame zero once during the 65.68 seconds from Play. Gaps measure time between first submissions of successive distinct pictures to Blood's queue. A gap at frame 222 spans the last new picture before 222 and the first at or after it, even if playback skips 222.

One baseline Smear trace parked on frame 1641 after submitting frame 1640 at clock 1642. Both submissions came after the timed window. We updated the validator to check the [terminal seek](../bridge.rs#L207) and reprocessed all 20 original logs. The first 18 rows stayed identical. No replay replaced the flagged run.

In the CSV, `caption_median_ms` covers the 20 caption starts after frame zero on track 10. `eos_offset_ms` measures when the first submission of frame 1641 arrived relative to the window end. Negative values mean it arrived early. `workers` lists the thread counts of Smear workers in launch order.

The editor ran on a private Xvfb display with a virtual audio sink, two lavapipe rendering threads and an eight-CPU quota on an i7-13620H. Rust 1.99.0 and Blood 0.0.26 used their release profiles. Blood warned about a possible Clang 23.1.4 loop-vectorization error on both builds. The Smear worker matched FFmpeg on all 3,100 source frames and after seeks. We did not test hardware Vulkan or measure when a physical screen showed the picture.
