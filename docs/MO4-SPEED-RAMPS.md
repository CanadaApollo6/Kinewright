# MO4 speed ramps

A clip can change speed while it plays: slow down, hold a frame, run backwards,
speed up again. A clip that keeps one speed still uses `speed_percent`
([M23](M23-CLIP-SPEED.md)), and nothing about it changed.

## What is stored

`Clip.time_remap` holds an optional `TimeRemap`:

- `curve`: an `AutomationCurve`. A key's `at` is one of the clip's own frames, in
  project frames. Its `value` is a source position in thousandths of a source
  frame. Every value is an integer.
- A speed curve can also carry `fractions`. At point `i`, the exact
  position in thousandths is `value + remainders[i] / divisor`. The
  divisor is positive and each remainder is smaller than the divisor.
  The editor omits the table when every remainder is zero.
- `duration`: how many project frames the clip lasts.
- `sampling`: `nearest` shows one source frame. `blend` mixes the two frames
  around the position.

The field is left out of the file when it is empty, so older projects save the
same bytes. A project with a curve in it needs the second project format, as one
with a track matte does. An older build refuses that file instead of dropping the
curve. Keys may lie before the clip's first frame or after its last. A trim
keeps them there, so pulling the edge out again brings the same pictures back.

`source_range` spans the frames the curve shows, including a frame blended
into the last one. At a constant speed, the last picture can fall several
source frames before the cut. Adding or removing points without changing
speed keeps that exact cut. Each point takes its position from the original
straight line, even between two other points. Linked clips use their own
source rates at the same timeline frames.

The core checks that the line follows the stored `speed_percent` and the cut
gives the same duration. Removing the last point brings back the original
clip, including its sound at 100%.

A curve has at most 4,096 points, and its points have no tangents. It must stay
inside its source over the whole clip, and may not overshoot between two points.
Rounding can put the clip's last frame up to one frame past the end of the source.
That frame shows the last picture. No earlier frame may.

Freezing that last picture keeps the earlier visible frames and their blend
weights. This can take extra points on a curve. The editor also tries to keep
the frames hidden by a trim, including those before the last cut in linked
sound. If the curve would need more than 4,096 points, or an eased stretch
would require checking more than 65,536 hidden frames, extending the clip
later can reveal different frames. If the visible frames alone need too many
points, the editor refuses the edit.

## Which source frame shows

`clip_time_map` is the only way from a clip's frame to its source. It returns a
`ClipTimeMap`, which is either `Constant` (a frame rate, as before) or `Remap`
(the curve). It took the place of `clip_effective_fps`, so the compiler listed
every caller, and each one had to say what it does with a ramp.

Preview, export and agent review use `TimeRemap::position`. It interpolates
the whole position and any fraction before rounding down to thousandths.
For example, at 5 fps on a 24000/1001 fps timeline, project frame 398 is
still on source frame 82 when both start at zero. Rounding the positions
at 397 and 399 first could advance it to frame 83. A hold repeats the same
fraction, and a reversal turns the fractions round with the points.
An eased segment applies the same easing to the fractional parts and to
the whole thousandths. Inserting a point on a straight segment preserves
the segment's source positions. The editor reduces common factors before
choosing a finer unit and declines the insertion if that unit cannot fit.

A steady change of speed is a parabola, and a cubic with its handles at one and
two thirds in time is exactly that parabola. Ramps are stored that way.

A split or a trim moves the keys and changes nothing else. The tests compare
trims and splits of thousands of random curves with a slow reference that works
each frame out on its own.

## Operations

- `set_clip_time_remap` stores a curve.
- `trim_remapped_clip` keeps the frames from `start` to `end` of a ramped clip,
  counted in its own frames. Values outside the clip make it longer.
  `trim_clip` refuses a ramped clip and names this operation.

`set_clip_speed` clears the curve. So do replacing a clip's media and fit to fill.

Only a recording's picture can blend. A still, a composite shot and a sound are
refused. The last picture of a blended clip needs no frame after it, so a blended
clip can slip as far as any other.

## Editing with a line

`SpeedLine` in the core turns a curve into speeds and back. The timeline and the
agent's planner both use it. Its rules are:

- Changing the speed of a stretch keeps its pictures. It lasts longer or shorter,
  and what follows moves.
- A stretch that is held or turned round keeps its length instead, and the clip
  plays on from the picture that stretch ends at.
- The clip's first frame stays the same. Unless a stretch was held or turned
  round, so does the moment of the source its end cuts at.
- Deleting the first or last point carries the speed at that end of the clip on
  to the next point. Where that end held a frame, it plays on instead.
- Before the first point of a curve and after its last one the clip holds a frame.
  Those parts read 0% and can be changed like the others.
- Opening a line and changing nothing gives back the same curve. An eased curve is
  drawn as it plays and stays eased until its own stretch is changed.
- Turning a clip round shows the same frames in the opposite order, for every kind
  of curve. It is refused when the turned curve would need more than 4,096 points,
  or when the clip's last frame relies on the rounding above.
