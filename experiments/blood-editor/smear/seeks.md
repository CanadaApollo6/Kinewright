# Why Blood sought during continuous playback

This trace describes `3566c9a3`. See [playback after the scheduler fix](steady.md) for the new results.

**Kinewright kept giving the next frame to the reader that just fell behind.** This happened with both Smear and FFmpeg. Each reader then sought to a keyframe and decoded forward to a picture the other reader could have supplied in sequence.

The [20 earlier release runs](release.csv) split into two groups on the same Helen Hill edit. Nine Smear runs recorded 793–828 seeks and nine FFmpeg runs recorded 877–936. Each decoder also completed one run with three seeks.

## How the readers start alternating

There is one jump in the video source. At timeline frame 151, the picture changes from source frame 413 to 1047. At the next clip boundary, frame 671, the source continues from 1566 to 1567.

[Preview looks ahead 15 frames](../../../crates/kinewright-media/src/render.rs#L54). When it sees the jump, the [scheduler splits the work](https://github.com/CanadaApollo6/Kinewright/blob/3566c9a39ce87f9100df6c5249d8816c7d166238/crates/kinewright-media/src/sched.rs#L626) into two ranges. In the traced Smear run, reader 0 finished frame 413, then closed its decoder to share its 16 threads. [Closing clears the cursor](https://github.com/CanadaApollo6/Kinewright/blob/3566c9a39ce87f9100df6c5249d8816c7d166238/crates/kinewright-media/src/sched.rs#L1699).

Reader 1 fetched frame 1047. On the next update, Kinewright assigned it the outgoing range because it was the only reader with a cursor. That entire range was cached. Reader 0 reopened to fetch 1048, leaving both readers on the incoming shot.

Once the cut passes, [reader selection](https://github.com/CanadaApollo6/Kinewright/blob/3566c9a39ce87f9100df6c5249d8816c7d166238/crates/kinewright-media/src/sched.rs#L1041) favors the cursor nearest the start of the range. Only afterward does [work selection](https://github.com/CanadaApollo6/Kinewright/blob/3566c9a39ce87f9100df6c5249d8816c7d166238/crates/kinewright-media/src/sched.rs#L1837) skip cached pictures. These three consecutive assignments show the result. Each cursor is the next frame that reader can decode without a seek.

| First frame in range | First missing | Reader 0 cursor | Reader 1 cursor | Reader chosen |
| ---: | ---: | ---: | ---: | ---: |
| 1047 | 1061 | 1061 | 1048 | 1 |
| 1049 | 1063 | 1061 | 1063 | 0 |
| 1051 | 1065 | 1065 | 1063 | 1 |

[Forward playback](../../../crates/kinewright-media/src/render.rs#L644) uses [exact continuation](../../../crates/kinewright-media/src/decode.rs#L3033). Even a one-frame mismatch triggers a seek. Each batch puts the chosen reader ahead, so the other reader wins the next assignment. Both stay active.

## Why a run can finish with three seeks

The order of two events at the cut matters. A temporary test drove the scheduler with source frames 397 through 412 already cached. It requested frame 399 with lookahead through 413 and 1047, then advanced two frames per update for 26 updates.

* If reader 0 delivers 413 before reader 1 requests threads, both readers end up on the incoming shot. The test recorded 19 jumps between nonconsecutive frames on open decoders.
* If reader 1 requests threads first, [reader 0 closes before decoding 413](https://github.com/CanadaApollo6/Kinewright/blob/3566c9a39ce87f9100df6c5249d8816c7d166238/crates/kinewright-media/src/sched.rs#L1753). It reopens on the outgoing shot and stays behind at 414. Reader 1 continues alone. The same test recorded zero jumps.

The archived three-seek Smear run opened its two eight-thread streams on different shots, then opened a 16-thread stream about five seconds later. That fits the [idle timeout](https://github.com/CanadaApollo6/Kinewright/blob/3566c9a39ce87f9100df6c5249d8816c7d166238/crates/kinewright-media/src/sched.rs#L26). The archived logs lack reader assignments, so they cannot establish the exact event order in either three-seek run.

## What changed in the experiments

Both decoders sought once with the proposed scheduler, at source frame 1047. Every seek after Play in all eight traces came from lookahead. On the current scheduler, all but two seeks per full run had an alternative at assignment time. The other reader was ready for the exact frame in 788 of 790 cases with Smear and 891 of 893 with FFmpeg.

| Decoder | Current, short | Distance change, short | Current, full | Proposal, full |
| --- | ---: | ---: | ---: | ---: |
| Smear | 91 | 3 | 790 | 1 |
| FFmpeg | 93 | 3 | 893 | 1 |

During the 65.68-second playback window, Smear submitted 882 distinct pictures with the current scheduler and 992 with the proposal. FFmpeg submitted 973 and 996. Both still fell short of 25 fps. The earlier FFmpeg runs with optimized graphics ranged from 974 to 1,026 pictures.

The short control changed just the distance calculation. For ranges with lookahead, it ranked readers by distance to the first uncached frame, checking required frames first. It kept the original rule for fully cached ranges. Both runs still sought twice as the cut approached and once when the remaining reader reopened with 16 threads.

The full experiment applied all five commits in `31b6056f..9295e366` from the local branch `t3/scheduler-seek-reader-assignment` to Blood revision `3566c9a3`. The proposal reserves readers for work they can continue and avoids closing a sequential decoder just to give it more threads. Both event orders produced zero jumps with the proposal. The scheduler test simulated successful decodes without advancing the clock.

## Measurement limits

We used the [release playback setup](playback.md#run-it) on a private X display with software Vulkan. Each row in [the trace summary](seeks.csv) counts all requests after Play in one launch. Short captures ran for 13 seconds and full captures for 67. The picture counts cover the first 11 seconds after Play for short runs and 65.68 seconds for full runs. The Blood player, Smear worker, media helper, and supervisor binaries stayed identical. The Rust library logged each plan, reader cursor, dispatch, close, and decoder seek count before and after each call.

[Play resets the counters](../../../crates/kinewright-media/src/engine.rs#L3687). The `new_decoder` column counts seeks without a previous cursor. The `other_reader_ready` column counts seeks by open decoders when another unassigned reader could continue at the first missing frame at assignment time. The opening still accounts for one extra keyframe request before Play. The final park at frame 1641 used the cache. All full runs requested the same 1,641 remaining source frames once each. Logging can change thread order, and one run per configuration cannot establish a frame rate improvement.

The standard log gives total seeks. The added tracing, the distance-only edit, and the event replay are local diagnostics outside this branch.

To compare the totals, use a scratch checkout of `3566c9a3`. Copy `captioned.kinewright` and `source.mp4` into its `target/title-shots/moving/` directory. In the project copy, set the media path to the absolute path of the copied `source.mp4`. The recorder can only read media inside that checkout. Run the commands below on that revision. Then apply `git diff 31b6056f 9295e366 | git apply` in the same scratch checkout and repeat both commands. The comparison requires the local proposal branch. Both builds use the release launcher from `3566c9a3`.

```sh
KINEWRIGHT_DECODER=smear ./experiments/blood-editor/run --release --build-only
python3 experiments/blood-editor/smear/playback.py --release --full --pairs 1 --gap-at 222
```

## What belongs in Smear

Keep testing against [the documented Smear revision](README.md#reproduce) and send reusable decoder changes [upstream](https://github.com/alecharmon/smear/blob/main/CONTRIBUTING.md#send-a-pull-request). The [build](build#L55) uses Smear’s libraries read-only and substitutes our streaming entry point. The [window timing experiments](present.md) reproduced the four-frame rhythm with one reader seek per run. A long-lived fork would add maintenance without addressing the window draw.

The alternating seeks came from Kinewright’s choice of reader. Fixing that choice works with the existing Smear API. [Our adapter](stream.blood#L36) starts a new H.264 decoder and worker team per seek. Smear's [Crew.stop](https://github.com/alecharmon/smear/blob/0f0729894727d9a28d2c81bdee081d8c59e1f8c5/libs/h264/decoder.blood#L147) closes the queue. [Video.close](https://github.com/alecharmon/smear/blob/0f0729894727d9a28d2c81bdee081d8c59e1f8c5/libs/h264/decoder.blood#L182) releases buffered pictures without waiting for outstanding work. Keep the stop and join sequence until there is a safe way to drain a decoder.

Before proposing a reset API upstream, measure unavoidable jumps on a cut with frequent source changes. Separate worker startup from [our linear keyframe lookup](stream.blood#L57) and the cost of sending pictures before the requested timestamp. Check timestamps and pixels against FFmpeg after each jump.
