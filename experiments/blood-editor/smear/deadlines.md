# Smoother playback at 25 fps in Blood

**Frame deadlines did most of the work.** At 25 fps the interval between pictures should be 40 ms. On the Helen Hill cut, the typical run’s mean absolute error fell from 9.49 ms to 4.04 ms with both changes. The 95th-percentile gap shrank in all five pairs of 14-second runs.

Deadlines alone gave the most regular spacing. Adding the panel cache moved the median submission about 5 ms earlier, with a little more variation between pictures. The cache alone made pacing worse. The two changes together still put the median picture about 4 ms later than the baseline.

## First 14 seconds with Smear

Values are medians across runs, with the lowest and highest in parentheses. Each trial starts a fresh process. The baseline is `b329e064`. Each run has 349 possible new positions.

| Build | Mean error, ms | p95 gap, ms | Gaps over 60 ms | Gaps under 25 ms | Median offset, ms | New pictures |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 9.49 (8.68 to 10.38) | 57.9 (56.0 to 59.6) | 10 (6 to 16) | 39 (24 to 40) | 29.5 (19.9 to 29.8) | 348 (345 to 348) |
| Cache only | 10.41 (9.97 to 10.97) | 61.1 (59.9 to 62.1) | 20 (16 to 21) | 43 (37 to 48) | 25.6 (16.1 to 28.8) | 349 (345 to 349) |
| Deadlines only | 3.38 (2.88 to 3.86) | 47.1 (46.1 to 48.5) | 0 (0 to 1) | 3 (1 to 5) | 38.9 (37.5 to 43.7) | 348 (347 to 349) |
| Both | 4.04 (3.81 to 5.15) | 49.5 (48.0 to 52.2) | 2 (1 to 6) | 5 (2 to 13) | 33.7 (33.0 to 34.3) | 347 (346 to 349) |

There was no throughput gain. The baseline submitted 1,737 of 1,745 possible new positions across the five starts. Both changes together gave 1,736. All nine misses with both changes occurred in the first four frames. The median time from Play to the first new picture rose from 107 to 135 ms. Both builds showed all 500 guest title pictures. The cache-only run `r16` missed two.

From frame 25, audio was ahead at 67 of 1,624 submissions on the baseline, 124 of 1,621 with deadlines alone and 78 of 1,625 with both changes. The largest difference with both was one frame.

## Full 65.68-second cut

We ran the baseline first in the first pair and last in the second. After the short trials and first pair, we replaced the painter's fixed-size slice iterators with array slices to satisfy Clippy. The second pair uses that final release library. These two pairs check behavior over the entire project. The five short trials per build give the better estimate of repeatability.

| Run | Build | New pictures | Mean error, ms | p95 gap, ms | Gaps over 60 ms | Gaps under 25 ms | Median offset, ms | Behind audio |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| cutA | baseline | 1,639 | 10.12 | 58.6 | 64 | 195 | 39.1 | 68 |
| cutB | both | 1,641 | 3.53 | 47.9 | 4 | 14 | 33.6 | 47 |
| cutC | both | 1,639 | 3.70 | 48.5 | 10 | 22 | 33.7 | 69 |
| cutD | baseline | 1,641 | 9.89 | 58.2 | 63 | 189 | 29.3 | 80 |

Across both runs per build, gaps over 60 ms fell from 127 to 14. Each build submitted 3,280 out of 3,282 possible new pictures. In `cutA`, positions 1 and 1,641 fell outside the count. In `cutC`, playback missed 1 and 471. A 77.8 ms gap preceded picture 467. The next four submissions were one position behind audio. The picture number then jumped from 470 to 472 in 39.7 ms. The log shows the jump but cannot identify which stage delayed the picture.

The offset stayed stable over the cut. Comparing the first and last 100 submissions from frame 25, the median went from 33.2 to 33.5 ms in `cutB` and 34.6 to 34.1 ms in `cutC`. “Behind audio” counts submissions from frame 25 where audio led by at least one frame. It never led by more than one in any of the four runs.

