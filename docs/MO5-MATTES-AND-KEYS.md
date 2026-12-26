# MO5: track mattes

A clip can take its shape from another track: footage showing through title letters, a
graphic wiped on by an animated shape, a picture confined to a moving solid. You choose
the track in the Inspector, and what that track shows at each frame decides how much of
the clip is there.

This page is the design as built. It covers track mattes, the first part of the MO5 entry
in [MO0 §8](MO0-MOTION-PROGRAMME.md).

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
