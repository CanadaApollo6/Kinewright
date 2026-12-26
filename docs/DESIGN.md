# Kinewright design system

## Direction: Cut Room

Kinewright is a professional editing instrument. It should feel dense, quiet, and
confident: a dark cut room where media, timing, and edit state carry the visual
weight. The reference territory is DaVinci Resolve, not consumer creator tools.
Surfaces are nearly flat, borders establish hierarchy, type is compact, and
color is reserved for state.

The timeline is the signature. Video texture and audio shape remain visible at
editing scale, the ruler is always legible, and the cyan playhead cuts through
the stack as the strongest line in the application. Other panels stay visually
subordinate.

Design rules:

- Information density is a feature. Prefer compact rows, labels, and controls.
- Hierarchy comes from tone, border weight, spacing, and type before color.
- `accent` is the only product accent. It marks selection, focus, playhead,
  active transport, and snap state. Never assign decorative colors per clip.
- Status colors are functional signals only. They never identify navigation,
  selection, panels, tracks, or media.
- Motion confirms a state change. It never delays input or decorates idle UI.
- Every visual value in the application must resolve to a token below. When a
  new value is needed, add a token here before using it in code.

## Color tokens

All values are sRGB. Alpha variants use the named color with the stated opacity;
they are not separate colors.

### Neutral surfaces

| Token | Hex | Use |
| --- | --- | --- |
| `canvas` | `#0A0D11` | Application and preview surround |
| `panel` | `#10141A` | Docked panel background |
| `surface` | `#161B22` | Cards, timeline lanes, inputs |
| `surface-raised` | `#1C222B` | Popovers, dialogs, hovered cards |
| `surface-active` | `#222A34` | Pressed controls and active drag bodies |
| `border-subtle` | `#252C36` | Panel dividers and quiet rules |
| `border-strong` | `#3A4553` | Focus-independent control outlines |
| `text-primary` | `#E6ECF2` | Primary copy and high-value numbers |
| `text-secondary` | `#A5AFBB` | Labels and supporting metadata |
| `text-muted` | `#707B88` | Disabled and tertiary information |
| `media-shadow` | `#05070A` | Preview letterbox and thumbnail fallback |

### Product accent

| Token | Hex | Use |
| --- | --- | --- |
| `accent` | `#42C7C9` | The one product accent |

Allowed accent treatments are `accent` at 100% for the playhead and keyboard
focus, 72% for selected borders, 28% for selected fills, 16% for hover fills,
and 10% for subtle focus/snap wash. Do not introduce another accent hue.

### Functional status colors

These colors communicate outcomes only and are not part of the product accent
system.

| Token | Hex | Use |
| --- | --- | --- |
| `status-success` | `#70C391` | Completed export or available service |
| `status-warning` | `#D7B26D` | Confirmation, cost, or degraded state |
| `status-danger` | `#F06C75` | Destructive action and error |

### Marker color token indices

Project files store marker color as a stable token index, never as an RGB
value. M13 keeps markers inside the existing accent and neutral system:

| Index | Token | Use |
| ---: | --- | --- |
| `0` | `accent` | Default editorial marker |
| `1` | `text-primary` | High-emphasis neutral marker |
| `2` | `text-secondary` | Supporting neutral marker |
| `3` | `text-muted` | Low-emphasis neutral marker |

Selection still uses `accent` regardless of the stored marker token. New marker
colors require a design-token change and a corresponding stable index; raw or
decorative per-marker colors are not allowed.

### Title presentation token indices

Title project data stores stable indices rather than raw presentation values.
Font-size index `0` is Small (40 px at a 1080 px short edge), `1` is Standard
(64 px), and `2` is Display (96 px). The shared title layout scales these sizes
with the output short edge, wraps captions against an 8% delivery-safe inset,
and adapts down only when the block cannot fit. Color index `0` resolves to
`text-primary`, `1` to `text-secondary`,
and `2` to `accent`. Title scrims use `media-shadow` at 72%. Inter is the only
title family in M14; its embedded bytes are shared with the media renderer.

### Color application

