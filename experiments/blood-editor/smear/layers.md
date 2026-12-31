# The two-layer cut in Blood

**The main shot loses its head start when the inset reads the same asset.** The outgoing shot and inset occupy both readers. The scheduler sees the next shot seven pictures early, then drops it from every plan until the cut. In the slowest traced example the main reader went back to the same keyframe twice. The inset was ready well before the cut.

## Where the next shot disappears

The [two-layer project](hardware.md#two-simultaneous-video-layers) cuts at picture 151, 6.04 seconds into a 25 fps timeline. The main video jumps from source frame 413 to 1047. The inset advances from 1950 to 1951. Both use one H.264 file.

In all three traces with one asset ID and the normal 1280 × 720 preview, the [15-picture horizon](../../../crates/kinewright-media/src/preview.rs#L1731) reached the cut at picture 136. The [per-source window](../../../crates/kinewright-media/src/render.rs#L870) held 16 source frames. Two went to the current picture, leaving seven pairs for future pictures. Frame 1047 entered the request at picture 144.

| At picture 144 | Needed now | Requested ahead | Assigned ahead |
| --- | ---: | ---: | ---: |
| Main shot | 407 | 408–413 | 408–413 |
| Incoming shot | | 1047 | None |
| Inset | 1944 | 1945–1951 | 1945–1951 |

[The planner](../../../crates/kinewright-media/src/sched.rs#L700) puts required ranges first. To stay within [two readers per source](../../../crates/kinewright-media/src/sched.rs#L29), it attaches the third range to the second. That reader must move forward from 1944, so the planner discards 1047. The same thing happens at pictures 145 through 150. The global reader limit did not force a merge.

## How one seek turned into two

In trial `ts1` the main reader finished 413 about 307 ms before Blood submitted picture 150. The inset delivered 1951 about 272 ms before that submission. That left the main reader free to start the next shot.

| Time from submission of 150 | Event |
| ---: | --- |
| −10.1 ms | The main reader starts 1047 for picture 151. |
| +63.5 ms | The [wait for 151 expires](../../../crates/kinewright-media/src/sched.rs#L2809). Playback next requests picture 153. |
| +64.8 ms | The reader returns 1047. The new plan needs 1049. |
| +112.2 ms | After seeking again, both inputs for 153 are ready. |
| +122.5 ms | Blood submits 153. Pictures 151 and 152 never appeared. |

The decoder could continue at 1048. [Forward playback](../../../crates/kinewright-media/src/render.rs#L644) uses [exact continuation](../../../crates/kinewright-media/src/decode.rs#L3033), so even that one-frame skip sends it back to the keyframe. Both reads logged PTS 531456, the keyframe at source frame 1038 (25 fps, time base 1/12800). In the other two same-asset traces the main reader delivered 1047 about 40 and 50 ms after picture 150 and both submitted 151. A late seek raises the risk of a skip, but does not guarantee one.

The [earlier 15 inset runs](hardware.csv) show the same pattern across both preview sizes and both pacing builds. Seven of nine runs that skipped picture 151 logged the same keyframe twice. All six that showed 151 logged it once. Those logs record keyframe replies, so only the new trace identifies which source frame triggered the second seek.

## Separate asset IDs change the workload

We kept the path, file, timeline and transforms fixed. Giving only the inset [another asset ID](../../../crates/kinewright-media/src/render.rs#L273) gave the main shot its own window and room for a second reader. In all three traces with separate IDs, 1047 entered the request and the plan at picture 138. It returned 444–467 ms before submission of 150.

In five pairs with the normal release build, the first keyframe response for the incoming shot moved from after picture 150 to after 137 or 138. The median gap across the cut fell from 47.0 to 41.7 ms. Neither configuration missed a picture from 126 through 177. Over that range, the median of each run's worst gap rose from 56.6 to 64.6 ms. We counted two gaps over 60 ms with one ID and three with separate IDs. Both configurations had a 68 ms gap between pictures 135 and 136.

With separate IDs, Smear started six or seven streams per run and the readers sought four or five times. With one ID, Smear started two streams and the readers sought once. Only the separate-ID traces showed [thread rebalancing](../../../crates/kinewright-media/src/sched.rs#L1843) closing decoders when the target fell from eight threads to five and again as it recovered. Splitting the asset changes both the cache and thread allocation.

## Reusing the outgoing reader

In a disposable build we changed only how the planner handles two required ranges with one optional range strictly between them. We appended the optional frames to the earlier reader's lookahead, after its outgoing tail, and marked that range merged. The inset reader kept its own range. Both builds used the same asset ID and the [raised 1920-pixel preview limit](hardware.md#what-we-measured).

The experiment shortened the gap across the cut in all six pairs without starting a third decoder. The first keyframe reply followed picture 150 on the current build and pictures 145 to 149 in the experiment. At 25 fps the target interval is 40 ms.

| Six runs each, 1920 × 1080 | Current | Early fetch |
| --- | ---: | ---: |
| Median gap across the cut | 119.2 ms | 40.8 ms |
| Longest gap anywhere from 126 to 177 | 218.2 ms | 56.8 ms |
| Gaps over 60 ms in that range | 6 | 0 |
| Missing pictures in that range | 12 | 0 |
| Smear streams started per run | 2 | 2 |
| Reader seeks per run | 1–2 | 1 |

In trial `m3`, even a 94.5 ms keyframe reply finished before picture 150. The cut took 45.9 ms. The median of each run's worst nearby gap also fell, from 119.2 to 52.2 ms. That checks whether the new assignment just moved the stall earlier.

**I recommend keeping the two-reader limit.** Give the outgoing reader the intervening range once the last frames of the outgoing shot are in the cache. Before shipping, check that evictions and incomplete tails cannot make the reader seek back to finish the old shot. Test other source orderings, reverse playback, shared memory pressure and FFmpeg as well. This experiment covers one forward cut with Smear. We did not change the production scheduler or check pixel parity in the experimental build.

## Reading the trials

The [trial table](layers.csv) follows launch order. We ran the [isolated Intel UHD setup](intel.md#isolated-display) on the laptop with Smear on the CPU, a private Weston display and virtual audio. The [1080p input](hardware.md#what-we-measured) was scaled from the practice edit. The primary RTX 3090 desktop was not tested. Times measure editor submissions. A physical display can show a different cadence.

* `s` and `d` use the release editor with one or two asset IDs. `ts` and `td` repeat that comparison with extra timestamps. `h` and `m` use the raised preview limit with the current and experimental assignment rules respectively. We alternated pair order within each batch. Each launch used a fresh player and ran for nine seconds after the first submission.
* `cut_ms` spans the last picture before 151 and the first one at or after it. `worst_ms` and `over60` cover intervals between first submissions of distinct pictures from 126 through 177. `missed` counts absent positions in that range. We checked the first eight seconds with [the pacing scorer](frame_pacing.py) and verified the adapter, program size, direct texture path and zero synchronous fallbacks. Seeks and stream starts cover the full log.
* `preceding_picture` is the last submission logged before the first Smear reply for PTS 531456. `first_reply_ms` times that reply alone, excluding subsequent decode up to 1047. `key_replies` counts all replies for that PTS. Each row records the player log's SHA-256.
* Only the traced runs record demand and assignment. `demand_at` and `plan_at` give the first timeline positions whose request and reader plan contain 1047. `excluded_plans` counts requests that lost it. Additional times are milliseconds relative to submission of picture 150. The columns track the return of 413, 1951 and 1047, the plan for 151, the start of the 1047 decode and the first complete input set from 151 onward. A returned frame can be stale. `rebalances` counts reader closes for thread redistribution. Extra logging can perturb timings, so these rows do not enter the release comparisons.

The traced and experimental builds used `8c3f00b1`. We reused the earlier paced release builds for the controls. The earlier bridge differs only in a unit test. The release library hashes start with `974214bca64a` for the normal preview, `bfe2ab778f2b` for the trace, `2d5c337e3e0a` for the raised limit and `d800a0067c54` for the experimental assignment. The player, media helpers and Smear binary stayed identical.
