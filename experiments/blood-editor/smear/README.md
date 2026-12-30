# Smear and FFmpeg on the same clip

This experiment measures two Linux command-line jobs. One decodes an entire H.264 MP4 to raw YUV. The other requests six full-size frames. The Blood editor still plays the timeline through Kinewright's FFmpeg backend.

## Reproduce

Install Bubblewrap, Python 3.11+, Clang, FFmpeg with ffprobe, and [Blood 0.0.26](https://github.com/anomalyco/blood/releases/tag/v0.0.26). Set `BLOOD_HOME` to the directory containing the compiler and standard library. Set `SMEAR_SRC` to a checkout of [Smear at 00cf6d6b](https://github.com/alecharmon/smear/tree/00cf6d6bd44d9c11a4b2a7a18e6e2f4f526fbc20).

```sh
./experiments/blood-editor/smear/run --clip path/to/source.mp4 --runs 7
```

Use an even-sized H.264 MP4 with a frame count and 8-bit 4:2:0 video. The default times in seconds are `0,0.04,1.76,10.4,60.6,112.2`. Set `--times` to a comma-separated list of exact frame timestamps in your clip. The tools can pick different frames between timestamps. Use `--no-thumbs` to skip this job.

The script builds Smear's native tools offline in two small Blood workspaces. It prints a fresh directory containing the build log, binaries, timings and checksums. Use `--out` to choose the parent directory. The compiler runs in Bubblewrap. The CPU decoders run locally.

## What we measured

The local practice project uses a 124-second, 960 × 640 H.264 High clip at 25 fps with no B-frames. Its SHA-256 is `99eda108defdcf3d101cacff65993df21d29ccb5fa9c2b383386b892a30c8099`. On a shared i7-13620H with 16 logical CPUs and an eight-CPU quota, we used `--cpus 0,2,4,6,8,10,12,13` to place both tools on the same processors for each pair. These CPU IDs are machine-specific.

Each value is the median of [seven runs](timings.csv) with alternating order after a warm-up. For each fixed CPU limit, we restricted the whole process to that many CPUs and passed the same number as the decoder thread setting. For the default run, we restored the original CPU affinity and let each decoder choose its thread count. The eight-CPU quota still applied.

FFmpeg 9.0.2 used software decode and one raw output thread throughout. Blood built Smear in release mode with default LTO. Blood warned about loop vectorization in Clang 23.1.4. Set `BLOOD_CC` to a compatible compiler such as Clang 23.1.8 or later to avoid that warning.

| Job | CPU limit | Smear | FFmpeg |
| --- | ---: | ---: | ---: |
| Decode | 1 | 661 fps | 732 fps |
| Decode | 4 | 1,501 fps | 1,221 fps |
| Decode | 8 | 2,898 fps | 2,289 fps |
| Decode | Default | 2,823 fps | 3,087 fps |
| Six frames | 1 | 86.5 ms | 146.5 ms |
| Six frames | 4 | 38.7 ms | 96.4 ms |

Sequential runs write to `/dev/null`. Before timing each setting, we checked the size and SHA-256 of all 3,100 decoded frames. Both tools produced the same 2,856,960,000 bytes. Each six-frame batch also matched, with five distinct pictures. The first two frames look identical.

The frame requests include startup and file writes. Smear opens the MP4 once and can use twice the requested decoder workers plus image workers. FFmpeg opens six independently indexed inputs in one process, each with its own decoder. We sampled 14 Smear threads and 50 FFmpeg threads in the four-CPU warm-up. These timings compare the complete jobs. An application with a persistent decoder could behave differently.

FFmpeg led with default decoder settings and on one CPU. Smear led on four and eight CPUs and finished both six-frame jobs sooner. Smear's default throughput varied substantially under shared load in earlier trials, so use the fixed CPU results as a starting point for further tests. These measurements exclude color conversion, audio, graphics, compositing, upload and presentation.