- Window and central canvas: `canvas`.
- Left/right docks: `panel`, separated by a 1 px `border-subtle` rule.
- Inputs and timeline lanes: `surface`.
- Cards and standard buttons: `surface`; hover uses `surface-raised`; pressed
  uses `surface-active`.
- Selected media and clips: `accent` at 28% fill with an `accent` 72% border.
- Video imagery is shown at 78% opacity under a 24% `media-shadow` veil so text,
  trim handles, and waveforms remain legible.
- Audio waveforms use `text-primary` at 64% when idle and `accent` at 72% when
  selected.
- Disabled content uses `text-muted` at 55%.

## Spacing tokens

Logical egui points, based on a compact 4 pt rhythm:

| Token | Value | Use |
| --- | ---: | --- |
| `space-0` | 0 | Flush joins and painter overlays |
| `space-0.5` | 2 | Icon optical adjustment and hairline gaps |
| `space-1` | 4 | Inline gaps and dense internal padding |
| `space-1.5` | 6 | Button padding and compact row gaps |
| `space-2` | 8 | Card padding and standard item spacing |
| `space-3` | 12 | Panel inset and grouped controls |
| `space-4` | 16 | Section separation |
| `space-6` | 24 | Major region separation |
| `space-8` | 32 | Empty-state breathing room only |

Standard panel inset is `space-3`. Standard control height is 26. Compact icon
controls are 26 square; primary transport is 30 square. Timeline header is 32,
ruler is 24, each track lane is 72, and the track header column is 96.

Mixer strips use their own size tokens:

| Token | Value | Use |
| --- | ---: | --- |
| `size-mixer-strip-width` | 72 | Track, bus, and master strip width |
| `size-mixer-fader-height` | 120 | Fader travel and meter-bar height |
| `size-mixer-meter-width` | 4 | Single mixer meter bar width |
| `size-mixer-chain-pane-width` | 400 | Chain pane beside the strips |
| `size-mixer-eq-curve-height` | 96 | Parametric EQ magnitude well |
| `size-mixer-reduction-meter-height` | 6 | Gain-reduction bar on a dynamics card |
| `size-mixer-loudness-bar-height` | 6 | Momentary and short-term loudness bars in the master pane |

The default desktop viewport is 1,440 by 900 points. The minimum supported
viewport is 1,100 by 700 points; below that size, the three-column editing
workspace no longer has enough room to remain a professional tool.

## Type tokens

Inter is embedded for the interface. JetBrains Mono is embedded for timecode,
frame counts, tool arguments, paths, and other machine-shaped data. Both are
licensed under the SIL Open Font License 1.1.

egui uses logical points and does not expose CSS-style line-height or tracking;
the sizes below are the source of truth and vertical rhythm comes from the
spacing tokens.

| Token | Family | Size | Treatment | Use |
| --- | --- | ---: | --- | --- |
| `type-title` | Inter | 18 | strong | Dialog title and major empty state |
| `type-heading` | Inter | 14 | strong | Panel and section heading |
| `type-body` | Inter | 12 | regular | Default UI copy |
| `type-button` | Inter | 12 | medium/strong | Button and tab label |
| `type-caption` | Inter | 10 | regular | Metadata and badges |
| `type-micro` | Inter | 9 | strong | Track labels and status lozenges |
| `type-timecode` | JetBrains Mono | 13 | medium | Transport timecode |
| `type-ruler` | JetBrains Mono | 9 | regular | Timeline ruler labels |
| `type-code` | JetBrains Mono | 10 | regular | Tool arguments, paths, and logs |

Use sentence case. Panel headings are not all-caps. Compact machine-state labels
may be uppercase when they are no longer than twelve characters.

## Corner-radius tokens

| Token | Radius | Use |
| --- | ---: | --- |
| `radius-none` | 0 | Panel joins, ruler, timeline lanes |
| `radius-xs` | 2 | Trim handles, badges, progress fills |
| `radius-sm` | 4 | Buttons, inputs, clip blocks |
| `radius-md` | 6 | Cards, menus, chat messages |
| `radius-lg` | 8 | Dialog windows only |

No pill-shaped controls. A badge may use `radius-xs`; it must not become a
capsule unless its height is 4 points or less.

## Border and elevation tokens