- A line with no points and one whole percent becomes `speed_percent` again, so
  100% brings the sound back.

### Linked clips

Linked clips play the same speeds at the same timeline frames, so sound and
picture stay together. They need not start or end together:

- One that starts before the changed clip, or ends after it, plays its own frames
  there at its own speed, as it did.
- One that ends earlier still ends on the same picture.
- When two linked pieces meet at a cut, the cut moves with the picture.
  The second piece starts there even when the first gets shorter. A clip that
  starts later without sharing a cut keeps its start unless a ripple moves it.
- A linked piece keeps its curve if a constant speed would change its first
  source position or its length. When both match at 100%, its sound plays again.
- If a speed change leaves a linked piece with no frames, the edit is refused
  and names that piece.
- One whose own source runs out sooner is cut short there. If it cannot play at
  all, the edit is refused with that clip's name.
- One that never plays at the same time as the changed clip is left alone.

Each clip that gets longer gets the room it needs on its own track. Tracks that
ripple together move together, once. On a track with its ripple turned off, only
the clips after the one that grows move. Track volume and pan curves there stay
where they are. All of it is one undo step.

One edit of a linked pair with 4,096 points on each clip fits in one undo step.

### On the timeline

**Speed** in the timeline toolbar shows the line on each clip. Drag a stretch up
or down to change its speed. Click the line to add a point, right-click a point
to delete it. A jump in speed has two dots: pull one away from the other to draw
a ramp between them. The scale gives slow speeds more room. A clip that runs
backwards somewhere has its standstill in the middle.

**Freeze**, **Reverse**, **Reset** and **Blend frames** are in the inspector.
Freeze holds the frame under the playhead for one second. "Muted" shows for a clip
whose sound its speed keeps from playing.

Switching project, opening a shot and starting playback let go of every drag on
the timeline, with nothing edited.

## For an agent

`plan_speed_ramp` takes a clip, a `moment`, a slow speed and the lengths of the
slow part and of the ramps around it. It centres the slow part on the picture at
that moment and returns the exact operations at the stated revision. It applies
nothing. When the ramp does not fit it says how many frames are missing and on
which side. It refuses a moment that already plays at that speed. It also works on a
clip inside a composite shot.

An editor that works inside a scope can plan a ramp too. Its scope is checked when
the plan is made and again when it is committed, as for any other edit.

The timeline text shows a ramp as `speed=[0:100%,40:100%>25%,...]`: the clip's
frame, then its speed there, with both speeds where it jumps.

## Sound

A clip with a curve is silent, as a clip at any other constant speed is. This
holds even where the curve runs at 100%, so adding a point to a clip at 100%
mutes it until the points are gone. Words, silences and beats of a ramped clip
are left out of dialogue tools for the same reason.

## Playing backwards

Video files only decode forwards. Preview and export read a backward stretch in
runs: seek once, decode the run forwards, and show it in the opposite order. A clip
that blends frames, and one that plays faster than real time, are read in runs too.

An export keeps up to 64 decoded frames for each clip. They count against the same
224 MB as the frames that are ready to show, so the run gets shorter when there is
less room: 13 frames of 8-bit 4K footage, 8 when it blends, and fewer when
several clips play at once.

The preview reads runs of 8 frames, or 4 where two are mixed for each one shown. It
never works at more than 1,280 pixels wide, so this holds for 4K footage as well.
Several sources share its memory. With room for only three frames of a source, it
reads two at a time. With less than that, or three when two are mixed, there is no
room for a run, and each frame costs a seek of its own.

Seeks for a 240-frame clip with one key frame at its start:

| Speed | Frames shown | Export | Preview |
| --- | --- | --- | --- |
| -100% | 240 | 5 | 30 |
| -100%, blended | 239 | 5 | 30 |
| -200% | 120 | 5 | 15 |
| -200%, blended | 120 | 5 | 30 |
| -350% | 69 | 5 | 9 |
| -350%, blended | 69 | 5 | 18 |

Backwards is slower. These are times to export a whole clip to an H.264 file with
`export_document`, encoding included: the best of three in a release build, on a
laptop that was also building other things. Read them as a comparison only.

| Clip | Forwards | Backwards | Backwards, blended |
| --- | --- | --- | --- |
| 1080p, 480 frames | 9.73 s | 11.63 s | 12.58 s |
| 4K, 240 frames | 17.37 s | 19.41 s | 26.70 s |

Each clip has a key frame every 240 frames.

`mo4_backwards_exports_are_timed` measures it again. Its ignored-test entry has the
reason it does not run by default.

## Left out

- MO0 also planned a choice between holding the last frame and hiding the clip
  outside its source. A curve cannot leave its source here, and a keyed clip
  switch can hide it.
- A keyed speed has no loop, optical flow or pitch-preserving sound.
- Studio's version review cannot line up two versions of a ramped clip. It
  reports the change as unknown.
