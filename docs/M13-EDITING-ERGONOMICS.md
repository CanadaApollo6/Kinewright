# M13 editing ergonomics

M13 adds per-track ripple edits, A/V clip links, project markers, and expanded
timeline snapping without changing the core architecture: integer project
frames, pure operations, snapshot undo, atomic `DoBatch`, durable journal
replay, and no I/O in core.

## Ripple design

`RippleDeleteClip { clip }` removes one clip and shifts every later clip on the
same track left by the removed clip's exact project-frame duration.
`RippleInsertGap { track, at, duration }` shifts clips whose start is at or
after `at` right by a positive project-frame duration.

Ripple is deliberately **per-track in M13**. Cross-track ripple preserves sync
in many NLE workflows, but it also makes an edit on one lane mutate unrelated
lanes unless sync intent is explicit. Per-track ripple is predictable. A
future sync-lock model can opt tracks into cross-track ripple without changing
the M13 primitives.

M15 implements that filed follow-up. Its exact cross-track boundary and marker
decisions are recorded in `M15-CROSS-TRACK-RIPPLE-SYNC-LOCK.md`.

Both operations use normal core validation and snapshot undo. Ripple delete is
classified as destructive by the MCP schema and confirmation broker;
insert-gap is reversible and non-destructive.

## A/V link model and enforcement

Each clip has an optional `link` id. `LinkClips { clips }` validates a unique
selection of at least two existing clips and assigns a fresh link id.
`UnlinkClips { clips }` validates one or more unique existing clips and clears
only those clips' link metadata. Same-asset and overlap checks are intentionally
not link requirements.

Core apply remains per-operation and does **not** make `MoveClip`, `TrimClip`,
or delete operations cascade. Link-follow enforcement belongs to the callers:

- Timeline drags collect the selected clips and their linked members into
  one `OverwriteMove`. Trim, normal delete, and ripple delete expand the
  selected link group into one atomic `DoBatch`.
- The agent system prompt requires the same expansion in one edit plan.
- A link id with one remaining member is valid metadata; core does not add
  hidden cascading behavior when another member is edited directly.

Adding an `AudioVideo` asset to the timeline now creates matching video and
audio clips and links them. The first existing video and audio tracks are used.
If no audio track exists, `AddTrack` creates one in the same batch before both
clips are placed. Linking picture and sound from the same asset marks the
video clip `picture_only`. Removing or unlinking its partner keeps the picture
silent. Linking picture to a different recording leaves its own audio intact.

## Overwrite on drop

Preview and release use the same operation. Only the final destinations
replace material. Kinewright keeps the gaps between selected clips, trims
partly covered clips, and removes fully covered clips on the destination
tracks. A surviving head keeps its incoming transition up to its new length.
Matching picture and sound pieces stay linked on each side of a cut. Cutting
only the picture leaves the continuous sound alone.

The editor updates the project duration and mix automation once the whole
selection has landed. An invalid cut leaves the timeline unchanged. A single
undo restores the entire drop, including everything it replaced. The agent's
`move_clip` still rejects overlaps.

## Copy, cut, paste and duplicate

| To | Do this |
| --- | --- |
| Copy or cut the selected clips | Ctrl+C or Ctrl+X |
| Paste at the playhead, over what is there (**Paste over**) | Ctrl+V |
| Paste at the playhead and move later clips along (**Paste and shift**) | Ctrl+Shift+V |
| Repeat the selection straight after itself (**Duplicate**) | Ctrl+D |

The same entries are in the **Edit** menu and in a clip's own menu. Each one is a
single undo step. A cut removes clips the way Delete does, so it closes the gap when
ripple editing is on.

A copy takes the selected clips and the clips linked to them. Pasting keeps their
spacing, their tracks and everything on them: source range, speed, effects and keys,
blend mode, opacity, sound level and envelopes, titles and transitions. Afterwards
the new clips are selected and the playhead is behind them, so pasting again
continues the row.

- **IDs.** Every pasted clip gets a new one. Clips that were linked to each other are
  linked again under a new link. A link to a clip that was not copied is dropped.
- **Transitions.** A transition belongs to the clip that comes in, so its copy keeps
  it even when the clip before it was not copied.
- **Tracks.** Clips go back to the tracks they came from. On another timeline they go
  to the tracks in the same places, counting video and audio apart. Missing tracks
  are added.
- **Track mattes.** A copy keeps its matte, and names the matte track's copy when that
  was copied too. On another timeline or in another project the paste is refused unless
  clips of the matte track were copied with it.
- **Motion tracks.** A copy of a clip that follows a tracked subject keeps the movement
  as ordinary keyframes. It is not linked to the track, so tracking again changes only
  the original.
- **Markers** are notes on the timeline and are not copied. Paste and shift moves
  them along with the clips behind the playhead.
- **The end of the timeline.** The playhead stops on the last frame. Pasting there
  adds the clips after that frame and does not replace it.
- **Duplicate** uses the free space after the selection. If there is not enough, it
  moves later clips along, so it never replaces anything.
- **Composite shots.** Clips can be pasted from one timeline to another in the project,
  and a pasted shot shows the same shot. A shot is refused inside itself, at any
  depth. Timelines with different frame rates refuse each other's clips.

Copied clips stay in the app and are not written anywhere. The system clipboard only
gets a line such as `2 clips from Kinewright`, because the window system reports a paste key
only while there is text to paste. In a text field these keys work on text. Text
selected in a label is copied as text.

Titles, colours and adjustment layers without a look can be pasted into another open
project. Clips that use media, a look or a composite shot are refused there,
because their IDs mean something else in that project.

