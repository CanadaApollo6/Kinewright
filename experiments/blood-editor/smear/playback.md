# Smear in the Blood editor

## Run it

Use the [Blood editor build](../README.md#first-build) and the [Smear checkout](README.md#reproduce). Run from the Kinewright root. Keep the standalone project and its media inside the checkout for the private display.

```sh
KINEWRIGHT_DECODER=smear ./experiments/blood-editor/run --build-only
python3 experiments/blood-editor/smear/check_stream.py path/to/source.mp4
python3 experiments/blood-editor/smear/playback.py path/to/project.kinewright
python3 experiments/blood-editor/smear/playback.py --full --pairs 3 path/to/project.kinewright
```

Omit the paths for the local practice project. The source check compares every YUV frame to system FFmpeg, then seeks to the last, middle and first keyframes on the same worker. It checks dimensions, time base and presentation timestamp against the MP4 packets. The playback command writes a CSV with paths to all the editor traces under `target/blood-editor/playback.*`. To collect a longer trace, use `KINEWRIGHT_DECODER=smear ./experiments/blood-editor/record --measure 67 path/to/project.kinewright`.

For the full release build, select the same profile at each step. Smear itself always builds in release mode.

```sh
KINEWRIGHT_DECODER=smear ./experiments/blood-editor/run --release --build-only
python3 experiments/blood-editor/smear/check_stream.py --release
python3 experiments/blood-editor/smear/playback.py --release --full --gap-at 222
```

`--gap-at` measures the time from the last distinct frame submitted before the target to the first at or after it. Choose a frame inside the timed window. The initial still and warm-up launches do not count. Frame 222 starts the name graphic in the Helen Hill cut.

See the [Clang warning](../README.md#release-build) before building. To check the timing rules without launching Blood, run `python3 -B -m unittest discover -s experiments/blood-editor/smear -p test_playback.py`.

## What changes

The Blood editor enables the private Cargo feature `blood-smear`. Setting `KINEWRIGHT_DECODER=smear` selects the [Smear worker](stream.blood) for standalone H.264 preview readers. FFmpeg still reads packets for timing and seeking, handles other codecs, and converts the decoded picture. Kinewright still mixes the audio, plans the timeline, composites titles and captions and submits the SDR texture to Blood.

The [reader](../../../crates/kinewright-media/src/decode/smear.rs) starts a worker lazily and reuses it across seeks. Each seek identifies a keyframe by its file offset. Sequential requests advance one picture. Raw YUV crosses a local socket, so the decoder handoff copies data. Only the handoff from the composited SDR texture to Blood is zero-copy.

Use trusted, unfragmented MP4s with one H.264 video track, even dimensions, 8-bit planar 4:2:0, no B-frames, a 1/N stream time base and a zero start. The worker requires a single edit segment and one picture per packet in decode order. Unsupported H.264 inputs or mismatched frame headers fail playback. Use the default FFmpeg path for other H.264 material. The comparison requires Smear activity, an SDR display slot, no full-frame display copies and a monotonic clock through playback. The benchmark rejects synchronous FFmpeg fallback. For the default 12-second window, use a cut longer than 14 seconds. With `--full`, leave several seconds of headroom beyond the five-second warm-up launch.

The harness checks for a decoded Smear frame during the timed window on the practice cut. For a custom project it checks for a Smear response anywhere in the trace. Only keyframe responses carry that log line. The full-cut validator allows the clock to move from the duration to the final frame only across the logged final seek, with both submissions outside the timed window. The picture must stay put or advance. If the validator rejects a run, inspect the player log.

## Timeline results

[Guest compositing and panel reuse](panels.md) compares release builds on the full edit and isolates the effect of each change during the Helen Hill title.

[Playback after the scheduler fix](steady.md) compares both decoders at two, four and six software rendering threads. Set `KINEWRIGHT_LAVAPIPE_THREADS` to change the thread count for the private display. It defaults to two.

See [release playback before and after the graphics optimization](release.md) for the 20-run comparison. The measurements below used development builds of the editor.

**FFmpeg delivered more pictures in five of six pairs.** Across six full runs per decoder, the median was 12.21 unique frames per second with FFmpeg and 11.65 with Smear. Both fell short of the 25 fps timeline on software Vulkan. FFmpeg stays the default.

The local Helen Hill edit has 1,642 frames, six tracks and 29 clips. Its three picture clips use the [same 960 × 640 source](README.md#what-we-measured). The project SHA-256 was `beb3ea94d6399f2900fc8edf8288d584b95178aa87d9667cc91831f278b2d053`.

| Full cut, six pairs | Smear | FFmpeg |
| --- | ---: | ---: |
| New pictures per second, median | 11.65 | 12.21 |
| Range across runs | 11.46–13.02 | 12.10–12.32 |
| Median of each run’s 95th percentile gap | 131 ms | 126 ms |
| Median of each run’s longest gap | 929 ms | 925 ms |

For the [full runs](full.csv), each launch played for 67 seconds. All twelve crossed cuts at 151 and 671 and submitted frame 1641. We counted the first submission of each new timeline position after frame zero during the 65.68 seconds from Play. The final picture arrived 140–277 ms after this window, so the CSV’s last measured frame is earlier.

The first three pairs ran Smear first, FFmpeg first, then Smear first. We then added reader counters at shutdown and ran another three pairs, starting with FFmpeg twice and Smear once. Each of the six launches with counters recorded zero synchronous fallback frames. The first three pairs and the short series predate the counters. Those logs confirm Smear responded during playback but cannot rule out occasional synchronous FFmpeg fallback.

The fastest Smear run submitted 855 new pictures (13.02 fps). The reader sought twice, compared with 706 and 700 seeks in the other two runs with counters. Those ran at 11.71 and 11.50 fps. FFmpeg recorded 748–754 seeks across those three pairs. The scheduler assigned the three Smear workers 16, 8 and 16 threads on the fastest run. It assigned 16, 8 and 8 on the other five. We would need to control both thread assignments and seeking to isolate decoder speed.

In the [short runs](playback.csv), the two medians differed by one picture in 12 seconds. The range of results was larger than this difference.

| First 12 seconds, five pairs | Smear | FFmpeg |
| --- | ---: | ---: |
| New pictures per second, median | 10.50 | 10.58 |
| Range across runs | 10.33–10.92 | 10.17–11.25 |
| First new picture after Play, median | 332 ms | 331 ms |
| Median of each run’s 95th percentile gap | 146 ms | 137 ms |
| Median of each run’s longest gap | 919 ms | 946 ms |

### Where playback paused

Every measured run’s longest gap spanned frame 222, where the “Helen Hill” composite starts. An initial FFmpeg pilot hit a 1,019 ms gap here. We changed the harness to report long gaps and restarted the comparison with both decoders.

We removed only clip 13, the instance of composite 2 on track 2, in a temporary copy. In one 12-second control per decoder, the gap across frame 222 fell to 96 ms with Smear and 113 ms with FFmpeg. The worst gap moved to the title at frame 137, about 620 ms on each.

[Tracing the intact composite](stall.md) identified the largest cost. The development build spent hundreds of milliseconds converting the title and solid to working color on the CPU. The player dropped two late frames in succession and skipped the name’s entrance.

### Scope of the comparison

Each launch opened the Blood window on a private Xvfb display with a virtual PipeWire sink. The short series began with a three-second warm-up per decoder, then five pairs alternating order. Timing excludes project load, screen recording and the initial still. Gaps are intervals between first submissions of successive distinct frames. Submission to the shared queue does not measure physical scanout.

Every measured run used the SDR display pool with zero full-frame readbacks or uploads at the monitor. In a separate 16-second Smear recording we submitted 180 frames across three slots. Forcing the upload path registered five readbacks and three uploads. At seven seek positions the visible program area matched FFmpeg pixel for pixel.

The worker matched FFmpeg on all 3,100 source frames and after backward seeks. After timing, we changed the worker to reject partial requests. We repeated the source check on the rebuilt worker. In two separate runs a temporary wrapper added one to the first response’s timestamp or width. The player rejected both responses before submitting a picture.

The `trace_smear_` columns count worker starts and keyframe responses across the entire launch, including the initial still. Sequential frames are excluded. Each measured Smear run started three workers. Four short runs had 88–89 keyframe responses and the third had three. That third run also used 16, 8 and 16 threads, yet ran at only 10.42 fps. The first three full runs had 703–720 responses. The `trace_reader_seeks` column reports the player’s counter at shutdown. Blank cells mean the counter was unavailable.

This experiment keeps FFmpeg’s threaded decoder context open for stream properties and flushes it on seeks. Smear also runs its own workers with up to 16 threads per reader. Seeking restarts their decoding tasks, which can discard work on upcoming frames. The numbers include that overhead, the socket transfer and the rest of the player.

The player used Blood 0.0.26 in development mode and unoptimized Rust 1.99.0. Smear used release mode with default LTO and the [same compiler warning](README.md#what-we-measured) as the source benchmark. This i7-13620H had an eight-CPU quota. Mesa lavapipe used two rendering threads. Rendering, decoding, audio and the UI shared the CPU. Hardware Vulkan performance remains unmeasured.
