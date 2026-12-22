# Media correctness policy

Kinewright's project timeline is constant-frame-rate (CFR). Every project and
source edit boundary remains an integer `TimeCode` plus an exact rational frame
rate. Importing variable-frame-rate (VFR) media does not change that model.

## VFR mapping

When FFmpeg's `avg_frame_rate` and `r_frame_rate` diverge, probe examines video
packet durations and presentation timestamps. Variable packet timing selects
`avg_frame_rate` as the asset's effective CFR rate; constant timing selects
`r_frame_rate`. This avoids treating a CFR file's last-PTS span as its frame
rate while still recognizing phone-style VFR. If only one valid rate exists,
probe uses it. Duration comes from the stream timestamp duration, rounded up
onto that effective grid. Probe also measures the final video packet end and
uses the longer of the packet and declared video-stream durations. Container
duration is only a fallback because its coarse time base can otherwise create
a phantom final frame. This includes a final CFR/VFR picture whose stream
duration stops at its PTS without trusting `nb_frames`, which does not describe
elapsed time for VFR sources.

Effective source frame `n` represents source time `n / effective_fps`. Decode
selects the source picture with the greatest presentation timestamp (PTS) not
after that time. A picture is therefore held until the next source PTS. Before
the first PTS, the earliest decoded picture is used; after the last PTS, the
last picture is held through the probed duration. Equal-PTS pictures resolve in
stable decoder order.

Seeking converts the requested integer source frame to the same timestamp,
seeks to a keyframe at or before it, decodes forward, and applies the same PTS
selection rule. Repeated seeks therefore land on the same picture, including
with long GOPs.

This policy has no cumulative A/V drift: video selection and audio range
boundaries are both derived from the same effective rational time base. At any
instant, a VFR picture can be older than the CFR grid time by less than the
current source inter-frame interval. That visible hold can be long in a
pathological source, but it does not grow across the clip. Edit boundaries can
also differ from an intended wall-clock point by less than one effective source
grid frame because edits are still integer frames.

Audio-only assets use the existing 30/1 source grid solely to express integer
edit boundaries; audio decode and export resample from the stream's real sample
rate, channel layout, and PTS.

## Rotation metadata

Display-matrix side data is authoritative, with the legacy `rotate` stream tag
as a fallback. Kinewright applies 0, 90, 180, and 270 degree rotations during the
shared decode path. Probe reports post-rotation display dimensions, and width
limits are calculated in display orientation. Preview, cached thumbnails,
compositing, and export all consume those same rotated RGBA frames.

Reflected matrices and non-right-angle rotations are rejected with an explicit
error instead of being rendered incorrectly.

## Preview memory and decode strategy

Interactive preview uses ephemeral in-memory scaled decode capped at 1280
display pixels wide. It does not generate a playable proxy media file. Height
is calculated from the source display aspect ratio, and
sources narrower than 1280 pixels are never enlarged. A 3840x2160 source is
therefore decoded and composited as 1280x720. This is the same bilinear
swscale conversion used by thumbnails, but `thumbnail_at` continues to honor
the caller's independent `max_width`. Export continues to open full-resolution
decoders and renders at the requested export resolution.

## Titles and the shared compositor path

Titles are declarative video-track clips. The media crate rasterizes their text
with the embedded Inter variable font into a full-frame transparent RGBA layer,
then submits that layer to the same wgpu compositor used for decoded media.
Preview and export both call `FrameRenderer::render`; there is no export-only
text path. Font-size and color indices resolve through the core title descriptor
tables, positions are fixed presets, and fade lengths remain integer project
frames. Title fade alpha multiplies the existing transition/opacity alpha before
the compositor blends layers bottom to top.

Rasterization is deterministic for a title, token set, and output resolution.
Preview frames rasterize at preview resolution; full-resolution export
rasterizes again at export resolution from the same embedded font bytes and
declarative title data.

Decoder/cache identity includes the asset ID and preview-width limit. A future
preview resize or zoom that selects another width therefore opens a matching
scaler and cannot reuse pixels from a differently sized preview. `FrameTexture`
dimensions are authoritative throughout the compositor and UI; the preview
panel scales each delivered texture to fit its available rectangle.