All 24 launches recorded one reader seek, zero synchronous fallback frames and zero full-frame readbacks or uploads between the compositor and Blood. The measurements cover submissions in a private window. Hardware GPU timing and physical display latency remain untested.

## Picture checks

We replayed 87 recorded Blood scenes with and without caching in both RGBA and BGRA. A changing solid color stood in for the program texture. In each format, the cache reached into the timeline on 83 draws at 1×. We also replayed seven scenes per format at 1.25× and 1.5× and with texture copies disabled and then enabled again. All 230 pairs matched byte for byte.

We stepped both releases through frames 219 to 324, including the entire guest title. The program and window matched on all 106 steps and after four changes to mute and loop. These comparisons cover paused pictures. The timing trials used uninterrupted playback.

We also ran `./record --release --verify` with the default FFmpeg decoder. It submitted 403 distinct positions across three display slots with zero full-frame readbacks or uploads. Forcing the upload path registered five of each.

## What changed

The [presentation clock](../bridge.rs#L30) uses the project frame rate. Each deadline advances from the previous one. An early audio tick can pull the deadline forward to keep the wait within budget. Polling the same frame again cannot postpone it. A late poll proceeds immediately.

On software Vulkan, the window reserves 16 ms for drawing and can wait up to 24 ms to pick up the next picture. These are scheduling targets. The [window loop](../dock/lib.blood#L125) still requests a 5 ms input timeout during playback. It keeps the current picture without acquiring a new lease while waiting. The deadline applies only to a single step from a current direct picture. A jump, the last frame or an audio restart bypasses the wait. Starting playback resets the schedule. The media clock still decides which picture is due.

The [panel cache](../painter.rs#L128) already held the first group of rectangles. It now learns how many more stay identical between draws. Moving a rectangle ahead of earlier text or video could hide it, so [the painter checks their clips](../painter.rs#L72) against the padded bounds of the next group. Shadows, missing bounds or a possible overlap keep the original order. A clip or viewport change invalidates the cached pixels. The playhead still moves on top of the timeline. The change uses the same single background texture.

## How to reproduce

Use the [release setup](../README.md) and the same standalone Helen Hill cut as the [panel experiment](panels.md). The 960 × 640 project has 29 clips on six tracks and 1,642 positions. Its SHA-256 is `beb3ea94d6399f2900fc8edf8288d584b95178aa87d9667cc91831f278b2d053`.

```sh
cd experiments/blood-editor
KINEWRIGHT_DECODER=smear ./run --release --build-only
KINEWRIGHT_DECODER=smear KINEWRIGHT_LAVAPIPE_THREADS=2 ./record --release --measure 16
KINEWRIGHT_DECODER=smear KINEWRIGHT_LAVAPIPE_THREADS=2 ./record --release --measure 67
```

We ran on a shared i7-13620H with a private 1,240 × 820 Xvfb display, virtual audio and two llvmpipe threads (LLVM 23.1.4). All builds shared the same Blood executable, Smear worker and media helpers. To isolate the changes, build the bridge library with each combination of `bridge.rs` (deadlines) and `painter.rs` (cache) from `b329e064` and `b372cfaf`. Clean the `blood-editor` release package between variants. We discarded an initial pilot after Cargo reused a library from another build. We checked the library hash in every measured launch. The [run table](deadlines.csv) lists the order and 12-digit SHA-256 prefixes. Each block of four short trials includes every build once.

Use the [playback checks](playback.py) and keep the first submission for each positive position inside the first 14 or 65.68 seconds after Play. Frame zero is already on screen. The picture count includes startup. Gap statistics start with pairs whose first frame is at least 25 and include jumps over missing frames. Mean error averages the absolute difference between each interval and 40 ms. The 95th percentile uses nearest rank.

Lag counts audio frames ahead of the submitted picture. Offset measures elapsed time since Play minus the frame number times 40 ms. It includes audio startup. Neither measurement captures physical scanout. These results apply to this project and software renderer.
