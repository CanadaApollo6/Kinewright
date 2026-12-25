# MO5: mattes and masks

A clip can take its shape from another track: footage showing through title letters, a
graphic wiped on by an animated shape, a picture confined to a moving solid. You choose
the track in the Inspector, and what that track shows at each frame decides how much of
the clip is there.

A clip can also be cut out by a mask of up to four windows that move with keys or follow a
saved motion track. [Masks with several windows](#masks-with-several-windows) covers those.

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

A solo render of a clip keeps what shapes it. Studio's version review leaves the picture
of a matted clip, and of a clip that shapes one, unchecked and says why. It does so for the
clip's whole time, whether or not the matte does anything on a given frame, and for every
[graphic inside a composite shot](MO3-COMPOSITE-SHOTS.md#in-a-studio-version-review) when a clip
on the way to it has or shapes a matte. It still checks the other graphics. Its colour proof
covers a clip that shapes another one, because that clip is part of the picture.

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

**Older masks do not change.** A mask without `window_count` is saved and drawn as before.
Adding a window to one, or dragging it in the viewer, first turns its shape into window 0
in the same undo step. Keys move across with their timing. Two things can differ: a very
steep soft edge moves by up to a hundredth of a percent of the picture, which is the
smallest step a window can store, and an edge whose size and softness both have keys can
differ while the two travel.

### Following a track

A window can follow a saved motion track. The link is `{"mask_window": {"window": 1}}`, and
it writes keys for that window's centre and nothing else. Where the subject was lost the
window stays where it was, as graphics on a track do. Correcting the track moves the window
with every other follower.

While a window follows a track, windows cannot be removed from that mask, and an older
single shape that follows a track cannot be turned into windows. Detach it in "Saved tracks"
first.

### In the editor

The mask card has two tools for the Program viewer. "Handles" shows every window: drag
inside one to move it, its squares to size it, the round handle to turn it and the diamond
to soften its edge. "Matte" shows the mask itself, white where the clip is there. A value
with keys is keyed at the playhead. One drag is one undo step.

The open tool is kept for each project and is not saved.

### For an agent

- The effect operations write the parameters above. Describing `mask` gives one window's
  controls once and says how the other three are named.
- `track_mask_region` plans the keys that make one window follow a subject. `window_index`
  names the window and is required when the mask has windows. It returns the operations at
  a stated revision, thins the keys and refuses a track it is not sure of.
- The `motion_track` actions attach, detach and correct mask windows.
- `inspect_grade_matte` measures a mask or a key, and shows it.

### Rendering

The compositor draws mask windows with the code that draws colour windows, so they cost the
same and look the same. The clip's picture is multiplied by the mask after its key, fade and
crop. The block travels with the layer's colour nodes and adds 256 bytes for a mask with
windows, and nothing for one without.

A project that changes size lists every mask that can reach further than before, including
any window that is turned.