Paused scrubbing uses deterministic keyframe seeks and the existing coalesced
latest-position request. Playback and export use sequential windows. The first
window seeks to the requested source time; directly adjacent windows retain
the demux/decoder cursor and M8 PTS-hold lookahead instead of flushing and
seeking again. A discontinuity still falls back to the seek path. This keeps
the audio master clock and the greatest-PTS-not-after selection rule unchanged.

Sequential rendering prefetches up to 15 frames and retains at most 32 entries per
source/scale. It also enforces a conservative 224 MiB aggregate RGBA cache
budget across sources, counting every grid entry even when held VFR frames
share one allocation. Prefetch shrinks for large full-resolution frames so a
single decode window fits that budget. Scrubbing decodes only its requested
frame because the next coalesced request may supersede it. The remaining
headroom below 256 MiB is for the current decoder lookahead, compositor output,
and channel-owned frame.

## Playback audio mixdown

Playback enumerates audio-bearing clips on every audio and video track for the
remaining project range. A clip on a video track plays its media's sound unless
it is marked `picture_only`. This flag keeps audio separate when a recording is
placed as a linked pair, imported as separate components, or patched as video
alone. The flag persists across unlinking, deletion of the audio partner, and
relinking offline media. Older projects default to `false`.

Playback and export apply the same stages, starting with clip shaping (gain,
fades, transition ramps), then the per-track stage
(mute/solo gate, gain, balance pan), then routing — unrouted tracks to master,
bus tracks to their bus, ducking sidechains tapping the post-track-stage signal —
then bus effects in order (a bypassed node still applies its delay), each bus's
alignment pad, the unrouted path's plain delay, the master sum, and a single
hard clamp to `-1.0..=1.0`. That clamp is the only one in the path. Unrouted tracks are summed
in `document.tracks` order, so both paths add the same floats in the same order
and the result is deterministic run to run. The output ring keeps two seconds of
capacity, but the feeder fills only to a one-second target
(`LIVE_FILL_MILLISECONDS = 1000`), so a live mixer edit is heard within about a
second plus device latency. A live track-mix change is applied to the running
processor over a 5 ms per-channel ramp; the ramp is playback-only transient
state, never document state, and neither export nor a freshly opened mixer ramps.
Project-frame boundaries are converted directly to device sample boundaries;
each source is trimmed to its source-sample range and padded with silence when
that range cannot fill its mapped project duration. Stream PTS is normalized by
the stream-start offset before trimming. A playback seek rebuilds the source
set at one shared project-sample position, while paused scrubbing remains
video-only.

A chain that declares processing lookahead delays the whole mix by that much.
The bus stage's latency is the largest lookahead any one bus declares, the
master stage's is the master chain's own, and every other chain and the
unrouted path are padded to match, so buses stay aligned with each other. The
total is computed once when the processor is built and is zero for any document
with no lookahead node, so every project written before AU2 mixes byte for byte
as it did. Export mixes past the requested end by the total and drops the same
number of leading sample frames; a playback seek runs past its target by the
total and discards it, so output frame `k` still carries project frame
`target + k` and the transport clock is unchanged. A live edit that changes any
chain's lookahead stops and re-cues playback once.

AU5's repair nodes add one block algorithm to that per-frame path, and it is
anchored, not free-running. `audio_denoise` runs a 512-frame periodic-Hann STFT
at a 128-frame hop (75 % overlap, reconstructed by overlap-add and divided by the
exact Hann-squared constant 1.5) at 48 kHz, and the window is derived from the
node's own declared latency — the largest power of two at or under
`stage_latency_frames(12 ms, rate)` — so 44.1 kHz and 96 kHz get 512 and 1 024
frames from the same declaration. The block clock ticks on **every** sample
frame, including frames the node is bypassed or has nothing learned to gate, so
the block grid is anchored at project sample 0 in playback and in export alike:
the seek preroll already replays from frame 0 whenever any bus exists, and that
preroll is what makes the two paths structurally identical rather than luckily
equal. It also means a denoiser on the chain runs an STFT for every prerolled
frame, which is why `forward_fft` reads a per-stage twiddle table computed once
per stage size rather than calling `sin_cos` per butterfly; the table is
bit-identical to the arithmetic it replaced, so no measurement moves. The three
repair nodes declare **12 ms** (`audio_denoise`, whose delay is the OLA's
`window − 1` plus a residual pad), **0 ms** (`audio_hum_removal`, which has no
`lookahead_milliseconds` row at all) and **3 ms** (`audio_declick`, whose delay
line holds the click detector's ceiling, its 1 ms pre/post guard and its
two-frame second-difference history) — 15 ms of the 20 ms chain budget, leaving
exactly the 5 ms a true-peak limiter needs. Every one of those declarations is
read from the effect descriptor in the mix path as well as in validation, so a
node whose `lookahead_milliseconds` is absent from the document still gets its
declared delay rather than none.

