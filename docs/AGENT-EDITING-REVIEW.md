# Editing with Kinewright as the primary agent

Engineering assessment, December 2026. The first part of the
[product brief](PRODUCT-BRIEF-2026-10.md) workflow is ready to try. The
acceptance edit is a dialogue scene with a graphic, a sound edit and a revision.

## Where the editor stands

Kinewright already has an important property for professional work. A cut,
a grade and a composite shot remain editable by both the person and the
agent. The editor can show the change, undo it and reopen the project. Keep
the Rust document and renderer authoritative. An assistant that hands back
a flattened movie loses much of what makes this editor valuable.

My biggest limitation as the editor is judging the result in time. A contact
sheet can show that a reaction shot exists. Choosing whether to cut to it
before the last word, on the word or just after it takes the performance,
the surrounding silence and the picture together.

| What I can use today | Where I lose information |
| --- | --- |
| The ordinary agent can [audition a range](#audition-a-range) of source, program or proposed edit with sound. | The installed Codex CLI carries ordered pictures and a separate WAV. For every frame, request up to 48 frames or 24 per cut in a comparison. |
| Studio keeps evidence tied to a revision, and its reviewer can request decoded stills from an output. | The Studio [source evidence reader](../crates/kinewright-agent/src/writer_host/task_context.rs) returns at most 2,048 bytes per frame or audio sample. For common YUV footage this is a prefix of the first plane. At 48 kHz stereo float it is about 5 ms of audio. These are useful decode checks. They cannot convey a performance. |
| Range review follows picture, sound and cached words through nested shots. | [Studio version review](../crates/kinewright-agent/src/writer_host/review_expectations.rs) follows shots too, but [does not compare their picture with its sources](MO3-COMPOSITE-SHOTS.md#in-a-studio-version-review). Open the shot to [edit its transcript or inspect its beats](MO3-COMPOSITE-SHOTS.md). |
| A prepared plan can be checked against a project revision and applied as one undo step. The editor can [loop a branch against the live edit](#compare-two-cuts-in-the-desktop-editor) before merging. | The desktop player needs a branch or two retained Studio versions. A plan that exists only as a preview is available through the agent’s range review. |

### What I verified locally

I used two synthetic recordings to make a three-second cut at 30 fps.
I linked each picture to its sound, overwrote the middle second of one
recording with the other, then saved both a flat timeline and a version
grouped into a shot. I reopened and exported each with `kinewright-eval`.
An independent FFmpeg decode found the intended picture and tone in all
90 frame intervals of each export. The two decoded mono mixes matched
sample for sample at 48 kHz. Each section was within 0.03 dB of its source.

That checks timing and audio routing for this edit. It leaves real-time
playback under load, the quality of a performance edit and the agent's
ability to receive that performance as separate questions. The
[overwrite tests](../crates/kinewright-core/tests/linked_sound_core.rs)
and [mix comparisons](../crates/kinewright-media/src/mo3_sound_fixtures.rs)
cover the underlying behavior in the workspace suite.

## Trim on the timeline

Pick a tool at the left of the timeline toolbar or press its shortcut.
Watch the clip edges and frame count while you drag. Release to apply
the edit in one undo step, or press **Esc** to cancel.

| Tool | Gesture | What changes |
| --- | --- | --- |
| **N** Roll | Drag either edge where two clips meet. | The cut moves. One clip gets longer and the other gets shorter. |
| **Y** Slip | Drag a clip right for earlier source frames or left for later ones. | The source In and Out change. The clip stays in its slot. |
| **U** Slide | Drag a clip that touches a neighbor on each side. | The clip moves with its source intact. Its neighbors trim to fit. |
| **V** Select | Drag a clip or one of its edges. | Return to ordinary moves and edge trims. |

For a **J-cut**, press **N**, hold **Shift** and drag the audio cut left
so the next voice starts before the picture changes. Drag it right for
an **L-cut** so the outgoing voice carries over the next shot. The clips
stay linked. Roll either cut again without Shift to move both by the same
number of frames and keep the offset.

When a picture-only cutaway interrupts an interview, use **U** to slide
the cutaway without moving the sound. If both interview segments overlap
their linked, continuous sound, **Y** on either segment slips all three
clips together. This also works when a J-cut or L-cut shortens the overlap
at one end. If you cut picture and sound together before adding the
cutaway, you can slip the dialogue under it independently.

Check the clip count in the Slip readout before releasing. Some transcript
edits leave several pieces with the same link. To match pieces across
tracks, Slip and Slide look for an overlap of at least three quarters
of the shorter piece. For an unmatched piece, they also check whether
overlapping clips play the same source frames in sync. A single linked
pair stays together even if offset.

Hold **Alt** to bypass snapping during a roll or slide. If a trim would
run past the available media or land between source frames at a different
frame rate, the timeline explains why it cannot apply the edit.

## Copy and paste clips

People use [the clipboard keys](M13-EDITING-ERGONOMICS.md#copy-cut-paste-and-duplicate).
An agent calls `plan_paste_clips` through `invoke_capability`. This prepares copies of
two linked clips at frame 300 of composite shot 2:

```json
{
  "expected_revision": 7,
  "clips": [4, 5],
  "at": 300,
  "to_composite": 2
}
```

List linked picture and sound together, because a link to a clip that is not in the list
is dropped. A clip with a track matte needs clips of its matte track in the list when it
goes to another timeline. Leave out `to_composite` to stay on the clips' own timeline, or pass 0 for
the main one. `mode` is `overwrite` unless you ask for `insert`, which moves later
clips along. `cut` also removes the originals, and the person is asked first. A cut to
another timeline can make the first one shorter, and its automation is then cut to the
new end.

The answer lists the new clip IDs, any tracks it adds, and the clips it replaces
(`replaced_clips`) or cuts into (`shortened_clips`). Commit `prepared_edit_plan` with
`commit_edit_plan`.

## Picture size and frame rate

`get_timeline_state` starts with the project's size and rate. `set_project_format` changes
them, on its own or in a prepared plan:

```json
{
  "op": "set_project_format",
  "resolution": [1080, 1920],
  "fps": {"numerator": 30, "denominator": 1},
  "keep_shapes": true
}
```

Send both values, and repeat the one that stays. Without `keep_shapes`, footage is stretched
over a frame of another shape. The preview of the prepared plan has a `size_change` with the
clips this crops or stretches, the layers that move with their place and size in pixels
before and after, and what `to_check` afterwards. It is left out when no step changes the
size. Each list has a `total` and at most 100 entries.

A plan can change the size more than once. Each step is then compared with the project as
the steps before it leave it, so clips the plan adds count too. A clip is listed once for
each thing that happens to it: one that is cropped by a first step and stretched by a second
is in both `cropped_or_fitted_clips` and `stretched_clips`. A moved layer has its place
before the first change and after the last.

When the project has clips, the person is asked before the format changes, with the old and
the new one named. They are asked as well about a plan that changes the format and changes it
back, because crops and new shot sizes stay. The rate is refused, with the reason,
while the project has clips or anything else that counts frames. See
[what a new size does](M13-EDITING-ERGONOMICS.md#picture-size-and-frame-rate). Studio tasks
cannot change the format, and an investigator cannot propose it.

## Loop an edit point

In the desktop editor, park the playhead near a cut and press
**Shift+Space** or click **Loop Cut**. The monitor repeats one second
before and after the nearest clip edge on any track. The gold line marks
the cut. The white line follows playback. Your playhead and In and Out
marks stay in place.

To judge a J-cut, press **N** and Shift-drag the audio edge to the left.
While you drag, you hear the last committed edit. Release to prepare the
new picture and mix. If an agent is rendering a review, the loop waits
for it to finish. The loop follows the same clip edge through trims
and undo. If you paused, the new preview opens on the cut. If you
removed that edge, the loop stops.

| To do this | Use |
| --- | --- |
| Move between the audio and picture cuts | **Up** for the previous edge or **Down** for the next. Edges at the same time count once. |
| Hear more of one side | Set **Before** and **After** independently to 0.5, 1, or 2 seconds. |
| Pause on the cut | Click the signed frame count next to the timecode. |
| Inspect a frame | Drag on the waveform or press **Left** or **Right** to pause and step. |
| Pause or resume | Press **Space**. |
| Return to the parked playhead | Press **Esc** or **Shift+Space**, or click **Exit**. Click the ruler or empty track space to exit and seek there. |

Choose an edge inside the timeline. Gap edges count, but the start and
end of the sequence do not. At a shared edge, select the clip you want
the loop to follow before you start. Each side fits within the timeline
and holds up to 120 whole frames. Playback requires an audio output.

## Cut between synced cameras

Record an event on several cameras, and a sound recorder if you have one.
In the media bin, **Ctrl**+click the recordings and choose **Sync** under
**Synced cameras**. Kinewright listens to all of them and finds where each
one starts against the longest recording with sound.

Check the result before you save:

| Column | What it tells you |
| --- | --- |
| **Angle name** | The name the angle strip shows. Each angle needs its own. |
| **Starts at** | The measured offset in project frames. Use **−** and **+** to nudge it by one frame, or type a number. |
| **Match by sound** | How far the best place stands clear of the next best one. 0% is a tie, and 100% means that nothing else fits at all. |

A recording is left out, with the reason, in these cases. Tick it to set its
offset by hand.

- It has no sound, or the two share less than three seconds of it.
- No place stands out. Loops, steady tones, silence and a single bang fit in
  more than one place, so they are refused.
  A loop is only recognised when one recording holds two whole rounds of it.
  With less, the offset can be a round out, so check it by hand.
- Its clock runs fast or slow enough that one offset cannot hold from start
  to end.
- It is longer than 5 hours.

Kinewright does not correct clock drift. For clocks that run apart, the
offset is right at the middle of the shared sound.

The offset follows the sound that reached each camera. Sound takes about
3 ms to travel a metre, so a camera 11 metres from the speaker is placed one
frame early at 30 fps. Nudge it later if the picture matters more.

Under **Synced cameras** in the media bin, choose a picture and a sound and
then **Add to timeline**. The picture goes on the first video track and the
sound runs under it on the first audio track, after the last clip. They are
not linked, so cuts in the picture leave the sound alone. **Adjust…** opens
the saved offsets and names again.

### Switch angles

The strip above the tracks shows every camera at the playhead, with its
number and name. The camera on the timeline is outlined. A camera that was
not recording at that moment says so, and refuses a cut there. The number
keys work while the strip is on screen and no window is open. The pictures
refresh when the playhead stops.

| To do this | Use |
| --- | --- |
| Cut to a camera at the playhead | Click it, or press its number from **1** to **9**. It shows until the next cut. |
| Change the camera of the current shot | **Shift**+click it, or press **Shift** and its number. No cut is added. |

Each switch is one undo step. The new shot is an ordinary clip that you can
roll, slip, trim or delete. Its effects, their keys and the transition into
the shot stay. A motion track on the shot still follows the old picture,
and the strip says so.

If a camera stops recording before the next cut, the camera before it comes
back at that point. When cameras run at different frame rates, some cuts
cannot land on the exact frame. The cut then moves to the nearest frame
where both cameras have a whole frame, and the strip says by how much. If
there is none close by, the cut is refused. A moved cut at the start of a
shot leaves a frame or two of the old camera.

A switch never adds sound. A camera with its own microphone stays silent
when it takes over from one without.

A shot that plays its own sound cannot be switched, because the sound would
change with it. Put the sound on an audio track first. A cut inside a
running transition is refused too.

The sound under the pictures keeps every cut in sync. Without it, each shot
is placed from the one before it, so cameras at different frame rates can
drift by a frame over many cuts.

### Switch angles as an agent

Read the sync group's angle names from `get_timeline_state`, then call
`plan_angle_cuts` through `invoke_capability`. It works on the main timeline.

```json
{
  "expected_revision": 12,
  "cuts": [
    {"at": 240, "angle": "Close"},
    {"at": 410, "angle": "Wide"},
    {"at": 500, "angle": "2", "whole_shot": true}
  ]
}
```

Name an angle, or give its number counted over the cameras from 1. The cuts
are made in order. One that cannot be made refuses the whole list and names
its place. The reply gives each switch's `start`, `end`, `source_in` and
`notes`, with a `prepared_edit_plan` to review and commit as one undo step.

## Place a sound effect on a cut

In an ordinary project, choose **File → Import sound to bin…** to add an
audio file without appending a clip. Select it in the bin, park the playhead
on the cut and choose **Place sound at playhead…** in the Source panel.
Choose the timing for **Impact in file** and **Fade out**.

- **Frames** starts the clip on the nearest frame. Enter the impact in
  milliseconds and the fade in frames. The dialog shows any timing error.
- **Samples · 48 kHz** aligns the hit with the first sample of the playhead
  frame. Enter both values in samples. Wait for the editor to measure the
  verified recording. The start and hit positions are timeline samples.

Leave the impact at zero for a sound that starts on the hit. Adjust gain
and choose **Place sound**. Leave room before the cut for the lead-in.
The tail can lengthen the timeline. Undo removes the placement and any
new SFX track.

In the editor you can also place a sound inside an open shot. The agent
plans on the main timeline with `plan_sound_cue` through `invoke_capability`. Supply
`expected_revision`, `asset_id` and one `target`. Use `{"frame":60}`,
`{"marker_id":7}` or `{"clip_id":2,"clip_local_frame":0}` for the start
of clip 2. A hit 100 ms into the file has `impact_sample: 4800` on the
48 kHz mix clock. At 30 fps the clip starts three frames before the target.
For sample placement, set `"exact": true` and use `fade_out_samples`
instead of `fade_out_frames`. At 30 fps, a hit at sample 2304 for frame
65 starts at `placement.at_sample` 101696 and lands at `target_sample`
104000. Frame placement puts that hit 704 samples late. Exact placement
requires the impact inside the decoded file, a start at or after zero and
an enabled, normal-speed clip for a clip-local target.

Positive `alignment_error_samples` means late. Gain defaults to −14 dB.
An optional `track_id` must identify an audible audio track with room for
the whole file. Otherwise the planner reuses a free, audible SFX track or
adds one. Audition the prepared plan with `get_review_range` before
`commit_edit_plan`.

## Change speed within a clip

Turn on **Speed** in the timeline toolbar to draw each clip's speed as a line. Drag the line
to change a stretch's speed, click it to add a point, and drag one half of a jump away from
the other to make a ramp. **Freeze** and **Reverse** are in the inspector. The clip is silent
while it has a speed line. [MO4](MO4-SPEED-RAMPS.md) has the rules.

An agent plans slow motion around one moment with `plan_speed_ramp`, through
`invoke_capability`:

```json
{
  "expected_revision": 12,
  "clip_id": 4,
  "moment": 310,
  "slow_percent": 25,
  "slow_frames": 48,
  "ramp_in_frames": 10,
  "ramp_out_frames": 16,
  "blend": true
}
```

It returns a prepared plan with the exact operations, where the picture from frame 310 lands,
and the clip's new length. Linked sound follows and later clips move when the clip needs room.
Nothing changes until `commit_edit_plan`.

## Animate a clip

Select a clip on a video track. Choose **Inspector** above the monitors to keep
Program visible as you edit. Scroll to **Motion** and choose **Plan move…**.
The same controls work on footage, stills, titles, solids and composite shots.

1. Choose a behaviour. Fade and slide can enter or exit. Drift moves on two
   axes. Spin makes one turn. Pulse, bounce and wiggle return to their starting
   values. Use **Strength** to scale the movement where available. Set a
   **Seed** to vary a wiggle and repeat it on another clip.
2. For a cue such as a hand movement, turn on **Set first and last frame**.
   Both numbers are inclusive and relative to the clip. The first frame is 0.
   Pulse needs at least 3 frames, bounce 5 and wiggle 7.
3. Check the affected channels and frames. **Replace** rewrites each affected
   curve, including keys outside the chosen interval. Leave it off to protect
   existing work.
4. Choose **Apply**. The move becomes ordinary keyframes in one undo step.
   Adjust individual keys in the inspector. A move holds its first and last
   values outside the interval.

### Shape the curve

Choose **Keyed only** to hide static channels. Choose **Graph** on a keyed
numeric parameter. The horizontal axis shows the frame within the clip.
The vertical axis shows the value. Toggle **Fit keys** to zoom in on a
short move or return to the full clip.

- Drag a diamond to change its time and value. Hold **Shift** to move on
  one axis. Release to commit the drag in one undo step and update Program.
- Click between keys to select a segment. Choose an easing preset or
  **Bézier**, then drag the round handles. **Out** and **In** also accept
  percentages of elapsed time and of the change in value.
- Double-click the plot to insert a key at the curve's current value.
  Use the key's row for exact numbers. To remove a key, click its diamond
  and press **Delete** while the graph has focus.

Projects with custom Bézier keys need a version of Kinewright that can
read those keys. The five earlier interpolation modes still work.

### Track a graphic

Place a title, image, or composite shot above the footage. On the first frame
of the graphic, position it where you want it relative to the subject. For a
callout above a runner, put the text above their head. The source clip must
stay enabled for the full graphic on the same timeline. Put adjustments
that change framing above both layers so they move together.

1. Select the graphic and open **Inspector → Motion → Plan move… → Track**.
   Choose the footage under **Follow in**. The preview isolates that layer.
2. Keep position alone for a label that stays upright at a fixed size.
   Select **Scale** to match changes in size or **Rotation** to follow a
   turn. Select both to attach a logo to a sign. The graphic keeps its
   first-frame placement. Its offset from the subject scales and turns
   with the options you select.
3. Drag a box around a distinctive feature, or click and adjust the box size.
   For position alone, centre the box on a solid detail with a clear edge.
   Fill most of the box. A hollow logo can leave the tracker following the
   background through its centre. For scale or rotation, keep the box inside
   the moving subject.
   Pick an asymmetric detail such as a printed letter. A plain circle
   gives no clue which way it turned. A detailed background can hold the
   box in place as the subject turns. Fine stripes and repeating patterns
   can also pull it onto the wrong feature.
   Choose **Track subject** and watch the sample count as it runs.
4. Scrub **Project frame** or choose **Next held frame**. Yellow marks samples where
   the selected channels hold their last trusted values. To correct drift, centre
   the box on the **same feature** and choose **Track again**. Your click
   sets the new centre. If the subject disappeared, the tracker looks for it
   by itself. Choose **Next recovery** to check each place where it was
   [found again](#when-the-subject-disappears). If it stays held, click the
   subject on the first frame where it returns. Only after a held sample can the centre snap
   to a nearby match. Position tracking looks within roughly 1% of the
   picture on each axis. With **Scale** or **Rotation** on, the centre
   can snap up to six preview pixels on either axis. If it snaps to the
   wrong spot, keep that correction and add another on the next frame.
   You can mark several corrections using **Next held frame**. The previous
   path stays visible while you edit corrections, **Frame step** or
   **Replace**. Track again or restore those settings to enable **Apply**.
   Switching from a runner's chest to their face
   will shift the callout. Use **×** to remove a correction.
5. Scrub to check the box. When **Rotation** is on, the arrow shows how
   far the feature has turned. Choose **Apply**.
   One undo restores the previous animation. To refine the move, open
   the graph for `x_basis_points`, `y_basis_points`, `scale_fine_hundredths`
   or `rotation_centidegrees`.

The tracker matches the original patch until a correction supplies a new
one. While it can see the subject, it searches within 10% of the picture width
and height around the last trusted centre. It estimates positions between pixels on a 384-pixel-wide
preview. Check slow moves at delivery size, where small errors become more
visible.

Scale and rotation need a fixed transform anchor and a starting box at
least one preview pixel wide and tall. Start with **Frame step**
at **1f** for graphics up to 120 frames long. For longer graphics, split
the graphic into shorter clips or increase the step. Kinewright adds extra
position keys between samples when a straight line would cut across a turn.

Between samples the tracker searches up to 20° in either direction and
roughly 75% to 133% of the last size. It assumes uniform scale and rotation
in the plane of the picture. Perspective changes can cause drift.

When you correct a tracked frame, Kinewright estimates size and angle
near your click while keeping the centre exactly where you placed it.
After a held sample it searches all angles and sizes between half and
twice the last trusted size. A turn of more than 180° during a gap can
look like a shorter turn in the opposite direction.

If the feature no longer matches or the best match falls outside the
six-pixel limit, the tracker keeps the last trusted size and angle and
starts following the patch at your click. Even a high match score can
fall outside that limit. Check flagged frames under **Inspect samples**.
Centre the box on the same feature or shrink it to exclude the background.
Choose **Track again** and check the rest of the shot before applying.
An incorrect size or angle can persist beyond the flagged frame.

Existing coarse transforms and unselected channels still contribute to
the result. Replacing a curve also replaces its automatic timing. If a key
would exceed a transform limit, the whole plan stops at that frame. For
example, the rotation curve must stay between −360° and +360°. Shorten
the graphic or change its starting angle and track again.

By default, the project saves only the keys. To reuse the path and
corrections, [save a motion track](#share-a-motion-track) before applying.
The 120 samples include the first and last frames and up to 16 corrections.

#### When the subject disappears

If the subject disappears, the graphic holds its last trusted position. A
nearby match can resume the track immediately. After two misses, the tracker
also searches the whole picture for the original patch if the box is large
enough. With **Scale** or **Rotation** on, it also tries other sizes and angles.

A match found by that search must resemble the original patch and clearly
beat lookalikes in the current, first and last trusted pictures. It needs
four consistent samples in a row. Once confirmed, the graphic moves on the
first of those samples and stays still across the gap.

When you track position alone, the tracker also checks nearby matches for
lookalikes once the search starts. A tie keeps the graphic still. Moving
closer still counts toward the four samples. If the sequence breaks, a
clear nearby match can resume the track without filling in the earlier samples.

The search can miss a return when:

- something that looks alike was in the picture with the subject
- two places match about equally well, or the pattern repeats
- the subject returns far away for fewer than four samples, for example near the end
- the subject returns partly hidden, cut off by the edge or in different light
- the box is less than about 8 pixels wide or tall on the 384-pixel preview, at the size the subject had when it was lost
- too many places look alike to compare them all
- **Rotation** is on and the feature looks the same at several angles

Click the subject in those cases. An identical object that arrives while the
subject is hidden can still fool it, so check every recovery. If one is wrong,
add a correction on that frame at the place where the graphic was holding, and
another where the real subject returns. A correction always wins from its frame.
Until the next one, the graphic follows whatever is under the box, so the first
spot needs some detail and should not be something that moves.

**Next recovery** visits the first sample of each confirmed return.
It skips nearby matches that resumed the track immediately.

An earlier version was tested on 1,344 generated clips with known answers, in 16:9 at
steps of 1 and 3 frames and in 9:16 at a step of 1. The tracker never left the
hold in the 384 clips where the subject stayed hidden or never returned. It left
it for the wrong thing in 3 of the other clips. Each was a plain white disc on a
flat background, replaced by an almost identical disc. When the subject returned
elsewhere, the tracker was still holding at the end of this many clips:

| Picture and step | Position | Position, scale and rotation |
| --- | --- | --- |
| 16:9, 1 frame | 3 of 48 | 12 of 48 |
| 16:9, 3 frames | 3 of 32 | 11 of 32 |
| 9:16, 1 frame | 3 of 16 | 4 of 16 |

The angle was within 1.3° and the size within 4.3% on every clip where it found
the subject at a step of 1 frame. At 3 frames the worst were 12.3° and 16.1%, both
on a repeating brick background.

Two identical subjects that return together are a separate risk. In a test made
to provoke this, the tracker followed one of them in 11 of 500 clips.

A long gap takes time to search. With **Scale** and **Rotation** on, 110 lost
samples add about 5 to 11 seconds in an optimised build, depending on the box and
the shape of the picture. Without them, the same gap adds up to about 1.3 seconds.

#### Track a graphic as an agent

Invoke `track_graphic` at the current revision. For example, clip 2 starts
at project frame 0 above clip 1. Its subject starts 32% across and 48% down
the picture, disappears, and returns at project frame 46.

```json
{
  "expected_revision": 12,
  "source_clip": 1,
  "graphic_clip": 2,
  "center": [3200, 4800],
  "box_size": [1500, 1500],
  "motion": "position_scale_rotation",
  "step_frames": 1,
  "corrections": [{"frame": 46, "center": [6500, 5000]}]
}
```

Use output coordinates in basis points. The box dimensions are full width
and height. Omit `motion` for `position` or choose `position_scale`,
`position_rotation` or `position_scale_rotation`. Each sample reports
`scale_basis_points` relative to the first frame (10000 is unchanged) and
`rotation_centidegrees` (9000 is 90° clockwise). Unselected channels
report 10000 and 0 respectively.

Omit `corrections` on a first pass. Check `held_frames`. `recovered_frames` lists
each frame where a search of the whole picture found the subject again. The
sample there has `recovered: true`. Look at those frames before committing. After corrections,
check `carried_pose_frames` for clicks that kept the previous size and angle.
Those samples have `pose_carried: true`. Review motion across the gap with
`get_review_range`, `compare_motion` and the returned
`prepared_edit_plan.plan_id`. Commit the reviewed plan at the same revision.
Set `replace` to `true` only if you intend to replace the fine X/Y curves and
any selected fine scale and rotation curves.

### Share a motion track

Track a subject once to keep a title, a mask and a colour window together.
Each linked target keeps its own editable keys. Saving the project also
saves the path, starting box and corrections.

1. [Track a graphic](#track-a-graphic). Before you apply the path, choose
   **Save as project track** and give it a unique name. Apply the result.
   The graphic becomes the first linked target.
2. Select another clip in the same timeline. Open **Inspector → Motion →
   Plan move… → Track → Saved tracks**. Pick the path. The clip needs at least
   two frames in common with the path.
3. Choose a target and select **Attach**. To overwrite existing animation,
   first choose **Replace all keys, including outside the overlap**.
   This replaces the entire curves for the selected channels.
4. To fix drift, choose **Edit corrections** and click the subject on a
   later frame. Select **Re-track** and review the path, held frames, recoveries
   and any warnings. **Apply correction** updates the path and all linked targets.
   One undo restores them together. Before switching tracks or attaching
   another target, apply the correction or choose **Restore saved** to
   discard the draft.

Place each graphic before you attach it. Kinewright keeps its placement on
the first shared frame. Choose position alone or include scale and rotation
if the track measured them. Keys start and end at the overlap. The graphic
keeps the nearest key value outside that range. Scrub through turns and
zooms to check the framing. A graphic placed far from the subject can
swing out of view.

For a mask, choose the last enabled mask effect. If it has windows,
choose the one you want to follow the subject. For a colour correction,
choose an active window on the colour node. Create windows in the Inspector
before linking them. Animating the count alone cannot create a slot for a link.
**W0** is the first window on each effect. Check the effect ID when several
nodes have a W0. The centre follows the subject directly.
Keep the clip and effect enabled and the layer transform fixed across the
overlap. Avoid spatial transitions during that interval. Kinewright accounts
for scale, rotation, anchor and position when it maps the centre into the
layer. A mask or window on the tracked source stays out of the analysis
while linked.

Choose **Detach** to keep a target's keys and stop future updates. Your
draft corrections stay open. If you change a target's timing, transform or
linked keys, detach it before correcting the others. Editing a title's text
keeps the link intact.

For masks and colour windows, changes to clip or effect activation, spatial
transitions, bypass or matte settings can also block corrections. Check
whether another mask on the clip has taken over, or whether the matte's
enable switch, window count or mix changed. Animating the count can hide
a window without deleting its keys. Before removing a window, detach all
linked windows on that mask or colour node. Removing a window renumbers
the ones that follow it. Detach linked windows before resetting a colour
node, too.

Moving, trimming or removing the source stops reuse, even if the trim falls
outside the tracked range. Changing the source's speed, framing, enabled
state or incoming transition also stops reuse. For a nested source shot,
changing its template fields, name, markers or audio mix also counts as
an edit. Undo the change or track the subject again. You can relink
verified media to the same file contents at a different path.

To delete a track, detach all its targets first.

A project can hold 64 named tracks with 32 targets each. Names are
case-sensitive and can use up to 80 UTF-8 bytes. Older versions cannot
open a project that contains saved tracks.

#### Share a motion track as an agent

Invoke `motion_track` with `{"action":"list"}`. Use
`{"action":"inspect","name":"Runner"}` to read the samples, corrections
and linked targets. Check `source_current` and each target's `current` flag.

To save the first graphic, set `action` to `save`, `name` to `Runner` and
`tracking` to the [graphic tracking request](#track-a-graphic-as-an-agent).
Every edit returns a prepared plan. Review it and commit at the same
revision before preparing the next edit. For an agent branch that changes a
saved track, use **Merge all** while the project is still at the branch's
starting revision. This keeps the track and its keyframes together.
You can still cherry-pick unrelated edits. Kinewright refuses a selection
that would change a saved path, remove a link or overwrite linked keys on
the live timeline.

To attach clip 3 without a new analysis, use the revision after the save.

```json
{
  "action": "attach",
  "name": "Runner",
  "expected_revision": 13,
  "clip": 3,
  "target": {"kind": "graphic", "motion": "position"}
}
```

Use the effect ID on the selected clip. Window indices start at zero.

| Target | Value of `target` |
| --- | --- |
| Older single-shape mask without windows | `{"kind":"mask","effect":5}` |
| First window of a mask | `{"kind":"mask_window","effect":5,"window":0}` |
| First window of a colour node | `{"kind":"matte_window","effect":6,"window":0}` |

Use `correct` with the complete replacement `corrections` list. It searches for a
lost subject in the same way as a new track. Check `held_frames`,
`recovered_frames` and `carried_pose_frames` before committing. Use `detach` with
`clip`, `effect` and, for a mask or colour window, `window`. Use `remove` for an
unused track. Each of these actions also takes `name` and `expected_revision`.

### Reuse a lower third with a new name

Group the name, role and colour bar into a [composite shot](MO3-COMPOSITE-SHOTS.md).
Keep that shot for the first guest. To add the next guest, move the playhead
on the main timeline and choose **Use as template…** on the shot's card in
the media bin. Name the copy, change the titles and solid colours, and
check the start and track. To put cards back to back, select **Append to
timeline**. The copy starts after the last frame of the project. Pressing
**End** alone puts the playhead on that last frame.

To give the next guest more or less screen time, set **Length in frames**.
The copy keeps the timing of the entrance and exit. Only the still part
changes length. For example, at 30 fps you can shorten a ten-second results
card to eight seconds by entering 240.

Kinewright finds the longest pause when all the titles have revealed
their words. Changing a name can change that pause. The dialog shows
its frame range in the original shot and the shortest copy you can make.
Markers inside the pause and keys that scale on later trims can limit
how much you can cut. Markers after the pause move with the exit.

If the graphic moves throughout or the titles take turns, including
when a title is split in two, keep the original length. A graphic with
no exit can lose its last pause if the entrance finishes on the last
frame. To make a longer version, copy the original again.

If a longer name runs into a score, the dialog can warn you and identify
both layers. Shorten the name or keep it as typed. Choose **Place copy**
when you're ready, even if the warning is still there.

The check compares text boxes on the first frame of the pause and while
the graphic moves. It flags overlap that your edits introduce or increase.
The warning gives the frame of the copy to look at. Letters can still have
space between them inside overlapping boxes. Check the graphic in motion
after placing it. The check skips a title during its own text animation,
including entrances and exits. Crops, masks and mattes can hide parts it
cannot check. It can miss a brief overlap in a long or crowded animation.

Double-click the new clip to edit its layers. Each copy has its own text,
colours, effects and keyframes. One Undo removes the placement and the
new shot together. For another use that should change whenever the
original changes, choose **Add to timeline** instead.

The shot must match the project's frame size and rate. Use at least one
title, with optional solids and adjustment layers. Leave footage, audio,
nested shots and linked motion outside the template. The limit is 128
tracks, layers, effects and markers combined. At the original length, copies
keep each trimmed layer's visible span. Source ranges start at zero. Empty
audio tracks, mix settings and unused motion paths stay with the original.

#### Choose what changes for each guest

On the shot's card, choose **Template fields…**. Check the name and role
titles, label them **Speaker** and **Role**, and uncheck the colour bar
to keep the same colour for each guest. Choose **Save**. The next time
you choose **Use as template…**, the two titles are editable and the bar
keeps its colour.
Each new shot gets its own copy of the field list.

You can still edit any layer by opening the shot. Deleting a layer removes
its field. Splitting one leaves the field on the first piece. If you
overwrite the start of a layer, the remaining piece loses its field.

Clear all the checkboxes to fix the words and colours. To offer every
title and solid again, choose **Reset** and then **Save**.

Older versions of Kinewright cannot open projects with custom field lists.
Keep an earlier copy if someone on the team uses an older build.

#### Fill a copy from a spreadsheet

In **Use as template…**, choose **Paste from a spreadsheet…**. This
button appears once the shot has named fields. Copy two columns without
a header and paste them with **Ctrl+V**. For example, to replace a
guest's name and role, copy these two rows from your sheet.

| Field name | New value |
| --- | --- |
| Speaker | Robin Wu |
| Role | Producer |

Use one row per field and leave out blank rows. Names ignore differences
between uppercase and lowercase ASCII letters. Keep each value on one line, with no tabs in
the value. For a colour field, paste a value such as `#14526B`.

Choose **Fill fields** to review the draft. Rows can come in any order.
Omit a row to keep what you already typed. An empty text cell clears
that title. If a row fails, correct it and try again. None of the rows
take effect until they all pass. **Cancel paste** returns to your draft.
Choose **Place copy** to add the graphic in one undo step.

#### Make a copy as an agent

Find the shot in `get_timeline_state`, then read its fields with
`get_composite_shot`. Call `plan_graphic_copy` through `invoke_capability`.
For example, if shot 1 offers a title named Speaker and a solid on clip 1, these
arguments prepare a 100-frame copy for a new guest at frame 150.

```json
{
  "expected_revision": 7,
  "composite": 1,
  "name": "Guest two",
  "at": 150,
  "duration": 100,
  "fields": [
    {"name": "Speaker", "text": "Robin Wu"},
    {"clip": 1, "color": {"r": 12, "g": 23, "b": 34}}
  ]
}
```

Use either `name` or `clip` for each change and set each field once.
Names follow the shot's field list even when a copy has new layer IDs.
If `template_fields=all`, use clip IDs. Omit any field to keep its
original value. Without `duration`, the copy
keeps the original length. To change it, pass the total frame count as
`duration`. The returned `source_hold` uses the new words and the original
frame numbers from `start` up to, but excluding, `end_exclusive`.
Its `minimum_duration` is the shortest copy in frames. A null
`source_hold` means only the original length is available.

When the plan includes `text_overlaps`, review the named layers before
committing. Each pair gives the template layer IDs and labels. Add the
pair's `at` frame to `placement.at` to check that moment on the main
timeline. If more than four pairs overlap, the plan lists the first four
and gives the full count in `text_overlaps_total`.

Pairs that overlap while the copy holds still come first, all at its first
still frame. The rest are clear by then and overlap only as something moves
or fades. For these pairs, `at` marks the clearest overlap the planner found.
The planner compares each sampled frame with the original words at the
same moment. A crossing already in the design counts only when it gets larger.

Check the copy in motion even when `text_overlaps` is absent. The planner
compares text boxes and draws no pixels. On moving frames it leaves out a
title while its own letters, words or lines animate in or out, before all
the words appear, while its letter spacing is below its widest, and when
it has or is a track matte. It cannot follow
crops, masks or an adjustment layer that moves the picture. A long or
crowded animation is checked at even steps, which can miss a brief overlap.

The copy goes on the top video track if it fits, or on a new track above
it. A track that shapes another clip at that moment does not count, because
it is not drawn. Supply `track_id` to require a particular free video track. Review the
returned placement and `prepared_edit_plan`, then pass its `plan_id` and
`expected_revision` to `commit_edit_plan`. After committing, use the new
shot ID in `placement.composite` to inspect the copy.

`get_composite_shot` reports `template_fields=all` or the number of
editable fields followed by their layer IDs, kinds and names. For a
configured shot, pass only listed names or IDs to `plan_graphic_copy`.

To let editors change just the guest's name, include this operation in
`prepare_edit_plan` and commit it before preparing the copy.

```json
{
  "op": "set_template_fields",
  "composite": 1,
  "fields": {"selected": [{"clip": 2, "name": "Speaker"}]}
}
```

The list replaces the previous one in display order. Use
`{"selected": []}` to keep every layer fixed or `"all"` to reset.
Each name must be unique in the shot, with at most 128 UTF-8 bytes.

### Add a ready-made graphic

Kinewright comes with six animated graphics: a lower third, a title card, an
end card, a callout, a big statistic and a two-player comparison. Put the
playhead where the graphic should start, then choose **Add graphic…** beside
**New shot** in the media bin. Pick one from its picture, fill in the words
and colours, and choose **Place graphic**. That is one undo step.

Each graphic lays itself out for the project's frame size, in landscape,
portrait or square. In portrait it keeps text out of the bottom fifth of the
frame and away from the right edge, where phone apps draw their buttons. If
you change the project's frame size later, add the graphic again to get the
layout for the new shape.

Replace the placeholder words before you publish. Clear a text field to leave
it out. A comparison closes the gap when all three cells of a row are blank.
Long text goes onto more lines where there is room and then gets smaller. It
is never cut off. When it gets too small to read easily, the dialog names the
field so that you can shorten it.

The length works as it does for a copy: the entrance and exit keep their
speed and only the still part changes. The result is an ordinary composite
shot. Open it to change anything, or use it as a template for the next one.

#### Add a graphic as an agent

Call `list_graphics` through `invoke_capability`. It gives each graphic's
field names, starting values, default length and shortest length in frames.
Then call `plan_graphic`. This example prepares a five-second lower third
at frame 150 of a 30 fps project.

```json
{
  "expected_revision": 7,
  "graphic": "lower_third",
  "at": 150,
  "duration": 150,
  "fields": [
    {"name": "Name", "text": "Robin Wu"},
    {"name": "Role", "text": "Head coach"},
    {"name": "Accent", "color": {"r": 59, "g": 130, "b": 246}}
  ]
}
```

Omit `name` to use the graphic's own name, numbered if it is taken, and
`duration` to use the default length. `track_id` works as it does for
`plan_graphic_copy`. The answer has the placement and a
`prepared_edit_plan` for `commit_edit_plan`.

Read two lists before you commit. `placeholder_text` names the text fields
you did not fill in, which would show their starting words. `tight_text`
names fields with too much text to read easily.

### Reuse animation

Open **Plan move…** on the clip with the finished animation. Select
**Save preset**, enter a name and choose what to copy.

- **Animated channels only** copies the exact key values and leaves other
  channels alone. A scale curve sets the same scale on both clips. To keep
  a still's fitted scale, use a preset without scale keys or adjust those
  keys after applying it.
- For a complete effect, choose its **Full** option. Replacing the corresponding
  effect also replaces its static values, keys and enable state.

Set **Entrance** and **Exit** in frames. For example, on a 61-frame clip,
protect 10 frames at each end. Apply the preset to a 121-frame clip. A key at
frame 8 stays at 8, a key at 30 moves to 60, and a key at 50 moves to 110.
If two keys would land on the same frame, Kinewright refuses the move.

On the destination clip, open **Plan move…** and select **My presets**.
Choose the preset and apply it. Presets stay on this machine across projects.
The project stores the keys and their timing. Deleting the preset leaves the
applied move intact.

### Trim a clip with a saved move

Find **Auto-fit** above the channel's keys in the Inspector. It shows the
protected entrance and exit lengths. Trim the example above to 81 frames.
The three keys now sit at 8, 40, and 70. Extend the clip to 121 frames to
put them back at 8, 60, and 110. Each fit uses the saved positions so
repeated trims do not accumulate rounding errors.

- Adjust a value or a Bézier handle to change the shape. The next trim
  keeps your edits. Move, add, or remove a key to make the current positions
  the new timing reference for that channel.
- Roll a cut, slide a neighbouring clip, or change playback speed. The
  affected curves fit their new lengths in project frames. Undo restores
  timing along with the edit.
- When a mixed-rate slip would change the clip length by one frame, the
  desktop Slip tool refuses it. An agent can apply the slip when the new
  length fits the timeline and the animation. The keys fit the new length.
- If the protected regions overlap or two keys would collide, the edit
  stops. Choose **Detach** on the affected channel to keep its current
  keys and return to ordinary trimming. On audio tracks, the Inspector
  still offers **Detach** for fitted picture channels.
- Splitting a clip leaves the animation playing continuously across the
  cut and detaches both pieces. This also applies when an overwrite or
  breaking apart a trimmed shot splits a clip.

Only channels applied from **My presets** gain timing automatically.
Existing curves and built-in moves keep their usual timing. Save and apply
a preset to fit them to future trims. Projects that store automatic timing
require a version of Kinewright that understands it.

### Plan a move as an agent

Look for `(auto-fit)` in `get_timeline_state`. Use `get_clip_info` to read
the full JSON curve for each fitted channel, including `enabled`. Single-key
operations keep automatic fitting. When replacing a whole curve with
`SetEffectKeyframes`, copy its `motion` field to keep fitting or omit it to
detach the channel.

Use `plan_motion` with the current revision. The agent's range excludes its
end frame. This example puts a half-strength pulse on frames 4 through 20.

```json
{
  "expected_revision": 12,
  "clip_id": 7,
  "preset": "pulse",
  "range": [4, 21],
  "strength_percent": 50
}
```

Set `wiggle_seed` for a reproducible wiggle. For custom easing, set the
outgoing key's `interpolation` to
`{"bezier":{"x1":85,"y1":0,"x2":170,"y2":255}}`.
Each coordinate runs from 0 to 255. X controls time and Y controls progress
toward the next value. Prepare the returned operations, review the motion
with `compare_motion` and commit the accepted version at the same revision.

## Audition a range

Ask the editor to “play the cut into the reaction, try starting the next
line six frames earlier, and compare both timings before committing.”
The ordinary agent uses `get_review_range` through `invoke_capability`.
For example, at 24 fps this request covers frames 228 through 299, with
half a second of context on each side of the two-second selection.

```json
{
  "name": "get_review_range",
  "arguments": {
    "expected_revision": 7,
    "range": {"start": 240, "end": 288},
    "handle_frames": 12,
    "format": "frames_and_audio"
  }
}
```

1. Read the revision from `get_timeline_state`. Use program frames for the
   open timeline. To inspect a video source instead, pass `asset_id` and
   use that asset’s own frame rate and frame numbers.
2. Find the moment in the overview. Request `motion` to see every frame
   around it. For more detail, request one frame with no handles.
3. Prepare the edit. Use `compare_motion` with its `plan_id` and the same
   revision. Judge the timing of each take, then commit only the chosen plan.
   Each review leaves playback, undo history and the stored plan alone. The
   plan must preserve the project's media and LUT assets. A conflicting
   revision requires a fresh inspection.

### Compare motion and sound before committing

At 24 fps the following request returns a second of each cut. It includes
four extra frames on either side of the selection. Replace the revision and
plan ID with the ones from the current session.

```json
{
  "name": "get_review_range",
  "arguments": {
    "expected_revision": 12,
    "plan_id": 3,
    "range": { "start": 260, "end": 276 },
    "handle_frames": 4,
    "format": "compare_motion"
  }
}
```

The reply gives the current program (A) first, then the prepared edit (B).
Each take has its own ordered frames, stereo WAV, layer map, audio inputs,
peaks and cached words. Read `takes.A` and `takes.B` in the manifest.
Both takes must cover the selection at the same frame rate. The shorter cut
limits the handles for both.

Every picture has an absolute frame label and a `wav_sample` offset from
the start of its take's WAV. Divide the offset by 48,000 for elapsed seconds.
At 30000/1001 fps a review starting on frame 1 labels frame 2 with sample
1,602. The two boundaries fall at samples 1,601 and 3,203.

### Check continuity at a cut

Suppose the pass seems to play twice when Wide cuts to Close at frame 36.
Request `motion` over frames 24–47. In the final text block, find the
cut in `picture_joins.joins`. Check the track, clip, asset and source frame
on both sides. A shot can appear more than once.

At 24 fps, Wide ends on source frame 35. Close starts at source frame 16
and its saved sync offset is +10. That places the first Close picture at
event frame 26. The clock steps back ten project frames (about 0.42 s).
Compare Wide at 26–35 with Close at 36–45. Do the players repeat the pass?
Check the sync and any decision to show a replay. If the ball is too small
to follow, ask the editor to step through those frames in Program.

Check the commentary separately. The cut falls at sample 24,000 of this
review WAV. Follow the clip through `audio.inputs` and [trace the word](#trace-a-word-to-its-source)
across the cut. For unbroken commentary from the same recording, check
that both `project_samples` and `source_samples` run continuously. Two
clips can meet exactly on the timeline yet skip a whole word in the
recording. That word won't appear in `cached_words`, even as a partial
word. A continuous input can be quiet in the final mix. Listen to the
WAV if available and say which checks you could complete.

To preview a correction, prepare a `slip_clip` on Close from source
frame 16 to 26, leaving the independent commentary alone. In
`compare_motion`, check `takes.A.picture_joins` and `takes.B.picture_joins`
separately. Expect a ten-frame step in A and zero in B. Check the pictures,
the mix and the extra ten frames at the end of Close. In local chat a
commit changes the branch. Use **Play A/B** before **Merge all**. Review
the new revision after merging or using Undo.

#### Read the timing evidence

- `examined` gives the interval of possible cut frames, end excluded.
  Each take reports up to 16 top-level picture changes. If `truncated`,
  the first omitted change is at `examined.end`. Start the next review
  a few frames earlier to include the outgoing pictures. When
  `outgoing_reviewed` is false, the previous frame supplied placement
  information only.
  A roll can move the cut outside the window. An empty list cannot clear it.
- `step_back_frames` is positive for a step back and negative for a skip.
  A step requires adjacent, normal-speed clips on one track with the
  same asset or a single shared sync group. `compare` pairs only frames
  covered on both sides.
  It is null when no pair fits.
- For one asset, `shared_source_frames` lists source frames mapped in both
  reviewed runs. Check `rate_conversion` before judging a hold or skip.
  Converting a recording or a saved sync offset to the open timeline’s
  frame rate can round the timing. At 60 fps
  on a 24 fps timeline a shot trimmed to [0, 5) can show only frames 0 and
  2. A following shot starting at 3 shares no displayed frame.
- If `limitation` is present, inspect the pictures and layer landmarks.
  Gaps, composites, transitions, retiming and missing or ambiguous sync
  can prevent a comparison. A nonzero `blend_next` gives the contribution
  of the next source frame in thousandths.

### Let the next line start under the previous picture

Suppose the picture and sound both cut at frame 24. At 24 fps, a six-frame
J-cut brings the next voice in a quarter second early. Check that the
incoming clip has those six frames of source audio before its current In.
In `get_timeline_state`, find the two adjacent sound clips and their linked
picture clips. If the sound clips are 3 and 4, send this operation in
`prepare_edit_plan`.

```json
{"op": "roll_edit", "left_clip": 3, "right_clip": 4, "to": 18}
```

Leave the picture clips and links alone. Compare frames 16 through 27 with
`compare_motion`. Check that the new sound starts at 18 and both pictures
still cut at 24. Listen for a clipped word on either side. For an L-cut,
extend the outgoing sound past the picture cut instead. Check that the
outgoing clip has enough source audio after its Out.

To move the whole edit two frames later, roll the picture to 26 and the
sound to 20 in the same plan. Each track keeps its own cut and the voice
still leads by six frames. For a different moment in the same slot, use
`slip_clip` with `new_source_in` in source frames. To move the slot and
resize its two neighbors, use `slide_clip` with `to` in timeline frames.

### Choose the review format

Ranges include the start and exclude the end. Handles stop at the document
boundaries. The covered interval can span at most six seconds and 360 frames.
The manifest includes the rational frame rate, actual bounds, audio sample
count and picture landmarks. Program landmarks identify contributing layers
through nested shots at those instants. The audio map covers the whole interval.

Kinewright sends review media to the selected client over MCP. The normal
rules for sharing footage with that provider apply.

- `motion` returns every frame of a source, program or prepared edit, then
  the 48 kHz stereo PCM16 WAV. Request up to 48 frames including handles.
  A one-frame review uses PNG up to 640 pixels on the long edge. Sequences
  use JPEG up to 384 pixels on the long edge. Check fine detail and color
  with a full-resolution proof.
- `compare_motion` uses the same pictures and audio format for up to 24
  frames per cut including handles. Both motion formats refuse a reply above
  3.5 MiB. Shorten the range if that happens.
- `frames_and_audio` returns up to 12 stills in row order and the continuous
  stereo mix as 48 kHz PCM16 WAV. Sound starts at the first covered frame.
  Locate a still in that sound by subtracting the covered start from its
  landmark and dividing by the frame rate. For an impact or plosive, use
  `audio.frame_peak_dbfs` to narrow the search. Entry zero corresponds to
  `covered.start`. There is one peak per covered frame, even between stills.
  It measures the hotter channel before PCM conversion, rounded to whole
  dBFS with a floor of −120. A peak can locate a sound without identifying it.
- `mp4` returns an embedded video resource up to 640 pixels on the long
  edge and 2 MiB. This is a timing preview. Check finishing decisions with
  full-resolution proofs and inspect the encoded delivery separately.

### Check what reached the agent

Both motion formats put the JSON manifest in the last text block, after
the labeled pictures and sound. On a timeline with many layers, Codex can
shorten that text and Claude Code can also omit pictures. Check the frame
labels for each take. If the client reports truncation or skips a frame,
request a shorter range around the missing detail. Try eight frames at a time.

Codex MCP clients receive `frames_and_audio` when they request `mp4`.
Check `format` for the delivered representation and `requested_format` for
the original choice. Sound requires a model that accepts audio input.
Claude Code 2.1.355 forwards the pictures and labels but saves the WAV to
a local file. Kinewright's Claude session cannot play that file. Use the
per-frame peaks for timing and leave listening judgments to the editor.

The server leaves `model_receipt` unconfirmed. State which pictures and
sounds you could actually inspect.

### Trace a word to its source

Find the word in `cached_words.words`. Use its zero-based `input` index
in `audio.inputs` to find the recording and track. Follow `clip_path` from
the outermost shot clip to the recording clip. Two uses of the same shot
share a recording clip ID but have different paths. Use the path to identify
the occurrence before editing. Source reviews have no clip path.

Each input describes a continuous stretch of source audio routed into the mix.
The map follows trims, enabled intervals, track mutes, solos and separate sound
edits. It excludes sidechain-only signals, picture-only clips, retimed clips and
padding after the source ends. Listen to the mix to judge audibility after
gain, fades and effects.

Use the frame bounds for editing and the sample bounds to check sync.

- `start` and `end` bound the frames that overlap the interval in the reviewed
  timeline. A source review uses the asset's frame rate.
- `project_samples` and `source_samples` count stereo sample frames at 48 kHz
  from the start of the timeline and the recording, respectively. Both
  exclude the end. At fractional frame rates, use these values for sync.
- On a word, `partial` means a cut, an enabled interval or the review window
  clipped the word. The text and `source_word_frames` describe the full
  original word at the input's `source_fps`.

Review reads the transcript available to the current session. The input's `transcript`
field reports `ready`, `no_speech`, `not_requested`, `pending` or `unavailable`.
An empty word list cannot establish silence. Review starts no recognition job.
If `cached_words.truncated` is true, the list contains the first 64 word
occurrences in time order. Each text field holds up to 128 characters.
If a review exceeds 256 audio intervals, request a shorter range.

### What reached the agent

The [MCP tests](../crates/kinewright-agent/tests/mcp_server/review_range.rs)
decode the returned media. Moving only the sound changes a tone from 250 ms
before the picture change to 250 ms after. A nested shot preserves both cues.
The proposed edit can still be committed after review. A second test plays
the same shot twice and trims the second use mid-word. It checks the
reported word fragments against the rendered peaks, then mutes the track
in a prepared plan and checks that both the peaks and the words disappear.

A local test with Codex CLI 0.179.0 and a recording endpoint found that the
CLI prioritized structured JSON over media blocks, and converted an MP4
resource to text. Kinewright now includes the manifest in text alongside
images and audio for this client. The endpoint received both `input_image`
and `input_audio`. The ordinary Codex progress reader discards the large
duplicate media payload echoed on stdout. This test exercised transport
without running a hosted model.

In a separate test, the Video Understanding tool opened two generated
MP4s returned by Kinewright. The reviewer correctly identified a red-to-green
change at 2.5 seconds and the two tones at 3.0 and 0.5 seconds before
checking the generator.

A second exercise used the actual image and audio sent by the CLI. In a
four-second synthetic animation, the overview showed the direction of a
bounce but missed contact. A 12-frame inspection showed contact on frame 47.
The beep started on frame 18. Moving the audio forward 29 frames aligned it
but extended the cut. Trimming 29 frames of trailing silence in the same plan
kept the duration at 96 frames. After commit, independent decoding found
identical picture frames and a 58,000-sample shift at 48 kHz. This exercise
used a separate audio measurement and motivated the per-frame peak readout.

I repeated the bounce test through Codex CLI 0.179.0 with a local recording
endpoint. The 48-frame sequence caught contact on frame 47. A one-frame
source request confirmed the contact. Comparing frames 36 through 59 gave
24 images and a WAV for each cut. The proposed ping began four samples into
frame 47. Its pictures and PCM matched a separate review of the prepared edit.

On a local 720p clip from *Tears of Steel*, I moved the picture six frames
later and left the sound in place. The overlapping JPEGs matched at that
offset and the two WAVs matched byte for byte. These checks verify what the
client sent to the recording endpoint. A hosted model's ability to judge
an actor's performance still needs a live editing test.

### Hear the same samples from any start point

A clip, a review or a loop can start reading a file anywhere. It gets the
samples that a read from the start of the file has at that place. A split
edit heard on its own then matches the same edit heard in context.

Kinewright numbers samples by counting them, not by trusting the time
stamped on each packet. Most containers stamp sound finely enough to find
the first number after a seek. Matroska and WebM round to a millisecond, and
some recordings stamp packets up to 30 ms late for seconds at a time. An MP4
or MOV copied from such a recording keeps those stamps. For these files
Kinewright counts the packets once, which means reading the file to its end.

The waveform and silence analysis that follow an import read the whole file
anyway, so they keep the count. It is stored with the other derived analysis,
where later sessions and other Kinewright processes find it. Clearing the
analysis cache removes it, and a changed file is counted again.

If a read starts more than a second into a file with no count yet, one reader
counts and the rest wait for it:

- An export, a review or an agent's check waits for the count, so it is always
  exact. Cancelling it stops the wait. A count that was cancelled or could not
  read the whole file is never kept.
- Preview playback waits at most 100 ms. After that it plays from the file's
  timestamps while the count goes on in the background. That sound can sit a
  few tens of milliseconds away from its exact place. Playback places every
  clip of a file the same way until it stops, so nothing jumps at a cut. The
  next play or seek uses the count.

At most two files are counted in the background at once, and the one being
played goes first. If a file is replaced while it is opened or counted, the
count is dropped and the read starts again with the new file. If that happens
twice in a row, the read ends with an error.

A drive that fails during a read ends it with an error, never with silence.
While a project is being moved, its files can be out of reach for a moment. An
export, a review or an analysis that reads one then ends with an error that
says so, and you can run it again. Preview playback waits, and goes on at the
sample where it stopped.

Measured on a 4.4 GB Matroska recording that was not in the disk cache,
playback from the middle started in about 20 ms with a stored count and about
120 ms without one, or while the count was still running. Counting that file
took about one second.

Every read also starts one second early, so the decoder has settled by the
first sample you hear.

| Sound | Compared with a read from the start |
| --- | --- |
| PCM, FLAC, ALAC, Vorbis, Opus music | The same samples |
| Opus speech at low bit rates | Within 0.00001 of full scale |
| AAC | The same samples, unless the encoder replaced noise with a noise marker. The decoder then makes up new noise in those bands on each read. |
| MP3 | Up to 1.4 16-bit steps apart in our measurements, and up to 2.6 after a change of sample rate. The decoder carries its rounding from sample to sample. |

A recording's sound clock can run a little faster or slower than its
timestamps. Once they are 100 ms apart, the count follows the timestamps by at
most one sample in a thousand, so nothing jumps. From there on, two reads that
start at different places can differ by the drift between those places. At a
typical drift of 50 parts per million that is 0.05 ms for each second. If the
two are more than 200 ms apart, the recording has a hole. Sound after it is
placed by its timestamp, so it stays with the picture. A read that runs across
a hole still closes it up.

## Compare two cuts in the desktop editor

To check whether a reaction lands on the right word, place the main playhead
near that word. After the agent finishes editing its branch, choose **Play A/B**
in the branch review. **A** plays the live edit and **B** plays the proposed
branch. The edit stays on the branch until you merge it.

In Studio, pause on one version and choose **A/B → Keep A still**. Switch to
the second version, pause near the change and choose **Keep B still**. Open
**Compare A/B → Play A/B**. The stills keep their individual capture times.
Playback uses the frame kept for B as the centre for both cuts.

With the review panel open, pause for a moment. **Preparing A/B…** means
Kinewright is preparing the first section. You can choose **Play A/B** right
away to continue that work or wait for **A/B ready**. The audio device opens
only when you press Play.

![A/B review paused at frame 162. The loudest peak on B is nine frames earlier than on A.](assets/ab-review.png)

In this test clip, the loudest cue lands at frame 162 in A and frame 153
in B. Click the peak on the lower row to pause at frame 153. Press **A**
and **B** to compare the pictures there, then press **Space** to hear how
the cue lines up with the action. The white line marks the same frame on
both rows.

**Continuous** starts at the beginning of the section around your playhead
and plays through to the end of the longer cut. Kinewright prepares the next
section first, then the previous one. Each navigation button lights up when
its section is ready. Playback stays on the same audio device and keeps your
choice of A or B. If two sections overlap near the end, continuous playback
skips the part you already heard.

If you see **Buffering**, the last picture holds and audio goes quiet until
the next section is ready. Playback resumes where it left off. If preparation
fails, choose **Next** to retry. At the end, playback pauses on the last
frame. Press **Space** to replay the final section.

The player keeps up to three sections in memory, each with both cuts.
Press **Esc** to return to the saved playhead. If the original section is
still cached, the review panel keeps just that pair for reopening. Moving
the branch review playhead, editing either cut or replacing a kept version
changes the comparison. Playback checks local source files and Studio read
permissions again before using saved pictures and sound.

| Control | Result |
| --- | --- |
| **A** or **B** | Switch picture and sound at the current timeline position. When paused, compare the exact same frame. |
| **Space** | Pause or resume both cuts together. |
| **←** or **→** | Pause and step one frame. |
| Click or drag on either peak row | Pause at that frame. Each row shows the highest audio sample magnitude for each frame. |
| **Loop** | Repeat the visible section. Choose **Continuous** to play through again. On a narrow monitor, toggle **Loop** off. |
| **Previous** or **Next** | Start the adjacent section at its first frame. If paused, stay paused. |
| **Centre on** | Choose a section anywhere in the edit. |
| **Esc** or **Return** button | Leave review and return to the saved playhead, paused. |

Each section lasts up to four seconds or 240 frames, whichever is shorter.
The player uses proxy pictures and the timeline mix on one audio device
clock. Both cuts need the same frame rate. Matching uses timeline positions,
so moving a shot or trimming a pause changes what you see and hear at the
same timecode. Past the shorter cut’s end, its monitor goes blank and its
audio falls silent. Use the full-resolution monitor for finishing decisions.

## Next steps for the same cut

- Check the exported file against the reviewed ranges and identify any unchecked
  intervals. Studio's version review already names the frames it skipped because
  a composite shot draws on them. Compare those frames too, and check titles
  [inside a shot](MO3-COMPOSITE-SHOTS.md#in-a-studio-version-review).

## A practical acceptance edit

Use a 60–90 second practice recording with a false start, two deliveries of
one line, a pause worth keeping and a gesture that motivates a graphic.
Give me the intended words and the source files. I should be able to choose
a take, keep the breath that sells the line, cover one join with a cutaway,
let the voice lead the picture, place an editable tracked label and duck
the music under speech.

Then give one note, “Leave the reaction a beat longer and bring the label in
on the hand movement.” The edit passes when the timing changes in the right
place, unrelated work stays put, and Riel can open the graphic, adjust it by
hand, undo, save, reopen and play the result. Compare the delivered file
against the timeline for sync, dropped words, doubled sound, flash frames
and caption boundaries. Record the first moment Riel needed to take over,
the reason, and the time spent correcting the result. Those observations
should determine the next development work.

## What I would prioritize after that

- **Premiere-style cutting.** Speed up source selection and scrubbing on
  long dialogue timelines. Reproduce the [reported talk playback holds](PF1-PLAYBACK-PERFORMANCE.md)
  on the actual machine before trusting a timing comparison.
- **Resolve-style finishing.** Make matching adjacent shots, isolating a
  voice, listening to the full mix and verifying the encoded delivery part
  of one revision-aware review. Let me return to the exact range that failed.
- **HitFilm-style compositing.** Try a [shared motion track](#share-a-motion-track)
  on camera footage with a busy background. Check that a callout and a mask
  follow the same subject through an obstruction and a later correction.

I would judge each addition by the edit it lets us finish. The first
milestone is a practice cut Riel would keep, with every creative decision
still open to revision.
