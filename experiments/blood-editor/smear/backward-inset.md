# Fetching the inset before a backward cut

The inset reader can now seek while the previous shot is still on screen. In 20 paired comparisons on Intel, the change shortened the gap across the cut every time. The old scheduler skipped 28 pictures and submitted two late on the question card. The new one submitted all 1,320 on time.

## Ten-second plays

Each row compares five runs per build. The target at 25 fps is 40 ms between pictures. The two timing columns show medians. Skips and late submissions cover the 66 pictures of the card in each run.

| Decoder | Preview | Before | Early seek | Skipped before | Late before |
| --- | --- | ---: | ---: | ---: | ---: |
| Smear | 720p | 120.7 ms | 39.3 ms | 10 | 1 |
| Smear | 1080p | 140.5 ms | 45.6 ms | 12 | 0 |
| FFmpeg | 720p | 55.6 ms | 37.2 ms | 2 | 0 |
| FFmpeg | 1080p | 67.6 ms | 43.5 ms | 4 | 1 |

The old build jumped from picture 150 to 153 twelve times and to 155 once. The new build went straight to 151 in every run. Its longest gap at the cut was 49.4 ms. Gaps over 60 ms on or across the card fell from 17 to one. That one came as the card opened, from 136 to 137 in FFmpeg's third 1080p run.

Smear's first keyframe reply for the incoming shot used to follow picture 150 in all ten plays. It now follows picture 143 or 144 at 720p and 146 to 148 at 1080p. The smaller preview fits more frames in the same cache. Across both decoders, reader seeks fell from 29 to 20, one per updated run.

## Full 1080p timeline

We played the full 65.68-second edit once per decoder on the new scheduler. Both runs submitted all 1,641 moving pictures and all 130 caption changes. Picture zero was already on screen.

| Decoder | Cut gap | 95th percentile gap | Longest gap | Late pictures |
| --- | ---: | ---: | ---: | --- |
| Smear | 38.3 ms | 47.7 ms | 55.4 ms | None |
| FFmpeg | 53.2 ms | 47.6 ms | 59.4 ms | 3 and 252 |

Both late pictures trailed the sampled clock by one frame. Neither was a caption change. Gap statistics exclude the first second. The late count includes it. Each run recorded four reader seeks. The one-minute system load at launch was 6.14 for Smear and 3.13 for FFmpeg, recorded as `load` in the data. One play per decoder under different loads is too little evidence to rank them.

We kept the original Smear trace after correcting a scoring error. The short test expected exactly two decoder starts. The full edit had two before Play and more after pictures 622, 661 and 671, well beyond the cut. We verified both the initial starts and the later ones separately.

## Why it works

The main shot and the inset use different parts of one file. At picture 151 the inset jumps from source frame 1950 back to 1047. The [old scheduler](inset-seek.md) discarded the early request for 1047 to keep the main reader moving. The inset reader had time to do the work.

[Timeline planning](../../../crates/kinewright-media/src/render.rs#L907) checks that each upcoming picture contributes two distinct new source frames. This check has to happen while we still know the timeline position of each request. With a half-speed layer, frames 401 and 1047 can look like a pair even though the timeline asks for them one picture apart.

[Reader assignment](../../../crates/kinewright-media/src/sched.rs#L700) checks that one sequence continues and the other cuts backward, in the same layer order as the current picture. This covers three separate ranges in the same file, with the incoming range between the continuing shot and the outgoing inset. Other shapes keep their previous plans. No clip name, frame number or decoder setting triggers the optimization.

The inset plan keeps the outgoing frames ahead of the lower-numbered incoming frames. The [reader](../../../crates/kinewright-media/src/sched.rs#L1993) checks this order when taking work. If the cache loses an outgoing frame, the reader can refill it and defer the seek until the next plan. The reader count and 224 MiB budget stay the same.

## Checks on the plan and picture

The [scheduler regression](../../../crates/kinewright-media/src/sched.rs#L5150) evicts the final outgoing frame after posting the plan. The inset reader restores that frame first. On the next plan it reads the new shot. The main reader stays on its original sequence.

A temporary test compared the previous and new planners over 1,120 cases. It varied the window from 3 to 16 slots, tried both layer orders and moved the cut one to eight pictures ahead. Of 224 backward cuts, 98 had room for the incoming pair and gained the early request. All other plans matched, including the forward cut, both half-speed variations and reverse playback.

On software Vulkan we compared each scheduled 1080p picture with a fresh seek through the synchronous renderer. All 168 images matched byte for byte. We checked positions 136 through 156 on the main cut, backward inset cut and both half-speed variants with both decoders. Each case used two readers. Only the backward variant changed assignment, giving the inset reader frame 1047 on plans 147 through 150.

The release timings and pixel comparisons preceded one Clippy cleanup. The pair check now uses `as_chunks::<2>()` in place of `chunks_exact(2)`. Both versions gave the same decisions for 131,071 sequences of up to 16 requests, with each arrival either on its expected picture or one picture later. The final planner also reproduced the 1,120 cases.

## Reproduce the comparison

Use the [backward inset edit](inset-seek.md#measurement) and the [isolated Intel display](intel.md#isolated-display) with virtual audio. Build the release player at `dbcbdbb4` and with this change. Keep the same Blood UI and helper binaries. Use the default 1280-pixel preview limit for 720p. Raise `PREVIEW_MAX_WIDTH` to 1920 in both builds for 1080p.

The [trial data](backward-inset.csv) lists launches in order. The baseline is `paired`, the new scheduler is `early`, and `normal-` marks 720p. Play ten seconds per short run and [score](frame_pacing.py) the first nine. Reverse build order in each successive round for each decoder and size. The final two rows cover full plays of the changed build.

The cut gap spans the last submission before 151 and the first at or after 151. The card covers pictures 137 through 202. Its longest gap includes both boundaries. A skipped picture never reached Blood. A late one trailed the sampled audio clock. `missing_positions` lists skips on the card. `missing` and `late_positions` cover the scored timeline positions. One baseline FFmpeg run also submitted picture 3 late outside the card. Seeks cover the whole launch. `key_after` is the last picture submitted before Smear's first logged reply for keyframe 1038. FFmpeg has no equivalent log entry.

All 42 runs advanced the Intel render counters. None used synchronous fallback or a full-frame readback or upload at the final display handoff. These are submissions to Blood on the Intel laptop. The test does not measure physical display or speaker timing. The RTX 3090 remains untested.
