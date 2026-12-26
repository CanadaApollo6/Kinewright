# MO6: export with transparency

One clip can be exported alone, with nothing behind it, as a folder of PNG files. A title,
a solid, a still, footage or a whole composite shot made in Kinewright can then be used in
another program, over another picture.

This page is the design as built. It fulfils the transparent export described in
[MO0 §7](MO0-MOTION-PROGRAMME.md).

## The files

| | |
|---|---|
| Frames | one file for each project frame of the clip, from its first to its last |
| Names | the folder's name and a number: `Lower third_00001.png` |
| Size | the full frame of the project, or of the shot when the clip is inside one; nothing is cropped, so the layer keeps its place |
| Samples | 16-bit red, green, blue and alpha |
| Alpha | straight: colour is not multiplied by alpha |
| Colour | sRGB, tagged with `sRGB`, `gAMA` and `cHRM` |
| Sound | none |

A frame where the clip is off by its keys is an empty file, so the numbers still match the
timeline. Inside a shot the shot's own frame rate decides how many files there are.

**Why 16 bits.** Kinewright mixes layers in linear light. One step of an 8-bit alpha is
1/255 of the light behind it. Under a soft edge in a dark part of the picture that is
several steps of the finished image, which shows as bands. At 16 bits a step is too small
to see. The files are larger, which matters less than a visible edge.

**Why sRGB.** It is what programs assume for a PNG, and what Kinewright assumes when it
reads one, so a title's colour comes back as the colour you chose.

**Where the edges can look different.** Kinewright mixes in linear light. A program that
mixes the encoded values instead shows half-transparent pixels a little darker or lighter
than Kinewright does. Solid parts look the same. Set the other program to linear blending
to match.

**What a PNG cannot hold.** A see-through pixel brighter or more saturated than the range
of sRGB, from an Add or Screen blend or a strong grade, is cut to the nearest colour. The
result says in how many frames that is enough to see. The limit is half a step of an 8-bit
picture. Solid pixels are cut as in every other export and are not counted.

**Glows.** A glow adds light without covering what lies behind it. PNG has no separate
channel for that light. On frames with a glow, Kinewright raises alpha where necessary
to hold the light over black. The halo can look darker over a bright background than it
does in the project. Frames with the glow switched off keep their original coverage.

## What a layer on its own leaves out

The clip is drawn by the renderer every preview and export uses, on nothing instead of
black, as composite shots already are. Some things need the picture around the clip:

| In the project | In the export |
|---|---|
| The clip's effects, transform, keys, fades, title reveal and opacity | kept |
| **The clip uses a track matte** | kept: the matte track, and whatever shapes that, come along |
| A clip or matte follows a parent | It keeps its inherited motion. The parent contributes no picture unless it also supplies a matte. |
| **The clip's track is a matte for other clips** | the clip's own picture, and a note naming those clips. Export one of them for the shaped picture |
| The clip has a blend mode | exported as Normal, with a note. The mode needs the picture below |
| A blend mode, adjustment clip or matte inside a shot | kept. They work on the shot's own layers. Where there is nothing below, a blend mode does nothing |
| Adjustment clips above the clip | not applied, with a note naming them |
| Wipe, slide or crossfade into the clip | kept, as transparency |
| Push into the clip | the clip moves; the picture it would push does not exist. A note says so |
| Dip through a colour | kept, with the colour as solid as it is in the project |
| The clip is an adjustment | refused: it has no picture of its own |
| The clip is on an audio track, or off for its whole length | refused |

Other clips are left out before anything is read, so a missing file elsewhere in the
project does not stop the export. A missing file or look the clip needs does.

What is exported is a small project of its own: the clip's timeline, the shots it shows,
the media and looks, the size, the frame rate and the colour settings. Everything else in a
project names clips, tracks or frames, and would point at something that was left out:
motion tracks, markers, bins and sync groups, the sound mix, the fields a graphic offers.
None of it changes the picture, because a clip that follows a motion track has that motion
as keys of its own. `only_the_picture` in `transparent_export.rs` lists every field of a
project, so a new one does not compile there until someone decides which kind it is.

## A folder is whole or not there

The files are written to a hidden folder beside the chosen one,
`.kinewright-export-<process>-<number>`. When all of them are written, Kinewright reads
them back:

- the number of files;
- the size, bit depth, colour tag and end of each file;
- every sample of the first, middle and last file, compared with what was drawn.

Only then does the folder get its name, in one step. If the export is cancelled or fails,
Kinewright removes the frames it created and tries to remove the empty folder. A crash,
a power cut or other files in the folder can leave it behind.

The chosen folder has to be new or empty. A folder with files in it is refused before the
export starts and again at the end, because the system itself will not rename a folder onto
one that has files. There is no overwrite. A link to a folder is refused too, however the
end of its name is written.

A folder is also refused where media of the project belongs, at that path or inside the
folder. The media may be missing: footage on a disk that is not connected, or pictures of an
earlier export that were moved. New files there would take its place. All of this is checked
when the export is asked for, again when its turn comes in the queue, and at the end.

Kinewright records the frame number and file identity after creating each file. During
cleanup it checks each identity in the folder it opened. It also checks the folder's
identity before publishing or removing it. Leave the hidden folder alone during export.
These checks and the filesystem changes are separate steps.

Before the first frame and before each file, the disk needs room for the frames being
written and 256 MB more. The export stops while there is still room.

