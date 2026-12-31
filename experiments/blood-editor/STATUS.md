# Kinewright and the Blood editor

You can play a saved Kinewright project in a native Blood window. The proposed next milestone is to make an edit in that window, undo it, redo it, save a copy and reopen it in either editor.

## What works today

| Area | Where it works |
| --- | --- |
| Projects and edits | The [original Linux editor](../../README.md#features) imports footage and edits timelines. Human and agent edits share the Rust operation history, validation and Undo. |
| Finishing | The original editor has grading, audio mixing, motion, compositing, captions and export. It also has transcript editing, agent tools and Studio review. |
| Blood window | [Blood](README.md#open-on-the-desktop) opens a standalone project through Kinewright. It shows the timeline and program monitor. You can play, pause, scrub, step, loop and mute. It has no edit or save commands. |
| Picture and sound | The Rust engine decodes and mixes the actual project. Blood [samples the finished SDR texture](README.md#how-the-window-draws-the-program) on the same GPU. Source frames can still need uploads. CPU and managed HDR previews use a copy. |
| Decoders | FFmpeg is the default. [Smear](smear/playback.md) is optional for supported H.264 MP4 files. Footage with B-frames still needs FFmpeg. |

## Current playback work

At 25 fps the editor has 40 ms per picture. We reduced GPU allocations, reused unchanged panels, [prepared the first moving picture while paused](smear/startup.md), and [kept captions in memory](smear/caption-residency.md) when two video layers compete for space.

The [full 65.68-second test](smear/paired-scheduling.md#full-timeline) included 130 caption changes. With the preview limit raised to 1080p, both decoders submitted every picture in one play each on Intel. That edit changes the main shot while the inset keeps going.

[Cutting the inset backward](smear/inset-seek.md) exposed a different stall. Both shots read the same file. As soon as the inset reader has the last frames of its old shot, it can seek to the new one while the other reader keeps playing the main shot. The [backward cut test](smear/backward-inset.md) measures that change at both preview sizes.

These measurements end when Blood submits the picture. They do not measure when a monitor displays it. The Intel runs use an isolated display and virtual audio. The default preview limit remains 1280 pixels wide.

## Recommended build order

1. **Make a real edit.** Select a clip in Blood, split it at the playhead and trim it. Send the same operations as the original editor. Refresh the timeline and monitor from the resulting document. Check that one Undo reverses one gesture and that Redo restores the same frames and sound.
2. **Prove the round trip.** Save a standalone copy, reopen it in both editors and compare the cut, sound and export. Keep the source project untouched on failure. Connect the Studio writer session before allowing writes to Studio projects.
3. **Build out the workspace.** Bring over import, the media bin, source marks, linked audio, snapping, ripple edits and the Inspector. Then connect transcript and agent edits, versions, review, finishing controls and export. Keep the existing Rust engine and history behind both interfaces.

Alongside that work, test longer cuts on the RTX 3090 desktop with real audio and display timing. Include half-speed layers, repeated frames, multiple source files and ordinary camera footage. Keep the Intel laptop as a second test machine. Use FFmpeg for broad format coverage while comparing Smear on supported clips.
