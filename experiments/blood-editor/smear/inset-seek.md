# Why the inset stalls when it cuts backward

This report describes the scheduler at `acf36b24`. See [the implementation and release results](backward-inset.md) for the follow-up.

At picture 151 the inset jumps from frame 1950 to 1047 in the same file. The main shot keeps playing. With the preview limit raised to 1080p, Kinewright asks for 1047 four pictures early, but the scheduler discards that request until the cut. That leaves the decoder racing the audio clock.

The 1080p experiment used the 66 pictures of the question card, from 137 through 202. The current scheduler skipped eight pictures and submitted two late in ten runs. In ten more runs we let the inset reader seek as soon as it cached the last outgoing frames. Every picture arrived on time. We tested that rule on this edit alone. The temporary switch only ran in the experiment.

## The request disappears during reader assignment

The [paired window](paired-scheduling.md) at picture 147 contains four future pictures for each layer. The main reader needs 410 through 414. The inset reader needs 1947 through 1950, then 1047.

[Reader assignment](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/sched.rs#L694) sorts those times into three ranges for two readers. The middle range contains 1047. Giving it to the main reader would interrupt the continuous shot. Giving it to the inset reader too soon would send that reader backward before it had finished 1950. The [fallback](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/sched.rs#L740) removes requests below the inset's current position, even when all remaining frames before the cut are already in memory.

## How a second seek starts

In the first Smear baseline run, the inset reader finished 1950 about 148 ms before Blood submitted picture 150. The main reader had 414 ready about 122 ms before that submission. Times below use submission of 150 as zero.

| Time | Event |
| ---: | --- |
| +5.0 ms | The inset reader starts 1047. Its next sequential frame would be 1951. |
| +51.9 ms | Smear returns keyframe 1038. The reader still has to reach 1047. |
| +63.6 ms | The [wait for 151 expires](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/sched.rs#L2825). The audio clock reads 152. |
| +63.9 ms | [Playback aims ahead of the clock](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/preview.rs#L2711) and requests 153, which needs 1049. |
| +66.2 ms | Frame 1047 finishes. The new plan has no use for it. The same reader starts another seek for 1049. |
| +106.4 ms | Frame 1049 finishes. |
| +135.9 ms | Blood submits 153. Pictures 151 and 152 never reached the editor. |

The cursor after 1047 points to 1048. [Sequential decoding](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/decode.rs#L3033) seeks on any gap, even one frame. The two replies for keyframe 1038 came from the same reader. The second seek added work after the first miss.

Smear repeated this sequence in round two. Only two of the four traced runs that skipped the cut issued a second seek. In Smear round four and FFmpeg round three, the inputs for 151 were ready when the clock already read 151. Neither run submitted 151. Both planned 153 next. The [clock check after rendering](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/preview.rs#L2801) can drop a picture once its time has passed. We did not trace that check or the handoff to Blood, so we cannot tell which one lost 151 in those two runs.

## A cached inset can release its reader early

A temporary switch changed just this cut. On pictures 147 through 150 it checked whether the cache held every inset frame still needed through 1950. If so, it added the incoming frames already in demand to the inset reader's plan. The main reader kept its original requests. Both modes used two readers and the same 224 MiB budget.

| Decoder | Scheduling | Median cut gap, ms | Range, ms | Skipped | Late |
| --- | --- | ---: | ---: | ---: | ---: |
| Smear | Current | 113.9 | 41.8 to 135.9 | 6 | 1 |
| Smear | Early seek | 46.6 | 37.5 to 47.5 | 0 | 0 |
| FFmpeg | Current | 59.3 | 57.4 to 126.6 | 2 | 1 |
| FFmpeg | Early seek | 45.5 | 40.7 to 49.4 | 0 | 0 |

The early seek shortened the gap in all ten pairs. The target is 40 ms at 25 fps. All 660 card pictures reached Blood on time with the switch on. The longest interval on or across the card was 59.0 ms. Five runs per setting give a small sample, especially for Smear, whose baseline varied by 94 ms.

With the current scheduler, all ten decodes of frame 1047 finished 21 to 66 ms after Blood submitted picture 150. With the switch on, 1047 entered the plan at picture 147, 148 or 149 and finished 29 to 137 ms before submission of 150. Even the slowest Smear decode, 102 ms, finished in time. Moving work earlier helped despite the cost of the seek.

## The stall also occurs at 720p

We repeated the cut with Smear and the current scheduler, without adding trace events. At the default 720p limit, all five plays skipped 151 and 152. The median cut gap was 111.0 ms. At 1080p, four of five plays skipped both pictures and the median gap was 114.3 ms. The fifth 1080p run also skipped 176, about a second later. That separate gap remains unexplained.

These runs establish that the stall can occur at either size without tracing. Changing the preview size also changes the number of frames that fit in memory. We tested the early seek only at 1080p.

## What to change

Keep the [guard for the continuing shot](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/sched.rs#L5084). Give the inset reader its next range once it has every outgoing frame through the cut. The probe knew the edit in advance. A general implementation needs to identify which layer cuts, including when frames repeat or a clip plays at half speed.

Recheck the outgoing frames when the reader takes the work. If memory pressure evicted one, defer the seek. The existing [eviction test](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/sched.rs#L5097) covers a forward jump. The scheduler [sorts by source time](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/sched.rs#L2730) and the [merged plan check](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/sched.rs#L1985) only looks at earlier source times. It would miss an eviction of 1948–1950 before a backward seek to 1047. The probe checked residency when posting the plan and never exercised that eviction.

## Measurement

Start from `acf36b24` and the [dense caption project](dense-captions.md#reproduce-the-stress-test). Keep the main layer on source frames 263 through 933 from timeline position 0. Put 1800 through 1950 and then 1047 through 1395 on the inset, using the same file. Compare the first ten seconds in the release editor on the [isolated Intel laptop display](intel.md#isolated-display) with virtual audio.

The [trials](inset-seek.csv) follow launch order. The first 20 used one instrumented library with `PREVIEW_MAX_WIDTH` raised from 1280 to 1920. In odd rounds we ran Smear first with the current scheduler, then with the early seek. We ran FFmpeg in the opposite order. In even rounds FFmpeg went first with the current scheduler and Smear started with the early seek. The laptop's one-minute load average ranged from 2.85 to 8.78 at launch.

To reproduce the switch, after [planning](https://github.com/CanadaApollo6/Kinewright/blob/acf36b2446d8a114ff53ce59d389dbe008136013/crates/kinewright-media/src/preview.rs#L2096) and before posting, check the inset cache at 147–150. With every frame from the current inset position through 1950 present, append only the requested times in 1047–1050 to that reader's lookahead and mark its region merged.

For the last ten runs we used the paired releases without added instrumentation or the early seek. Each odd round started at 720p and each even round at 1080p.

The cut gap is the interval from submission of 150 to the next picture, `cut_to`. The longest card gap includes the two boundaries. The `skipped`, `positions` and `late` columns cover only pictures 137–202. A skipped picture never reached Blood. A late one arrived after the sampled audio clock passed its position. For example, FFmpeg's fifth early-seek run submitted picture 3 late but delivered the whole card on time.

Seeks cover the whole launch. All launches advanced the Intel render counters with zero synchronous fallback frames and zero readbacks or uploads at the final handoff. Physical display timing and the RTX 3090 remain untested.

In the trace columns, `tail_ready` records the first check with the remaining inset frames cached. `first_plan` records the first reader plan with 1047, and `next_plan` the next timeline picture requested after 151. Event times in milliseconds use submission of 150 as zero. `key_ms` marks Smear's first reply for keyframe 1038. The wait for 151 either expired (`held151_ms`) or finished with inputs available (`ready151_ms`). Blank fields mean the event did not occur or the build did not record it. The hash identifies the player log.

Separately, we rendered 136 through 156 at 1080p on software Vulkan with a 60-second deadline per picture. For each decoder the early seek started at 148. All 42 scheduled pictures matched fresh seeks with the same decoder byte for byte. This checks the image under a relaxed deadline. We did not read back the Intel window.