**Memory.** Drawing, waiting and encoding frames take at most 2 GiB together, beside what the
renderer itself uses. A drawn frame takes 16 bytes a pixel and one being encoded at most 32.
Up to four frames are encoded at a time, with as many waiting, and fewer when the picture is
large:

| Picture | Encoded at a time | Waiting | Most memory |
|---|---|---|---|
| 1920x1080 | 4 | 4 | 0.4 GiB |
| 3840x2160 | 4 | 4 | 1.6 GiB |
| 5120x2880 | 2 | 2 | 1.5 GiB |
| 7680x4320 | 1 | 1 | 2.0 GiB |
| 8192x8192, the largest | 1 | 0 | 3.0 GiB |

The last one goes over, because one frame has to be drawn while another is written. The
files do not depend on any of this. Fewer encoders take longer: in a test build, ten frames
of 5120x2880 took 111 seconds with two and 74 with four, and the process held 1.6 GiB
instead of 3.5.

If footage changes while an agent's export runs, the folder is renamed to
`<name>.untrusted` and the job fails, as for a movie.

## In the editor

Select a clip and choose **File > Export with transparency…**, or right-click the clip.
The window shows the number of files, their size, the notes above, the folder and the
progress, with Cancel. When it is done it shows the size on disk, empty frames and frames
with cut colours. It shares the movie export's place, so one of them runs at a time. Each
window shows and cancels its own export, and the other one's Export button is off until it
ends. Closing the project asks about either.

The window belongs to its project. When another project is in front, the export goes on, the
status bar says how it ended, and the window has the result when you come back. What an
export of a closed project says is ignored.

## For an agent

`queue_transparent_export { expected_revision, clip_id, output_folder }` queues the same
export. It uses the queue of `queue_export`, so `get_export_jobs` lists it with progress
and `cancel_export` stops it. The job has a `transparent` part with the clip, the notes and,
once the folder is there, the report. Its `profile` and `conformance` are absent and
`delivery_bit_depth` is null, because they describe a movie. Refusals carry a code such as
`transparent_export_adjustment`.

It is a capability of its own and not a delivery profile: it takes a clip and a folder,
and has no codec, bitrate, crop or loudness. The clip can be inside a composite shot.
Investigator sessions cannot call it, as with `queue_export`.

## Checks

| Check | Where |
|---|---|
| Files over black and over a saturated red match Kinewright's own picture of the same layer over them: titles, a soft edge, a half-transparent solid, transitions, a shot with Multiply and Screen inside, mattes each way round, footage with LUTs | `export/transparent/tests.rs` |
| Another decoder (ffprobe) reads the number of files, size, format and colour tags | same |
| Cancel, failure, a full disk and a folder with files in it | same |
| A link, a place where media belongs, what is removed, how many frames are held | same |
| A shot with a frame rate of its own | same, and `transparent_export_core.rs` |
| Which clips come along, notes and refusals | `kinewright-core/tests/transparent_export_core.rs` |
| Queue order, cancel, late cancel, changed footage, a folder taken while waiting | `export_queue/tests/transparent.rs` |
| An agent exports a shot, and a title inside it | `tests/mcp_server/transparent_export.rs` |
| The window, from the menu to the files, with two projects and with a movie export | `transparent_export_ui_tests.rs` |

The tolerance is two steps of the half-float picture the renderer works in, at the value
compared, and never under 1/1024 of full light. That floor is one step of a nearly solid
alpha: composite shots are stored the same way and have the same limit.

## Not here

- **Bringing the folder back as one clip.** Kinewright imports a single PNG as a still, and
  one of these files comes back looking the same. It does not import a numbered sequence.
  MO1 lists that as later work.
- **A movie with transparency.** See below.

### What ProRes 4444 would need

- **Encoder.** The build in [MS1](MS1-MINIMAL-FFMPEG.md) decodes ProRes and writes `mov`,
  but its encoders are only x264, x265, AAC and PCM. `prores_ks` would have to be added to
  the list in `scripts/ffmpeg-profile.json`. It is part of FFmpeg, so it needs no new
  library. A new FFmpeg build is needed for every platform and CI cache.
- **Pixel format.** `yuva444p10le` with `profile=4444` and `alpha_bits=16`: 10-bit colour
  and 16-bit alpha. The swscale library in the build would convert from 16-bit RGBA. The
  export would have to state the Rec.709 matrix, limited range and transfer, and say that
  the alpha is straight, since `mov` has no reliable tag for it. The colour would lose
  precision against the PNG files. Alpha would not.
- **Reading it back.** The decoder is there, and import already knows the `yuva444p`
  formats. A test would have to show that alpha survives the round trip.
- **Licence.** The encoder is under FFmpeg's own LGPL terms. This build is already under
  the GPL because of x264 and x265, so nothing changes there. ProRes is Apple's format and
  name, and FFmpeg's encoder is not one Apple has approved. Read Apple's terms before
  Kinewright is given to others with it.
- **Size on disk.** Apple states about 330 Mbit/s for 1920x1080 at 29.97 frames a second,
  [without alpha](https://support.apple.com/en-us/102207). That is about 2.5 GB a minute,
  and alpha adds to it. PNG files depend on the picture: a title on an empty frame is far
  smaller than that, and full-frame footage is larger.

The rest of this export would stay as it is: only the writer and the checks of the
finished file would be new.