The application uses borders instead of broad drop shadows.

| Token | Value | Use |
| --- | --- | --- |
| `border-hairline` | 1 px `border-subtle` | Panel divisions, cards, lanes |
| `border-control` | 1 px `border-strong` | Inputs and idle controls |
| `border-selected` | 1 px `accent` at 72% | Selected card or clip |
| `border-focus` | 2 px `accent` | Keyboard focus and active trim edge |
| `border-danger` | 1 px `status-danger` | Destructive confirmation |
| `elevation-0` | none | Docked panels and lanes |
| `elevation-1` | 0 4 14 `media-shadow` at 48% | Menus and tooltips |
| `elevation-2` | 0 10 30 `media-shadow` at 64% | Modal dialogs only |

## Motion tokens

| Token | Duration | Use |
| --- | ---: | --- |
| `motion-instant` | 0 ms | Press, drag, playhead, trim, snapping |
| `motion-fast` | 80 ms | Hover and selection wash |
| `motion-standard` | 140 ms | Panel disclosure and dialog state |
| `motion-navigation` | 180 ms | Timeline zoom and scroll interpolation |

Motion uses linear interpolation for direct manipulation and egui's standard
easing for disclosure. No animation exceeds 180 ms. Playback, scrubbing, drag,
and snap feedback are immediate. `Context::animate_value_with_time` drives only
the viewport's zoom and scroll targets; media decode never gates animation.

## Icon tokens

Icons use a 16 by 16 SVG viewbox, 1.5 px round strokes, no fill unless the
symbol requires a solid primitive, and `currentColor` semantics represented by
the exported `text-secondary` stroke. Hover and active states recolor the icon
through widget state; selected/playing uses `accent`.

| Token | Value | Use |
| --- | ---: | --- |
| `icon-sm` | 14 | Inline metadata and disclosure |
| `icon-md` | 16 | Standard toolbar and panel action |
| `icon-lg` | 18 | Primary transport action |

The set covers play, pause, step backward, step forward, split, delete, undo,
redo, import, add-to-timeline, send, stop, export, folder, filmstrip, waveform,
sync lock/unlock, and panel/chat identity. Icons are original Kinewright assets
and ship under the repository's GPL-3.0-only license; no external icon library
is bundled.

## Component rules

### Application frame

The top bar is 34 points tall. Project actions sit left, a quiet status line
occupies the center, and export/errors sit right. Docks have no floating-card
treatment. The preview is centered in `canvas` with a 1 px `border-subtle`
frame and a `media-shadow` letterbox.

### Timeline

The timeline is the dominant lower work surface. Its toolbar uses icon buttons,
a compact zoom control, and a visible scale readout. The 24 point ruler adapts
major/minor tick intervals to keep labeled ticks at least 72 points apart and
minor ticks at least 8 points apart. Labels are SMPTE-like
`HH:MM:SS:FF` timecode using `type-ruler`.

Each clip has three visual layers:

1. Filmstrip frames tile across the full clip at 78% opacity.
2. A lower waveform band uses 42% of clip height and a `media-shadow` veil.
3. The clip name sits at top-left on a compact surface scrim; source duration
   sits top-right only when space permits.

Hover adds an `accent` 16% wash. Selection uses the selected fill/border tokens.
Active drag uses `surface-active`, a `border-focus` outline, and 92% opacity.
Trim handles are 6 points wide and appear on hover/selection. Snap candidates
are clip edges on every track, project markers, and the playhead. Ruler ticks
are visual guides only. Holding Alt during a drag disables snapping. A snap
uses a 1 px `accent`
guide through the timeline plus a 4 point `accent` diamond at the snapped edge.
The snap tolerance is 8 screen points, independent of zoom.

Video lanes stack with the top layer first and audio lanes sit below them, so
the picture that covers the others is the highest lane. Track names keep their
project order. The `+` above the headers adds a video or audio track, and a
header's context menu deletes its track.

A drag previews the edit on the lanes while the pointer is down and commits it
once, on release, as one undo step with its linked clips. Escape abandons it. A
clip moves to any lane of its own kind. A trim stops at the neighbouring clip or
at the end of the source. Dropping a clip replaces only the portions it covers
on the destination tracks. The lanes preview the result before release. When a drop cannot be made, the ghost turns `status-danger`,
nothing changes, and the status line says why.

