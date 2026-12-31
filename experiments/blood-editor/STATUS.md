# Kinewright and the Blood editor

You can [edit a standalone Kinewright project](README.md#edit-a-clip) in the native Blood window and save a new copy. Both editors use Kinewright's Rust operations and history.

## What works today

| Area | Where it works |
| --- | --- |
| Projects and edits | The [original Linux editor](../../README.md#features) imports footage and edits timelines. Human and agent edits share the Rust operation history, validation and Undo. |
| Finishing | The original editor has grading, audio mixing, motion, compositing, captions and export. It also has transcript editing, agent tools and Studio review. |
| Blood window | [Blood](README.md#open-on-the-desktop) supports playback, scrubbing, stepping, looping and mute. You can [drag clips and trim handles](README.md#edit-a-clip), snap to cuts, split clips, undo and redo edits, and save numbered copies. |
| Picture and sound | The Rust engine decodes and mixes the actual project. Blood [samples the finished SDR texture](README.md#how-the-window-draws-the-program) on the same GPU. Source frames can still need uploads. CPU and managed HDR previews use a copy. |
| Decoders | FFmpeg is the default. [Smear](smear/playback.md) is optional for supported H.264 MP4 files. Footage with B-frames still needs FFmpeg. |

## Current playback work

At 25 fps the editor has 40 ms per picture. We reduced GPU allocations, reused unchanged panels, [prepared the first moving picture while paused](smear/startup.md), and [kept captions in memory](smear/caption-residency.md) when two video layers compete for space.

The [full 65.68-second test](smear/paired-scheduling.md#full-timeline) included 130 caption changes. With the preview limit raised to 1080p, both decoders submitted every picture in one play each on Intel. That edit changes the main shot while the inset keeps going.

[Cutting the inset backward](smear/inset-seek.md) exposed a different stall. Both shots read the same file. As soon as the inset reader has the last frames of its old shot, it can seek to the new one while the other reader keeps playing the main shot. The [backward cut test](smear/backward-inset.md) measures that change at both preview sizes.

These measurements end when Blood submits the picture. They do not measure when a monitor displays it. The Intel runs use an isolated display and virtual audio. The default preview limit remains 1280 pixels wide.

## Recommended build order

1. **Compare the saved edit in both editors.** Check picture, sound and export around linked cuts and gaps. Connect the Studio writer session before allowing writes to Studio projects.
2. **Extend timeline editing.** Add timeline zoom for precise edits on short clips and ripple edits to close gaps.
3. **Build out the workspace.** Bring over import, the media bin, source marks and the Inspector. Then connect transcript and agent edits, versions, review, finishing controls and export.
4. **Bring over [3D models](#3d-models-in-blood).** Start with a compressed model over footage and check that the saved project opens in both editors.

Alongside that work, test longer cuts on the RTX 3090 desktop with real audio and display timing. Include half-speed layers, repeated frames, multiple source files and ordinary camera footage. Keep the Intel laptop as a second test machine. Use FFmpeg for broad format coverage while comparing Smear on supported clips.

## 3D models in Blood

The original editor [places GLB models over footage](../../docs/BL1-3D-LAYERS.md#slice-1-a-model-on-footage). Blood still needs to copy the model files beside each saved project before it can edit these cuts.

First, try [Needle's Blood decoders](https://github.com/needle-tools/blood-3d-formats#compress-gltf-files) on self-contained GLBs with Draco or meshopt compression. Bound the memory used during decompression and pass the expanded GLB through [Kinewright's model checks](../../crates/kinewright-media/src/model/load/document.rs). Save a copy, reopen it in both editors and compare the camera, animation and video mapped onto a model screen in preview and export.

Then measure whether Needle's packed scenes and KTX2 textures reduce GPU memory or frame time on the same shot. Evaluate MaterialX separately for editable materials.

### Reconstructing a selected shot

Try [SceneAnything's reconstruction method](https://arxiv.org/html/2611.25340v1) on one continuous shot of a room. Run it in the background and keep the footage intact. Compare the reconstructed camera and lighting with the original frames, then move one object and inspect the surfaces it reveals. Mark which surfaces the system inferred. The paper leaves human reconstruction and continuity across cuts open.

Start reconstruction only when the editor requests it. The authors [estimate a median cost of $47 per scene for output tokens](https://arxiv.org/html/2611.25340v1#S4.SS1), before running the vision models, fitting the scene or rendering it. Measure the cost and time for one shot before trying a longer sequence.
