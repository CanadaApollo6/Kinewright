# Frequent captions in Blood at 1080p

[Follow-up measurements](caption-residency.md) cover the compositor change and a separate decoder scheduling experiment.

**The question card lost a third of its pictures.** In ten complete plays of the same 65.68-second edit, Blood skipped 245 of 16,410 new pictures. All skips fell between pictures 143 and 209 (5.72–8.36 seconds). The card accounts for 220 skips across 660 positions. The other 25 occurred just after it. Neither the later Guest composite nor the rest of the edit skipped a picture.

We changed captions every 12 or 13 frames. Blood submitted the opening picture at 1,283 of 1,300 changes. At the other 17 it submitted the next picture, so no cue lost its entire interval. This counts which timeline positions reached the editor. We did not inspect the pixels of every submission.

| Five plays each | Skips per play, median (range) | Late pictures, total | Median p95 gap | Worst gap |
| --- | ---: | ---: | ---: | ---: |
| FFmpeg | 19 (11–33) | 4 | 48.6 ms | 104.2 ms |
| Smear | 29 (21–31) | 10 | 49.0 ms | 161.9 ms |

FFmpeg went first in every round, so the runs cannot separate launch order from decoder effects. We excluded the editor's CPU sample from the comparison. It includes FFmpeg decoding but misses the [separate Smear workers](../../../crates/kinewright-media/src/decode/smear.rs#L124).

The skip ranges overlap. Both decoders encountered the same trouble spot. The longest gap spanned the [main shot change at 151](layers.md), but skips also occurred before and after the cut. Every run logged two reader seeks, no synchronous fallback and zero full-frame copies at the editor bridge. That counter excludes the compositor's layer uploads. Smear run 4 submitted picture 1,641 about 15 ms past the nominal end. It counts separately from skips and from pictures behind the sampled audio clock.

## One static caption also triggered the slowdown

The original edit leaves a gap in its caption track during the question card. We kept the main cut, inset, card background, question and audio fixed. For pictures 137–202 only, we changed what appeared on track 10. The first caption in the changing and fixed versions was identical.

| Caption on the card | Missing out of 66, median (range) | Median longest gap |
| --- | ---: | ---: |
| None | 0 (0–0) | 54.5 ms |
| One held for 66 frames | 28 (23–29) | 104.1 ms |
| Six consecutive clips | 28 (13–31) | 98.4 ms |

[Five blocks of three FFmpeg launches](caption-card.csv) varied the order of the three versions. Each played from zero for ten seconds. We counted gaps crossing any card position, including the boundaries. The held caption alone reproduced the slowdown. These numbers cannot isolate any additional cost of changing the text.

## Five layers compete for four spaces