Split cuts the selected clip when the playhead is over it, and otherwise the
topmost clip there, together with its linked sound. Clicking empty lane space
clears the selection; the ruler only moves the playhead.

Project markers are compact ruler flags using their stored marker color token.
Hover reveals the marker label; selection and active drag use `accent`. The
timeline toolbar's ripple-mode control uses the standard selected button fill
and border plus a compact `RIPPLE` accent state label while enabled.

Each track header is 96 points wide and carries, left to right, the label column
with the kind icon, an `M`/`S` micro-toggle column, and the sync-lock toggle. The
mute and solo toggles are micro caps: inactive is `text-muted` on no fill, an
active `M` is `status-warning` text on `surface-active` (a functional warning
that the track is silent), and an active `S` is `text-primary` text on
`surface-active`. Neither state uses `accent`.

The sync-lock toggle is compact. The default locked state uses the closed-lock
icon in `text-muted` so it remains subordinate to edit content. The exceptional
free-running state uses the open-lock icon and a `FREE` micro-label in
`status-warning`. Its tooltip describes whether ripple edits on other tracks will
shift the track. Neither control reuses `accent`, which remains reserved for
selection and direct manipulation.

Title clips use an `accent` 16% fill, an `accent` 72% border, a compact Inter
`T` glyph, and the first line of title text. Selection and drag reuse the
standard timeline states. They remain ordinary video-track clips; their visual
treatment distinguishes content without adding a decorative per-clip color.

The playhead is a 2 px `accent` line with a 10 by 8 downward handle in the ruler.
The ruler and handle use immediate pointer tracking. Zoom and horizontal scroll
settle over `motion-navigation` without decoding or file access.

An audio or audio+video clip carrying a gain envelope draws it as a rubber band
inside the waveform band. The band is
`band.shrink2(vec2(2, 4))`, the same rect the waveform uses, so the ride and the
waveform agree pixel for pixel.
Keys are 3.5 point handles on a 1.6 point line, in `text-primary` at 64% and in
`accent` while the clip is selected. The value axis is linear over
−40 to +12 dB, with unity 23.1% down the band; a key outside that range clamps
to the edge and marks it. The pointer takes the band only within a
9 point hit radius of the line or a key, so clip drags and the 6 point trim
handles are untouched everywhere else, and no band is drawn or hit-tested under
24 points of clip width. Clicking the line adds a key, dragging one moves it
between its neighbours, right-clicking removes it, and the last key stays:
clearing the envelope belongs to the inspector.
Delete or Backspace over a key removes the key, not the clip.
A clip with no envelope yet still shows a band: one flat, muted line at its
parked clip gain, and
a click on that line lands the first key there, holding that gain.
Keys snap to the same guides
every other timeline drag uses, and
Alt bypasses snapping on envelope keys as it does everywhere. An
`Envelopes` toolbar toggle hides the overlay and its hit-testing; it is view
state, not something undo restores. One ride is one undo entry. The band is
deliberately coarse — 1.4 dB per point on a 72 point track, 5.2 dB on the 44
point minimum — so
the band is the coarse gesture and the inspector's keyframe list is the exact one.

A `Room tone` toolbar button sits beside `Envelopes` and is grey until a clip is
selected and that clip's track has a gap in it. It fills the gap nearest the
playhead on that track, tiling one room-tone capture forward with butt joins and
no fades, and captures from that track's longest silence the first time it is
pressed. Leading and interior gaps only: a track that ends before the project
does is not a hole. The result is an ordinary clip — it trims, splits and
deletes like any other, and deleting it brings the gap warning back — and the
whole fill, capture included, is one undo entry.

A video clip carrying effect keyframes draws one key-lane strip below its
label, with a diamond per animated frame unioned over every owner. Diamonds
are `text-primary` at 64%, `accent` on the selected clip. Clicking the strip
selects the clip; hovering a diamond and pressing Delete or Backspace removes
that frame's keys (E49 arbitration — a bare press still deletes the clip).
Lane drag-move, multi-select, and key copy/paste are deferred: the lane
paints, hovers, and deletes (MO1 R23).

