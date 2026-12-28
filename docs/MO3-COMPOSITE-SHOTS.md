# MO3: composite shots

A composite shot is a timeline used as a clip. You select clips and turn them into a
shot, or start an empty one. It then trims, moves, fades, grades and takes effects like
any other clip, and you can open it to work on its layers. HitFilm built its editor
around this idea; the [roadmap](ROADMAP-AND-WORKFLOWS.md#1-composite-shots-mo3) says why
it comes first here.

This page is the design as built. It replaces the resolver refactor that
[MO0 §4](MO0-MOTION-PROGRAMME.md) planned.

## The model

`Document.composites` holds every shot. A `CompositeShot` has everything a timeline has:
tracks, markers, an audio mix, a frame rate, a size and a duration. A clip shows one
through `ClipContent::Composite(id)`.

**Opening a shot is a swap.** `Document::opened_at(id)` returns the project with the
shot's timeline in the document's own fields and the main timeline parked in the shot's
place, under the reserved id `MAIN_TIMELINE` (0). `Document.opened` says which shot is
open and is never saved. Code that reads or edits `document.tracks` therefore works
inside a shot without knowing shots exist. That is why this did not need a resolver.

Rules the core enforces:

- Clip, link and track ids are unique across the whole project, so an id names one thing.
  Use `next_clip_id`, `next_link_id`, `next_track_id` and `next_composite_id`.
- A shot cannot contain itself, at any depth. Shots nest at most 8 deep, counting the
  innermost, and that holds for shots nothing shows yet.
- One frame of a shot may stack at most 1,024 layers, counting those of the shots in it.
- The shots on one timeline may come to at most 100,000 clips, counting a shot again
  wherever it is used. Ten shots of ten clips, nested eight deep, would otherwise be a
  tiny file that comes to a hundred million.
- A shot cannot be removed while a clip shows it.
- The media pool, looks and catalog belong to the project and are shared by every shot.

Three ways to walk a project, and when each is right:

| Question | Use |
|---|---|
| What is on the timeline I am at? | `document.tracks` |
| What does this timeline show or play, shots included? | `reachable_tracks()` |
| What does the project hold or refer to anywhere? | `every_track()`, `every_clip()` |

## Editing

| Operation | What it does |
|---|---|
| `AddComposite` | an empty shot with this timeline's rate and size |
| `RenameComposite`, `RemoveComposite` | as named; removing refuses while it is used |
| `AddCompositeClip` | shows a shot on a video track, or plays its sound on an audio track |
| `MakeComposite` | moves the chosen clips into a new shot and shows it where they were |
| `BreakComposite` | replaces a shot's clips with copies of its contents; the shot stays |
| `InComposite` | applies any one operation inside a shot |

Every operation in the editor's history is relative to the main timeline. An edit made
while a shot is open is the ordinary operation wrapped with `operation.inside(shot)`.
Code that asks what an operation does should look at `operation.edit()`, which unwraps it.

**Make** keeps clip ids, timing, effects and order.

- The shot goes on a chosen track if it can stay above and below everything its clips
  did there, and otherwise on a new track between the ones they were on. If a layer you
  left out sat between two you chose, no place is right and the shot goes on top.
- If every chosen track with sound had the same level, pan and bus, the shot uses them
  outside. Otherwise each track's mix moves into the shot with it.
- It refuses, saying why, when music that ducks under a voice would be separated from
  that voice. Choose both or neither.
- A clip and the clips that shape it as a [track matte](MO5-MATTES-AND-KEYS.md#editing-around-a-matte)
  go in together, or it refuses.
- A bus with a compressor that also serves tracks you left out reacts slightly
  differently once the mix has moved inside, because it no longer hears them.

**Break** replaces each chosen clip with copies of what it showed.

- It refuses, saying why, when copies could not reproduce the clip: an effect, a speed
  change, a blend mode or a volume of its own, an edge that cuts through a fade inside,
  audio buses inside, a track matte of its own, or a frame rate or size that differs from
  the timeline's.
- Blend modes and adjustments inside the shot reach what lies below once it is broken.
- Level automation is cut at the clip's edge, to within 0.1 dB.
- Where the clip ran past the shot's contents, nothing is left.

A shot's clips keep their length when its contents change. Past the end of the contents a
clip shows nothing and is silent, once the shot's own effects have rung out. The editor does not limit how long a shot's contents
may be.

Splitting a speed-changed shot cuts on the frame that plays there, and slipping one never
changes its length. Recordings can be a frame off in both cases and stay that way: saved
histories are checked by applying their edits again, so an edit's result cannot change.

### In the editor

| To | Do this |
|---|---|
| Select several clips | Ctrl-click, drag a box, or Ctrl+A |
| Make a shot | Ctrl+G, or right-click the clips |
| Start an empty one | **New shot** in the media bin |
| Open one | double-click its clip or its card in the bin |
| Reuse the same shot | **Add to timeline** on its card |
| Move clips in or out | [cut and paste them](M13-EDITING-ERGONOMICS.md#copy-cut-paste-and-duplicate) |
| Name the words and colours that can change in a copy | [**Template fields…** on the shot's card](AGENT-EDITING-REVIEW.md#choose-what-changes-for-each-guest) |
| Give another guest an independent lower third | [**Use as template…** on a title shot](AGENT-EDITING-REVIEW.md#reuse-a-lower-third-with-a-new-name) |
| Step back out | Ctrl+Up, or the path above the timeline |
| Break one apart | right-click it, or use the Inspector |

Opening a shot keeps the playhead on the same moment, and undo works across shots. A
project is always saved from its main timeline, whichever shot is open. Studio and its
versions work on the main timeline, so going there steps out first.

### For an agent

`get_timeline_state` lists the shots and `get_composite_shot` shows what is inside one,
with a frame of it on its own. The operations above go through `prepare_edit_plan` like
any other. A tool that only reads the main timeline says so when a shot is on it, and one
asked about a clip inside a shot names the shot. Removing something inside a shot asks
first, as it does outside.

An edit to a layer affects every use of the shot, so the agent needs permission
for each clip that shows it and for each of those tracks. Changing the list
of editable fields leaves every picture and sound intact. That edit requires
permission for the shot and its `composite.template_fields` field.

Studio's editing agents have these operations too, and read a shot's contents in their
timeline evidence. The default Studio scope reserves IDs for up to 8 new shots, 16 tracks
and 64 clips. Projects close to the scope limit may have fewer available IDs.

An editor can move a graded clip into a shot with its effects intact. The default scope
does not grant permission to tune those effects or create new ones, including copies
produced by splitting a graded clip.

### In a Studio version review

Version review follows every clip that shows a shot, including shots inside shots and a
shot used more than once. Each place a recording is seen or heard gets its own entry with
its time in the export. A disabled clip, a muted track and the part of a clip that runs
past its shot's contents get none. A frame that only such an empty part covers is
reported as a hole.

| Inside a shot | What the review does |
| --- | --- |
| Sound at a fixed level | Compares it with the recording, through the levels and pans at each depth. Speech is checked word by word. |
| Sound with a fade, volume or pan automation, an audio effect, ducking or an enable curve | Leaves it unchecked and says why. The version cannot be sealed. |
| Picture | The report marks frames as skipped with the reason `CompositeShot` and sends them to visual review. It still checks edit timing. A one or two frame cutaway over another layer can trigger a flash finding. |
| A caption, title or image card | Compares it with the exported file at each place the shot is used, as on the main timeline, and applies the usual delivery rules to its text. |

The review follows a graphic out of its shots through each clip's crop, position, scale,
rotation, opacity, keys and transition. It then draws the frame with and without the
graphic and compares both with the export. A graphic that is missing, wrong, moved, early,
late or hidden fails the overlay row. If a layer in your own edit hides it, the review
names that layer.

A [mask, chroma key or track matte](MO5-MATTES-AND-KEYS.md) can cut away part of the graphic,
on its own clip or on a shot around it. Studio compares the part that shows.
If a mask or matte closes for a frame, extra letters showing through in the export can
still block a pass. When enough of the cue is visible to check, Studio marks
the span of the unexpected pixels. Otherwise the whole cue stays unverified.

Just before and after the cue, Studio checks the visible letters against the
background and looks for stray pixels across the whole graphic area. It keeps
the mask, key and matte on the timing reference. A name hidden throughout the cue,
or indistinguishable from the background at an edge, stays unverified.
When only one frame beside the cue differs too much to verify, Studio
points to that frame. If both edges differ, the range spans both. If the
cue itself is too faint to measure, the range includes the cue and the
affected edge.
For a rectangular wipe, Studio favours frames where more of the mask is
open, including a mask on a non-inverted matte. A matte that hides
the letters at an edge can still leave timing unverified. If the matte shows
on its own outside the cue, the letters must stand out against both the matte
and the picture behind it.
If the background differs too much to estimate compression noise reliably,
Studio cannot use that estimate to excuse a colour change or to conclude
that an adjustment layer hid the letters.

The standalone reference still leaves out graphics with these treatments and says why.
The decoded still shows the actual export. If a sampled reference omits a
graphic, the separate visual judgment stays unknown and the version cannot
be sealed, even if the export comparison passes. The visual review names
the first sampled frame affected and includes the text when it can identify it.

Some graphics cannot be compared fairly. The row is then unknown, the version cannot be
sealed, and the report gives one of these reasons:

- The graphic, a shot around it, or a layer above it inside a shot uses a blend mode.
- An adjustment layer is above it inside a shot. An adjustment layer on the main timeline
  that only changes colour is fine.
- The graphic or a shot around it uses a reframe.
- The graphic or a shot around it sits on a track used as a matte. Studio leaves
  the whole use unchecked even when the track supplies the matte at another time.
- A track matte has a gap that hides a graphic inside a shot for part of that use.
  Studio can still check a second use starting after the gap.
- A layer above it moves with a push, or an adjustment layer above the shot moves or
  reshapes the picture.
- It is too faint, too small or too covered to tell from the picture behind it.

A layer with a track matte above a graphic is compared like any other layer above it.

In these cases, change the treatment, or break the shot apart and check the graphic on the
main timeline. If the graphic supplies a matte, it stays unchecked there too.

**Versions** shows the export as two coloured strips, one for the graphics and one for the
picture, with a count of each result. Open **All checked and skipped parts** for the times,
names and reasons. **Show** goes to that time in the editor, opens the shot and selects the
layer. The same list stays with a sealed version. Versions sealed before this list existed
open as before, without it. An older Kinewright refuses to open a project, with or without
composite shots, once one of its reviews has this list.

A version whose whole picture is inside shots has no frame to measure sync against, so
its sync stays unmeasured if it also has sound. To get a sealed review in that case, break
the shot apart first.

## Picture

A shot's layers are drawn together into a transparent picture of their own, which then
goes through the clip's effects, transition and blend mode like a decoded frame.

- **A shot looks like its layers did flat**, to one step of the half-float working frame,
  as long as none of those layers blends with something left outside.
- **Blend modes and adjustments inside a shot stop at its edge.** They act on the shot's
  own layers and never on what lies below the shot. An adjustment that only changes
  colour leaves the shot's transparency alone; one that moves or blurs the picture moves
  or blurs its transparency too.
- A shot is drawn at the size it was authored, scaled as the timeline around it is.
- A layer that overflows inside a shot refuses the frame and names the clip showing it.
- **Exporting another shape lays a shot out again.** A vertical or square version crops
  the footage inside a shot and sets its titles for the new frame, as it does flat. A shot
  whose shape differs from the project's is cropped like footage instead, and so is one
  whose clip has a reframe animated by hand for that shape.
- A [model screen](BL1-3D-LAYERS.md#slice-2-a-phone-with-a-playing-screen) plays a shot's
  picture without its sound. The picture follows the model's source time and stays in its
  original shape on portrait or square export if it appears only on screens. You can place the
  shot on an audio track to hear it without changing the screen layout.

## Sound

The mixer plays the sound of media on video tracks as well as audio tracks, except where a
clip is there for its picture only because its sound is on a clip of its own. So a shot's
clip on a video track plays what the shot's video tracks would, and its clip on an audio
track plays what the shot's audio tracks would. Together they play exactly what the flat
timeline did, and nothing twice.

The shot's own levels, pans, buses and master apply inside it, before the clip's gain and
fades. A clip whose speed is changed is silent, as any clip is.

- A bus inside a shot can duck picture-track sound under an audio track, or the reverse.
  Each of the two clips mixes the other kind's tracks as well, only to listen to them.
- Picture and sound come out of two clips, so they go through the shot's effects apart. A
  compressor or limiter that serves both kinds of track inside a shot works on each by
  itself, and is a little gentler than when the shot is open.
- At frame rates like 29.97, where a frame is not a whole number of samples, a clip inside
  a shot can start or end one sample away from where it would flat. Splits and trims of
  ordinary clips round the same way.
- A shot is not limited. Only the timeline that is playing has the limiter at its end, so
  a loud shot turned down outside is not distorted first.
- If the project uses the constant-power pan law and a chosen track is panned, the law
  applies inside the shot too, and Make sets the shot's track to +3 dB to make up for it.
  That matches in stereo. Mono output comes out 3 dB louder.

## What only looks at the timeline you are on

The [range review](AGENT-EDITING-REVIEW.md#trace-a-word-to-its-source) follows
sound and cached words through each use of a shot. Its clip paths identify
what played. Open the shot before editing the underlying recording.

The editable transcript, silences, scene changes, beats and the dialogue checks cover the recordings
on the timeline that is open, not those inside its shots. The review of a finished export
and the matte tools do the same. Open the shot to use them on its clips.

## Layer parenting

A clip can follow another clip of its timeline. It then moves, turns and scales with it,
as a hand does with an arm.

### The link

`Clip.parent` is empty or a `ParentLink`:

| Field | Meaning |
|---|---|
| `clip` | the clip that is followed, on a video track of the same timeline |
| `offset` | a fixed turn, scale and shift between the two, in whole billionths |

`SetClipParent { clip, parent, keep_at }` sets the link, and a null `parent` clears it.
`keep_at` is a frame at which the clip stays where it is on screen. The difference goes
into `offset`, so the clip's own values and keys never change. Clearing a parent that moved
leaves an offset with no clip. Without `keep_at` any offset is dropped and the clip may jump,
unless the edit gives an `offset` of its own, as a copy of a graphic does.

An empty link is not saved, so a project without one is written exactly as before. A project
with one needs file format 2, which an older Kinewright refuses to open.

These rules hold for an edit and when a project is opened:

- The parent is on a video track of the same timeline. A missing one is refused.
- Links cannot loop, and at most 16 parents can follow one another.
- An offset has to leave the picture some size, and cannot mirror it.

### What is inherited

The child takes the position, rotation and scale of its parent's `transform`, with its keys.
It does not take opacity, effects, transitions, blend mode or the enable switch. Titles
move as whole pictures.

A parent also counts outside its own time on the timeline, where its first or last key
holds. Trimming a parent, turning it off or making it shorter than its child therefore
moves nothing.

A turn under a parent with different width and height scales makes the child lean. That is
what the same layers do on paper, and it is not corrected.

### Editing around a parent

| Edit | What happens |
|---|---|
| Delete a parent in the editor | its children stay where they are at the playhead, in the same undo step, and the status line says how many no longer follow it |
| Delete a parent with an operation | refused with `MissingClipParent` until its children are free |
| Delete several, with or without closing the gap | as for deleting one, for the children of all of them |
| Cover a parent by a drop, a paste or a Source edit | as for deleting it |
| Delete a track with a parent on it, or break apart a shot that others follow | as for deleting it |
| Cut a whole parent with its words | the same, except that the children stay where they are when the cut starts |
| Split a parent | children that start at the cut or later follow the right part; the others stay with the left one. Both parts move alike, so nothing moves |
| Split a child | both parts follow the parent; when it was cut there too, each follows its own part |
| Delete or cover one part of a split parent | its children follow a part that is left, by the rule below |
| Trim a parent or a child | nothing moves |
| Move a parent or a child in time | they are carried by other keys than before; the status line, and `preview.out_of_step` in an agent's plan, say which. The check skips spans with constant values and can flag a layer for review when a comparison would take too long |
| Copy both | the copy of the child follows the copy of the parent |
| Copy a child alone | the copy follows the same parent; on another timeline or in another project the paste is refused, saying why |
| Copy a clip's attributes | the parent of the clip pasted onto is left alone |
| Move a child to an audio track | its parent is cleared |
| Move a parent to an audio track | refused, also in the editor |
| Make a composite shot | a clip and what it follows go in together, or it is refused |
| Break a composite shot | the copies follow each other; refused when the shot's own clip has a parent. When others follow that clip, see deleting a parent |
| Copy a graphic | the layers of the copy follow the copy's own layers. A new length is refused when a followed layer has keys outside its own time |
| Change the picture size | placed layers keep their place, and clips with a link are listed [to check](M13-EDITING-ERGONOMICS.md#to-check) |

A part of a split parent takes over from a lost part only when all of this holds:

- It was there before the edit. A clip that is being pasted never takes over.
- It is on the same track, and shows the same thing.
- It touches the lost part on the timeline and also in its source.
- The two move alike, apart from what a split itself changes.

Parts that were moved apart are separate clips. When one of them goes, an operation is
refused and the editor lets its children go. Clips that go in one edit are handed over
together: when the first two of three parts are deleted, the third takes over from both.

### In the editor

Choose a clip under **Parent** in the Inspector. The list leaves out clips that would
make a loop or too long a chain. The child stays where it is at the playhead, and its
clip on the timeline says "Parent:" with the track and name of that clip. **Reset
offset** puts the child where its own values alone place it.

Dragging a child in the viewer follows the pointer, also under a turned or scaled parent.
The outline, the corner handles and the matte windows are drawn where the parents carry
them.

**+ Layer**, then **New controller**, adds a clip that carries others and has no picture. It
is a solid with its opacity at 0, so it needs no clip kind of its own and is never in an
export. While it is selected the viewer shows it as a small cross, which can be dragged.

### For an agent

`set_clip_parent` goes through `prepare_edit_plan` like any other edit. The timeline listing
shows ` parent=clip:3` after a clip that has one, and ` parent=clip:3,offset` when a fixed
offset places it. A scoped editor needs permission for the clip and for its parent. It also
needs permission for every layer that a change to a parent moves. Studio checks between
keys too, since timing changes can move a layer for a single frame. If a long animation
takes too much work to compare, Studio requires permission for that layer as well.
A split or a deletion that only gives a layer another part to follow, and moves nothing,
does not need it. A solo
render keeps a clip where its parents carry it. The tools that track something in the
picture or pin a graphic to it refuse a clip with a parent, because they work out where it
is from its own values.

Studio's version review follows a graphic through its parents as it does through a shot,
frame by frame when a parent has keys. It does the same for an adjustment that follows
something. The parents count towards the review's limit on work. The check for text that
overlaps in a copied graphic also looks where the parents put each title. A
comment drawn on a carried picture keeps its frame, but its place on the picture is not
mapped to another version.

### How it is worked out

Core works out where the parents take a layer, in whole numbers with 40 bits after the
point. Preview, playback, export, the picture size planner and the version review all ask
it. The renderer gets six numbers and applies them after the layer's own transform, so a
layer that follows nothing is sampled exactly as before.

## Checks

| Where | What it holds |
|---|---|
| `crates/kinewright-core/tests/mo3_core.rs` | where Make puts a shot, the sound mix, Break, limits, history |
| `crates/kinewright-project/tests/kernel_contracts/mo3_core.rs` | every operation, through undo and reload |
| `crates/kinewright-media/src/mo3_fixtures.rs` | picture, starting with the flat comparison over seven layers |
| `crates/kinewright-media/src/mo3_sound_fixtures.rs` | sound, exported and live, against the flat mix |
| `crates/kinewright-core/tests/parenting_core.rs` | links through every edit and undo, who takes over after a cut, thousands of random chains against a slow version, and the time taken with many parents |
| `crates/kinewright-media/src/parenting_fixtures.rs` | the picture of carried layers against a separate CPU version, an arm of three layers, exported and in a shot |
| `crates/kinewright-project/tests/parents_project.rs` | saving links, and refusing a broken file |
| `crates/kinewright-app/src/parent_ui_tests.rs` | the picker, letting go on every way to delete or cover a clip, controllers, dragging under a turned parent |
| `crates/kinewright-app/src/timeline_ui/drag/tests/parents.rs` | dropping a clip on one that others follow |
| `crates/kinewright-agent/src/writer_host/review_expectations/tests/carried.rs` | the version review of carried titles and adjustments |
| `crates/kinewright-agent/src/orchestration/policy/tests/followers.rs` | what a scoped agent may move |
| `crates/kinewright-agent/tests/mcp_server/layer_parenting.rs` | an agent linking layers and being told what it breaks |

Playback speed is measured by hand, because it depends on the machine:

```bash
cargo test --release -p kinewright-media --lib mo3_a_shot_plays -- --ignored --nocapture
```

On Riel's laptop on 2026-12-21, one 720p preview frame of three 1080p videos with blends,
push transitions and a grade took 19.0 ms flat, 20.9 ms as a shot, and 21.5 ms as a shot
inside a shot. Decoding is not in those times. It does not change, because a shot asks the
readers for the same frames.
