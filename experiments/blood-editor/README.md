# Play a Kinewright cut in Blood

## Record without opening a desktop window

After building, run this from the Kinewright root to record 16 seconds of the native editor in a private X server.

```sh
./experiments/blood-editor/record path/to/project.kinewright
```

The command prints the output directory under `target/blood-editor`. It saves a silent `playback.mp4` and the frame log in `player.log`. Use a standalone project and footage stored inside this checkout. With no argument it uses the local example below.

The recording runs inside Bubblewrap with Xvfb, Mesa lavapipe and a virtual PipeWire sink. It has its own display sockets and no hardware GPU devices. This path needs Xvfb, Mesa EGL and lavapipe, D-Bus, PipeWire, WirePlumber and a system FFmpeg with x11grab and libx264. The script uses the Arch Linux paths for the Mesa drivers.

## Open on the desktop

Run from the Kinewright root on Linux with a Wayland or X11 display and Vulkan.

```sh
./experiments/blood-editor/run path/to/project.kinewright
```

The window plays the saved timeline and starts muted. Space toggles playback. Click or drag across the tracks to seek. A drag resumes playback if the cut was playing. Left and Right step one frame. Home and End seek to the first and last frames. M toggles sound. L toggles looping.

Without an argument the launcher loops the local Helen Hill practice edit at `target/title-shots/moving/captioned.kinewright`. That project and its footage are local files. On a fresh checkout, pass a standalone project with accessible media. Use `KINEWRIGHT_LOOP=1` to loop a supplied project.

## First build

Follow [the Linux build instructions](../../docs/BUILDING.md) and install Bubblewrap. The UI build needs three unpacked directories.

- Set `BLOOD_HOME` to the directory containing the [Blood 0.0.26 Linux x86-64 compiler](https://github.com/anomalyco/blood/releases/tag/v0.0.26) and its standard library.
- Set `BLOOD_SRC` to the root of the [matching source tree](https://github.com/anomalyco/blood/tree/v0.0.26) containing `pkg/ui`.
- Set `WGPU_HOME` to the unpacked [wgpu-native v29.0.1.1 Linux x86-64 release](https://github.com/gfx-rs/wgpu-native/releases/tag/v29.0.1.1) containing `include` and `lib`.

The launcher also recognizes these under `target/swarm/wave7/blood` as `tool`, `blood-0.0.26` and `wgpu`, respectively.

```sh
source ./scripts/setup-ffmpeg.sh
./experiments/blood-editor/run --build-only
```

The launcher builds missing binaries and reuses them on subsequent runs. Repeat `--build-only` after source changes, or use `--build` to rebuild and open a desktop window. Build output, cached native library paths and the playback cache live in `target/blood-editor`. Set `KINEWRIGHT_TRACE=1` to log seeks, play requests and frames submitted to Blood.

## Scope

This is a read-only playback experiment for standalone documents. Studio-owned projects need a writer session. The window has no editing or save commands.

[Blood](dock/lib.blood) owns the native window, input, transport, timeline and program monitor. The [Rust bridge](bridge.rs) opens and validates the document through Kinewright, then drives its media engine. The engine decodes the source clips, mixes audio and composites the timeline, including titles and captions. Blood copies each new RGBA frame into a reusable buffer and uploads it with `Window.replace_image`. The bridge acknowledges the frame after calling present. A submission does not prove physical scanout. If the audio stream fails during playback, the bridge tries to reopen it once. A second failure within ten seconds stops playback. If rendering falls behind the clock, intermediate frames can be skipped.