Level measurement streams. `mix_pass` hands each chunk to an observer (per
track, per bus, and the pre-clamp master) inside the per-family windows the
latency trims define, and one `LoudnessMeter` per family accumulates 100 ms
block energies, so measuring a programme costs the decoded track buffers and a
few thousand floats, not one stem per family. The live loudness meter runs on
the post-clamp master at the device rate, but it is published by audible
position: the feeder fills the ring up to a second ahead, so the worker keeps
a small ring of per-block snapshots keyed by sample position and publishes
the one at or behind the device clock on every tick. A pause truncates the
integration state to what has actually been heard, so pausing and continuing
counts nothing twice; a seek or a play from elsewhere resets it, as EBU Mode
prescribes. Playback is never normalised; normalization is an export step.

Automation is evaluated once. Every automated value — a clip's gain envelope,
a track's gain and pan, a bus or master fader — is an integer at every project
frame (`AutomationCurve::value_at`), and `automation_step` turns the two
anchors bracketing a sample into one per-sample ramp, `a + (b − a) * t`, that
is bit-identical at each frame's first sample to the static value. Both mix
paths call it with the same absolute project sample, so playback and export
agree by construction rather than by tolerance. A `Hold` segment stays flat,
steps at the next key's first sample, and is declicked forward over 5 ms; the
automation key is the processor's input frame, so a clip envelope and a track
ride are exactly aligned with the picture and a bus or master fader ride leads
the audible result by that chain's own declared lookahead.

The worker mixes fixed 1,024-sample-frame chunks and lazily opens a decoder only
when the feeder reaches its clip. Since the feeder fills to one second, this
normally opens an upcoming boundary about a second before it is heard.
Completed sources are closed immediately after their final mixed sample. The
audio callback is unchanged: it only pops interleaved samples (or zero on
underflow) and atomically advances the sample-count master clock. A project with
no audio therefore still advances on callback-generated silence.

The two-second output ring is shared by the entire mix rather than duplicated
per source. Kinewright-owned f32 sample storage is
`2 * sample_rate * channels * 4` bytes for that ring, plus
`1,024 * channels * 4` bytes for the feeder chunk, plus one unread resampled
decoder chunk per simultaneously active source. At 48 kHz stereo the fixed
portion is 750 KiB + 8 KiB. For a decoded frame of `F` sample frames, source
staging is normally `F * channels * 4` bytes. Initial PTS-gap padding is capped
at one second, making the explicit per-source ceiling
`(sample_rate + F) * channels * 4` bytes, plus FFmpeg's codec and resampler
state. At 48 kHz stereo with 1,024-frame AAC this is normally 8 KiB and at most
383 KiB when the full gap allowance is used. Thus long timelines do not retain
a two-second buffer or an open decoder per clip; only actual overlap increases
live decoder memory.

## Room-tone store

Captured room tone is a real 48 kHz stereo `f32` WAV written into the project's
own `<stem>.kinewright-assets` directory — the same root the LUT store uses —
under `room-tone/<sha256>.wav`, and registered as an ordinary `MediaAsset`, so a
fill is an ordinary media clip that the mix path, the survival rules and the
`"track_gap"` QA warning all already understand. Two independent caps guard it
and are deliberately not one number: a 32 MiB file cap, read from file metadata
before a byte is touched, guards the reader against a file nobody wrote, while a
500 ms floor and a 60 s ceiling guard the writer. A capture is truncated to a
whole 30 fps asset frame before it is written, because an audio-only asset
probes at `Rational::default()` and a fill's source range is a whole number of
asset frames.