`opacity.percent` gets the envelope treatment: an AU4-style rubber band on video
clips under the same `Envelopes` toggle, with a parked-value line and
click-to-insert-first-key when curveless. The vertical axis is linear 0–100 and
a horizontal drag never lifts a stored 0. No band under 24 points of clip
width (MO1 R24).

A disabled clip dims under the `media-shadow` veil wash; its lanes and band
dim with it. Enable is instant and obvious mid-playback (MO1 R22/R23).

Right-clicking a clip body opens the clip menu: `Copy attributes` always, plus
`Paste attributes (with keys)` and `Paste attributes (values only)` when the
clipboard holds another clip. Paste is one undo entry (MO1 R25).

### Media bin

Assets appear as full-width 16:9 cards. A cached thumbnail fills the image area;
`media-shadow` is the fallback. The duration badge is bottom-right in
`surface` at 88% with `type-caption` timecode. Name and media metadata occupy
one compact row below. Selection uses the standard selected tokens. The
add-to-timeline action is an icon control revealed on hover or selection.
Stills badge `STILL` with their pixel dimensions, and land on the timeline as
5-second freeze clips with the scale-to-frame fit already baked (MO1 R25).

### Agent panel

The conversation is visually distinct from configuration. User messages align
right with `accent` at 16%; agent messages align left on `surface`; tool calls
use `surface-raised`, a `border-subtle` left rule, and `type-code` for arguments.
Tool results remain collapsible. Cost and token usage are compact metadata, not
chat bubbles. Confirmations use `status-warning`; rejection/destructive actions
use `status-danger`.

### Inspector panel

The inspector occupies the top of the existing right dock, above the agent
panel. It is collapsible, remembers disclosure through egui panel state, and
caps its expanded height at 360 points so it never claims another timeline
column. Exact frame and second ranges, paths, and raster dimensions use the
monospace data treatment. Controls stay in compact descriptor-driven rows;
the empty state is a single `text-muted` sentence with `space-3` breathing room.

The `MOTION` section holds one card per motion effect (`transform`, `crop`,
`reframe`, `opacity`, `mask`, `chroma_key`, and the
[blur, glow and drop shadow](BLUR-GLOW-SHADOW.md)). Each animated parameter is a row with a value readout,
prev/next-key navigation, `+ Key at playhead` / `Clear`, and a `KEYFRAMED`
badge; editing a value at the playhead auto-keys there. A keyed control shows
the value at the playhead, and keying controls disable with the playhead
outside the clip — static (curve-free) params stay editable there, since
they are not keying (Premiere rules, N5 K4, refined N5.1 L1). Per-effect and
clip-header enable toggles sit on the card and header, with `+ Key at
playhead` for the enable curve. `Plan move…` opens the plan dialog (MO1 R22).
Clips on audio tracks show no `MOTION` section (N5.1 L5).

### Transport

Transport is a centered 34 point bar. Step, play/pause, and seek controls are
icons; play/pause is the only `icon-lg` control. The current timecode uses
`type-timecode` and `text-primary`, the total duration uses `text-secondary`.
The scrub rail stays visually quiet because the timeline playhead is primary.
The master output meter is the one place in the bar that carries colour: it
fills `status-success` below 0.8, `status-warning` from 0.8, and
`status-danger` from 0.95, decaying at 0.9 per second. This is a functional
level signal, not decoration, and it is the only status colour in the transport.

### Mixer

The Mixer is a tab of the bottom material strip beside Timeline and Transcript.
It owns its dock height (default 320 points, minimum 260) so the Timeline keeps
its own. Strips run left to right in a scroll area: one per track in document
order, a `border-subtle` rule, one per bus (with a second rule only when buses
exist), then the master strip. Each strip is `size-mixer-strip-width` wide and
fits in 240 points of height in its tallest state: 232 for a track strip
carrying its `SILENCED` or `NO AUDIO` line, its button row and its automation
chip, 219 for a bus strip
whether it holds one node or six, and 210 for the master.

