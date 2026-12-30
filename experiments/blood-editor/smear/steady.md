# Blood playback after the scheduler fix

**Each decoder sought once on the full edit.** The [previous release](release.csv) recorded a median of 807 reader seeks with Smear and 899 with FFmpeg over the five runs per decoder after the graphics change. With two rendering threads in both builds, Smear went from 13.60 to 15.15 new pictures/s. FFmpeg stayed near 15. These are historical medians against single new runs, so the size of the speedup is uncertain.

**Four lavapipe threads brought both decoders close to the 25 fps timeline.** [Full runs](steady.csv) used the same 65.68-second [Helen Hill project](playback.md#timeline-results). We repeated the four-thread pair in reverse order. Each cell lists the runs in launch order.

| Rendering threads | Smear pictures/s | FFmpeg pictures/s | Smear p95 gap | FFmpeg p95 gap |
| ---: | ---: | ---: | ---: | ---: |
| 2 | 15.15 | 15.00 | 110.5 ms | 109.6 ms |
| 4 | 24.88, 24.76 | 24.92, 24.85 | 58.8, 58.9 ms | 58.1, 59.1 ms |
| 6 | 17.07 | 20.28 | 132.3 ms | 111.7 ms |

Going from four to six rendering threads used more CPU and delivered fewer pictures. The quota group averaged 2.92–3.00 cores at four threads in the first sweep and 4.93–5.06 at six. Throttling affected two of 707 periods for FFmpeg and none for Smear at six. These counters leave the cause of the slowdown at six threads open.

Across the four-thread trials the window missed 35 pictures. Nine fell in the first second and 18 in the 100 frames of the [guest graphic](release.md), frames 222–321. Together those intervals span just 124 of the 1,641 new pictures.

Spacing varied even on the first four-thread Smear run, which submitted 1,634 of 1,641 new pictures. From frame 25 onward, 65 gaps exceeded 60 ms and 80 were shorter than 20 ms. The only miss after startup in that run was frame 787, between submissions 76 ms apart in a continuous shot. The release trace cannot identify the cause of an individual miss.

## Guest title control

We ran [four more pairs](guest.csv) with Smear and four lavapipe threads. In a scratch copy, we set `enabled` to false on clip 13, the 100-frame Helen Hill composite on the Guest track. The video, captions, audio and project duration stayed the same. Each launch recorded 15 seconds. We measured the first 14 seconds, alternating which version played first in each pair.

| Guest graphic | Misses during frames 222–321, by pair | Total misses in the preceding 100 frames |
| --- | --- | ---: |
| Enabled | 19, 42, 2, 1 | 2 |
| Disabled | 0, 0, 0, 0 | 2 |

The 95th percentile of gaps ending during the graphic rose in every pair. The size of the change varied widely. These are separate short trials. They point to the composite as a source of missed frames on this renderer, but they cannot separate the moving bar from the name animation or show how often the worst stalls recur. Time those two layers separately next.

## How the scheduler keeps a decoder ready

At the [first cut](seeks.md), two readers used to take turns jumping back to a keyframe. The [scheduler](../../../crates/kinewright-media/src/sched.rs#L1172) now keeps work with the reader that retained the decoded pictures. For playback it also looks past cached pictures to the first one missing from each range. A reader already decoding that picture has priority, followed by one ready to read it next. This leaves a spare reader free to prepare the next shot.

A stop request rules out a decode in progress until it stops. An idle reader can take new work even if its old stop flag is still set. A reader that got fewer threads than it asked for can claim more when another reader gives them up. A change in the number of active ranges can still cause an extra reopen if a reader is partway through its lookahead when the scheduler rebalances threads.

## Why preview misses frames

At 25 fps a new picture is due every 40 ms. In four short Smear runs with the complete editor and two lavapipe threads, preparing a preview took **48.3–49.5 ms** on average. Rendering accounted for 41.5–44.3 ms, including waits on the shared graphics queue. The [scheduling call](../../../crates/kinewright-media/src/preview.rs#L2046) also [polls the shared graphics device](../../../crates/kinewright-media/src/compositor.rs#L3185). It averaged 5.0–6.7 ms with the full editor and 0.56–0.58 ms with rectangle draws skipped. That time includes more than waiting for a decoder.

Of 606 targeted pictures in the four complete runs, 329 had a window paint finish between the start of preview work and the point when layers were ready. The scheduling call averaged 9.74–11.57 ms for those pictures and 0.12–0.15 ms for the others. All 217 calls that took at least 5 ms fell in the first group. The markers bracket more than the scheduling call itself. They point to contention on the shared device but cannot locate a specific wait.

The [preview loop](../../../crates/kinewright-media/src/preview.rs#L2447) handles one picture at a time. When the [moving average](../../../crates/kinewright-media/src/preview.rs#L2685) exceeds 40 ms, it [aims two frames ahead](../../../crates/kinewright-media/src/preview.rs#L2488). It holds the picture until its target time, publishes it and then chooses again. If the clock has already passed the target, preview drops the picture.

Of 1,096 timeline positions, 596 reached the window. The two-frame target skipped 475 positions. The clock had already caught up with or passed another 15. Eight pictures finished late and two were published without a new window submission.

Forcing a one-frame target at the same thread count left 60 and 66 pictures late. The 95th percentile of the gap between new pictures rose from 116–123 ms to 193–197 ms in the paired runs. A shorter lead can help when rendering is faster. In a single six-thread trial it reached 24.36 pictures/s.

At four threads the three complete short diagnostic runs averaged 24.4–25.3 ms per preview. Timing still varied at startup and during the animated title. In launch 21 the opening render took 60 ms and preview aimed at frame 3 next. Over the first 274 frames, the two-frame lead skipped 15 positions and clock advance skipped one. Launch 18 hit every target through frame 274. In the two four-thread runs that forced a one-frame target, the clock skipped one and two positions. That setting helps some workloads and makes others worse.

## What the editor draws

The [Blood painter](../painter.rs#L245) draws panel and timeline rectangles, the program image and text on the device that composites the video. A temporary release build skipped one kind of draw at a time. The window still showed the program with its titles and captions.

| Window draws | Distinct pictures/s | Mean preview time | Mean window time |
| --- | ---: | ---: | ---: |
| All | 13.45, 13.91 | 49.5, 48.3 ms | 25.5, 25.9 ms |
| Skip rectangles | 22.55, 22.55 | 32.0, 31.7 ms | 6.9, 6.7 ms |
| Skip text | 12.73, 13.45 | 49.4, 48.0 ms | 25.7, 24.8 ms |

These six runs used two lavapipe threads, in table order and then reverse order. Window time covers acquisition of the surface through presentation and polling. It overlaps preview work. The compositor also [waits for a validity flag](../../../crates/kinewright-media/src/compositor.rs#L2055) on the shared queue. Adding the two columns would double-count time.

The rectangle draws are the strongest lead on this software renderer. The next test should reuse unchanged panels across [clock updates](../dock/lib.blood#L140), check that their pixels match and measure gaps with every control visible. These runs cannot isolate an individual panel or shader instruction.

## How to read the traces

[Short diagnostic runs](cadence.csv) used two temporary builds of the initial scheduler patch, before the changes for partial thread grants, idle stop flags and cached frames at the end of a range. Both logged target selection, preview completion, publication and window submission. The second could skip rectangles and glyphs separately. Every run used Smear and recorded one reader seek. The final build omits those probes and draws the entire window.

* Picture rates and gaps cover the first 11 seconds after Play. The position counts cover frames 1–274, excluding the opening still. A picture submitted just outside the time window can still count toward the latter. The four complete two-thread trials are launches 1, 11, 12 and 17. Forcing a one-frame target changed the target selection only. The wait limit kept its original calculation.
* For each target, skipped positions through the observed clock count as `skip_clock`. A skipped position one frame beyond the clock counts as `skip_lead2`. Changing the target can change subsequent clock readings.
* Preview time includes scheduling, acquiring a display slot and rendering. The wait for the picture’s target time is separate. Window time covers paints that finished between the first and last new submission markers. It includes repeat draws and omits the paint immediately before the first marker. The probe ends before the texture view drops.

## Repeating the full run

Follow the [release build instructions](playback.md#run-it), including the Clang warning, then run from the repo root.

```sh
KINEWRIGHT_LAVAPIPE_THREADS=4 python3 experiments/blood-editor/smear/playback.py --release --full --pairs 1 --gap-at 222
```

Change the value to 2 or 6 for the other settings. The capture script still defaults to two. This controls Mesa’s software rasterizer. Each decoder gets its threads from Kinewright separately.

The measurements used the release library built from `e926c8fb`, with the same Blood executable, Smear worker, media helper and supervisor as the [earlier release](release.md). We checked each binary by SHA-256. The CSV records the library hash prefix. The 1,240 × 820 editor ran on a private Xvfb display with a virtual audio sink, a 960 × 640 program picture and an eight-CPU quota on an i7-13620H. The `cpu_cores` column gives CPU time divided by elapsed time for the quota group during each launch, including startup and shutdown. The `throttled` and `periods` columns count throttled and total quota periods for that group.

We counted [distinct timeline frames submitted to the window](playback.py#L65) in the 65.68 seconds after Play, excluding the opening still. The p95 gap is the 95th percentile of intervals between new submissions. The first two missing-frame columns split the timeline at frame 25. The `missing_222_321` column counts the subset during frames 222–321. Lag measures the difference between the clock and the submitted frame. Play resets the reader seek counter. The trace reports its final value at shutdown. Every trace reached frame 1641, with zero synchronous fallback frames and zero full-frame readbacks or uploads at the program handoff. We did not measure hardware Vulkan, physical display timing or isolated decoder speed.
