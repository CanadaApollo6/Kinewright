# MO4 speed ramps

A clip can change speed while it plays: slow down, hold a frame, run backwards,
speed up again. A clip that keeps one speed still uses `speed_percent`
([M23](M23-CLIP-SPEED.md)), and nothing about it changed.

## What is stored

`Clip.time_remap` holds an optional `TimeRemap`:

- `curve`: an `AutomationCurve`. A key's `at` is one of the clip's own frames, in
  project frames. Its `value` is a source position in thousandths of a source
  frame. Every value is an integer.
- `duration`: how many project frames the clip lasts.
- `sampling`: `nearest` shows one source frame. `blend` mixes the two frames
  around the position.

The field is left out of the file when it is empty, so older projects save the
same bytes. Keys may lie before the clip's first frame or after its last. A trim
keeps them there, so pulling the edge out again brings the same pictures back.

`source_range` of a ramped clip is the span of source frames the curve shows, with
the frame that blending mixes into the last one. The
core works it out after every edit, and refuses a document where it does not
match. `speed_percent` keeps its last value and is not used while there is a
curve.

A curve has at most 4,096 points. It must stay inside its source over the whole
clip, and may not overshoot between two points.

## Which source frame shows

`clip_time_map` is the only way from a clip's frame to its source. It returns a
`ClipTimeMap`, which is either `Constant` (a frame rate, as before) or `Remap`
(the curve). It took the place of `clip_effective_fps`, so the compiler listed
every caller, and each one had to say what it does with a ramp.

One integer function, `source_position`, evaluates a curve for the preview, the
export and the agent. It always rounds down. A straight curve at a constant
speed therefore gives the same frame as `speed_percent` does.

A steady change of speed is a parabola, and a cubic with its handles at one and
two thirds in time is exactly that parabola. Ramps are stored that way.

A split or a trim moves the keys and changes nothing else. The tests compare
trims and splits of thousands of random curves with a slow reference that works
each frame out on its own.

## Operations

- `set_clip_time_remap` stores a curve, or clears it.
- `trim_remapped_clip` keeps the frames from `start` to `end` of a ramped clip,
  counted in its own frames. Values outside the clip make it longer.
  `trim_clip` refuses a ramped clip and names this operation.

`set_clip_speed`, replacing a clip's media and fit to fill all clear the curve.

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
  to the next point.
- Linked clips get the same speeds at the same timeline frames.
- A clip that would grow into the next one opens a gap first.
- A line with no points and one whole percent becomes `speed_percent` again, so
  100% brings the sound back.

**Speed** in the timeline toolbar shows the line on each clip. Drag a stretch up
or down to change its speed. Click the line to add a point, right-click a point
to delete it. A jump in speed has two dots: pull one away from the other to draw
a ramp between them. The scale gives slow speeds more room. A clip that runs
backwards somewhere has its standstill in the middle.

**Freeze**, **Reverse**, **Reset** and **Blend frames** are in the inspector.
Freeze holds the frame under the playhead for one second.

## For an agent

`plan_speed_ramp` takes a clip, a `moment`, a slow speed and the lengths of the
slow part and of the ramps around it. It centres the slow part on the picture at
that moment and returns the exact operations at the stated revision. It applies
nothing. When the ramp does not fit it says how many frames are missing and on
which side. It also works on a clip inside a composite shot.

The timeline text shows a ramp as `speed=[0:100%,40:100%>25%,...]`: the clip's
frame, then its speed there, with both speeds where it jumps.

## Sound

A clip with a curve is silent, as a clip at any other constant speed is. This
holds even where the curve runs at 100%, so adding a point to a clip at 100%
mutes it until the points are gone. Words, silences and beats of a ramped clip
are left out of dialogue tools for the same reason.

## Playing backwards

Video files only decode forwards. Preview and export read a backward stretch in
short runs: seek once, decode the run forwards, keep it, and show it in the
opposite order. An export keeps up to 64 frames, and the preview runs of 8.

Exporting a whole clip backwards took no longer than exporting it forwards, on a
machine that other builds were using. Both times include encoding the file:

| Source | Frames | Forwards | Backwards | Seeks |
| --- | --- | --- | --- | --- |
| 1920 x 1080 H.264 | 480 | 22.8 s | 18.6 s | 16 |
| 3840 x 2160 H.264 | 240 | 37.6 s | 32.7 s | 26 |

`mo4_backwards_costs_little_more_than_forwards` measures it again. Its ignored-test
entry has the reason it does not run by default.

## Left out

- MO0 also planned a choice between holding the last frame and hiding the clip
  outside its source. A curve cannot leave its source here, and a keyed clip
  switch can hide it.
- A keyed speed has no loop, optical flow or pitch-preserving sound.
- Studio's version review cannot line up two versions of a ramped clip. It
  reports the change as unknown.
