# Why Blood stalls on the second caption

The second caption adds a full-screen layer at picture 47. Blood now [prepares that layer during playback](#preparing-the-next-caption-during-playback). On the Intel laptop, this cut median preview time at the cue from 48.4 to 24.1 ms across 12 traced pairs.

For the full edit with a new caption every half second, see the [question card stress test](dense-captions.md).

## Where picture 47 spends its time

In the original build the [reader plan](../../../crates/kinewright-media/src/render.rs#L788) looked ahead for video alone. The first request for clip 15 missed the [title cache](../../../crates/kinewright-media/src/render.rs#L2385). Blood receives the finished picture through a shared texture. Its zero upload count excludes the compositor's own layer uploads.

These are medians from eight ordinary FFmpeg starts in the CPU experiment (`run=cpu`, `case=cold`). Picture 46 has no caption. Picture 48 reuses the second caption.

| Wall time in ms | CSV column | 46 | 47 | 48 |
| --- | --- | ---: | ---: | ---: |
| [Schedule the video inputs](../../../crates/kinewright-media/src/preview.rs#L1812) | `schedule_us` | 0.28 | 0.50 | 0.16 |
| [Rasterize the caption](../../../crates/kinewright-media/src/title.rs#L47) | `raster_us` | | 4.20 | |
| [Convert to linear half floats](../../../crates/kinewright-media/src/frame.rs#L125) | `conversion_us` | | 10.33 | |
| [Stage the caption for upload](../../../crates/kinewright-media/src/compositor.rs#L3163) | `caption_stage_us` | | 7.50 | |
| [Submit the whole picture to the GPU queue](../../../crates/kinewright-media/src/compositor.rs#L3384) | `queue_submit_us` | 0.31 | 8.10 | 0.43 |
| [Wait for validity flags](../../../crates/kinewright-media/src/compositor.rs#L2106) | `map_wait_us` | 7.85 | 9.54 | 8.34 |
| Total preview time | `preview_us` | 21.02 | 51.53 | 19.55 |

Rasterization took 4.20 ms. That includes text layout (`layout_us`, 0.10 ms), canvas preparation (`canvas_us`, 2.07 ms) and glyph drawing (`draw_us`, 1.98 ms). The two lines occupy a fraction of the screen, but the conversion scans all 2,073,600 pixels. The [upload batch](../../../crates/kinewright-media/src/upload_ring.rs#L159) needs a new 16,588,800-byte third buffer. The queue measurement includes time inside the driver. It does not isolate GPU execution. The table omits some stages and the medians do not add up to the total.

## Why ten pictures later helped

In [earlier runs](startup.md#the-gap-at-picture-47), moving the caption also lengthened the blank interval. We varied both timings in 30 uninstrumented starts. At 47, we tested zero, two and twelve blank pictures. Each condition missed the tick twice in six starts. One run with no blank pictures skipped 47 and 48 entirely. At 57 all twelve starts were on time, split evenly between two and twelve blank pictures.

In the CPU experiment, moving the cue from 47 to 57 barely changed median FFmpeg preview time (51.53 to 51.94 ms). Both positions had about 42 ms of lead. Two other timings changed.

* The [audio clock](hardware.md#what-changed) advances every three or four callbacks. It spent 32.06 ms at 47 and 42.73 ms at 57. Blood had 10.67 ms more to submit the later cue.
* Blood's median time from pickup to submission (`editor_us`) fell from 9.67 to 2.95 ms. Across the whole pipeline, median time left at submission rose from 7.85 to 26.98 ms. The experiment cannot separate the effects of these changes.

In the CPU experiment, FFmpeg block 2 shows how an ordinary run missed. Rendering took 61.7 ms. When the preview finished, 12.9 ms remained before the clock reached 48. Blood took 5.7 ms to pick up the picture and 13.3 ms to submit it. It missed by 6.1 ms. The gap was 67.8 ms, followed by 14.0 ms.

Across all three traced experiments, the preview finished before the next tick in all 12 late submissions at the cue. Pickup and submission used the remaining time. A long gap alone does not prove a miss. Six of the 24 cue gaps over 60 ms across all 108 starts ended on time.

## How much to prepare

We changed when the work happened in temporary builds. The CPU experiment prepared either the drawn pixels or the converted layer while paused. At 47, FFmpeg missed the tick in three of eight drawn starts, two of eight converted starts and two of eight ordinary starts.

We also tried reserving the upload buffer while paused. In six FFmpeg pairs with the CPU conversion already done, the median time to acquire the buffer fell from 7.80 ms to under 0.01 ms. The queue call rose from 7.79 to 15.78 ms. Median preview time rose from 38.31 to 46.15 ms and the median submission gap rose from 37.22 to 48.54 ms. Each measure improved in only three of six pairs. Each case missed once. The traces do not explain the longer queue call.

We excluded six earlier trials where the first caption could take the spare. All six allocated again at 47. The corrected probe checked that picture 47 used the spare.

In the GPU experiment, preparing the texture before Play cut median preview time from 44.04 to 23.05 ms in [ten matched pairs](caption-stages.csv). We uploaded the same converted pixels to a dedicated RGBA16F texture while paused. We checked the title key and the pixel allocation at reuse. The queue call fell from 6.86 to 0.51 ms across six FFmpeg and four Smear pairs. The preview finished before tick 47 in five ordinary runs and all ten prepared runs.

Blood still had until tick 48 to submit the picture. One of ten ordinary starts missed that deadline. All ten prepared starts met it. Blood had more time left at submission in six pairs and less in four. The median submission gap fell from 42.79 to 39.87 ms. The longest prepared gap was still 54.0 ms. With Smear alone, preview time fell from 43.6 to 21.6 ms, but the gap rose from 38.7 to 42.8 ms.

## Preparing the next caption during playback

During GPU playback, Blood can [pick one static title](../../../crates/kinewright-media/src/render.rs#L800) from the next 15 pictures. After publishing a picture, [the preview worker](../../../crates/kinewright-media/src/preview.rs#L2629) draws the title and converts it to linear pixels. After a later picture it [uploads the texture](../../../crates/kinewright-media/src/compositor.rs#L3298). The worker skips preparation for the first two pictures. It defers preparation when the clock moves on, work is pending, the cue is one picture away or the recent average render time reaches 75% of the frame interval. Letter animations and automated word reveals take the ordinary path.

The pixels count against the preview cache. The texture shares the [64 MiB residency limit](../../../crates/kinewright-media/src/compositor.rs#L1168) with video and retiring textures. At 1920×1080, one RGBA16F layer costs 15.82 MiB per copy, plus temporary upload storage. Reuse requires the same generated layer and pixel allocation. [A playback test](../../../crates/kinewright-media/src/preview.rs#L3304) fills the cache, releases the space, compares the cue pixel for pixel with a cold seek and checks the text after an edit. [A compositor test](../../../crates/kinewright-media/src/s3b_tests.rs#L880) checks that six pictures of two changing video layers leave the caption available, and that the upload stays charged through completion.

In all 12 traced starts with prefetch, Blood converted the second caption after picture 32 and uploaded it after 33. The two steps took medians of 15.1 and 11.0 ms. The CPU step alone took as long as 31.4 ms of a 40 ms frame interval. All 12 baseline starts uploaded at 47. None of the prepared starts did.

Median preview time at 47 fell from 48.4 to 24.1 ms. FFmpeg improved in six of six pairs (55.4 to 24.6 ms) and Smear in five of six (38.2 to 22.9 ms). The prepared picture had more time left at submission in only six pairs. Rendering early can leave the picture waiting on the audio clock.

In 12 more pairs without tracing, each build submitted all 1,200 pictures on time. Gaps into picture 47 got shorter in seven pairs. The ranges overlap, especially with Smear, so these runs give stronger evidence for faster rendering than for smoother presentation.

| Median submission gap in ms | On demand | Prefetch |
| --- | ---: | ---: |
| Into 33, after CPU preparation | 37.1 | 42.7 |
| Into 34, after upload | 38.8 | 40.6 |
| Longest gap per run into 32–46 | 49.3 | 48.8 |
| Into 47, both decoders | 45.3 | 40.9 |
| Into 47, FFmpeg | 49.7 | 40.3 |
| Into 47, Smear | 43.1 | 41.9 |

Preparation moved some work earlier. The gap into 33 grew in ten pairs. No gap into 32–46 exceeded 60 ms in either build. Across the full four seconds, one baseline gap passed 60 ms and none did with prefetch.

We played the first four seconds of the [two-layer 25 fps cut](hardware.md#what-we-measured) in a fresh Blood process under [private Weston with virtual audio](intel.md#isolated-display). The source was scaled and padded H.264. We raised the release preview width limit from 1280 to 1920 for both builds. We checked library, launcher and helper hashes on every launch. This measures submissions on the Intel laptop. Physical scanout and the RTX 3090 remain untested.

The [trial data](caption-prefetch.csv) lists launches in run order, excluding pilot runs. Compare builds within each series, decoder and pair. Each build ran first in three of six pairs per decoder. The baseline was the executable code at `d7155583`. Traced runs measured preview time, the pictures after which CPU and GPU preparation ran, the third layer upload at 47 and time left before audio tick 48 at submission. Use the separate uninstrumented runs for presentation timing. A gap ends at the named picture, or spans it if that picture was skipped. We counted missing pictures and submissions behind the audio clock separately over pictures 0–99. A miss includes either case. The preceding window covers 32–46.

## Reading the trials

Each of the 108 [original launches](caption-stages.csv) used a fresh Blood process with [private Weston and virtual audio](intel.md#isolated-display). We used the [two-layer 25 fps cut](hardware.md#what-we-measured) and raised the preview width limit from 1280 to 1920 in release builds of `1a1b53b7`. The source is scaled and padded H.264. Both video tracks run through the caption without a cut. We requested immediate Play and measured the first four seconds. We did not measure physical scanout or test the RTX 3090.

Filter to `picture == cue` for one record per launch. Compare cases within each series, decoder and block. The first FFmpeg block in the CPU series was the pilot. Across all eight blocks, each case ran twice in each position. The release series records only the cue. Traced runs also include its neighbors. The library hashes start with `02f0bb348daa` for release, `195330de1a37` for CPU, `c44ba4e9036c` for GPU and `f57b361a96b3` for buffer.

| CSV case | Cue | Blank pictures | Prepared before Play |
| --- | ---: | ---: | --- |
| `cold` | 47 | 2 | None |
| `adjacent` | 47 | 0 | None |
| `longer` | 47 | 12 | None |
| `shifted` | 57 | 12 | None |
| `shifted-short` | 57 | 2 | None |
| `drawn` | 47 | 2 | RGBA pixels |
| `converted` | 47 | 2 | Linear pixels |
| `buffer` | 47 | 2 | Linear pixels and an empty upload buffer |
| `texture` | 47 | 2 | Linear pixels uploaded to a GPU texture |

* `first_end` is the exclusive end of clip 14 on track 10. `cue` starts clip 15. `gap_us` spans the last submission before a picture and the first at or after it. `clock` gives the audio position at submission. A late picture arrived after its tick ended. An absent picture never appeared.
* `lead_us` runs from the preview's start to the picture's tick. `window_us` spans that tick to the next. We timed crossings of 1,920 samples at 48 kHz in the [audio callback](../../../crates/kinewright-media/src/audio.rs#L5879). `preview_us` ends when rendering returns. The two `left_at` columns count down to the next tick.
* `hold_us` ends at publication, `pickup_us` at Blood's reservation and `editor_us` at [submission](../bridge.rs#L307). Blood logged submission gaps separately from the probe. At the cue, the two measurements agreed within 2 microseconds. The trace digest identifies the log. Blank cells indicate skipped or unmeasured work.
* `title_miss` records a miss in the ordinary title cache before the probe checks for prepared pixels. In the `drawn` case, `raster_us` measures the lookup of those pixels. The drawing happened before Play. `used_spare` and `used_pinned` flag reuse of the test buffer and texture respectively.

From the repository root, this compares the paired GPU runs. Shorter preview times and gaps are better. More time left at submission is better.

```sh
python3 - <<'PY'
import csv, statistics
pairs = {}
with open('experiments/blood-editor/smear/caption-stages.csv') as f:
	for row in csv.DictReader(f):
		if row['run'] == 'gpu' and row['picture'] == row['cue']:
			pairs.setdefault((row['decoder'], row['block']), {})[row['case']] = row
for field in ['preview_us', 'gap_us', 'left_at_submit_us']:
	before = [int(p['cold'][field]) for p in pairs.values()]
	after = [int(p['texture'][field]) for p in pairs.values()]
	if field == 'left_at_submit_us':
		better = sum(b > a for a, b in zip(before, after))
	else:
		better = sum(b < a for a, b in zip(before, after))
	print(field, statistics.median(before), statistics.median(after),
		  'improved in', better, 'of', len(pairs))
PY
```
