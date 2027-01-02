# Kinewright and the Blood editor

You can [make a rough cut from fresh footage](README.md#make-a-rough-cut) in the native Blood window, [add text, transitions and color correction](README.md#finish-a-cut), [export an MP4](README.md#export-a-movie) and open the saved project in either editor. Both editors use Kinewright's Rust operations and history.

## What works today

| Area | Where it works |
| --- | --- |
| Projects and edits | The [original Linux editor](../../README.md#features) imports footage and edits timelines. Human and agent edits share the Rust operation history, validation and Undo. |
| Finishing | The original editor has grading, audio mixing, motion, compositing, captions and export. It also has transcript editing, agent tools and Studio review. |
| Blood window | [Blood](README.md#open-on-the-desktop) supports playback, scrubbing, stepping, looping and mute. Preview a source, mark a range, choose video and audio tracks, then append, insert or overwrite. Jump between cuts and markers, zoom and pan. |
| Timeline | [Edit linked clips](README.md#edit-a-clip) with split, trim, drag, snap, nudge, slip, roll, cut, copy, paste, delete and ripple delete. Undo and redo work across clip and marker changes. [Select and edit groups](README.md#edit-a-clip) across tracks. |
| Projects in Blood | [Save in place or under another name](README.md#manage-projects-and-footage), recover a draft, relink footage and [manage tracks](README.md#manage-tracks). |
| Speed and multicam | [Retime a clip](README.md#change-playback-speed) with a constant speed, ramp, hold or reverse. [Sync cameras by sound or In marks](README.md#cut-between-cameras) and switch between simultaneous previews without interrupting playback. Change angles, cut timing, sync offsets and sound after placement. Blood preserves pitch on speed changes and silences holds. |
| Composite shots | [Nest selected clips](README.md#edit-a-nested-shot), edit inside the shot, return to its parent or break it apart. Save and export cover the whole project. |
| [Inspector](README.md#adjust-picture-and-sound) | Drag, resize and rotate a shot in Program. [Animate position, scale, rotation, opacity, crop and gain](README.md#animate-a-shot). [Select, move and paste groups of keys](README.md#select-and-reuse-keys). [Shape moves](README.md#retime-a-key-or-shape-a-move) with Bézier handles. [Drag gain points over timeline waveforms](README.md#mix-on-the-timeline) and adjust fade lengths. |
| [Finish](README.md#finish-a-cut) | Create and edit titles and captions, choose from 15 incoming transitions and adjust exposure, white balance, contrast, tonal ranges and saturation. |
| Picture and sound | The Rust engine decodes and mixes the actual project. Blood [samples the finished SDR texture](README.md#how-the-window-draws-the-program) on the same GPU. Source frames can still need uploads. CPU and managed HDR previews use a copy. |
| Decoders | FFmpeg is the default. [Smear](smear/playback.md) is optional for supported H.264 MP4 files. Footage with B-frames still needs FFmpeg. |

## Current playback work

At 25 fps the editor has 40 ms per picture. We reduced GPU allocations, reused unchanged panels, [prepared the first moving picture while paused](smear/startup.md), and [kept captions in memory](smear/caption-residency.md) when two video layers compete for space.

The [full 65.68-second test](smear/paired-scheduling.md#full-timeline) included 130 caption changes. With the preview limit raised to 1080p, both decoders submitted every picture in one play each on Intel. That edit changes the main shot while the inset keeps going.

[Cutting the inset backward](smear/inset-seek.md) exposed a different stall. Both shots read the same file. As soon as the inset reader has the last frames of its old shot, it can seek to the new one while the other reader keeps playing the main shot. The [backward cut test](smear/backward-inset.md) measures that change at both preview sizes.

These measurements end when Blood submits the picture. They do not measure when a monitor displays it. The Intel runs use an isolated display and virtual audio. The default preview limit remains 1280 pixels wide.

## From a rough cut to a finished project

The [December comparison](../../docs/reports/2026-12-31-kinewright/report.html) shows which controls have moved to Blood. The [original roadmap](../../docs/ROADMAP-AND-WORKFLOWS.md#development-priorities) covers nine areas. Blood can show an existing grade, composite or mix through the shared renderer and [export the timeline](README.md#export-a-movie) as H.264 SDR with AAC sound. Use the original editor for advanced grading, compositing, external LUTs, 3D models, Blender scenes and other delivery settings.

We reopened one linked trim and move saved by Blood at `c687f466`. The two preview paths matched byte for byte on 31 sampled pictures. The mix matched the source calculation within 0.01 dBFS across 205 windows. The original engine exported the full 65.68-second edit with sound. The [native editing check](README.md#record-without-opening-a-desktop-window) covers newer commands by comparing the saved project files.

The [fresh-footage check](README.md#verify-a-rough-cut) exports a 155-frame cut made from two sources before saving the project. In a separate test, we made a 20-second cut from three ranges of the Helen Hill practice footage. The original editor opened it and showed both ends of all three shots. The Blood window exported 500 frames and 20 seconds of stereo audio at 48 kHz. We checked the decoded pictures and sound against the selected ranges on an isolated software display.

1. **Refine the edit.** Add tools to adjust an existing camera set and correct a switch after recording a pass.
2. **Finish and review.** Connect the Studio writer before saving Studio projects. Bring over transcript and agent edits, versions, review, advanced grading and more delivery options.
3. **Bring over [3D models](#3d-models-in-blood).** Start with a compressed model over footage and check that the saved project opens in both editors.

Alongside that work, test longer cuts on the RTX 3090 desktop with real audio and display timing. Include half-speed layers, repeated frames, multiple source files and ordinary camera footage. Keep the Intel laptop as a second test machine. Use FFmpeg for broad format coverage while comparing Smear on supported clips.

## 3D models in Blood

The original editor [places GLB models over footage](../../docs/BL1-3D-LAYERS.md#slice-1-a-model-on-footage). Blood still needs to copy the model files beside each saved project before it can edit these cuts.

First, try [Needle's Blood decoders](https://github.com/needle-tools/blood-3d-formats#compress-gltf-files) on self-contained GLBs with Draco or meshopt compression. Bound the memory used during decompression and pass the expanded GLB through [Kinewright's model checks](../../crates/kinewright-media/src/model/load/document.rs). Save a copy, reopen it in both editors and compare the camera, animation and video mapped onto a model screen in preview and export.

Then measure whether Needle's packed scenes and KTX2 textures reduce GPU memory or frame time on the same shot. Evaluate MaterialX separately for editable materials.

### Reconstructing a selected shot

Try [SceneAnything's reconstruction method](https://arxiv.org/html/2611.25340v1) on one continuous shot of a room. Run it in the background and keep the footage intact. Compare the reconstructed camera and lighting with the original frames, then move one object and inspect the surfaces it reveals. Mark which surfaces the system inferred. The paper leaves human reconstruction and continuity across cuts open.

Start reconstruction only when the editor requests it. The authors [estimate a median cost of $47 per scene for output tokens](https://arxiv.org/html/2611.25340v1#S4.SS1), before running the vision models, fitting the scene or rendering it. Measure the cost and time for one shot before trying a longer sequence.