Copied clips can use media, a look, a composite shot, or the track of a matte that was
not copied. The copy is let go when one of these leaves the project, even if something
new gets its ID. Editing one of them keeps the copy. Undoing or redoing such an edit
lets it go, and so does a new [picture size](#picture-size-and-frame-rate).

`PasteClips` puts whole clips on their tracks as one operation, so 500 clips are checked
once and undone once. It refuses IDs that are in use. It can also take clips off the same
timeline first, which moves them and keeps the automation after them. An agent uses
[`plan_paste_clips`](AGENT-EDITING-REVIEW.md#copy-and-paste-clips).

## Picture size and frame rate

**Project > Project settings...** in the editor changes the format of the whole project:
landscape, portrait and square presets, or any size with even sides from 16 to 8192
pixels. One undo brings the old format back. Before you apply a size, the dialog lists what
it does to this project.

### What a new size does

- **Placed layers.** Places and scales are stored as a share of the frame, and those
  numbers do not change. A layer 25% right of the centre stays 25% right of it, which is
  480 pixels in a 1920 pixel wide frame and 270 in a 1080 pixel wide one. The dialog
  lists each layer that does not fill the frame, with its distance from the middle and its
  size in both frames. A layer with keys shows its first frame.
- **Footage.** Footage fills the frame, so a frame of another shape would stretch it.
  **Crop instead of stretching** is on to begin with. It crops footage about its middle
  with an ordinary reframe effect, which you can then move onto the subject. A crop that
  already has the shape of the frame takes the new shape and keeps its focus and its keys.
  Footage you scaled unevenly keeps the shape it had.
- **Stills** that have the fit they were imported with are fitted again and shown whole.
- **Track mattes.** A clip and what shapes it stay in register. Because the crop enlarges
  footage, a still that shapes it, or is shaped by it, is scaled by as much instead of
  being fitted again. It can then be larger than the frame, like the footage. This holds
  while both are on screen: a clip that is switched off, or off by its keys, neither
  shapes nor is shaped.
- **Titles and captions** are laid out again in the new frame.
- **Composite shots** that have the project's old size take the new one at every depth,
  saved graphics included. Shots of another size keep it, and a resized shot inside one of
  them is cropped to the shape it had there. A shot seen only on a
  [model screen](BL1-3D-LAYERS.md#slice-2-a-phone-with-a-playing-screen) keeps its original
  size, as do shots seen only inside it. Placing the sound separately leaves that picture alone.
- **Preview, Studio and export** read the size from the project. The export dialog starts
  from it, and follows a new size or rate while it is open. A delivery preset of the
  project's own shape now exports the picture as it previews, so it has no focal point.
  Before, it replaced the crops of a project that already had that shape.

A size of the same shape, such as 3840x2160 for 1920x1080, only changes the number of
pixels.

### To check

Some things cannot follow by themselves. The dialog names each layer that has one under
**To check**, and an agent gets the same list. Each table shows the first 100 layers and
how many more there are.

| Listed as | When |
|---|---|
| Crop | cropped edges on footage that is cropped, a crop to a shape of its own or with a keyed shape, or a shape no crop can have (narrower than 1:10 or wider than 4:1) |
| Mask | a mask on footage that is cropped, or on a title, colour, adjustment or resized shot |
| Power window | the same for a colour window, and a turned window on anything that takes another shape |
| Track matte | a clip and its matte that did not move as one: they have different places, crops or keys, or the matte is a title, a colour or a resized shot |
| Text does not fit | a title or caption with more text than the new frame has room for. Preview and export cannot draw it until the text is shorter or the frame larger |
| Motion track | every layer that follows a track, or the tracked clip if none does, at any new size. A track belongs to the size it was made at, so track the subject again |

Colour keys work on the colour alone and need no check.

### Frame rate

The frame rate can change only while the project has no clips, markers, motion tracks or
synced cameras. All of those store frame numbers at the project's rate, and most would
fall between two frames at another rate. The dialog names what is in the way. There is no
conversion yet.

### The operation

`SetProjectFormat { resolution, fps, keep_shapes }` is one operation. It is always the
project's, also when it is applied inside a shot. The limits are checked when the format
changes, so a project that already has another size still opens and keeps it. An agent uses
[`set_project_format`](AGENT-EDITING-REVIEW.md#picture-size-and-frame-rate).

## Markers

Markers live on `Document` and contain an id, project-frame position, label,
and stable design-token color index. `AddMarker`, `RemoveMarker`, and
`MoveMarker` are pure, validated, non-destructive operations. The confirmation
broker does not prompt for them because they are an editorial suggestion
surface, not media removal.

The timeline ruler paints compact flags. `M` adds a marker at the playhead;
click-drag moves it; right-click or Delete removes the selected marker. Agent
guidance prefers markers over edits when the user asks for footage review.

## Snapping and renderings

Move, trim, marker, and playhead drags snap within an 8-screen-point tolerance.
Targets are the playhead, markers, and clip edges from all tracks. Ruler
ticks are visual guides only. Alt bypasses snapping during a drag. The accent
guide and diamond show where the edit will land.

`get_timeline_state` reports marker and link-group counts, compact link member
lists, and marker position, token index, and label lines.

## Project-format compatibility

This is an additive project-format change and does not require a version bump.
`Clip.link` defaults to `None` when absent and is omitted when empty;
`Document.markers` defaults to an empty list and is omitted when empty. The
pre-M13 fixture in `crates/kinewright-core/tests/fixtures` proves that an old
project JSON document loads, validates, and reserializes without either field.
