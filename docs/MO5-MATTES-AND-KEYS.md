# MO5: mattes, masks and keys

A clip can take its shape from another track: footage showing through title letters, a
graphic wiped on by an animated shape, a picture confined to a moving solid. You choose
the track in the Inspector, and what that track shows at each frame decides how much of
the clip is there.

A clip can also be cut out by a mask of up to four windows that move with keys or follow a
saved motion track. [Masks with several windows](#masks-with-several-windows) covers those.
A clip shot in front of a green or blue screen can have the screen taken out.
[Taking out a green screen](#taking-out-a-green-screen) covers that.

This page is the design as built, for the MO5 entry in
[MO0 §8](MO0-MOTION-PROGRAMME.md).

## The model

`Clip.track_matte` is empty or a `TrackMatte`:

| Field | Meaning |
|---|---|
| `track` | another video track of the same timeline |
| `channel` | `alpha` reads how opaque the track's picture is, `luma` how bright |
| `invert` | show the clip where the matte is empty instead |

A matte names a track and never a clip, so splitting, trimming or replacing clips on
either side leaves nothing dangling. An empty matte is not saved, so a project without
one is written exactly as before. An older Kinewright refuses to open a project that has
one instead of dropping it.

`SetClipTrackMatte { clip, matte }` sets it, and a null `matte` clears it. The same rules
hold for an edit and when a project is opened:

- The clip has to be on a video track, and the matte has to be another video track.
- Mattes cannot loop, directly or through other tracks. The check looks at tracks and not
  at when their clips play, so moving a clip in time can never close a loop.
- At most 8 mattes can follow one another.
- A matte's layers count towards the 1,024 a frame of a composite shot may stack.

## What it does to the picture

- **The matte is what its track shows** at that frame: after the clip's own effects,
  transform, keys, mask, transition and opacity, and its own matte if it has one.
- **An empty matte hides the clip**, or shows it whole when inverted. An adjustment clip
  counts as empty, because it has no picture of its own.
- **The track is not drawn on its own** while a clip on screen uses it. It is an ordinary
  layer again at any frame where nothing does. Its sound plays throughout: use a disabled
  or silent clip if you do not want to hear it.
- The matte is drawn alone, so its blend mode does nothing and its push transition has
  nothing to push.
- Brightness is the Rec.709 luma of the picture as you see it, not of its linear light,
  so a mid grey lets a little under half through. Where the matte is see-through it counts as dark.
- The clip's own transform does not move the matte. To move both, group them into a
  [composite shot](MO3-COMPOSITE-SHOTS.md) and transform its clip.
- A clip that pushes the picture below it still does so where its matte is empty.
- [Exported with transparency](MO6-TRANSPARENT-EXPORT.md), a clip keeps its matte, and a
  clip on a matte track is exported as its own picture.

## Editing around a matte

| Edit | What happens |
|---|---|
| Split or trim | both sides keep the matte |
| Move a clip to another video track | it keeps the matte; refused if that would make a loop or make a track shape itself |
| Move a clip to an audio track | the matte is cleared, because nothing is left to shape |
| Copy and paste a clip | it keeps the matte; on another timeline, only when clips of the matte track are copied with it |
| Copy a clip's attributes | the matte of the clip pasted onto is left alone |
| Remove a track that is used as a matte | refused, naming the clip that uses it |
| Make a composite shot | a clip and the clips that shape it go in together; choosing only one side is refused, unless the shot takes the place of the whole matte |
| Break a composite shot | mattes inside follow their tracks to the new ones; refused when the shot's own clip has a matte |
| Copy a graphic | the copy's mattes name the copy's tracks |
| Change the picture size | the clip and its matte stay in register, or the clip is listed [to check](M13-EDITING-ERGONOMICS.md#to-check) |

Removing a track is refused instead of clearing the matte, because clearing would make
hidden footage appear with nothing to say why.

## In the editor

Select a clip on a video track and choose a track under **Track matte** in the Inspector.
The list leaves out tracks that would make a loop or too long a chain. **Opacity** and
**Brightness** choose what is read, and **Invert** turns it round. On the timeline the
clip says "Matte: *track name*" and the header of the track it uses has a small square
with a hole. Rest the pointer on that to see which tracks it shapes.

## For an agent

`set_clip_track_matte` goes through `prepare_edit_plan` like any other edit. The timeline
listing shows ` matte=track:3,luma,inverted` after a clip that has one, and a range review
gives the matte and what it shows. A scoped editor needs permission for the clip, for the
track it takes up and for the one it gives up, because each starts or stops being drawn.

A solo render of a clip keeps what shapes it. Studio checks the part of a title,
caption or image card that shows through a matte in the exported file. This also
works when the matte shapes a [shot around the graphic](MO3-COMPOSITE-SHOTS.md#in-a-studio-version-review).
A graphic on the track that supplies the matte can disappear into the shape of
another layer. Studio leaves that graphic unchecked for its whole use. It still
checks the other graphics.

When a matte starts late or ends early, Studio checks the frame just
before or after the title. It looks for stray letters where they enter or
leave the picture as well as where they show most clearly. If the matte
hides that part of the move, an unexpected change there can leave timing
unverified. For a title inside a shot, a gap can leave that use unverified.

The separate picture scan skips both the shaped clip and the source of its matte.
The colour proof covers the source because it contributes to the picture.

## Rendering

The matte's track is drawn into a transparent half-float picture of the frame's size, the
way a composite shot is, and the clip's shader reads one texel of it per pixel. Clips that
use the same track in the same frame share the picture. Preview, playback and export use
the same code.

## Checks

| Where | What it holds |
|---|---|
| `crates/kinewright-core/tests/mo5_core.rs` | what is refused, and what each edit does to a matte, through undo |
| `crates/kinewright-project/tests/mo5_project.rs` | saving, and refusing a broken file |
| `crates/kinewright-media/src/mo5_fixtures.rs` | the picture against a separate CPU version, in and around shots, exported, and what it costs |
| `crates/kinewright-media/src/mask_window_fixtures.rs` | masks with windows against the CPU version, exported, and older masks unchanged |
| `crates/kinewright-media/src/screen_key_fixtures.rs` | the same for keys, and how good a key is on a made-up shot |
| `crates/kinewright-app/src/track_matte_ui_tests.rs` | the Inspector section and the timeline marks |
| `crates/kinewright-agent/tests/mcp_server/track_mattes.rs` | an agent setting, reading and clearing one |

The CPU comparison allows 0.001 on a scale where white is 1, and two steps of 255 once
converted for the screen.

Cost is measured by hand, because it depends on the machine:

```bash
cargo test --release -p kinewright-media --lib mo5_one_matte_plays -- --ignored --nocapture
```

On 2026-12-25 one matte in a four-track blend scene at 1920x1080, against the same layers
without it, took 16,588,288 more bytes of graphics memory, which is one half-float picture.
Time per frame, averaged over 120 frames of each:

| | Without | With one matte |
|---|---|---|
| Laptop's Intel graphics | 21.2 ms | 20.5 ms |
| Software renderer | 51.9 ms | 56.6 ms |

Two rounds of the same picture differed by up to 1.6 ms on the Intel graphics and 6.6 ms
in software, so no cost shows on the graphics chip and the software figure is rough.

## Masks with several windows

A `mask` effect holds up to four windows. Each one is a rectangle or an ellipse with a
centre, a size, a rotation, a soft edge and its own invert. The windows are joined by
union or intersection, and `invert` turns the joined mask round.

| Parameter | Range | Meaning |
|---|---|---|
| `window_count` | 0 to 4 | 0 draws the older single shape from its seven parameters |
| `combine_token` | 0 or 1 | union or intersection |
| `window0_*` to `window3_*` | as `matte_window0_*` | one window |

The window parameters are the colour windows' own, without the `matte_` prefix: the same
units, bounds, neutrals and geometry. Every one takes keys. Switches such as the shape and
the invert only take `hold` keys. Both are checked for an edit and when a project is opened.

A mask that never shows a window, by its stored count or by keys on it, takes no `window0_*` to
`window3_*` or `combine_token`: nothing would show it until windows appeared. An edit that writes
one is refused and asks for `window_count` first, and copying a mask leaves such values behind.

The last window takes all of these values with it, by value and by keys. That is any edit after
which neither the stored count nor a key on it shows a window: a count of 0, keys that are all 0,
or the last such key removed. One undo brings them back. Lowering the count to 1 or more keeps
the values of the windows above it, as colour windows do. Values that a project file holds
without showing them stay as they are until the mask gets windows, and are dropped then.

**Older masks do not change.** A mask without `window_count` is saved and drawn as before.
Adding a window to one, or dragging it in the viewer, first turns its shape into window 0
in the same undo step. The window looks like the shape at every frame, not only at the keys.

- The shape softens inwards from its edge and a window softens both ways. So the window's half
  size comes from the shape's size and softness together, and its softness is not in proportion
  to the shape's.
- Where one of them moves, the window gets keys at every key of either, and more in between
  where the straight way from one key to the next would leave the shape's. Easing is kept where
  it gives the same values and is written out as keys where it does not.
- What is left is rounding. The old shape was drawn with fractions of a percent between its
  keys, and keys hold whole numbers. While a value moves, the window can be off by half a
  percent of what that value measures, plus two hundredths of a percent. At rest it is off by
  one hundredth of a percent at most, the smallest step a window can store.
- Window 0 starts upright, not inverted and joined by union. Nothing that older windows left on
  the mask is kept.

### Following a track

A window can follow a saved motion track. The link is `{"mask_window": {"window": 1}}`, and
it writes keys for that window's centre and nothing else. Where the subject was lost the
window stays where it was, as graphics on a track do. Correcting the track moves the window
with every other follower.

While a window follows a track, windows cannot be removed from that mask. An older single
shape that follows a track cannot be turned into windows, by a value, by keys on the count or
by copying another mask onto it. Its handles show where it is and cannot be dragged. Detach it
in "Saved tracks" first.

### In the editor

The mask card has two tools for the Program viewer. "Handles" shows every window: drag
inside one to move it, its squares to size it, the round handle to turn it and the diamond
to soften its edge. "Matte" shows the mask itself, white where the clip is there. A value
with keys is keyed at the playhead. One drag is one undo step.

The open tool is kept for each project and is not saved. It closes when its clip or effect goes,
and never passes to another effect that is given the same number, by an edit or by undoing or
redoing one. Other edits, before and after such a one, leave it open. A drag ends when another
project takes the focus.

### For an agent

- The effect operations write the parameters above. Describing `mask` gives one window's
  controls once and says how the other three are named.
- `track_mask_region` plans the keys that make one window follow a subject. `window_index`
  names the window and is required when the mask shows windows at the frame the tracking
  starts. For named windows, the tracker accounts for the clip's anchor, position and
  uniform scale. It refuses clips with a parent or parent offset, rotation, unequal
  axis scales or a placement that changes between samples. A named window gets
  one key per axis for each sample with confidence of at least 5,000 basis points.
  The planner requires at least two such samples. For an older single-shape mask,
  omit `window_index`. The planner uses every observation for both axes.
  Both paths return the centre curves in `curves` and a `prepared_edit_plan`.
  Review the preview, then pass the plan’s `plan_id` and `expected_revision` to
  `commit_edit_plan`.
- The `motion_track` actions attach, detach and correct mask windows.
- `inspect_grade_matte` measures a mask or a key, and shows it.

### Rendering

The compositor draws mask windows with the code that draws colour windows, so they cost the
same and look the same. The clip's picture is multiplied by the mask after its key, fade and
crop. The block travels with the layer's colour nodes and adds 256 bytes for a mask with
windows, and nothing for one without.

A project that changes size lists every mask that can reach further than before, including
any window that is turned.

## Taking out a green screen

A `chroma_key` has two ways to work, chosen by `method_token`.

- **Colour** (0) is the original key. It hides what is close to a colour. A key without
  `method_token` works this way, so older projects are saved and drawn exactly as before.
- **Screen** (1) measures how much of the screen's light each pixel holds and takes that
  light out. New keys in the editor start this way.

| Parameter | Range | Starts at | Meaning |
|---|---|---|---|
| `key_red`, `key_green`, `key_blue` | 0 to 255 | 0, 255, 0 | the screen's colour in 8-bit BT.709 codes, used by both |
| `screen_removal_percent` | 0 to 95 | 25 | how much of the screen goes: raise it for a dark or uneven screen |
| `screen_softness_percent` | 0 to 100 | 90 | how gradual the edge is |
| `screen_spill_percent` | 0 to 100 | 100 | how much screen light is taken off the subject |
| `screen_balance_percent` | 0 to 100 | 45 | the tint left where that light was |

`threshold_percent`, `softness_percent` and `spill_percent` belong to the colour way. Neither
way reads the other's controls. Every value takes keys, and `method_token` only takes `hold`
keys. The bounds are checked for an edit and when a project is opened.

### How the screen way works

All of it happens in linear light, where light adds up, on the clip's own picture after its
colour corrections. Call the screen's strongest channel its main one.

1. A pixel holds screen light when its main channel is above both others. The share is how far
   above, measured against the screen's own colour. Where the main channel is well above, the
   other two count by their mean, which reads a mixture of screen and skin more truly.
2. The matte is what is left of the pixel, cut at `screen_removal_percent` and stretched over
   the width `screen_softness_percent` gives it.
3. The screen's share is subtracted from the colour, so hair and motion blur keep their own
   colour and not a green one.
4. What the main channel still has above a point between the other two is taken as spill and
   removed as screen light. `screen_balance_percent` sets that point. A strong colour with no
   screen behind it, such as a yellow shirt, is left alone.

A pixel that is all screen is transparent black, and stays that through a fade, a mask, opacity
and blending. A fade to or from black or white covers what lies below with the picture, not with
the hole the screen leaves in it.

Two things follow. A pixel that is not more the screen's colour than both others is never made
see-through, so skin, yellow and every warm colour stay whole at any setting. A key colour too
close to grey does nothing.

### The formula

The compositor and its CPU reference both follow these steps. All numbers are linear light with
white at 1, and the settings are shares from 0 to 1.

Write `S` for the screen's colour and `C` for the pixel. `m` is the screen's main channel: green
if two are equal, then red. `lo` and `hi` are the smaller and the larger of the other two, and
`mid(X) = (lo(X) + hi(X)) / 2`.

| Step | Value |
| --- | --- |
| Strength of the screen | `strength = S.m - mid(S)`. At 0.02 or less the pixel is left as it is, whole |
| How far it is above both | `over = C.m - hi(C)` |
| Trust in the mean | `trust = clamp(over / (0.3 * strength), 0, 1)` |
| Share of screen light | `light = clamp((over + trust * (hi(C) - lo(C)) / 2) / strength, 0, 1)` |
| What is left | `kept = 1 - light` |
| Width of the edge | `band = max((1 - removal) * softness, 0.0001)` |
| Matte | `alpha = clamp((kept - removal) / band, 0, 1)`. At 0 the pixel is transparent black |
| Colour without the screen | `D = (C - light * S) / max(alpha, kept)`, held between `min(C, 0)` for each channel and `max(1, brightest channel of C)`. With no screen light `D = C` |
| Where spill starts | `limit = lo(D) + balance * (hi(D) - lo(D))`. Nothing below happens unless `D.m > limit` |
| How strong a colour is | `vivid = (D.m - mid(D)) / strength` |
| The subject's own colour | `own = smoothstep(0.2, 0.35, vivid) * (1 - min(10 * light, 1))` |
| Reach of the screen | `reach = S.m - (lo(S) + balance * (hi(S) - lo(S)))`, at least 0.02 |
| Spill taken off | `taken = (D.m - limit) / reach * spill * (1 - own)` |
| Result | `max(D - taken * S, min(D, 0))` for each channel |

Dividing by a small `max(alpha, kept)` makes noise and light the picked colour does not account
for much larger. The two limits on `D` bound that: a pixel gives back no colour brighter than
white or than its own brightest channel, and none darker than nothing or than it was itself. So
light past white in the footage is kept and none is made up. A pixel with a channel that is not
a finite number is passed on as it came, so the check at the end of the compositor still refuses
the frame.

### In the editor

The key card has two tools for the Program viewer. "Pick colour" shows the clip alone, without
its key, mask, opacity, blur, glow or shadow, even when the clip is switched off.
A click takes the mean of a five by five pixel square. Where the clip has no picture a click takes nothing, and it refuses a
colour too grey to key by the screen. "Matte" shows how much of the clip is kept, white for all
of it. "Reset effect" keeps the way a key works.

### For an agent

The effect operations write the parameters above. `get_video_scopes_v2` with a region gives the
mean of the screen before a key is added, and `inspect_grade_matte` measures the matte after.

### How good it is

The figures come from `the_screen_key_beats_the_old_key_on_a_hard_shot`, on a made-up shot whose
matte and colours are known: seven skin tones, hair from 0.7 to 2.5 pixels wide, arms smeared
over 24 pixels, a screen a third darker in one corner, screen light on every subject, camera
noise and 8-bit codes. "Tuned" is the original key at the best of 49 settings for this shot: seven
thresholds from 8 to 26 with seven softnesses from 4 to 52, and its spill removal fixed at 100.
Best means the smallest colour error along edges, which this setting pays for inside the
subjects. The test holds the screen key against the better of the two original columns for the
matte along edges, the finished picture, skin and the grey and white cards.
Matte errors are means from 0 to 1. Colour errors are mean CIELAB differences.

| Mean error | Original, untouched | Original, tuned | Screen, untouched |
| --- | --- | --- | --- |
| Matte, whole picture | 0.028 | 0.063 | 0.023 |
| Matte, along edges | 0.217 | 0.162 | 0.099 |
| Matte, inside a subject | 0.000 | 0.110 | 0.000 |
| Matte, on the bare screen | 0.000 | 0.029 | 0.016 |
| Colour of the finished picture | 4.07 | 3.48 | 1.82 |
| Colour along edges | 22.5 | 9.1 | 5.6 |
| Colour of skin | 5.6 | 5.6 | 4.5 |
| Colour of the grey and white cards | 2.8 | 2.2 | 0.5 |
| Colour of a yellow card | 1.8 | 1.8 | 1.8 |

The bare screen is where the screen key is worse than the original left alone: a faint trace stays
in the dark corner. More "Screen removal" clears it.

A blurred edge of a strong orange on green has the same colour as a yellow one, so it can keep a
yellow rim.