The main video and inset keep advancing under the solid background, question and caption. That makes five layers. At 1920 × 1080, one linear RGBA16F texture takes 16,588,800 bytes. Four need 63.3 MiB and five need 79.1 MiB. The [residency limit](../../../crates/kinewright-media/src/compositor.rs#L1168) is 64 MiB, including textures waiting to retire.

We traced [one run of each setup](caption-cost.csv) in a separate release build. With the held caption, FFmpeg targeted 38 of the card's 66 pictures. The CPU converted the caption once, but the compositor staged it for upload **38 times**. The solid and question needed another 75 uploads between them. Median preview time was 47.0 ms against a 40 ms budget.

The [scheduler](../../../crates/kinewright-media/src/preview.rs#L2711) increases its lead from one picture to two when [smoothed render time](../../../crates/kinewright-media/src/preview.rs#L2940) rises above 40 ms. It [waits for the clock](../../../crates/kinewright-media/src/preview.rs#L2789) before publishing each picture. If the next target is two ticks beyond the just-published one, it skips the intervening position. In the held run, that accounted for all 28 skips. On the changing card with FFmpeg it accounted for 18 of 20 skips.

On the full FFmpeg trace, the CPU [converted caption pixels](../../../crates/kinewright-media/src/frame.rs#L139) 125 times in advance and five times on demand after Play. The respective medians were 5.05 ms and 12.27 ms. Even a much faster conversion loop would leave the repeated uploads on the held caption.

## Keeping graphics in the cache reduced skips in every pair

We ran [five pairs](caption-cache.csv) of ten-second FFmpeg plays with the six changing captions. Both arms used the same instrumented release binary. We reversed the order after each pair, starting with the current policy. The experimental setting skipped [admitting new video textures](../../../crates/kinewright-media/src/compositor.rs#L1244) to the resident cache. Both policies uploaded both video layers for every targeted card picture. This forward-only sequence gave up no video reuse.

**The 64 MiB limit covers only the resident cache.** Under the experimental setting the two active video textures use 31.6 MiB outside it. They can return to a [separate recycling pool](../../../crates/kinewright-media/src/compositor.rs#L2971) with a [256 MiB limit](../../../crates/kinewright-media/src/compositor.rs#L1050). Four resident graphics including the next caption plus two live video textures would occupy 94.9 MiB. That is a size estimate for those six textures. We did not measure peak GPU memory.

| On the 66-frame card | Current policy | Cache graphics only |
| --- | ---: | ---: |
| Skips per run, median (range) | 26 (14–29) | 0 (0–2) |
| Skips across 330 positions | 117 | 4 |
| Median of per-run median render times | 43.6 ms | 24.8 ms |
| Median of per-run median layer staging times | 26.1 ms | 11.4 ms |
| Median graphics uploads per run, including advance uploads | 123 | 8 |

The experimental policy uploaded each graphic once, counting the background, question and six captions. It also let the renderer do more work in advance. Blood [prepares a title after publication](../../../crates/kinewright-media/src/preview.rs#L2637) only when smoothed render time is below 30 ms at 25 fps and other checks pass. Advance uploads rose from the question alone to the question and five captions. The timings include both effects. They describe favorable conditions for the experiment. We did not repeat these pairs without instrumentation or with Smear.

## The caption also squeezed the next shot out of the decoder plan

Within the 66-frame card, all four remaining skips and both late pictures in the five experimental plays fell at the cut. In two plays, scheduling picture 151 took 58.9 and 67.3 ms. Blood jumped from 150 to 153 in both, with a worst gap of 114.7 ms. In two others, scheduling took 42.5 and 44.9 ms and 151 arrived late. The fifth took 22.3 ms and showed 151 on time. The separate no-caption trace spent 0.2 ms scheduling 151.

Outside the scored card, the same five traces also showed two late pictures in the Guest composite. Picture 227 in the first play and picture 240 in the fourth each trailed the audio clock by one frame.

We replayed pictures 136–151 of all three projects in a CPU probe using the actual visual layers, the [window calculation](../../../crates/kinewright-media/src/render.rs#L896) and the [region planner](../../../crates/kinewright-media/src/sched.rs#L694). Both video layers read one file. At picture 146 the [224 MiB frame cache](../../../crates/kinewright-media/src/render.rs#L55) has room for 12 source frames without a caption, or 11 with one. Two slots serve the current picture.

| Plan at picture 146 | Future main frames | Future inset frames | Fetch source frame 1047 for picture 151 early? |
| --- | ---: | ---: | --- |
| No caption | 5 | 5 | Yes |
| Held or changing caption | 5 | 4 | No |

The [early fetch rule](../../../crates/kinewright-media/src/sched.rs#L720) requires the inset to look at least as far ahead as the main shot. With four inset frames the planner drops the incoming range, even though the request includes it. This explains why the renderer can still wait for the cut after the upload problem subsides. The replay checked the plan. It did not time the decoder or attribute every millisecond of the gap.

We then [played the full edit once per decoder](caption-cache-full.csv) with the experimental policy. FFmpeg submitted every picture, with picture 151 late. Smear skipped 151 and 152. Scheduling 151 took 30.9 and 60.2 ms respectively. Both reached the first picture of all 130 caption changes on time by the sampled audio clock. Neither skipped a picture outside the card.

## Reproduce the stress test

Use the [HD inset project](hardware.md#two-simultaneous-video-layers) and the [isolated Intel display](intel.md#isolated-display). We used release commit `03673fab` with the [preview width limit](../../../crates/kinewright-media/src/render.rs#L50) raised from 1280 to 1920 in a temporary copy. Blood shared the Intel GPU with the renderer. Each launch opened a fresh 1240 × 820 window on a private Weston display with virtual audio. These measurements cover submissions to Blood. They exclude physical scanout and the RTX 3090 desktop.

The project has 1,642 frames at 25 fps. Cycle through the 21 static caption texts on track 10 in order, keeping the style, scrim and transform of each clip. For each index `i` from 0 through 130, assign clip ID `501 + i` and start `floor(i × 1642 / 131)`. Use a source range starting at zero with length equal to the distance to the next boundary, including the final boundary at 1,642. This yields 131 clips with no gaps. The first caption is already present at Play. The 130 changes exercise new clip identities, with text repeating every 21 clips. All other tracks and media stay unchanged. This tests frequent static captions. It does not exercise per-word animation.

In each of five rounds, play the full edit from zero once with FFmpeg and once with Smear, in that order. Use the [frame pacing scorer](hardware.md#score-a-trace-from-another-machine) on each log. The [full runs](dense-captions.csv) count the first submission of each new position through 65.68 seconds after Play. A skip means the position never appeared. A late picture arrived with the sampled audio clock ahead of it. Gap statistics start at picture 25 and include gaps spanning skips. Frames 137–202 contain the card, 203–221 the interval before the Guest composite, 222–321 the composite and 322–499 the rest of the inset. The last 1,142 frames run without the inset.

The [stage measurements](caption-cost.csv) came from a diagnostic build at the same revision. We traced a full FFmpeg play, then the card controls and a short Smear play. Each row covers a half-open range of timeline positions. We recorded the target, audio clock, lead, actual uploads by layer, publication and submission. Stage times are medians across targeted pictures. They cover scheduling, layer staging, submission and waiting for the GPU validity flags. They do not sum to total render time. The lead count covers skipped positions one beyond the clock when the worker chose the next target. The target can lie just outside the range.

We saved the caption descriptions during the full diagnostic play. After playback we rasterized all 131 again and measured the rectangles enclosing nonzero alpha before transforms. The [first 21 bounding boxes](caption-bounds.csv) repeated with the text. Right and bottom coordinates mark the exclusive edges. The median rectangle held 43,712 pixels (2.1% of the canvas). This measures geometry. A cropped upload would also need padding, filtering at the edges and correct placement of transformed captions.

In the paired runs, `ncopygen` counts regular uploads of generated layers on the card. `early_for_card` adds advance uploads of the question and captions used on the card, including preparation just before it starts. `gen_total` sums the two. In all three diagnostic tables, regular upload counts exclude advance work. For example, `card_generated_uploads` in the two full checks counts two regular uploads and excludes six advance uploads.

In the two cache tables, `cut_ms` spans the last submitted position before 151 through the next submission. `schedule_151_ms` times the call to schedule 151. It is blank when the scheduler never targeted 151. A production change should preserve reuse of repeated video frames during holds and scrubbing, check pixel parity across edits and measure memory across both pools.
