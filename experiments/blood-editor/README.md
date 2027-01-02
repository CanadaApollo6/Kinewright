# Edit a Kinewright cut in Blood

Start with footage or open a standalone project. You can build a sequence, watch it back, export an MP4 and save the project for either editor. See [the migration overview](STATUS.md) for playback results and what still needs [the original editor](../../README.md).

## Make a rough cut

After the [first build](#first-build), run one of these commands from the Kinewright root.

```sh
./experiments/blood-editor/run
./experiments/blood-editor/run --new interview.mp4 "cutaway 2.mov" voice.wav
./experiments/blood-editor/run path/to/project.kinewright
```

1. **Import** files with Ctrl+I or pass them to `--new`. A new project has two video and two audio tracks. A batch imports as one undoable edit. Cancel with Esc. A cancelled or failed batch adds nothing.
2. Click a row in **Media** to open **Source**. Press Space to play, M to unmute, or drag along the source ruler. Step with Left and Right. Audio files have a waveform.
3. Mark the first frame with **I** and the last frame to include with **O**. Press **X** to clear the range. Each source keeps its own marks, position and track choices while you work.
4. Click the video and audio track buttons, or press **V** and **U** to cycle through the available tracks. Turn off one stream to place just the other. Placing both links picture and sound.
5. Choose **Append** (A) to add the marked range at the end. For a cut elsewhere, position the playhead in **Program** before opening the source. **Insert** (comma) shifts later material. **Overwrite** (period) replaces material on the destination tracks. Both advance to the end of the new shot.
6. Press Ctrl+S to choose a new project filename. Keep the original media accessible. Reopen the `.kinewright` file in either editor.
7. Click **Export** or press Ctrl+E and choose a new MP4 filename. You can also [export the cut](#export-a-movie) before saving.

Enter switches between Source and Program with Media open. Esc returns from Source. In Program, **Append full** (A) takes the entire selected file on the first matching tracks. Append a still for about five seconds. Stills have no In or Out marks.

When playback finishes or you jump to the final cut with Down, Program holds the last picture. The next shot goes after it. Press End to place the playhead on the last frame itself, where Overwrite can replace it.

New sequences start at 1920×1080 and 30 fps. The first video sets the size and frame rate of an empty, unsaved sequence. Blood rounds odd dimensions up to even numbers. If a source exceeds the sequence size limit or falls outside 1–240 fps, the affected setting keeps its default. For example, a 300 fps clip keeps its original frame rate in Source and plays at 30 fps in the sequence. An existing project's format stays fixed.

Where a compatible video lacks color tags, Blood can assume Rec. 709. For untagged full-range 8-bit RGB stills it can assume sRGB. The import notice identifies these assumptions and the project keeps the original metadata.

## Export a movie

Click **Export** or press Ctrl+E and choose an unused filename. Blood adds `.mp4` to a name like `Cut`. If the name includes a dot, include the extension yourself, as in `Cut.v2.mp4`. Export includes all unsaved edits and renders the entire timeline, even when Source is open. The monitor mute button only affects playback.

The movie uses the project's size and frame rate, 8-bit Rec.709 SDR H.264 video and stereo AAC audio at 48 kHz. Use the original editor for other delivery settings or for projects that depend on imported LUTs, 3D models or Blender scenes.

Editing pauses during export. Press Esc or click **Cancel** to stop. If Blood is checking a large file, cancellation can take until that check finishes. Closing the window during export asks whether to cancel. Either choice keeps the edit open.

Blood checks the media used in the cut before and after rendering. Missing, changed or unverified footage blocks export. The finished movie appears under the chosen name only if that name is still free.

## Manage projects and footage

Open **File** or press Ctrl+O to open a standalone project. Ctrl+N starts a new one. A dot beside the name marks unsaved changes. Before closing or switching projects, choose **Save**, **Discard** or **Cancel**.

**Ctrl+S updates the open file.** For a separate cut, use Ctrl+Shift+S and choose an unused name. Future saves go to the new file. Both projects reference the same footage. If another editor changed the file on disk, use Save As.

Blood checks for unsaved changes every two seconds between gestures. It keeps a recovery file per session in the Kinewright state directory. After a crash, reopen the project or start a blank one for untitled work. **Recover** (Enter) restores the newest draft as unsaved edits with a fresh Undo history. If a draft fails to open, Blood leaves it on disk and offers the next one. **Later** (Escape) keeps the drafts for next time. **Discard** removes only the offered draft.

**Media** opens on a missing source when the project loads. Choose **Relink** and locate the original file. Blood verifies the recording before changing the path. Ctrl+R also works with a source selected in Media. Save the project to keep the new path.

## Manage tracks

Click **Tracks** or press T. Add video or audio tracks, move a track within its section, or remove an empty track. The top video track appears in front of the others. Keep at least one track. **Mute** and **Solo** change the project mix, including exports. **Lock** blocks clip edits for the current session, including edits to a linked partner on another track. You can still change the mix, reorder tracks and use Undo and Redo.

## Edit a clip

In Program, press Space to pause playback. Click a clip to select it. Click the ruler to move the playhead without changing the selection. Use Left and Right to step to the exact frame.

Shift-click to add or remove a clip and its linked partners. Click one clip to select just that shot, or drag any selected clip to move the group. Press Ctrl+A to select all clips outside the keyframe editor. Move, nudge, slip, copy, cut or delete the group in one undoable edit. Split cuts selected clips under the playhead. Trim and roll one shot at a time. The Inspector edits the primary clip.

Use **+** or **−** to zoom around the playhead. Ctrl+scroll zooms around the pointer over the timeline. Scroll to pan, or drag the mint bar between the zoom buttons in a wide window. **Fit** shows the whole cut. The timeline follows playback when the playhead leaves the visible range.

Drag the middle of the selected clip to move it along its track. Drag a mint handle inward to shorten the clip. The timeline previews the new position of linked clips together. The timecode above the tracks shows where the clip will start or where the trimmed edge will land.

Either end of a moving clip can snap to a cut on another clip. Press Shift after starting the drag to turn off snapping. Release to apply one edit or press Escape to cancel. If a clip is too narrow to show handles, zoom in or use **Trim in** and **Trim out** at the playhead.

To change which frames play inside a clip, select it and press **,** or **.** to slip the source by one frame. To move a cut without changing the combined length of two clips, select the clip on the left and press **Shift+,** or **Shift+.** to roll the cut. Linked picture and sound move together. A roll needs adjacent clips with enough source material on every linked track.

| Key | Action |
| --- | --- |
| + or =, − | Zoom in or out. |
| 0 | Fit the whole cut. |
| Page Up, Page Down | Pan earlier or later without seeking. |
| Up, Down | Jump to the previous or next clip edge across all tracks. |
| Ctrl+M, Shift+M | Add or remove a marker on the displayed frame. |
| Ctrl+Up, Ctrl+Down | Jump to the previous or next marker. |
| B | Show or hide Media. |
| P | Show or hide the Inspector. |
| R | Open Speed for the selected clip. |
| C | Open Cameras at the playhead. |
| Ctrl+G, Ctrl+Shift+G | Nest the selected clips in a shot or break a shot apart. |
| Ctrl+Enter, Alt+Up | Open the selected shot or return to its parent. |
| 1–9 | Choose an available angle in Cameras. |
| Shift+Left, Shift+Right | Nudge the selected keys one frame while paused in Motion, Crop, Audio or Curve. With no keys selected, nudge the key at the playhead. |
| [ and ], A | Select the previous or next file, then append the full file with Media open. |
| Alt+Left, Alt+Right | Move the selected clip and its linked clips one frame earlier or later. |
| Comma, Period | Slip the source one frame earlier or later. |
| Shift+Comma, Shift+Period | Roll the cut at the end of the selection one frame earlier or later. |
| S | Split at the playhead and select the right piece. |
| I | Trim the start. Keep the frame under the playhead. |
| O | Trim the end. Stop just before the playhead. |
| G | Move the start to the playhead on the same track. |
| Delete | Remove the selection and leave a gap. |
| Shift+Delete | Remove the selection and ripple later clips and markers earlier. |
| Ctrl+C, Ctrl+X | Copy or cut the selected clip and its linked clips. With keys selected, Ctrl+C copies keys and Cut is unavailable. |
| Ctrl+V | Paste keys or clips at the playhead. Pasting clips on or just after the last frame appends the entire linked group. |
| Ctrl+Z | Undo one edit, including linked clips. |
| Ctrl+Shift+Z or Ctrl+Y | Redo. |
| Ctrl+N / Ctrl+O | New project / Open project. |
| Ctrl+S / Ctrl+Shift+S | Save / Save As. |
| Ctrl+E | Export the whole timeline as MP4. |
| F | Open or close Finish. |
| Ctrl+T / Ctrl+Shift+T | Add a title / caption at the playhead. |
| Esc | Cancel an export or drag, clear the selection or cancel closing. |

Edits pause playback. A trim leaves a gap. A move keeps linked clips together and refuses overlaps. To split or trim a linked group, its clips must have the same start and duration, with one clip per track.

The clipboard belongs to the open project. Pasting keeps the original tracks and refuses to overwrite another clip. Ripple delete follows track sync locks and refuses a shift that would separate linked clips. Choose disjoint shots or matching spans for ripple delete. Deleting the last clip keeps the media available for another cut.


## Change playback speed

Select a timeline clip and press **R** or choose **Edit → Speed**. Pick a constant speed or use **−** and **+** to step from 10% to 1000%. A constant speed replaces the existing curve. **Reverse** plays the pictures in the opposite order. **Hold 1s** inserts a freeze at the playhead.

To build a ramp, click the graph and choose **Add point** at the start and end of the speed change. Drag a diamond sideways to move it in time or vertically to change its speed. Release to commit one edit or press **Esc** to cancel. Click a diamond or use **Previous** and **Next** to step through the points, adjust one by a frame or a percentage point, or remove it. At a jump, the control changes the speed after the point. **Blend** mixes adjacent source frames between samples.

Blood stretches recorded sound with the picture while keeping its pitch. **Reverse** plays the sound backwards. A freeze holds the picture and goes silent. The waveform follows the source, so you may still see peaks in silent parts of a ramp. Gain keys and fades work on the retimed clip. Choose constant **100%** to return to normal speed.

At very slow speeds, you may hear repeated sounds, especially on drum hits. Parts of a ramp below 5% or above 1000% play silently in either direction. Retiming a composite shot also silences it. Use Blood for playback and export when you want to hear retimed clips. The original editor mutes them.

Changing the speed of a linked picture also changes its linked audio timing. A longer clip can push later clips and markers forward. A shorter clip can leave a gap. Blood refuses changes that split a shared linked cut or move overlapping members of a camera set apart. At a J-cut or L-cut, this can prevent a slowdown that would shift the next shot’s picture and sound by different amounts.

## Cut between cameras

1. Press **C** and open **Sync**. Select at least two cameras with **+**. Choose an opening **Picture** and a **Sound** source. Sound can come from a camera or a separate recording.
2. If all the recordings share audio, click **Match sound**. Check the resulting **In** frames before placement. Blood chooses the closest match it finds within one frame of the slowest recording or timeline clock. If the match fails, the marks stay unchanged. For manual sync, open each recording in **Media** and press **I** on a common event, such as a clap.
3. Click **Add to end**. The marks align the recordings. The first video and audio tracks get the opening angle and continuous sound, including footage before the marks.
4. In **Cameras**, choose **Cut here**. Press **Space** to play, then click a preview or press **1–9** to switch pictures. The sound keeps playing. The editor uses the playback clock for the cut, even if a preview is a few frames behind. At mixed frame rates, the cut can snap to the nearest shared frame boundary. Undo removes one cut at a time.
5. For an exact frame, pause and step to it before switching. **Whole shot** pauses playback and replaces the entire shot, including frames before and after the playhead.

The highlighted tile shows the selected angle. Up to nine previews refresh at about six frames per second or slower, depending on decoding speed. **Gap** means that camera has no picture at this time. Switch angles before retiming a shot. An existing set can be reused with the same sources and relative offsets.

### Refine a camera cut

Place the playhead in the shot that starts at the cut. Open **Cameras → Refine**.

- **Incoming cut** moves to the next boundary both cameras can represent, searching up to 240 timeline frames. **Remove** extends the preceding picture through this shot. Both edits leave the sound alone.
- **Sync offset** moves a recording earlier or later. A complete recording moves on the timeline. When sound starts before frame zero, Blood trims its beginning and keeps the rest. Cut shots keep their boundaries and use different source frames. The camera needs enough footage on that side of the cut. At mixed frame rates, each step searches up to 240 timeline frames for the nearest shift that fits every cut and the recording.
- **Sound** replaces the continuous recording for the take. To switch sound inside a shot, nest the picture and recording together at each level. A longer or shorter recording can change the project length. Blood refuses to overwrite other clips or discard edits to the sound.

Offsets apply across the project. Blood blocks changes when the group is in another take or a nested shot on the timeline. After **Break apart**, you can adjust sync again once no other placement uses the group. If you copied clips before changing their sync, undo the change or copy them again before pasting.

Use **Whole shot** to replace an angle. Each correction is one Undo step.

## Edit a nested shot

Select clips on one or more tracks, then choose **Edit → Shots → Nest selection** or press **Ctrl+G**. Select the new shot and press **Ctrl+Enter** to work on its internal timeline. You can nest another selection there.

Press **Alt+Up** to return one level. **Break apart** puts the contents back on the parent timeline when the shot can be expanded safely. Undo follows edits across timelines. Opening a shot and returning to its parent add no history entries. Source marks follow you between timelines. Track destinations reset to the first available tracks.

Save, recovery and MP4 export always use the whole project. A saved project opens on the main timeline.

## Finish a cut

Press **F** or click **Finish**. For linked footage, select the picture on the timeline. The panel edits the primary clip even when several clips are selected.

### Titles and captions

Import your first video before adding text if you want the sequence to match the footage. Adding a title or caption to a new, empty project sets the sequence to 1920×1080 at 30 fps. Later imports leave your timing and layout alone.

Press **Ctrl+T** for a title or **Ctrl+Shift+T** for a caption. Type the words, use **Shift+Enter** for another line and press **Enter** to add the clip. **Esc** cancels. The first duration is three seconds for titles or two seconds for captions, rounded to whole frames at the displayed frame rate. Use **−1s**, **+1s**, **−** and **+** before adding the clip, or trim its edges afterward.

Text starts at the playhead. If the top video track is locked or occupied there, Blood creates a video track above it. Undo removes the new clip and any track it needed together.

Select the text clip and choose **Edit text** to change its words. Text must fit both the preview and the movie, up to 512 characters including line breaks. Captions wrap automatically. For a long title, add a line break with **Shift+Enter**.

**Clean**, **Social** and **Minimal** apply caption styles. Choosing **Title** on a caption restores the default title style. You can then set size, color, position, alignment and backdrop separately.

### Transitions

Select the incoming clip and open **Transition**. For a crossfade between shots, overlap them on separate video tracks with the incoming shot above. **Crossfade** reveals that shot over the layers below, or over black if the lower tracks are empty. **Black** and **White** start from a solid color. For **Push**, **Slide** and **Wipe**, choose the edge where the new picture enters.

The amber bar on the video track shows the transition length. Use **−** and **+** to change it one frame at a time, choose another effect to replace it, or click **Remove**.

Transitions affect the selected video clip. Sound inside that clip fades in over the same frames. Audio on separate tracks keeps its own fades and transitions, even when linked to the picture.

### Color

Open **Color** and drag a number horizontally to preview the change. Hold **Shift** for finer adjustments. Release to commit one Undo step, or press **Esc** during the drag to cancel. Exposure is in stops. **Reset** restores one value and **Reset all** restores the ten primary controls together.

You can correct footage, freeze frames and solid colors. A clip with more than one primary correction or a disabled, animated, masked or tracked correction needs the original editor.

### Masks and chroma key

Select a video clip, open **Finish → Matte** and pause on a frame in the clip. Choose **Rectangle** or **Ellipse** under **Mask**. Drag inside the outline to move it. Drag a corner to resize it around its center. **Feather** softens the edge inward. **Invert** swaps which side stays visible. The shape follows the clip when you move, scale or rotate it.

Choose **Path** to turn a rectangle or ellipse into a closed Bézier curve. Drag a mint square to move a point and its two handles. Drag an orange handle to bend one side of the curve. **Ctrl-drag** to pull a handle out from under a point. **Shift-click** an edge to insert a point, or **Shift-click** a point to remove it. A path has 3 to 12 points.

Remove visible path keys before changing the point count or switching back to a rectangle or ellipse. Either change also clears path keys outside the trimmed clip. If those keys were animating the outline inside the trim, that motion stops. **Undo** restores it.

Press **Add key** to record a pose. Move to another frame and drag the mask, change its size or feather, or reshape the path. **Prev** and **Next** visit hand-keyed poses. **Remove key** clears the pose at the playhead.

To track a mask, pause on a frame with a clear view of the subject. Fit the mask around a distinctive patch of texture. Keep both dimensions at 75% or less and choose a mode.

- **Position** follows movement with subpixel precision.
- **Turn + zoom** also follows rotation and uniform changes in size.
- **Plane** follows a flat surface as its perspective changes. Include detail across the whole surface, especially near the corners.

**← Track** follows the subject back to the start of the clip. **Track →** follows it to the end. You can run both from the same frame. Starting again from a tracked frame uses the current placement. Each pass replaces tracking keys in its range. **Undo** reverses one pass. **Clear track** removes all tracking from this mask. Blood applies tracking on top of your hand-keyed poses. Clearing the track leaves those poses intact.

Blood compares each frame with the starting patch, including when you invert the mask. Fast movement, occlusion or changing light can break the match. If tracking fails or you cancel, Blood discards that pass. Long runs of continuous movement can exceed the size limit for a single Undo step.

Under **Chroma key**, choose **Green** or **Blue**, or press **Pick** and click in Program. Pick samples the selected clip at that point, even where a mask or an existing key has revealed another layer. You can adjust the RGB values, **Threshold** and **Softness**. **Green spill** reduces green fringing at the edge.

Drag a number horizontally or use **−** and **+**. Hold **Shift** while dragging a number for finer control. **Esc** cancels a drag. **Remove** clears only the effect on the active tab.

Blood edits one mask and one static distance key per clip. Window masks, linked motion tracks, animated chroma keys and screen-method keys are outside this panel.

### Corner pins

Select a clip and pause over it. In **Finish → Matte → Pin**, drag any corner in Program. Drag an X or Y value to move a corner outside the viewer. Hold Shift on a value for finer control. The four corners describe the whole layer, including transparent space around titles and shapes. Crossed and collapsed corners are refused.

To put an insert on a moving surface, track a rectangle on the background clip first. Choose **Plane** for perspective. Place the insert above it within the tracked range, select the insert and click **Use track below**. Blood uses the nearest playing video layer below with a tracked mask. The track must cover the entire insert. An intervening layer that reframes the background blocks the transfer.

This copies the motion and disables the background mask in one Undo step. Later changes to the background leave the copy alone. To edit the original track, select the background and choose **Mask → Enable tracked mask**. **Reset** removes all pins from the insert, including disabled pins, in one Undo step. It leaves the background alone.

Dragging an animated corner edits it at the playhead. A pin takes effect before the clip’s regular transform. Adjust the transform in the Inspector. To edit a mask on a pinned clip, use the numeric controls under **Finish → Matte → Mask**. The ordinary transform and mask handles are hidden while the pin is active.

## Adjust picture and sound

Click a timeline clip and open **Inspector** with **P**. For linked footage, select the video clip to frame the shot or the audio clip to change its sound.

Pause on a frame inside the selected clip. Drag the picture in Program to move it. Drag a corner to scale around the center, or the round handle to rotate. The outline follows the crop. If a handle is outside the window, use the **Motion** controls.

Drag a number horizontally, hold Shift as you drag for finer control, or use **−** and **+**. **Reset** restores that value to its default. For a still image, resetting Scale restores its fit in the frame. Each drag makes one Undo step. Press Esc before releasing to cancel.

- **Motion** sets position as a percentage of the frame width and height, uniform scale, clockwise rotation and opacity.
- **Crop** trims up to 45% from each edge of the picture before rotation.
- **Audio** sets gain in dB and fades in frames. The two fades together can cover at most the length of the clip.

For dialogue cleanup, auditioning removed sounds and making Foley, use the [optional offline audio tool](sound.md). Import the new WAVs with Ctrl+I.

### Mix on the timeline

Select a clip with sound. On linked footage, select its audio clip. The gold line shows clip gain from −60 to +12 dB. You can edit it with the Inspector closed, even while the waveform loads.

The waveform shows the original recording before gain and fades. Blood draws peaks only when it can verify the recording. Long recordings can show broad peaks even when zoomed in. Zoom in to see closely spaced gain changes.

- Click the line to add a key. Drag up or down to adjust the level, or sideways to change its time. Hold Shift for 0.1 dB steps. The ruler shows the time and level during a drag.
- Click a point to seek to it. Ctrl+click removes it. Removing the last point holds its level across the clip.
- Press Esc to cancel a drag. Release to commit both changes in one Undo step. Play back to hear the mix.
- Drag away from the line to move the clip. The mint handles still trim it. If the clip is too small to show points, zoom in or use **Audio** in the Inspector.

The first gain key sets the level across the whole clip. To lower one passage, place keys at the original level on either side, then drag the line down between them. The clip fades still apply.

### Animate a shot

1. Park the playhead inside the selected clip. Click the diamond beside a **Motion** property, a **Crop** edge or **Gain** in **Audio**. The first key uses the current value.
2. Move to a different frame. Drag the number or adjust the picture in Program. Each animated property you change gets a key at that frame. To animate a diagonal move, turn on both position diamonds first. Properties without keys change across the whole clip.
3. Click a property name to show its keys. Use **‹** and **›** to jump between them. In taller windows, click the strip below the controls to seek within the shot.
4. At a filled diamond, click the timing button to cycle through **Linear**, **Ease in**, **Ease out**, **Ease in/out** and **Hold**. The setting controls the move from that key to the next. Click the filled diamond to remove a key.

### Retime a key or shape a move

Click the property name in **Motion**, **Crop** or **Audio**, then open **Curve**. The tab appears when the property has a visible key. Drag a diamond along the strip to move it. It stops at the edge of the shot or one frame short of the next key.

For close spacing, use **‹** or **›** to clear the key selection and jump to a key. **Shift+Left** or **Shift+Right** nudges the key at the playhead. The playhead follows it. Step to another key to nudge that one.

#### Select and reuse keys

- Click a diamond on the strip. Ctrl+click toggles individual keys. Shift+click selects a range. Ctrl+A selects all visible keys on that property.
- Drag across empty space on the strip to draw a box. Hold Ctrl or Shift as you start to add to the selection. Selected keys turn gold.
- Drag any selected key or nudge the group. The keys keep their spacing. The whole group stops when any key reaches the clip edge or would touch an unselected key.
- Press Ctrl+C, move the playhead and press Ctrl+V. The first copied key lands at the playhead. You can paste on another shot by selecting the same property. A collision, an out-of-shot key or a value the destination cannot represent cancels the whole paste. Undo reverses the whole group in one step.

When two shots use different whole percentages for scale, Blood matches the copied key values exactly or refuses the paste. Rounding between keys can differ slightly.

Esc clears the key selection before it clears the clip. Cut and Delete leave the clip alone while keys are selected. Ctrl+V uses the last thing you copied or cut. A copied clip still pastes when keys are selected. To paste keyframes, select the matching property in the Inspector on the destination clip.

#### Shape the timing

With two or more visible keys, the graph shows the move highlighted on the strip. Time runs left to right. Height shows progress toward the second value, even for a fade out. At a middle key the graph shows the move that starts there. Outside the range of visible keys it shows the nearest visible pair.

While several keys are selected, the graph is read-only. Press **Esc** to clear the group or click one key to bring back the timing controls.

Pause between the keys to preview the change in Program. Drag the orange circle to shape the start or the blue circle to shape the finish. **Hold** has no handles. Click **Hold** or **Bezier** to return to **Linear**. Press **Escape** during a drag to cancel, or release to make a single edit.

Adding a key inside an eased move samples the value at that frame. The new key inherits the previous key’s timing, so the easing starts over and the motion on either side can change. **Reset** changes the value at the playhead for an animated property. One Undo reverses both axes of a drag.

Splitting or trimming hides Motion and Crop keys outside the shot. If all keys lie before or all lie after the shot, the property holds its nearest value. Changing that value or starting a new animation replaces those hidden keys on this clip.

Keys on opposite sides of a shot still animate it, even if the strip is empty. To freeze the property at its current value in that case, click its diamond twice. The first click adds a key. The second removes it, clears the hidden keys for that property and holds the value across the clip. Choose **Undo** twice to restore the original curve.

Trimming or splitting an animated audio clip drops gain keys outside each new clip and sets keys at its boundaries. This can change the shape of an eased ramp. Use Undo to recover the original envelope. Fade lengths stay static. Blood hides unsupported controls, including tracked transforms, motion presets, and gain or fades on clips edited in audio samples.

## Record without opening a desktop window

After building, run this from the Kinewright root to record 16 seconds of the native editor in a private X server.

```sh
./experiments/blood-editor/record path/to/project.kinewright
```

The command prints the output directory under `target/blood-editor`. It saves a silent `playback.mp4` and the frame log in `player.log`. Use a standalone project and footage stored inside this checkout. With no argument it uses the local example below.

The recording runs inside Bubblewrap with Xvfb, Mesa lavapipe and a virtual PipeWire sink. It has its own display sockets and no hardware GPU devices. This path needs Xvfb, Python 3, libX11, Mesa EGL and lavapipe, D-Bus, PipeWire, WirePlumber and a system FFmpeg with x11grab and libx264. The script uses the Arch Linux paths for the Mesa drivers.

### Verify a rough cut

Build the fixture tools with `python3 scripts/build-ffmpeg.py --profile testgen`. Install Python 3.12 or later, `ffprobe`, `libXtst`, `xdg-desktop-portal` and its GTK backend alongside the recording dependencies. After the [release build](#release-build), run the following check.

```sh
./experiments/blood-editor/record --release --verify-rough-cut
```

The check generates two H.264 sources with sound. It imports them with `--new`, plays the first shot through to the end, places the next shot with Overwrite, repeats the edit after Undo and inserts a middle shot. After Undo and Redo, it opens Source and exports the unsaved timeline through the GTK file chooser. It saves and reopens the project in Blood, then verifies the media fingerprints, frame ranges and linked tracks. It decodes `master.mp4` and checks the pictures and sound against the three selected source ranges. The test's paths under `/out` belong to its private filesystem.

### Verify editing

Run `./experiments/blood-editor/record --release --verify-refine` to match two cameras by sound, move and remove a cut, correct sync and change microphones. The check edits a shot two levels deep and compares the picture and both audio channels in two exports, one from inside the shot and one after reopening the project.

Run `./experiments/blood-editor/record --release --verify-tempo` to sync two cameras five frames apart, cut between them, replace a shot and edit linked speed points. The check switches cameras by keyboard and mouse during playback, samples both moving tiles and Program, then checks the exported frames and uninterrupted stereo against the sources. It also tests Undo, Redo and reopening the saved cut. Exports at half and double speed use two tones with changing levels to check pitch and timing. The ramp and reverse checks compare pictures with source frames, measure silence inside each hold and check both tones in sampled sections before and after it.

Run `./experiments/blood-editor/record --release --verify-paths` to edit an animated Bézier mask, follow a moving subject and check the exported edges after reopening the project.

Run `./experiments/blood-editor/record --release --verify-motion` to track a rotating plane in both directions. It checks the saved corner positions, reopens the project and tests all four mask edges in every exported frame.

Run `./experiments/blood-editor/record --release --verify-pins` to fit a four-color insert to a moving plane. It checks the manual drag, track transfer, Undo, Redo, the saved corners, Program and the reopened export.

Run `./experiments/blood-editor/record --release --verify-matte` for a two-layer composite. The check reads Program pixels, edits rectangle and ellipse masks, samples the screen color behind a mask, exercises Undo and Redo, reopens the project and checks all 80 frames in the exported movie.

Run `./experiments/blood-editor/record --release --verify-finishing` to edit two overlapping solid colors. The check changes the transition and exposure, cancels a drag, undoes and redoes a grade, types a multiline title and restyles a caption. It reopens the saved project, exports from that session and checks the decoded colors and text placement.

Run `./experiments/blood-editor/record --release --verify-projects` to test project recovery. This check moves one source file, reopens the project, relinks the missing source, moves three linked shots and saves under a second name. It checks waveform peaks after Open, Relink and Recover. It ends the sandboxed editor process after Undo, recovers the edits past a deliberately damaged draft and compares the two saved projects byte for byte.

Run `./experiments/blood-editor/record --release --verify-edits` after a release build. The check uses `libXtst` to edit a two-track project of solid colors in the sandbox. It checks the project file after each of 28 saves.

It exercises linked edits, ripple delete with a marker, canvas moves, crop, rotation and Bézier handles. It also box-selects two keys, moves the pair, pastes their values and timing, undoes and redoes the paste, then nudges two nonadjacent keys and a range. Finally it nudges two keys independently at the playhead and pastes a linked clip while keys are selected.

### Verify the display path

For an SDR cut with at least five different timeline frames, add `--verify` before the project path. This checks that the recording used at least two display slots with zero full-frame readbacks and uploads. It then starts the player again on the private display with `KINEWRIGHT_FORCE_UPLOAD=1`. The check fails unless the second run detects both kinds of copy. Its trace is in `control.log`.

## Open on the desktop

Run from the Kinewright root on Linux with a Wayland or X11 display and Vulkan.

```sh
./experiments/blood-editor/run path/to/project.kinewright
```

An existing cut opens playing and muted. An empty project waits for footage. Space toggles playback. Drag the ruler to scrub without changing the selection. Starting a drag on an unselected clip selects it and scrubs. Scrubbing resumes playback if the cut was playing. Left and Right step one frame. Home and End seek to the first and last frames. M toggles sound. L toggles looping.

Use `--demo` to loop the local Helen Hill practice edit at `target/title-shots/moving/captioned.kinewright`. That project and its footage are local files. Use `KINEWRIGHT_LOOP=1` to loop a supplied project.

## First build

Follow [the Linux build instructions](../../docs/BUILDING.md) and install Bubblewrap. The UI build needs two unpacked directories.

- Set `BLOOD_HOME` to the directory containing the [Blood 0.0.26 Linux x86-64 compiler](https://github.com/anomalyco/blood/releases/tag/v0.0.26) and its standard library.
- Set `BLOOD_SRC` to the root of the [matching source tree](https://github.com/anomalyco/blood/tree/v0.0.26) containing `pkg/ui`.

The launcher also recognizes these under `target/swarm/wave7/blood` as `tool` and `blood-0.0.26`, respectively.

```sh
source ./scripts/setup-ffmpeg.sh
./experiments/blood-editor/run --build-only
```

The launcher builds missing binaries and reuses them on subsequent runs. Repeat `--build-only` after source changes, or use `--build` to rebuild and open a desktop window. Build output, cached native library paths and the playback cache live in `target/blood-editor`. Set `KINEWRIGHT_TRACE=1` to log seeks, play requests and frames submitted to Blood.

### Release build

Put `--release` first on both commands to optimize the Rust engine, media helpers and Blood UI. Development builds remain available in a separate directory.

```sh
./experiments/blood-editor/run --release --build-only
./experiments/blood-editor/record --release --verify path/to/project.kinewright
```

Use `./experiments/blood-editor/run --release path/to/project.kinewright` for a desktop window. See [timeline playback](smear/playback.md) to build the Smear worker and compare decoder performance.

Blood warns that Clang 23.1.4 can miscompile vectorized loops in optimized builds. Use a fixed system Clang such as 23.1.8 or later for the UI. The Smear worker also accepts a compiler path through `BLOOD_CC`.

## Scope

The window creates and opens standalone projects, including empty sequences. Use the original editor for Studio projects, projects with LUT, model or Blender assets, sample-level audio edits and trims across speed curves.

Blood separates the `Library`, `Media`, `Editing` and `Projects` services. Applying an edit needs no file-writing effect. The [clip commands](cut.rs) use Kinewright's operations and [history](timeline.rs). Each UI build checks [selection at cut boundaries](dock/cut_tests.blood) and [dragging and snapping](dock/drag_tests.blood).

[Blood](dock/lib.blood) owns the native window, input, transport, timeline and program monitor. The [Rust bridge](bridge.rs) opens and validates the document through Kinewright, then drives its media engine. The engine decodes the source clips, mixes audio and composites the timeline, including titles and captions. A failed audio stream gets one retry within ten seconds. The player can skip pictures when rendering falls behind the clock.

## How the window draws the program

[The build script](build-ui) overlays a small [Linux host](host.c) on the pinned Blood UI package in a private mount. The original package stays unchanged. The host draws rectangles, glyphs and clipped images. Program uses one texture slot. Up to nine [camera previews](monitors.rs) use separate slots and update independently.

[The window](surface.rs) creates a Vulkan device and queue that Kinewright also uses for compositing. For SDR, [the bridge](picture.rs) takes a display frame from Kinewright and creates an sRGB sampling view of the same texture. The program is composited over opaque black. Blood's shader handles premultiplication, so the display lookup table leaves the color bytes unchanged.

[The painter](painter.rs) binds the current texture for each draw. It reuses unchanged panel rectangles when moving them into the background cannot cover earlier text or video. The player retains the frame lease across paused redraws and resizing, returning it on replacement or close. Only a submitted picture with a current media stamp gets an acknowledgement. Submission does not prove physical scanout.

At the start of a cut, Blood [prepares picture 1 while paused](smear/startup.md#preparing-picture-1-while-paused) in a spare GPU texture. If it cannot reuse that picture, the [startup wait](smear/startup.md#preparing-picture-1-before-audio-starts) still allows up to 60 ms after the audio buffer fills. In 48 paired Intel trials, the first moving picture arrived a median 17.5 ms sooner after Play. Immediate playback from project open still took about 1.49 seconds.

[Frame deadlines](smear/deadlines.md) smooth out irregular audio ticks during direct playback. At 25 fps the editor can wait up to 12 ms on hardware and 24 ms on software Vulkan. A seek, restart or jump to a later picture can bypass the wait. See the [hardware pacing and 1080p trials](smear/hardware.md) for the effect on picture timing and startup.

Zero-copy here means Blood samples the composited SDR texture directly from Kinewright's display pool. The counters cover full-frame readbacks and uploads on that path. They exclude source decoding, uploads into the compositor, startup checks, small validity flags, UI data, swapchain and window-system copies, and screen recording. CPU preview frames, including managed HDR output, use an upload. The trace prints the slot, readbacks and uploads so a fallback is visible.

## Try Smear on a timeline

FFmpeg remains the default. To use [Smear](smear/) for H.264 pictures, set `SMEAR_SRC` to the pinned checkout described there. After the first build, run these commands from the repository root.

```sh
KINEWRIGHT_DECODER=smear ./experiments/blood-editor/run --build-only
KINEWRIGHT_DECODER=smear ./experiments/blood-editor/record --verify path/to/project.kinewright
python3 experiments/blood-editor/smear/playback.py path/to/project.kinewright
```

The second command records the private window. The third compares both decoders without a screen recorder. For interactive playback, set `KINEWRIGHT_DECODER=smear` when using the desktop launcher above. See the [timeline results and format limits](smear/playback.md).