A track strip reads top to bottom: the caption and kind icon at the track
header's type size, with an `A` chip inline after the kind icon while the track
carries gain or pan automation (plus `NO AUDIO` on the next line, in
`text-muted`, for a track with no audio-bearing clip); one
`size-mixer-fader-height`-tall group with a pair of vertical L/R meter bars on
the left, each `size-mixer-meter-width`
wide and using the transport meter's thresholds, colours, and 0.9 per second
decay, and the vertical gain fader labelled in dB on the right (`SILENCED` in
`text-muted` sits under the meters when another track's solo silences this one
and the strip does not already say `NO AUDIO`); a horizontal pan control
labelled `L`/`C`/`R`; the `M`/`S` toggles side by side, which use the same states
as the timeline track header; and a bottom row holding a `Reset` small button
that appears only while the track's mix is not neutral — it returns the five
scalars to unity and keeps the automation. Sliders have no
double-click reset. Neither micro label disables the strip's controls.

While a curve drives a track's gain or pan, that rail is disabled and shows the
automated value at the audible position, and the numeric readout beside it stays
editable and writes the parked value. The split follows two rules. The first is
the product's existing one:
editing a keyframed control writes its static value.
The second is an affordance rule:
a control you can drag never lies about what you hear.
On a fader the editor believes they are riding what they hear, and the first rule
is invisible there; in a numeric field it is not.

A bus strip reads: an inline name the operator can type, member tracks,
a node count with the full chain as its tooltip, one row carrying the
meter pair and the vertical gain fader with its dB readout, an `Edit`
toggle, and the timeline's delete icon, which
confirms once in `status-warning` before `RemoveAudioBus`. The master
strip is the label `MASTER`, a node count, that same meter-and-fader
row fed by the post-limiter master peaks, the integrated loudness
line, and its own `Edit` toggle. Each track strip carries a
`+ Bus` button, disabled with its reason when the track has no audio
or is already routed. Meters read zero whenever nothing is playing.

`Edit` opens the chain pane beside the strips, inside the same dock — the Mixer
adds no floating surface. The pane carries the chain's routing and sidechain
checkboxes, its effects as cards, a `+ Effect` menu, and, on the master, the
pan-law choice. One card is expanded at a time; a collapsed card is a single row
with the effect's display name, a `Bypass` checkbox, its gain-reduction readout,
move-up and move-down buttons, and a `Remove` button in status-danger text. An
expanded card adds a wrapped row of controls labelled in their own units (dB,
Hz, ms, ratio, Q), a read-only magnitude well on a parametric EQ, and a
gain-reduction bar on a dynamics node. The gain-reduction bar is the one meter
in the product that fills from the right, because it shows how far a signal has
been pushed down; it uses status-warning and never accent.

The `+ Effect` menu offers nine nodes. Three of them repair rather than shape:
Denoise, Hum removal and De-click, which belong at the head of a bus chain,
ahead of the EQ and the dynamics that assume a clean signal. The hum card
carries the same read-only magnitude well the parametric EQ does, drawn from
the notch cascade instead of the shelves. The denoise card carries a different
chart: `size-mixer-noise-well-height` tall, thirty-one bars over −120…0 dB in
`text-secondary`, reading `No profile learned.` in `text-muted` until it has
been taught. It is the floor the node was taught, not a meter, so it never
takes a status colour — quiet is never a failure. Under it sits a
`Learn profile` button, which measures the longest silence on the tracks
feeding that chain and writes all thirty-one bands in one edit; it says
`Silence analysis is still running for these tracks.` while the analysis is
out, and `No silence span reaches 469 ms.` when the analysis is in and nothing
is long enough. The three repair nodes declare fifteen of the chain's twenty
milliseconds, which is why a repaired bus can still take a delivery limiter and
nothing else.

The master pane opens with a `LOUDNESS` section: momentary and short-term as
horizontal bars over −40…0 LUFS, each `size-mixer-loudness-bar-height` tall,
integrated, loudness range, and true peak as micro readouts, and a `Reset` that
restarts integration. The readouts describe what has been heard, not what has
been rendered ahead into the output ring. The bars carry a status colour
against the export dialog's current profile target — success inside the
target's tolerance, warning above it — and are `text-secondary` below it; quiet
is never a failure. The master strip carries the integrated figure as one micro
line under the fader. Monitoring is not delivery: playback is never normalised;
the export step normalises the file. A press-and-hold `A/B` on that section
applies a monitor gain that matches the live integrated figure to the export
target without moving the master fader.

