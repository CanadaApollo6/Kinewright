# BL1: 3D models and particles beside footage

Riel agreed on the order on 2026-12-25. [2D particles](MO9-PARTICLES.md), [native GLB models](#slice-1-a-model-on-footage),
[model screens and floor shadows](#slice-2-a-phone-with-a-playing-screen),
[camera matching and motion blur](#slice-3-match-a-real-shot), and [Blender renders](#render-from-blender) are available in local projects.

This plan covers 3D models and particles in an edit. It replaces the parts of
[BL0](BL0-BLENDER-PROGRAMME.md) listed at the end. The original code references are to `9f3da28c`. Links
were read, and tests run on Riel's laptop, on 2026-12-24 and 2026-12-25. Anything inferred or not yet measured
says so. The Blender measurements below are from 2026-12-27.

## Recommendation

**Use a GLB when you want to adjust the model on the timeline. Render a Blender scene when you need the scene’s lighting, materials or simulation.**

A model drawn by Kinewright changes while you drag it, plays without a render step, and uses the same keys, undo and
export as every other layer. Most of what the brief asks for is this kind of work: device mockups, camera moves with
depth, and 3D layers ([job E](PRODUCT-BRIEF-2026-10.md#jobs-in-priority-order)).

Blender can render bounced light, glass, cloth and smoke. You can keep editing while it works.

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

The model pass uses its own depth buffer and antialiasing. It hands the finished layer to the
compositor on the GPU. Particles use the same kind of transparent layer without depth.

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
3. Select the clip. With the default **Fitted** camera, drag the centre to move it, drag the ring to turn it about Z,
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
`path` first. This reads the stored copy and records its surfaces and cameras in one Undo step. The
Inspector records the parts and the first screen together.

### Slice 3: match a real shot

**Match a table or floor.** Pick a frame with a rectangular surface in view. Select the model
and choose **Match perspective**. Mark two opposite edges of the rectangle, then the other
two. Each pair must run parallel in the room. The two directions must meet at right angles
there. Longer edges, farther apart, give a steadier result. Check that the grid follows other
lines in the picture, then choose **Confirm**. The grid covers the nearer part of the floor.
A distant tabletop can lie beyond it, so check the direction of the grid against nearer edges too.

Use a still camera and footage with little lens distortion. If one pair stays parallel in the
picture, choose a more oblique view. If several pictures overlap, turn on **Optical centre**
and enter its position. Draw the guides on a picture that keeps its original proportions
relative to the model. Other pictures can have different shapes. Pick a frame outside any
Push transition that moves the picture. A crop can put the optical centre outside the frame.

For a shot used as the background, the default centre is the centre of the shot. If you
reframed footage inside it, specify the original picture's centre as it appears in the viewer.
The match assumes square pixels and a 24 mm high sensor. You choose the product's size and position.

**Place the model.** Drag its base along the grid. As it moves farther away it appears smaller.
The ring turns the product around the upright axis. Drag the light to line up its shadow with
the shadows in the footage. The matched camera sets the lens and the floor angle. Choose
**Fitted** to return to the original lens and floor controls.

**Use a moving camera.** If the GLB includes a perspective camera, select it under **Camera**.
It follows the first animation along with the model. A camera with a fixed aspect ratio fills
the frame and crops equally on opposite sides. Give the camera and its parents distinct node
names so that **Update** can keep your choice. Ambiguous paths tie the choice to one file.
Orthographic cameras and camera paths with shear, reflection or uneven scale are unavailable.
For a camera move solved from footage, export the solved camera alongside the model.

**Motion blur.** Set the shutter to 180° to expose half a frame. The angle accepts keyframes.
At 0° or on a one-frame clip, Kinewright draws a single pose. Otherwise it averages eight
samples in linear light, including camera motion and the shadow. The screen plays one video
frame throughout the exposure. Sampling stops at the ends of the model clip. A split can
change the blur next to the cut. A surface click uses the pose at the centre of the exposure.

**Agent edits.** Use `plan_camera_match` with the two pairs of lines in pixels of the open
timeline. Check the proposed frame and grid, then submit the returned operations through
the normal edit plan. Planning leaves the project unchanged. For an imported camera, use
`get_model_cameras` and pass the exact key to `set_model_camera`. Send `camera: null` for
**Fitted**. Older assets can be inspected with `import_model` and their `model_asset` ID.
The optional `model_shutter` effect takes `shutter_degrees` from 0 to 360.

### Render from Blender

1. Save a local project. Choose **Import** and select a `.blend` file. Keep its textures and other
   resources packed in the scene. Kinewright stores a copy beside the project.
2. Check the Blender version and location before approving it. Kinewright supports 5.2 LTS from
   5.2.3 and stable 5.3 releases. Linux needs bubblewrap, unprivileged user namespaces and a
   systemd user session with memory and process limits.
3. Choose the camera, first and last frame, size, engine and samples. **Cycles CPU** runs without
   GPU access. **EEVEE** uses Vulkan. **Cycles GPU** needs a supported compute device.
4. Choose **Test frame** to check the first frame. If Blender reports blocked scripts, compare
   the preview with the picture you expected. Only allow scripts for a project you trust.
5. Choose **Render**. When the clip appears in the bin, place it where you want it. Undo removes the
   bin entry in one step. **Cancel** preserves completed frames for a retry with the same settings.
   **Re-render** makes a separate take and leaves the earlier movie alone.

Keep the editable Blender scene in a local project. You can import the finished movie into Studio as ordinary media.

Local agents have `inspect_blender_scene`, `render_blender_still` and `render_blender_clip`.
A chat agent’s changes appear on its branch until you merge them. You must approve the Blender
installation yourself. Creating a scene from a script also requires permission in that project.
If setup is missing, local chat can ask the editor to open it before the first scene exists.
After making your choices, ask the agent to try again.

Blender writes 16-bit PNG frames with the scene’s display transform already applied. Kinewright
checks each frame and copies its compressed image data into a QuickTime movie. Transparency
survives the trip. Kinewright applies no second AgX transform. One frame appears as a still.
The limits are 8,192 pixels per side, 33,554,432 pixels per frame, 4,096 samples, 100,000 frames
and 1–240 fps. Leave room on disk for the frames and the resulting movie.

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
only. A later run used Blender 5.2.6 with a private runtime folder and no display.

The jail still trusts the Linux kernel and the graphics driver. A file that attacks those could escape. Rendering on
the CPU without GPU devices narrows that risk, and is offered as **Cycles CPU**. That uses Cycles, because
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
evidence](PF1-EVIDENCE.md), software Vulkan). Kinewright runs one Blender job at a time with 6 GiB of memory, no swap and a limit of 512 tasks. The GPU has 6 GiB, and other programs held 3 GiB of it when checked. A render that
runs out of memory fails with that reason.

## What the project stores

**Models.** Kinewright copies each file to
`<project>.kinewright-assets/models/<sha256>.glb`. The project holds its ID, hash, name, size, origin and
lists of usable surfaces and perspective cameras. Older models can play without those lists.
The renderer checks the stored copy against its hash and any recorded lists. A clip with a
screen stores the surface key and a reference to the shot, so edits to that shot appear on
the phone too. The clip also stores the selected camera key or the matched lens, orientation
and optical centre. Shutter keys stay with the clip when you change cameras or screens.
Clips without a camera choice keep their previous format.

**Blender scenes** are stored the same way under `scenes/`. A render record holds the scene's hash, the Blender
version and build, engine, samples, camera, frame range, frame rate, size, colour view, driver script version and
whether scripts ran.

The hash of that record identifies the render. The movie name also includes the file digest.
Save As copies stored scenes. As with other imported media, the new project still points to the original
movie paths. Keep those movies in place. The new project starts with an empty render cache.
Within a project, asking for the same render again returns the stored movie. A Blender update leaves old
movies intact. If you cancel **Render**, the next **Render** resumes at the first missing frame.
**Re-render** always starts at the first requested frame and makes a new clip beside the first.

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

### Camera preview measurements

The 720p preview missed the 33 ms target on Intel Graphics (RPL-P). These are two runs
of the same release build, each with 72 timed frames per case after warm-up. Times cover
the whole frame through readback, including three generated 1080p layers under the
100,000-triangle phone. The second run started after the builds finished.

| Matched phone with a soft shadow | First median / p95 (ms) | Second median / p95 (ms) |
| --- | ---: | ---: |
| Generated screen | 14.2 / 51.7 | 24.0 / 76.2 |
| Generated screen, 180° shutter | 24.8 / 61.5 | 34.8 / 76.3 |
| 1080 × 1920 H.264 screen | 162.0 / 230.0 | 163.0 / 286.8 |
| H.264 screen, 180° shutter | 170.2 / 253.4 | 178.3 / 271.0 |

The four screen and camera cases produced identical frame 15 PNGs across runs.
The highest tracked GPU memory use was 244,935,628 bytes with video and shutter blur.
Each renderer returned its tracked memory to zero when dropped. NVIDIA results are unavailable.

### Blender measurements

On 2026-12-27, Blender 5.2.6 LTS rendered a synthetic phone at 1920×1080 with four samples,
transparent film and two CPU threads. Each run started a new isolated Blender process. Times
include startup and the ten PNGs, before packaging or playback. The memory column records the
highest observed cgroup memory use. This is one run per engine on this laptop.

| Engine | Ten frames | Peak memory |
| --- | ---: | ---: |
| EEVEE, Intel Vulkan | 11.90 s | 2,056 MiB |
| Cycles CPU | 24.80 s | 375 MiB |
| Cycles GPU, NVIDIA | No CUDA device available to Blender | Unmeasured |

All twenty PNGs had valid checksums, 16-bit RGBA data and an sRGB tag. Each ten-frame sequence
contained ten different images. The NVIDIA device appeared in `nvidia-smi` but CUDA initialization
returned no device. The GPU request stopped without substituting CPU rendering.

For each sequence, we packaged the ten frames into a MOV at 24000/1001 fps and decoded it five times
with a warm file cache and one FFmpeg thread. The median time per frame was 30.11 ms for EEVEE
and 27.05 ms for Cycles CPU. A frame lasts 41.71 ms at that rate. The measurement covers packet reads
and native 16-bit decoding. Colour conversion, compositing and display take additional time.

To test import, preview, cancellation, resume and cache reuse with a generated scene, set
`KINEWRIGHT_TEST_BLENDER` to the absolute path of a supported Blender executable and run
`cargo test --locked -p kinewright-project --test blender_render -- --ignored` in a user systemd session
with bubblewrap installed. The test uses a temporary preferences directory and Cycles on the CPU.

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
