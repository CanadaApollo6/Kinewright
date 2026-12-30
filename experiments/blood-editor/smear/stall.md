# Why the Helen Hill title skipped its entrance

At frame 222 (8.88 seconds), the [Blood editor benchmark](playback.md#timeline-results) introduces a sliding bar and a name that appears one word at a time. In all five FFmpeg replays of the original development build, Blood received no new picture for frames 222 through 241.

## Where the time went

On a [cache miss](../../../crates/kinewright-media/src/render.rs#L2346), the preview thread prepares a full 960 × 640 image for each generated layer before compositing. The [conversion loop](../../../crates/kinewright-media/src/frame.rs#L125) decodes sRGB, applies the project's color transform and stores half-precision RGBA. The original loop converted 614,400 pixels individually even for a single color or a fully transparent title.

In one instrumented run, frame 222 took 515 ms. Drawing the two layers took 0.58 ms combined. Converting the solid took 247 ms and converting the blank title took 206 ms. Scheduling took 5.5 ms and waiting for the compositor's validity flags took 40 ms.

The next attempt targeted frame 235. The [revealed words](../../../crates/kinewright-core/src/title.rs#L527) changed the title's cache key, costing another 210 ms of conversion. By frame 244 both layers were cached and preparing all layers took 0.37 ms.

A separate trace recorded the [late-frame decisions](../../../crates/kinewright-media/src/preview.rs#L2529). The clock reached frame 234 before 223 was ready, then 241 before 236 was ready. The player discarded both and published 244. At 25 fps the renderer normally aims at most two frames (80 ms) ahead.

## Replaying the intact edit

The [18 runs](stall.csv) used commit `1fbdfcc2` as the baseline, a private Xvfb display and two lavapipe threads. Each launch played from zero with `record --measure 12`. We measured the gap at each target frame from the last new submission before it to the first at or after it. The table gives medians over five FFmpeg launches per build.

| Build | Gap at 222 | Longest gap ending in 222–251 | Distinct frames in 222–251 |
| --- | ---: | ---: | ---: |
| Original dev (`stock`) | 920 ms | 920 ms | 5 |
| Dev with repeated colors converted once (`runs`) | 132 ms | 134 ms | 15 |
| Original code with optimized media crate (`opt`) | 156 ms | 156 ms | 15 |

The first two builds alternated order in pairs. The experimental loop converts the first pixel of each consecutive run of identical RGBA values and fills the run with that result. We timed the third build separately with Cargo's `--config profile.dev.package.kinewright-media.opt-level=3`. This optimizes the whole crate. One Smear launch per build gave 963, 208 and 165 ms respectively.

In a separate paused check, we fed each image to both loops in the same process, experimental first. The blank title took 4.4 ms versus 206 ms originally. The full name took 4.8 ms versus 208 ms. All half floats matched bit for bit on the solid, blank title, “Helen” and “Helen Hill”. The visible monitor pixels matched at frames 137, 221, 222, 228, 231, 236, 244 and 252. Every timed run reported zero synchronous fallback frames, monitor readbacks and monitor uploads.

These measurements end at queue submission. The optimized media build still delivered only 154 distinct frames in 11 seconds at the median. The [full release comparison](release.md) measures the same edit with both decoders before and after the conversion change.
