# The two-layer cut in Blood

**Blood can fetch the next shot before the cut while the inset keeps playing.** With Smear, the [median gap across the cut](#early-fetch-in-the-scheduler) fell from 66.5 to 38.8 ms at 720p and from 109.9 to 40.6 ms in the 1080p stress build. At 25 fps the target is 40 ms.

## Where the original planner lost the next shot

The [two-layer project](hardware.md#two-simultaneous-video-layers) cuts at picture 151, 6.04 seconds into a 25 fps timeline. The main video jumps from source frame 413 to 1047. The inset advances from 1950 to 1951. Both use one H.264 file.

In all three traces with one asset ID and the normal 1280 × 720 preview, the [15-picture horizon](../../../crates/kinewright-media/src/preview.rs#L1731) reached the cut at picture 136. The [per-source window](../../../crates/kinewright-media/src/render.rs#L870) held 16 source frames. Two went to the current picture, leaving seven pairs for future pictures. Frame 1047 entered the request at picture 144.

| At picture 144 | Needed now | Requested ahead | Assigned ahead |
| --- | ---: | ---: | ---: |
| Main shot | 407 | 408–413 | 408–413 |
| Incoming shot | | 1047 | None |
| Inset | 1944 | 1945–1951 | 1945–1951 |

The original planner put required ranges first. To stay within [two readers per source](../../../crates/kinewright-media/src/sched.rs#L29), it attached the third range to the second. That reader had to move forward from 1944, so the planner discarded 1047 at pictures 144 through 150. The global reader limit did not force a merge.

## How one seek turned into two

In trial `ts1` the main reader finished 413 about 307 ms before Blood submitted picture 150. The inset delivered 1951 about 272 ms before that submission. That left the main reader free to start the next shot.

| Time from submission of 150 | Event |
| ---: | --- |
| −10.1 ms | The main reader starts 1047 for picture 151. |
| +63.5 ms | The [wait for 151 expires](../../../crates/kinewright-media/src/sched.rs#L2834). Playback next requests picture 153. |
| +64.8 ms | The reader returns 1047. The new plan needs 1049. |
| +112.2 ms | After seeking again, both inputs for 153 are ready. |
| +122.5 ms | Blood submits 153. Pictures 151 and 152 never appeared. |

The decoder could continue at 1048. [Forward playback](../../../crates/kinewright-media/src/render.rs#L644) uses [exact continuation](../../../crates/kinewright-media/src/decode.rs#L3033), so even that one-frame skip sends it back to the keyframe. Both reads logged PTS 531456, the keyframe at source frame 1038 (25 fps, time base 1/12800). In the other two same-asset traces the main reader delivered 1047 about 40 and 50 ms after picture 150 and both submitted 151. A late seek raises the risk of a skip, but does not guarantee one.

The [earlier 15 inset runs](hardware.csv) show the same pattern across both preview sizes and both pacing builds. Seven of nine runs that skipped picture 151 logged the same keyframe twice. All six that showed 151 logged it once. Those logs record keyframe replies, so only the new trace identifies which source frame triggered the second seek.

## Separate asset IDs change the workload

We kept the path, file, timeline and transforms fixed. Giving only the inset [another asset ID](../../../crates/kinewright-media/src/render.rs#L273) gave the main shot its own window and room for a second reader. In all three traces with separate IDs, 1047 entered the request and the plan at picture 138. It returned 444–467 ms before submission of 150.

In five pairs with the normal release build, the first keyframe response for the incoming shot moved from after picture 150 to after 137 or 138. The median gap across the cut fell from 47.0 to 41.7 ms. Neither configuration missed a picture from 126 through 177. Over that range, the median of each run's worst gap rose from 56.6 to 64.6 ms. We counted two gaps over 60 ms with one ID and three with separate IDs. Both configurations had a 68 ms gap between pictures 135 and 136.

With separate IDs, Smear started six or seven streams per run and the readers sought four or five times. With one ID, Smear started two streams and the readers sought once. Only the separate-ID traces showed [thread rebalancing](../../../crates/kinewright-media/src/sched.rs#L1849) closing decoders when the target fell from eight threads to five and again as it recovered. Splitting the asset changes both the cache and thread allocation.

## Prototype with the outgoing reader

In a disposable build we changed only how the planner handles two required ranges with one optional range strictly between them. We appended the optional frames to the earlier reader's lookahead, after its outgoing tail, and marked that range merged. The inset reader kept its own range. Both builds used the same asset ID and the [raised 1920-pixel preview limit](hardware.md#what-we-measured).

The experiment shortened the gap across the cut in all six pairs without starting a third decoder. The first keyframe reply followed picture 150 on the original build and pictures 145 to 149 in the experiment. At 25 fps the target interval is 40 ms.

| Six runs each, 1920 × 1080 | Original | Prototype |
| --- | ---: | ---: |
| Median gap across the cut | 119.2 ms | 40.8 ms |
| Longest gap anywhere from 126 to 177 | 218.2 ms | 56.8 ms |
| Gaps over 60 ms in that range | 6 | 0 |
| Missing pictures in that range | 12 | 0 |
| Smear streams started per run | 2 | 2 |
| Reader seeks per run | 1–2 | 1 |

In trial `m3`, even a 94.5 ms keyframe reply finished before picture 150. The cut took 45.9 ms. The median of each run's worst nearby gap also fell, from 119.2 to 52.2 ms. That checks whether the new assignment just moved the stall earlier.

## Early fetch in the scheduler

The [planner](../../../crates/kinewright-media/src/sched.rs#L716) now gives the main reader frames 408 through 413 and then 1047. The inset reader keeps frames 1945 through 1951. The reader limit, cache size and thread budget stay the same.

The scheduler infers the cut from source times. It needs exactly three ranges, with only the middle one optional. The requests below the highest range must move forward in timeline order. The highest range needs at least as many future frames as the other two combined. A split of six main frames and five inset frames keeps the original plan. Relaxing that rule could make the main reader seek away for a backward cut on the inset.

[Before decoding](../../../crates/kinewright-media/src/sched.rs#L1980), a reader with a combined plan checks for earlier outstanding frames. If the cache evicts an outgoing frame, the reader can defer the seek until the next plan. This check also applies to ranges that share a reader because of the global limit.

We repeated the cut with [paired release builds](early.csv) on the same isolated Intel display. Each launch played the same project for nine seconds. We alternated which build played first in each pair. Only the stress builds raised the preview cap from 1280 to 1920 pixels.

| Decoder and preview | Pairs | Median gap before | Median gap after | Missing before | Missing after |
| --- | ---: | ---: | ---: | ---: | ---: |
| Smear 720p | 6 | 66.5 ms | 38.8 ms | 4 | 0 |
| Smear 1080p | 6 | 109.9 ms | 40.6 ms | 9 | 0 |
| FFmpeg 1080p | 4 | 56.5 ms | 34.0 ms | 3 | 0 |

Smear crossed the cut faster in all 12 pairs. Its first keyframe reply for the next shot followed picture 150 in every control. With early fetch it followed picture 143 or 144 at 720p and pictures 145 through 148 at 1080p. Each early run used two Smear streams and one reader seek.

We counted missing pictures from 126 through 177 across all runs in each group. With Smear, the worst gap in that range fell from 138.7 to 63.5 ms at 720p and from 153.9 to 54.0 ms at 1080p. Three gaps over 60 ms remained at 720p. Every 1080p Smear run still [missed pictures 1 and 2 at startup](startup.md).

FFmpeg also crossed the cut faster in every pair. Its worst nearby gap fell from 129.0 to 54.8 ms. The two decoders ran in separate batches. The pairs compare scheduler versions within each batch.

In a separate software Vulkan check, we compared pictures 143 through 155 at 1280 × 720 with a fresh synchronous render of each picture. All 13 matched byte for byte with each decoder. Both runs used two readers with no synchronous fallback.

The controls used the same release libraries as the prototype study. The new library hashes start with `139bb2c7a2cd` at 720p and `598e78fba9d3` at 1080p. All 32 launches used direct textures with zero full-frame readbacks, uploads or synchronous fallback frames. The times measure editor submissions on the Intel UHD laptop. We did not measure physical display timing or the RTX 3090.

## Reading the original trials

The [trial table](layers.csv) follows launch order. We ran the [isolated Intel UHD setup](intel.md#isolated-display) on the laptop with Smear on the CPU, a private Weston display and virtual audio. The [1080p input](hardware.md#what-we-measured) was scaled from the practice edit. The primary RTX 3090 desktop was not tested. Times measure editor submissions. A physical display can show a different cadence.

* `s` and `d` use the release editor with one or two asset IDs. `ts` and `td` repeat that comparison with extra timestamps. `h` and `m` use the raised preview limit with the current and experimental assignment rules respectively. We alternated pair order within each batch. Each launch used a fresh player and ran for nine seconds after the first submission.
* `cut_ms` spans the last picture before 151 and the first one at or after it. `worst_ms` and `over60` cover intervals between first submissions of distinct pictures from 126 through 177. `missed` counts absent positions in that range. We checked the first eight seconds with [the pacing scorer](frame_pacing.py) and verified the adapter, program size, direct texture path and zero synchronous fallbacks. Seeks and stream starts cover the full log.
* `preceding_picture` is the last submission logged before the first Smear reply for PTS 531456. `first_reply_ms` times that reply alone, excluding subsequent decode up to 1047. `key_replies` counts all replies for that PTS. Each row records the player log's SHA-256.
* Only the traced runs record demand and assignment. `demand_at` and `plan_at` give the first timeline positions whose request and reader plan contain 1047. `excluded_plans` counts requests that lost it. Additional times are milliseconds relative to submission of picture 150. The columns track the return of 413, 1951 and 1047, the plan for 151, the start of the 1047 decode and the first complete input set from 151 onward. A returned frame can be stale. `rebalances` counts reader closes for thread redistribution. Extra logging can perturb timings, so these rows do not enter the release comparisons.

The traced and experimental builds used `8c3f00b1`. We reused the earlier paced release builds for the controls. The earlier bridge differs only in a unit test. The release library hashes start with `974214bca64a` for the normal preview, `bfe2ab778f2b` for the trace, `2d5c337e3e0a` for the raised limit and `d800a0067c54` for the experimental assignment. The player, media helpers and Smear binary stayed identical.