Below it, and at the top of a bus pane, sits an `AUTOMATION` section: a combo
choosing one parameter at a time — the chain's `Fader` plus every node parameter
that may carry a curve — over a scrolled list of `{frame} {value}
{interpolation}` rows, with `+ Key at playhead` and `Clear`. It spends
116 points of the pane against a 120 point budget, empty or scrolled, because
the list is allocated at a fixed four rows. The section now opens on a track as
well as a bus or the master: a track offers exactly the two parameters
`TRACK_AUTOMATION_PARAMETERS` publishes (`gain_tenth_db` and `pan_percent`), and
the 116-point budget against 120 is unchanged because the list is still four
fixed rows. Timeline automation lanes are not part of this surface; the mixer is
where a track, bus or master ride is edited.

### Transcript and utility panels

Transcript scopes are compact segmented controls. Words use `type-body`; active
words use the standard accent selection treatment. Errors, harness detection,
and advanced settings begin collapsed unless they require action.

### Dialogs and confirmations

Dialogs use `surface-raised`, `radius-lg`, `elevation-2`, and a 1 px
`border-strong` outline. Labels align in a compact grid. The primary action uses
the accent selection treatment. Cancel remains neutral. Destructive actions use
`status-danger` text and `border-danger`; they never use the accent fill.

The export dialog's `Loudness` row is a checkbox naming the profile's target in
LUFS and dBTP; like the delivery depth it is a job parameter and never a
document edit, and its muted line says that monitoring is not delivery. After
an export the verification block carries an `AUDIO` sub-block whose own status
line reads `AUDIO VERIFIED`, `AUDIO OFF TARGET`, `AUDIO OVER CEILING`,
`AUDIO MEASURED`, or `AUDIO NOT VERIFIED`; only the ceiling is danger.

The plan-a-move dialog previews the exact operations a `plan_motion` preset
would send — one plain-language line each, with the by-hand sender under it
in muted text — plus a preset picker and a `Replace existing curves`
checkbox. `Apply` sends them revision-gated as one undo entry, bound to the
session the dialog opened on (N5 K3); `Cancel` sends nothing. A refusal
(short clip, existing curves, missing clip) replaces the preview with the
reason and disables `Apply` (MO1 R25).

## Performance contract

- The UI thread performs no media decode, hashing, cache file access, or image
  encoding/decoding from disk.
- Waveform and thumbnail-strip requests are content-addressed and coalesced.
  Workers publish results through bounded channels; the UI only polls and
  uploads ready RGBA bytes to egui textures.
- Waveforms are peak envelopes, not raw samples. Store at most 2,048 min/max
  pairs per asset and downsample again at paint time to at most one vertical
  stroke per screen point.
- Timeline thumbnail strips request a bounded set of periodic frames at a fixed
  small width. Keep at most 128 decoded thumbnails or 64 MiB, whichever comes
  first. Media-bin thumbnails share the same service.
- The worker queue is bounded and duplicate asset/time/size requests coalesce.
  Requests outside the visible timeline are not issued.
- Per-frame painting is proportional to visible clips and visible pixels, never
  source duration. Texture handles and peak vectors are reused between frames.
- Playback and direct manipulation take priority over derived-art requests. If
  thumbnail density threatens the frame budget, reduce tile count before
  reducing interaction fidelity.

## Licensing and distribution

- Inter font files and `Inter-OFL.txt` are embedded in `kinewright-app` and must be
  copied into the Windows installer's `LICENSES/` directory.
- JetBrains Mono font files and `JetBrains-Mono-OFL.txt` are embedded in
  `kinewright-app` and must be copied into the Windows installer's `LICENSES/`
  directory.
- Kinewright SVG icons are original project assets covered by GPL-3.0-only. The
  installer does not need a separate third-party icon license.
- The installer licensing manifest must name both fonts and preserve their OFL
  texts verbatim.
