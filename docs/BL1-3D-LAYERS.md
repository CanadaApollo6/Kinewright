# BL1: 3D models and particles beside footage

Riel agreed on the order on 2026-12-25. [2D particles](MO9-PARTICLES.md), [native GLB models](#slice-1-a-model-on-footage), and
[model screens and floor shadows](#slice-2-a-phone-with-a-playing-screen) are available in local projects.

This plan covers 3D models and particles in an edit. It replaces the parts of
[BL0](BL0-BLENDER-PROGRAMME.md) listed at the end. The original code references are to `9f3da28c`. Links
were read, and tests run on Riel's laptop, on 2026-12-24 and 2026-12-25. Anything inferred or not yet measured
says so. Operation names after slice 2 are proposals.

## Recommendation

**Draw glTF models inside Kinewright first. Add Blender later, as a background renderer whose result is an ordinary
video clip. Ship 2D particles before either.**

A model drawn by Kinewright changes while you drag it, plays without a render step, and uses the same keys, undo and
export as every other layer. Most of what the brief asks for is this kind of work: device mockups, camera moves with
depth, and 3D layers ([job E](PRODUCT-BRIEF-2026-10.md#jobs-in-priority-order)).

Blender makes better pictures: bounced light, real glass, cloth, smoke. It also makes you wait. Until it is connected,
you can still model in Blender yourself and export a `.glb` file.

I would change my mind if:

- the first real video needs glass, cloth, smoke or soft indoor light that slice 1 cannot fake. Then Blender moves up
  to second;
- you mostly want finished Blender animations, not models you place yourself. Then Blender goes first;
- slice 1 cannot hold 30 fps in a 720p preview on this laptop with footage below it. Models would then need a render
  step anyway, and Blender does that better.

## The renderers compared

| | Kinewright draws glTF | Blender in the background | Both, in that order |
| --- | --- | --- | --- |
| Videos it suits | Phone and laptop mockups, logos, 3D type, products | Hero shots, glass, cloth, smoke, finished scenes | All of them |
| Seeing a change | Next preview frame (target, to be measured) | A test still, then a full render. Time to be measured | Live first, render only when needed |
| Camera and depth | Real perspective. Parts of a model hide each other | The same, plus lens blur | The same |
| Light and shadow | One main light, a studio surround, a shadow on a floor | Bounced light, soft shadows, [shadow catcher](https://docs.blender.org/manual/en/5.2/render/cycles/object_settings/object_data.html) | Good enough live, better when rendered |
| Motion blur | Several draws averaged across the shutter | [Built in](https://docs.blender.org/manual/en/5.2/render/cycles/render_settings/motion_blur.html) | Both |
| Transparency | The path composite shots already use | [Transparent film](https://docs.blender.org/manual/en/5.2/render/cycles/render_settings/film.html), saved as PNG with alpha | Both |
| Colour | Linear light in the working frame, then the normal grade | sRGB PNG first. Glow and HDR need EXR later | Both |
| Work | Large: file checks, shading, shadows, handles, a CPU reference | Medium: a jail, a driver script, jobs, scene checks | Largest, but each part is usable alone |
| Memory | About 111 MiB of GPU targets at 1080p, plus the model | A second large program. Capped, one at a time | Each part as listed |
| Later, without Blender | Always works. The model is in the project | Works. The rendered clip is in the project | Works |

The 111 MiB is arithmetic: 4x antialiasing on a half-float colour target (63.3) and a 32-bit depth target (31.6), plus
the resolved picture (15.8). At 720p it is 49 MiB, and at UHD 443 MiB. The compositor's pool of spare textures holds
256 MiB (`crates/kinewright-media/src/compositor.rs:936`), so UHD export needs its own allowance.

Neither renderer knows how deep the footage is. A model can sit in front of a person or behind a masked copy of the
clip. A clean outline of a moving person waits for [JA-2](JA2-PERSON-SEPARATION.md), which has not started.

## How it fits the renderer

A composite shot is already a picture that the GPU draws before the layer that shows it. `stage_shot` schedules a pass
into a transparent half-float texture (`compositor.rs:2269`). The layer samples it as linear, premultiplied colour
(`compositor.rs:566`, `compositor.wgsl:908`), and effects, transitions and blend modes follow. Preview and export
prepare every kind of layer in one place (`crates/kinewright-media/src/render.rs:1722`).

A model layer would do the same with a different pass, and nothing would be copied back to the CPU. The compositor has
no depth buffer today (`compositor.rs:1547`, `:2048`), so the model pass brings its own depth and antialiasing.
Particles need the same kind of layer without depth, so building them first proves this part on a smaller feature.

Existing Rust renderers do not fit. [rend3](https://github.com/BVE-Reborn/rend3) is archived. Bevy's renderer 0.20.1
needs wgpu 30, while Kinewright pins 29.0.4 (`Cargo.toml:66`). A small shading pass of our own is the better choice.
To read files, use the [`gltf`](https://docs.rs/crate/gltf/1.4.1) crate with its file loading off, and check sizes and
offsets first. Its last release, 1.4.1, is from 2024-05-10. A ["Fix panics"](https://github.com/gltf-rs/gltf/pull/471)
change merged on 2026-05-11 is unreleased, so pin that commit if damaged test files make 1.4.1 panic.

## Particles (MO9) can come first

The 2D compositor draws [particle clips](MO9-PARTICLES.md) directly. A particle's position can be worked out from its
number, a seed and its age, with no stored simulation. Any frame can then be drawn on its own, so scrubbing, reversing
and exporting give the same picture.

- **You click** **Add particles** in the media bin and choose dust, sparks, snow, confetti or embers. Drag the emitter
  on the picture. The Inspector has amount, size, speed, spread, gravity, colour, lifetime and seed. Position, amount
  and size take keys.
- **The agent calls** `prepare_edit_plan` with `add_particle_clip`, then the existing effect operations
  to change it.
- Sparks use the existing **Add** blend. Streak length comes from speed and shutter time, so fast particles blur
  correctly.
- Attach a named motion track to **Transform · Position X / Y** to follow a subject with the whole layer.
  The emitter keeps its own keys. Direct attachment to the emitter would need a separate target.

Each clip supports up to 4,096 live particles. Particles that pass behind a model or bounce
come after slice 3. Smoke and fluid belong to Blender.

## The slices

### Slice 1: a model on footage

1. Save a local project. Choose **Import** and select a self-contained `.glb`, or drop the file into
   the editor. Keep the project's `.kinewright-assets` folder beside it. Studio projects don't yet
   support model files.
2. Drag the model's card from the Media Bin to the frame where it should appear. This places a
   two-second clip above the picture, in the main timeline or the shot you have open. Extend the
   clip to see more of the animation. Kinewright plays the first animation once and holds its last pose.
3. Select the clip. In the viewer, drag the centre to move it, drag the ring to turn it about Z,
   or scroll over the control to resize it. Use **Model** in the Inspector to tip the object about
   X or Y. **Scale** resizes it. **Lens** changes perspective.
4. Under **Lighting**, use **Azimuth** and **Elevation** to aim the main light. Set both to zero
   to shine it straight at the model. Raise **Surround** to bring up the unlit side. All eleven
   model and lighting controls accept keys. For a product turn, key **Rotation Y** at 0° near the
   start and 360° near the end. The model's own animation continues underneath that move.

**Changing the original.** Preview and export read the stored copy. While the original you chose is
available in the session, **Newer file found** offers **Update** on the card. Updating changes all
uses of that model, including inside shots. Undo restores the old version. Opening a project alone
doesn't give it permission to monitor the original. If the stored copy is missing, restore it from
backup or import the identical file again, then refresh the bin.

**Moving the edit.** Save As copies the models used in the project, the versions retained for Undo
and Redo, and the models in open agent branches. It doesn't merge the branches or save the local
Undo stack for the next session.

**Preparing a file.** Use solid or cut-out materials and embed PNG or JPEG textures. Kinewright
draws metallic and rough surfaces, normal maps and emissive parts. A card lists optional extensions
that Kinewright ignored. Export the mesh without skinning, shape keys, translucent materials,
compressed geometry or external file links. Unsupported required extensions stop import.

The file limit is 64 MiB. The selected scene can draw up to 500,000 triangles including instances.
Textures are limited to 4,096 pixels on either side and 33,554,432 decoded pixels in total.

**Agent edits.** Approve `import_model` to add the asset to a saved local project. A
`prepare_edit_plan` can then use `add_model_clip`, set keys on the clip's existing `model`
effect and use saved moves. After applying the plan, check the model with `preview_solo`.

### Slice 2: a phone with a playing screen

1. Make a [composite shot](MO3-COMPOSITE-SHOTS.md) with the picture you want on the phone.
   For the closest fit, use a shot with the same proportions as the display.
2. Select the phone clip. Click the display in the viewer, then choose **Show on this part** in
   the Inspector and pick the shot. You can still drag to move the phone. Click another surface
   and choose a shot to move the picture there. Each clip has one screen.
3. Turn on **Floor** for a shadow. Set **Height** to meet the base of the phone and **Tilt** to
   line up with the ground. Key **Opacity** and **Softness** to change the shadow over time.
   The shadow follows the posed model and the main light. It disappears when the light is off
   or below the floor.
4. Choose **Clear screen** to restore the original material. Other clips using the same model
   keep their own screens.

**Timing and sound.** The picture starts at the beginning of the model's source. Trimming or
splitting the phone keeps the shot in step with its animation. The screen is black where the
picture is transparent and after the shot ends. To hear the shot, place it on an audio track.
A shot cannot show itself, even through another shot or a model.

**Preparing the surface.** Give the display its own mesh primitive and UV coordinates. The shot
fills the used UV rectangle and follows its orientation. A surface without usable UVs can block
a click on a surface behind it. The pick tests the centre of the pixel, including cutouts, masks
and track mattes. A faint antialiased edge can fall outside that point.

**Changing the file.** Give each node along the display's path a distinct name among its
siblings. For a mesh with several primitives, name the display material uniquely. This lets an
Update keep the picture on the same part even if the file lists parts in a different order.
Parts with ambiguous identities belong to that exact file. If Update cannot preserve a screen,
clear it on every affected clip before updating and choose the surface again afterward.

**Project size.** Shots used only on model screens keep their shape when the project changes
from landscape to portrait. Placing their sound separately preserves this behaviour. A shot
also placed on an ordinary video track follows the usual project sizing rules. Duplicate that
shot if the phone needs an independent layout.

**Agent edits.** Use `get_model_parts` with the model asset ID. In an edit plan, give
`set_model_screen` the clip ID and a `screen` containing the exact `part` key and `shot` ID.
Send `screen: null` to clear it. Add the optional `model_floor` effect for the shadow.
For older models without a parts list, approve `import_model` with `model_asset` in place of
`path` first. This reads the stored copy and records the parts in a separate Undo step. The
Inspector records the parts and the first screen together.

The following slices are planned.

### Slice 3: match a real shot

- **You click** **Match perspective** and lay two pairs of lines along edges that are parallel in the room, such as a
  table or a wall. Kinewright works out the lens and tilt for a still camera. Place the floor, drag the light until
  the shadows agree, and set the shutter angle for motion blur.
- **The agent calls** `plan_camera_match` (new) with the same lines. It returns exact operations and a frame with the
  grid drawn on it. It does not apply them.
- For a moving camera, bring an animated camera inside the `.glb`. glTF [stores
  cameras](https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html), and Blender can [solve one from
  footage](https://docs.blender.org/manual/en/5.2/movie_clip/tracking/clip/toolbar/solve.html). Kinewright's tracker
  is 2D only (`motion_track.rs:40`), so solving a 3D camera here is separate work.
- Curves give whole-frame values (`automation.rs:179`). Blur blends the poses of neighbouring frames, so no sub-frame
  keys are needed. Eight draws per frame is the starting point.

### After that: render from Blender

- **You click** **Import**, choose a `.blend`, pick its camera and frame range, and press **Test frame**. If it looks
  right, press **Render**. The finished clip appears in the bin, and you place it.
- **The agent calls** `inspect_blender_scene`, `render_blender_still` and `render_blender_clip`, all new. It can write
  a scene script when you have allowed scripts in that project.
- Start with the 5.2 LTS line. [5.2.6](https://download.blender.org/release/Blender5.2/) came out in mid-December 2026. Arch
  currently packages [5.3.1](https://archlinux.org/packages/extra/x86_64/blender/), so accept both and record which
  one made each render.

A finished render is an ordinary media asset, so it trims and grades like any video. It does not wait for
[AW2](AW2-CODE-GENERATED-CLIPS.md), which has not started. Blender writes 16-bit PNG frames. Kinewright copies them
into one `.mov` without encoding them again. On the system FFmpeg 9.0.2, 30 such frames kept identical pixels, alpha
and sRGB tags. Kinewright's build has the PNG decoder and MOV writer (`scripts/ffmpeg-profile.json`), and its colour
rules accept full-range sRGB (`crates/kinewright-core/src/color.rs:634`). I found an alpha test for stills
(`decode.rs:5247`) and none for moving clips, so write that first. If PNG decodes too slowly at 1080p, add the FFV1
encoder to the build. Keep the view the scene was made with and record it. Blender bakes it into the PNG and
Kinewright adds no tone map of its own, so AgX is not applied twice. Standard cuts off highlights brighter than white.

## Running Blender safely as an ordinary user

**The threat.** A `.blend` file can run Python, and Blender
[says](https://docs.blender.org/manual/en/5.2/advanced/scripting/security.html) Python does not restrict what a script
can do. This has been used:
[Morphisec](https://www.morphisec.com/blog/morphisec-thwarts-russian-linked-stealc-v2-campaign-targeting-blender-users-via-malicious-blend-files/)
reported password-stealing `.blend` files on CGTrader in November 2025. Turning scripts off is not enough. The same
manual says Freestyle rendering still runs them, and
[CVE-2026-119722](https://www.cve.org/CVERecord?id=CVE-2026-119722) let a crafted file run code through a memory error
in versions before 4.5.15 and 5.2.3. So Kinewright must treat the whole Blender process as hostile.

**What exists.** The media supervisor starts limited processes with no administrator rights, but it is built for a
tiny decoder. It allows two processes of at most 2 GiB (`crates/kinewright-media-supervisor/src/service.rs:35`,
`:40`), with 8 tasks and one CPU (`bus.rs:60`). Its helper may not open files or start programs
([MS2](MS2-MEDIA-SANDBOX.md#seccomp-syscall-table)). Blender cannot run inside that. The approach carries over.

**The jail.** Start Blender with [bubblewrap](https://github.com/containers/bubblewrap), inside a systemd user scope.
Both are installed on this machine. Every call to Blender goes through it, including the version check and reading a
scene's cameras, because a crafted file can attack Blender as soon as it is opened.

| Part | Setting | Why |
| --- | --- | --- |
| Files | System programs, `/sys` and the stored scene, read only. Private `/tmp` and home folder. No project, no real home | Nothing of yours to read or change |
| Output | One new, empty folder for each run | A script cannot touch frames from an earlier run |
| Network and desktop | `--unshare-net` | Also cuts off X11 and D-Bus sockets without a file, and Kinewright's own local agent server |
| Processes | `--unshare-pid`, `--unshare-ipc`, `--die-with-parent`, `--new-session` | A forked script dies with the job and cannot type into a terminal |
| Environment | `--clearenv`, then only what Blender needs | No display, sound or login addresses leak in |
| Devices | A minimal `/dev` and the GPU's drawing devices (`/dev/dri/renderD*`, and NVIDIA's own `/dev/nvidia*`). No sound, camera or display devices | Drawing only |
| Limits | The scope sets `MemoryMax`, `MemorySwapMax=0`, `TasksMax`, `RuntimeMaxSec` and `OOMPolicy=kill` | A stuck or greedy render ends by itself |
| Cancel | Stop the whole scope, then check that it is gone | Killing only the first process is not enough |

**What comes out is hostile too.** A script can leave a link to one of your files where a frame should be. Once the
scope is gone, Kinewright opens each expected frame by name without following links, refuses anything that is not a
regular file of a sensible size, and moves verified frames to its own store. Only then do they take the same import
path as any downloaded picture. After a cancel, a retry gets a new empty folder and the number of the first missing
frame.

I ran these settings on 2026-12-25 as an ordinary user, with a Python script in place of Blender and no GPU devices.
The script could not reach the home folder, the login's runtime folder, the internet, local ports, the X11 socket or
sound, and could not change the scene. A process it left behind was gone when the job ended. It did manage to leave a
link to `/etc/passwd` in the output folder, which is why the rule above exists. In an earlier run a 300 MiB limit
stopped a program at about 290 MiB, and the NVIDIA card was visible to `nvidia-smi` only when `/sys` was shown read
only. Blender is not installed, so its behaviour in the jail is untested. EEVEE without a window will also need a
private runtime folder and a graphics backend that works without a display.

The jail still trusts the Linux kernel and the graphics driver. A file that attacks those could escape. Rendering on
the CPU without GPU devices narrows that risk, and is offered as **Render without the GPU**. That uses Cycles, because
[EEVEE needs the GPU](https://docs.blender.org/manual/en/5.2/render/eevee/limitations/limitations.html).

**What you confirm.**

| When | What you see | How often |
| --- | --- | --- |
| First use | The Blender that was found, its version, and **Use this Blender** | Once per machine |
| A scene has scripts, or the agent wants to write one | "Run scripts in the sandbox for this project?" with **Render without them** beside it | Once per project |
| Any render | Nothing. It appears in the job list with progress and **Cancel** | Never |

Answers live in Kinewright's own settings, not in the project file, so a downloaded project cannot grant itself
anything. Scripts stay in the same jail when allowed. Kinewright always starts Blender with `--factory-startup` and
`--offline-mode`. It adds `--disable-autoexec` for the version check, for reading a scene, and for every render where
scripts are not allowed. Where they are, it uses `--enable-autoexec`. It reads
[`autoexec_fail`](https://docs.blender.org/api/5.2/bpy.app.html) to learn that scripts were blocked, and says so,
because a blocked driver can change the picture.

**What is refused.** There is no fallback outside the jail. Kinewright refuses to render when bubblewrap or user
namespaces are missing, when Blender predates the fixes in 4.5.15 and 5.2.3, or when a scene needs personal add-ons. A
scene with unpacked files is refused with a list and the fix, which is Blender's [Pack
Resources](https://docs.blender.org/manual/en/5.2/files/blend/packed_data.html).

**Memory.** This machine has 15 GiB, and Kinewright has peaked between 0.9 and 3.0 GiB in tests ([PF1
evidence](PF1-EVIDENCE.md), software Vulkan). Allow one render at a time, start at a 6 GiB limit with no swap, and
read the scope's peak to tune it. The GPU has 6 GiB, and other programs held 3 GiB of it when checked. A render that
runs out of memory fails with that reason.

## What the project stores

**Models.** Kinewright copies each file to
`<project>.kinewright-assets/models/<sha256>.glb`. The project holds its ID, hash, name, size, origin and
list of usable surfaces. Older models can play without that list. A clip with a screen stores
the surface key and a reference to the shot, so edits to that shot appear on the phone too.
The renderer reads the stored copy and checks its hash and recorded surfaces. Projects without
models save byte for byte as before.

**Blender scenes** are stored the same way under `scenes/`. A render record holds the scene's hash, the Blender
version and build, engine, samples, camera, frame range, frame rate, size, colour view, driver script version and
whether scripts ran.

The hash of that record names the render. Asking for the same render again returns the stored one, and a Blender
update does not discard old ones. A re-render you ask for makes a new clip beside the first. After a cancel, a retry
starts at the first missing frame.

**When the source file changes,** nothing on the timeline changes. The card says **Newer file found**. **Update**
copies the new file and swaps it in one operation. For a scene, the old render keeps playing until you render again
and choose the new one. An update that removes the chosen camera, animation or screen part is refused and names what
is missing.

**Undo.** Placing, moving, updating and swapping are each one step. Undo returns to the earlier hash, whose file is
still stored. A finished render adds its clip to the bin as its own step and never edits the timeline. The first
version deletes no stored files. A later clean-up must look through undo history, versions and copies before it
removes anything.

## What must be measured

| Question | How | Bar |
| --- | --- | --- |
| Does it play smoothly? | A 100,000-triangle phone over three 1080p layers, 720p preview, on the Intel and NVIDIA GPUs | Whole frame under 33 ms. The same layers took about 21 ms as a shot ([MO3](MO3-COMPOSITE-SHOTS.md#checks)), without decoding |
| Is the picture right? | A CPU reference for shading, depth, edges and shadow, and Khronos sample models | A tolerance set before the first run |
| Are frames repeatable? | Projects without models, and new layers drawn in order, reversed and at random | Bit for bit the same on one GPU |
| What does Blender cost? | Ten 1080p frames of a phone scene in the jail, with EEVEE, Cycles on the GPU and Cycles on the CPU | Record time and peak memory, then set the limits |
| Does the jail hold? | A test scene whose script tries the home folder, network, project, desktop and sound, leaves a process running, and leaves links and oversized files as frames | Every attempt fails, and no such frame is imported |

## What stays from BL0

Kept: models as one clip with depth inside it, a playing screen on a device, stored renders that never need Blender
again, first result wins, and undo that swaps a reference. Dropped: BL0's slices, the consent service, passwords,
mounted disk images, the image helper, Windows, the live Blender session (it would run with all your rights),
timeline-locked scripts, and the required AW2 changes. Put off until a video needs them: see-through glass, a chosen
HDRI surround, and EXR frames through the [`exr`](https://docs.rs/crate/exr/1.74.3) crate, 1.74.3 from 2026-11-08.

## Decided by Riel, 2026-12-25

- Kinewright draws models itself first. Rendering from Blender comes later.
- Particles come before the first model slice.
- Blender may be installed on the laptop when a slice or a sandbox test needs it.

## Questions for Riel

1. **Which real video should the first model go in?** Suggested: a short MockingBoard clip with a phone.
2. **May the agent write and run Blender scripts in the sandbox after one yes per project?** Suggested: yes. It gets
   no network and no access to your files.