## Derived audio and scene analysis

Silence and scene data are reproducible derived assets. They never enter the
project `Document` or operation journal. Import only queues background work;
hashing, cache access, audio decode, and proxy video decode stay off the UI
thread. Cache files are keyed by the source SHA-256 plus the relevant analysis
configuration, written atomically, and treated as misses when corrupt or when
their source metadata or algorithm version does not match.

Silence analysis decodes 48 kHz mono audio and measures non-overlapping 10 ms
RMS windows. The default threshold is -40.00 dBFS. Window boundaries map back
to the asset's rational frame rate using floor starts and ceil ends, and callers
apply an integer source-frame minimum duration (six frames by default).

Scene analysis decodes sequentially at a maximum 320-pixel proxy width. It
combines normalized luma SAD with a 64-bin luma histogram distance, then uses a
temporal-difference score to suppress persistent motion in the same manner as
`scdet`. Confidence is stored as integer basis points. The UI and timeline
tools default to a 10.00% threshold; lower-level cached candidates remain
available for callers that request another threshold.

## Unsupported or damaged media

Probe verifies that the linked FFmpeg build has decoders for every selected
audio and video stream. Missing decoders identify the media kind, codec, and
file. Container-open, seek, packet-decode, pixel-conversion, and audio-resample
failures include the file and operation; damaged-container errors state that
the file may be truncated. These errors flow through `MediaError` and the
existing application error log. A failed decode never substitutes a silent
black frame.

## Torture-matrix generator and tests

The generator is the test-support module
`crates/kinewright-media/src/media_matrix_tests.rs`. It invokes only the
provisioned FFmpeg CLI, writes into a unique temporary directory, and removes
the generated files after the test. No fixtures or codec binaries are checked
in.

The default fast matrix generates small VFR, rational CFR, long-GOP, HEVC,
portrait, rotation-metadata, odd-rate audio, audio-only, video-only, and very
short sources. It verifies probe data, first/middle/last decode, deterministic
seek, applicable audio resampling, damaged-input errors, and one mixed-timeline
export. Run it with:

```powershell
cargo test -p kinewright-media --lib fast_media_matrix -- --nocapture
```

The gated matrix adds 3840x2160 H.264 with a 250-frame GOP and three-second
duration plus 1920x1080 HEVC. It performs the same checks and prints a per-file
result table:

```powershell
$env:KINEWRIGHT_MEDIA_MATRIX = '1'
cargo test -p kinewright-media --lib full_media_matrix -- --nocapture
```

The provisioned FFmpeg build contains `libx265`. The generator detects it; if a
different supported build lacks it, the test uses `libx264` as the documented
fallback and prints that substitution in the matrix output.

## Preview performance gate

The gated preview performance test generates only the 4K H.264 long-GOP and
1080p HEVC cases. It reports 20 deterministic random cold-cache seeks, a
sequential decode in 15-frame windows, and 20 forward scrub steps, all at the
1280-pixel proxy limit:

```powershell
$env:KINEWRIGHT_PERF_TEST = '1'
cargo test -p kinewright-media --lib proxy_preview_performance -- --nocapture
```

The local machine-class budgets are cold-seek p95 below 250 ms, scrub-step p95
below 250 ms, sequential decode at or above 60 fps, and exactly one FFmpeg
seek for the sequential run. The gate is opt-in and is not run in CI.

M9 baseline measured on Windows 10.0.26200, an Intel Core i5-13600K (20
logical processors), and software FFmpeg decode capped at 16 frame threads.
The installed RTX 3080 was not used for video decode:

| file | proxy | cold seek p50/p95 | sequential | scrub step p50/p95 |
|---|---:|---:|---:|---:|
| 4k-h264-g250 | 1280x720 | 89.4/140.7 ms | 125.9 fps | 94.7/120.9 ms |
| hevc-1080p | 1280x720 | 27.0/35.6 ms | 251.0 fps | 24.7/31.0 ms |
