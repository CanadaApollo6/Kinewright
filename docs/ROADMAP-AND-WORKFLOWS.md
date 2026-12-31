# Roadmap and development workflows

Updated 2026-12-25. The [product brief](PRODUCT-BRIEF-2026-10.md) describes
the videos Riel wants to make. The [development priorities](#development-priorities)
below set the order of work. The milestone documents record what each change tested.

**Current workflow** · [Fill a graphic from a spreadsheet](AGENT-EDITING-REVIEW.md#fill-a-copy-from-a-spreadsheet).
Two columns update the named fields of one copy. An agent can use those
same names even after the copy gets new layer IDs.

You can [animate a title](MO6-WORD-REVEAL.md#move-the-text-a-letter-word-or-line-at-a-time)
and [export it as a transparent PNG sequence](MO6-TRANSPARENT-EXPORT.md)
to use over footage in another edit.
[Where each area stands](#where-each-area-stands) says what is already in the editor.

A local check on one 118-frame FaceOcc2 camera clip followed two titles
through a partial occlusion against busy shelves. One correction at frame
100 reduced mean position error over frames 101–117 from 20.38 to 5.00
pixels at 320×240. The tracker held its position for the last four frames.
The tracker can now also [find a subject again](AGENT-EDITING-REVIEW.md#when-the-subject-disappears)
that comes back in another place. It keeps holding when it is not sure. That still needs
a real shot.

A local edit of [Dan Streible's interview with Helen Hill](https://commons.wikimedia.org/wiki/File:HelenHillInterview.theora.ogv)
placed two [independent lower thirds](AGENT-EDITING-REVIEW.md#reuse-a-lower-third-with-a-new-name)
over eight silent seconds. Moving the bar to the lower right kept it clear
of Hill's mouth. The two copies retained their own text, colour and animation
through undo, redo and reopening. The check compared 18 preview frames with
the decoded H.264 export on software Vulkan.

[Template fields](AGENT-EDITING-REVIEW.md#choose-what-changes-for-each-guest)
let authors offer the guest's name and role while keeping the artwork fixed.
Editors and agents can still open the copied shot to adjust any layer.

A 21-second tennis results edit used one 20-layer design with 12 named
fields. The first card lasted ten seconds. Setting **Length in frames**
to 240 for the second card kept the entrance and exit at their original
speed and left 6.7 seconds to read the result. All 240 preview frames
matched the earlier eight-second edit, which took 21 trims. Both edits
produced identical H.264 files on the test machine.

At 1280×720, Vandenberg-Castellanos left 72 pixels before the score.
Featherstonehaugh-Adeyemi ran into it. **Use as template** and
`plan_graphic_copy` now flag the surname and score at frame 29 of that
copy, while the editor can still change the name or place it in full.
In a second version the score rises past the surname and stops clear of
both names. The warning catches the longer surname during the entrance.
It compares text boxes at the same point in the original and revised
animation. It can miss a brief clash between samples. It skips a title
while its letters, words or lines move in or out.

The [interview edit](#practice-edits) now runs 65.68 seconds. Hill's name
appears as she lifts her head. [Top captions](M19-CAPTIONS.md#burn-in-titles)
leave the lower third clear. A single agent edit moved the label 19 frames
earlier and held the wider shot for ten more frames. The two H.264 exports
had identical decoded audio. All 1,513 frames outside those changes matched
within the compression tolerance.

**Next** · Check the last line by ear and try the revision on a shot with
a visible hand cue. [Composite shots](#1-composite-shots-mo3) still need
a real edit on Riel's desktop.

## Development priorities

Use Premiere as the editorial benchmark, Resolve for colour and sound, and HitFilm for
compositing inside the edit. Give the agent and the editor the same controls. A person
should be able to pick up any proposed edit, inspect it, change it and undo it.

| Order | Area | What to build and how to judge it |
| --- | --- | --- |
| 1 | Motion graphics | Apply a fade, slide, drift, spin, pulse, bounce or wiggle. Refine the generated keys with Bézier handles. Reuse a move on a longer clip without slowing the entrance or exit. Follow with typography and editable title templates. |
| 2 | Motion tracking | Attach a title, effect or composite shot to a subject. Correct drift by hand and recover the track after an occlusion. |
| 3 | Automated finishing | Watch and listen to the exported file. Trace a defect back to a timeline range and propose a correction. Show which ranges were checked and which were skipped. Include visible composites in Studio review. |
| 4 | Compositing | Combine track mattes, animated masks, keying, shape tools, layer parenting and procedural effects in an editable shot. |
| 5 | Editorial depth | Cut between synced cameras, ramp speed, refine source selections and trims, and sustain playback through long sequences. |
| 6 | Colour finishing | Match shots, track local corrections and preserve colour through managed SDR and HDR delivery. Check the rendered shots together. |
| 7 | Audio post | Isolate dialogue, repair spectral defects, edit at sample precision and automate the mix. Listen for damaged consonants and changes in room tone. |
| 8 | 3D and visual effects | Place models and particles beside footage. Match the camera, depth, light and motion blur. Kinewright [draws GLB models](BL1-3D-LAYERS.md#slice-1-a-model-on-footage) and [renders Blender scenes](BL1-3D-LAYERS.md#render-from-blender). |
| 9 | Agent intelligence | Carry story intent and project style across a long edit. Explain take choices, check continuity and apply creative notes selectively. Exercise these skills throughout the preceding work. |

### Where each area stands

As of 2026-12-28, in the same order. Each row still needs a real edit by Riel.

| Area | In the editor now | Next |
| --- | --- | --- |
| Motion graphics | Moves, Bézier handles, [letter, word and line animation](MO6-WORD-REVEAL.md), template fields, spreadsheet paste, six [ready-made graphics](AGENT-EDITING-REVIEW.md#add-a-ready-made-graphic) and [transparent PNG sequences](MO6-TRANSPARENT-EXPORT.md) | — |
| Motion tracking | Shared tracks with corrections for graphics, [individual mask windows](MO5-MATTES-AND-KEYS.md#following-a-track) and colour windows. A [lost subject can be found again](AGENT-EDITING-REVIEW.md#when-the-subject-disappears) | — |
| Automated finishing | [Studio review](MO3-COMPOSITE-SHOTS.md#in-a-studio-version-review) checks captions, titles and image cards on the main timeline and inside composite shots, including masks, chroma keys and track mattes | Matte sources, gaps in a shot's matte and reframes. A sampled reference that omits a graphic blocks sealing |
| Compositing | Composite shots, [track mattes, multi-window masks and screen keying](MO5-MATTES-AND-KEYS.md), [shape layers](MO2-BLEND-ADJUSTMENT-TRANSITIONS-SOLIDS.md#16-shapes), [layer parenting](MO3-COMPOSITE-SHOTS.md#layer-parenting), [blur, glow and drop shadow](BLUR-GLOW-SHADOW.md) | — |
| Editorial depth | [Synced cameras](AGENT-EDITING-REVIEW.md#cut-between-synced-cameras), [copy and paste](M13-EDITING-ERGONOMICS.md#copy-cut-paste-and-duplicate), [picture size and frame rate](M13-EDITING-ERGONOMICS.md#picture-size-and-frame-rate), [the same sound from any start point](AGENT-EDITING-REVIEW.md#hear-the-same-samples-from-any-start-point) and [speed ramps, freezes and reverse playback](MO4-SPEED-RAMPS.md) | Long-sequence playback |
| Colour finishing | Compare and match SDR shots, track colour windows, [grade HDR and export HLG or SDR](HDR-EDITING.md) | Verify YouTube HDR recognition and finish the precision and hardware checks |
| Audio post | Mixing, loudness, [sample editing](AU7-SAMPLE-EDITING.md), [spectral repair](AU8-SPECTRAL-REPAIR.md) and [offline voice isolation](AU9-VOICE-ISOLATION.md) | Compare dialogue on a wider range of location recordings |
| 3D and visual effects | [Particle clips](MO9-PARTICLES.md), [GLB models](BL1-3D-LAYERS.md#slice-1-a-model-on-footage), [playing screens and floor shadows](BL1-3D-LAYERS.md#slice-2-a-phone-with-a-playing-screen), [camera matching and motion blur](BL1-3D-LAYERS.md#slice-3-match-a-real-shot), [Blender renders](BL1-3D-LAYERS.md#render-from-blender) | [Evaluate Needle's Blood packages](../experiments/blood-editor/STATUS.md#3d-models-in-blood) for GLBs with Draco or meshopt compression |
| Agent intelligence | Agents find [complete takes](JA4-TAKE-CHOICE.md#what-is-built), [compare a reading with the cut](JA4-TAKE-CHOICE.md#compare-a-take-with-the-cut) and [check continuity across a cut](AGENT-EDITING-REVIEW.md#check-continuity-at-a-cut). Local chats receive [story goals, style and rejected choices](PROJECT-DECISIONS.md) from the editor. Studio can [compare an exposure proposal for one selected note](JA1-STUDIO-ORCHESTRATION.md#one-exposure-proposal-on-a-marked-shot). | Verify note interpretation on a real edit |

The Studio check used a scripted Director and Colour task. The editor marked the
second use of a recording, then shortened the opening. **Play A/B** in **Notes**
compares the submitted cut with the exposure change at the remapped frame. This
requires one selected note on an ungraded, unlayered main video clip at normal
speed with the same source range. A live model’s interpretation of the request
and the editor’s approval of the result remain untested.

### Motion graphics checkpoint

[Saved moves fit later trims](AGENT-EDITING-REVIEW.md#trim-a-clip-with-a-saved-move)
by the editor or the agent. A title can keep its entrance, exit, and edited
Bézier handles as its duration changes. Reuse this timing for editable title
templates. Keep the text and layout editable as well.

### Practice edits

- Make a 60 to 90 second talking-head piece. Choose takes, keep deliberate pauses,
  split picture and sound at a cut, cover an edit, add graphics, mix dialogue and
  caption the result. Play the exported file. Then give the agent one revision note.
  “Leave the reaction a beat longer and bring the label in on the hand movement.”
  Check both changes in context and compare the rest of the cut with the original.
  In the Hill interview, a question card covers the picture cut four frames
  after the sound changes. The close-up offered a head lift for the cue.
  On a 25 fps timeline the name moved from frame 241 to 222 and the punch-in
  from 661 to 671. Applying the same revision with 21 editable captions
  already in place gave the same saved project as adding them afterwards.
  One undo restored the previous cut, including the caption track.
- Build a branded comparison of two NFL tight ends. Reuse the animation for a new
  pair of players with different names, statistics and screen time. Keep the text,
  timing and graphics editable inside Kinewright.
  A portrait practice edit used the NFL's 2024 regular-season
  [receptions](https://www.nfl.com/stats/player-stats/category/receiving/2024/reg/all/receivingreceptions/desc)
  and [receiving yards](https://www.nfl.com/stats/player-stats/category/receiving/2024/reg/all/receivingyards/desc)
  tables. Ten fields changed from Bowers and McBride to Kittle and Kelce.
  Pasting the values in the editor and choosing **Append to timeline**
  produced the same project file as an agent sending the fields in reverse
  order by name. The second card started at frame 240, immediately after
  the first. One undo restored the original file.
  In the 435-frame H.264 export, the second card kept the 28-frame entrance
  and 12-frame exit. Only the hold shortened, from 200 to 155 frames.
  The practice design still needs a check with MockingBoard artwork and
  Songbird data on a phone.

Keep investigating long-form playback stalls and intermittent audio gaps during loop
capture. The 144-sample seek discrepancy on a WebM with uneven Opus timestamps is
[fixed](AGENT-EDITING-REVIEW.md#hear-the-same-samples-from-any-start-point).

## The outcome

Kinewright is the video editor Riel builds for Riel (2026-12-21). Others are welcome to
use it, but nothing is built, generalised or scheduled on their behalf, and there is no
alpha or release to prepare for. The [product brief](PRODUCT-BRIEF-2026-10.md) has the
full statement.

It has two equally necessary outcomes:

1. **High-leverage assistance.** An agent can inspect unfamiliar footage, propose a
   credible edit, explain its choices, and save meaningful setup time.
2. **A capable editor.** Riel can correct, reshape, composite, polish, verify and
   deliver that edit without leaving Kinewright.

**Editing and compositing happen in one place.** The model is HitFilm, where layers and
effects were built inside the editor and stayed on the timeline, rather than Premiere
with After Effects beside it. This replaces two earlier statements in this document: the
goal of a full Premiere Pro competitor, and the rule that After Effects-style work waits
until that is done. There is no separate After Effects programme any more. The parts of
it Riel wants are in the [order of work](#near-term-sequence), and the rest waits until Riel
wants it.

Each capability is still built as a deep vertical slice with a written contract and
measured exit gates. A slice that stops at "preview only" or "agent only" leaves a gap
Riel hits the first time they use it.

**Power available, expertise not required.** Every power tool stays reachable by
hand, exactly as a developer can still edit code and run a terminal. But the default
experience abstracts most of that away: the person states intent and answers
judgement questions, and the agents carry the technical decisions. That only works
if the harness gives the agents what they need to decide correctly, quickly, and
cheaply, so **harness efficiency is a measured product outcome**: tokens, wall time,
tool calls, and corrections per completed job are gated numbers, not by-products.
The first smoke session (2026-09-15) set the bar: an untagged WebM produced a typed
colour rejection whose recovery was one button in the Media panel, and a person
without colour knowledge had no way to find it. A person must never be asked a
recovery question; they may be asked a judgement question. The investigator
programme below is how that rule becomes mechanism.

We do not copy another editor's feature list. A narrower tool that completes an entire
job reliably is more useful than a wide collection of controls that stop at preview or
cannot be used by both the person and the agent.

> Taste checks are acceptance tests, not the roadmap.

The V10 montage machine contract/model artifact remains pending human review and is
frozen as a technical regression fixture. Its separate director reference records
accepted editorial direction; it is not a blanket acceptance of the model artifact.
We should not keep making taste-only variations of the same footage unless a new
capability or a failure on unfamiliar footage gives us a concrete reason to revisit
it.

## Who owns which decisions

| Responsibility | Product/system | Model | Editor |
| --- | --- | --- | --- |
| Exact media, time, and colour semantics | Owns and enforces | Reads them | Can inspect them |
| Valid, atomic, undoable operations | Owns and enforces | Proposes or applies them | Applies, changes, or undoes them |
| Analysis and first-pass plans | Supplies evidence and tools | Owns the proposal | Directs or rejects it |
| Creative intent and taste | Preserves choices faithfully | May offer alternatives | Owns final judgement |
| Preview/export agreement | Owns and verifies | May request proofs | Trusts what is shown |
| Delivery correctness | Owns tags, transforms, and validation | May run QC | Selects and approves output |
| Recovery from errors and technical dead ends | Types every incident with its safe recoveries and enforces the per-code policy | Investigates, applies safe recoveries visibly, asks only judgement questions | Answers judgement questions; can always act by hand |

Models must not silently make technical assumptions that the application can
represent explicitly. They may recommend a white-balance change, a cut, or a look;
the resulting change must still be a typed operation, visible in the project,
revision-safe, undoable, and independently verifiable.

## Default investment balance

This is a planning heuristic, not a timesheet:

| Share | Workstream | Typical result |
| ---: | --- | --- |
| 50% | Capability breadth and depth | A complete editing, colour, audio, compositing, media, or delivery workflow |
| 25% | Agent integration and reliability | Better inspection, planning, proofs, revision safety, latency, and human/agent parity |
| 25% | Evaluation and evidence | Deterministic regression tests, rendered-output checks, and periodic human review |

Most evaluation effort should be objective and continuous. Human taste review is
used when the question is genuinely editorial: pacing, shot choice, emphasis,
emotional shape, or whether a creative grade supports the intended story. It is
not the primary way to test trim math, colour transforms, scope accuracy, audio
levels, serialization, preview/export parity, or platform support.

Two operating rules keep this balance honest:

- Do not run consecutive taste-only cycles on the same artifact.
- Every development cycle must advance at least one editor capability or remove a
  concrete reliability barrier; an eval by itself is not product progress.

## The capability-slice workflow

Every substantial capability follows the same path. The slice may be small, but it
must be vertical.

1. **Choose a job Riel has.** State the real task and the footage/project conditions
   in which it matters. Prefer “match a two-camera interview” over “add a colour
   wheel.”
2. **Write the contract.** Define inputs, outputs, units, defaults, limits, failure
   behaviour, and what the user can inspect. Separate technical correctness from
   creative preference.
3. **Add the typed core model.** Project state and mutations must serialize, migrate,
   validate, journal, branch, undo, and redo through the `Core` actor.
4. **Implement media semantics.** Decode, playback, render, proof, and export must
   agree. A proxy may be faster, but it cannot use different creative or colour
   semantics from the final render.
5. **Expose the human workflow.** The UI must let an editor perform and revise the
   job with useful feedback. A raw effect parameter is not automatically a usable
   workflow.
6. **Expose the agent workflow.** Give the model the minimum context, analysis,
   plan, action, and proof surfaces needed to do the same job. Changes remain
   revision-gated and use the generated operation vocabulary.
7. **Build deterministic evidence.** Test math, state transitions, serialization,
   rendered pixels or samples, error cases, and preview/export agreement before
   asking for a taste judgement.
8. **Exercise unfamiliar material.** Use a fixture that was not tuned during
   implementation. Include hostile or ambiguous media where the capability claims
   to handle it.
9. **Freeze the regression.** Record the accepted behaviour, remaining limits, and
   proof artifact. Update this roadmap when the next bottleneck becomes clearer.

### Definition of done

A capability is not complete until all applicable items below are true:

- The operation and project state are typed, validated, serialized, and undoable.
- Human and agent changes reach the same core operation path.
- Preview, still proof, playback, and export use compatible semantics.
- Error and unknown states are explicit; the model is not asked to guess hidden
  engine state.
- Deterministic tests cover the contract and a rendered or decoded result where
  applicable.
- Performance and memory are measured at a realistic project size.
- It works on Riel's Omarchy desktop, checked by hand there rather than assumed from
  Ubuntu CI.
- The user-facing workflow is documented, and known deferrals are stated without
  implying support that does not exist.
- A creative workflow has a before/after proof and human acceptance; a purely
  technical workflow has an objective exit gate.

## Capability portfolio

This table says what exists and what each track could do next. The
[order of work](#near-term-sequence) decides what is actually worked on.

| Track | Working today | Next, when it is needed |
| --- | --- | --- |
| Editorial and long-form | Three-point edits, slip/roll/slide, replace, fit-to-fill, bins, string-outs, sync groups, transcript editing, independent Source and Program viewers with track patching, selecting several clips at once, copy and paste, project size and frame-rate settings, speed ramps | Long-sequence playback |
| Motion, compositing, and retiming | GPU compositor, keyframe editing, full transform, blend modes, adjustment and solid clips, composite shots, stills, transitions, masks with up to four windows, screen keying, tracked graphics, shared motion tracks, speed controls, reusable title shots, ready-made graphics, track mattes, shape layers, parenting, blur, glow, drop shadow, [particle clips](MO9-PARTICLES.md), [GLB models](BL1-3D-LAYERS.md#slice-1-a-model-on-footage) | Playing screens and floor shadows |
| Colour | Managed Rec.709 and [HDR Rec.2020](HDR-EDITING.md), source overrides, wheels, curves, LUTs, tracked windows, qualifiers, SDR shot matching, scopes, QC and H.264 delivery | [Open CC8 checks](CC8-FLEXIBLE-COLOUR-AND-YOUTUBE-HDR.md#16-exit-gates) and PQ/HDR10 output (CC9) |
| Audio | Track, bus and master mixing, parametric EQ, dynamics, loudness metering and delivery, clip envelopes and automation, noise, hum and click repair, room tone | Riel's listening sessions, outdoor audio repair for job A |
| Media and interchange | Verified source identity, relink, scoped cache clearing, hostile-media policy, sandboxed decoding, OTIO and FCPXML import | Proxies and hardware decoding. More formats are parked |
| Delivery and performance | Shared preview/export path, H.264/AAC export queue and profiles, decoded checks of the written file, single-clip transparent PNG sequences | Talk-playback holds (PF1-H item H-T), other codecs when a video needs one |
| Creator workflows | Captions, titles, named template fields, two-column paste, transcript operations, reframing | Branded cards with Songbird data, publish kit |
| Agent and Studio | Compact seven-tool runtime, plans bound to a revision, agent branches, typed incidents and investigator sessions, Studio with versions, pointing and sealed review (Linux), script takes (JA-4) | Person separation (JA-2), saved take choices (JA-4), code clips (AW2), task-scoped capability packs |
| Multicam | Sync by sound, cut between synced cameras by hand or by agent | Clock drift between long recordings |

## Near-term sequence

Check each step in a real edit. Keep unfinished checks visible when starting the next one.

### 1. Composite shots (MO3)

*Decided by Riel, 2026-12-21.* Several layers become one clip on the timeline, and that
clip can be opened, changed and closed again. **Built 2026-12-21.** The design, as built,
is in [MO3](MO3-COMPOSITE-SHOTS.md).

Riel can now:

- select clips and turn them into a composite shot, or start an empty one;
- open it, work on its layers on their own timeline, and step back out;
- cut, trim, move, fade, colour and add effects to it like any other clip;
- use the same one twice, so a change shows up in both places;
- put one inside another, and break one apart again;
- ask an agent to build one, then open it and change any layer by hand.

The parts:

1. **The model.** Nested timelines in the project file, IDs unique across all of them,
   refusal of a shot that contains itself, and a depth limit. The plan was to send about
   1,250 lines in 108 files through one resolver first. Opening a shot swaps its timeline
   into the document instead, so most of that code did not have to change.
2. **Picture and sound.** A shot renders to a transparent layer, and its sound is mixed
   the way the main timeline's is.
3. **The editor.** Selecting several clips comes first, because the timeline could only
   select one. Then make, open, step out and break apart.
4. **The agent.** The same operations through the existing runtime.

Every automated check in MO3's exit gate passes. It is finished once both of these also
hold on Riel's desktop, in a real edit:

- a composite shot plays on the main timeline as smoothly as the same layers laid out
  flat, with no proxy or render step;
- a composite shot built by an agent opens, edits and undoes like one made by hand.

### 2. Motion and tracking

MO8 attaches a graphic to a subject with editable position, scale and
rotation keys. A lost match holds the last trusted values until the tracker
finds the subject again or you correct the path. Save the path to attach more graphics,
mask centres and colour windows. Review a correction once for all linked
targets or detach one to keep its keys.
The [development priorities](#development-priorities) give the order after tracking.
A [mask](MO5-MATTES-AND-KEYS.md#masks-with-several-windows) can combine up to
four rectangles or ellipses. Each window’s centre can follow its own saved track.

### Job-driven order

The five jobs (Riel, 2026-10-20) are unchanged. Each is finished when Riel makes and
publishes a real video with it:

1. talking head;
2. video essay;
3. MockingBoard football reels;
4. screen demos;
5. launch videos.

A specific need on the next video can bring a later priority forward.

Job A is the furthest along. Studio (JA-1) is built on Linux through stage S6, with the S7
practice video still to do. An agent can match a script to every complete
take in transcribed recordings (JA-4). The local Project API can [remember one reading](JA4-TAKE-CHOICE.md#remember-one-reading-in-a-saved-cut)
and check whether an edit cuts into its words. Studio controls for those choices and person separation
(JA-2) are still pending.

PF1-H item H-T (talk-playback holds) belongs to job A. CC8 HDR and the rest of PF1-H stay
in the background lane.
Additional interchange formats can wait for a project that needs them. The mapping is in the
[product brief](PRODUCT-BRIEF-2026-10.md#programme-mapping).

### Studio on Linux

- When mise keeps several installations, Studio checks the Claude or Codex version
  variable and then the global selection. [Explicit executable paths](../README.md#getting-started)
  still take precedence.
- **File → Open a copy in Studio** opens a separate tab with the current edit. Save it
  under a new name. Projects with imported colour looks still need the ordinary editor.
- The [speech model](TRANSCRIPTION.md) downloads only when the editor chooses
  **Download**. A missing model leaves spoken notes and transcripts waiting.
- Studio and the ordinary editor use the same rules for [choosing streams](MS2-MEDIA-SANDBOX.md).
  Extra tracks such as timecode can stay in camera files. Studio still limits stream
  count and decoder memory.

### Dropped on 2026-12-21

- **Windows support.** CI, releases and new work are Linux only. The Windows code that
  exists stays until it gets in the way of a change, and is then deleted rather than kept
  working. Windows gates and lanes in older contracts no longer apply.
- **Blender's consent service.** BL0's administrator-installed service, its password
  prompts and its Windows lanes will not be built. [BL1](BL1-3D-LAYERS.md) is the shorter
  design that replaces the rest of BL0 without them.

### Finished so far

The contracts keep the detail, and the programme sections below keep what is still owed.

| Finished | Slice |
| --- | --- |
| 2026-08-24 | CC0 colour contract; [M41](M41-OFFLINE-RELINK-CACHE-VISIBILITY.md) offline media and relink; [CC1](CC1-MANAGED-SDR-PRIMARY.md) managed SDR primaries; [M42](M42-SOURCE-PROGRAM-PATCHING.md) Source and Program patching; [CC2](CC2-SCOPES-AND-MATCHING.md) scopes and matching; [CC3](CC3-CURVES-AND-WHEELS.md) curves and wheels |
| 2026-08-25 | [CC4](CC4-LOOK-MANAGEMENT.md) looks and LUTs; [CC5](CC5-SECONDARIES.md) secondaries; [CC6](CC6-QC-AND-MANAGED-DELIVERY.md) QC and delivery |
| 2026-08-27 | [CC7](CC7-WORKFLOW-EVALUATION.md) colour workflow evaluation |
| 2026-09-07 to 09-14 | [AU1](AU1-MANUAL-MIX.md) to [AU6](AU6-WORKFLOW-EVALUATION.md), the audio programme |
| 2026-09-16 to 09-23 | [IN1](IN1-INCIDENTS-AND-THE-COLOUR-CASE.md) incidents; [IN2](IN2-INVESTIGATOR-SESSIONS.md) investigator sessions |
| 2026-09-24 to 09-26 | [MO1](MO1-KEYFRAMES-TRANSFORM-STILLS.md) keyframes, transform and stills; [MO2](MO2-BLEND-ADJUSTMENT-TRANSITIONS-SOLIDS.md) blend modes, adjustment clips, transitions and solids |
| 2026-10-17 | [PF1](PF1-PLAYBACK-PERFORMANCE.md) playback performance (qualified; H-T is still open) |
| 2026-11-18 | [IX1](IX1-OTIO-FCPXML-IMPORT.md) OTIO and FCPXML import; [MS2](MS2-MEDIA-SANDBOX.md) media sandbox |
| 2026-11-22 | [JA-1](JA1-STUDIO-ORCHESTRATION.md) stages S1 to S6: Studio, versions, pointing and sealed review, on Linux |
| 2026-12-07 | [Speech recognition](TRANSCRIPTION.md) with Cohere Transcribe 2 |
| 2026-12-25 | [Track mattes](MO5-MATTES-AND-KEYS.md), tracking recovery, exact seeking, review of graphics inside composite shots, ready-made graphics, synced cameras, copy and paste, picture size and frame rate, and [script takes](JA4-TAKE-CHOICE.md) |

## Colour correction programme

### Product boundary

Kinewright distinguishes three jobs:

1. **Technical normalization** interprets the source correctly and maps it into the
   project working space.
2. **Correction and matching** makes shots readable, neutral where intended,
   consistent with one another, and safe for the target delivery.
3. **Creative grading** deliberately shapes palette, contrast, focus, and mood.

The application owns the first job. The model may propose the second with measured
evidence. The editor owns the intent and final acceptance of the third. “Auto
grade” must never collapse all three into an unexplained transform.

### Current foundation and limits

The present implementation includes the first managed SDR vertical slice, with
deliberate limits that define the remaining colour work:

- Clip effects are typed and serializable, with static values and keyframes.
- The managed `primary_correction` node is the only current-generation colour
  control. The older display-coded `brightness`, `contrast`, and `saturation`
  effects load for compatibility only, are not offered for new insertion, and
  report `legacy_colour_semantics`; `color_grade` is canonicalized to
  `primary_correction` on load. Four built-in looks and `.cube` LUT loading also
  exist as post-primary compatibility stages. File-backed LUTs are currently a
  core/agent capability and intentionally lack a human file-picker workflow.
- Managed preview, isolated full-resolution proof, and export share the production
  visual-layer resolution and compositor semantics.
- CC2 scopes are measured at the named managed post-composite monitoring stage and
  provide bounded full-raster or explicitly labelled proxy histograms, statistics,
  clipping, waveform, RGB parade, vectorscope, geometric ROI, temporal sampling,
  and signed reference comparison. The same typed engine feeds the non-blocking
  editor panel and the read-only agent analysis/matching tools.
- The layer `mask` effect applies to final layer alpha and remains a
  compositing operation. Since CC5, effect-scoped colour secondaries are the
  node-owned mattes on the managed colour nodes, which never touch alpha.
- CC0 preserves explicit source, working, monitoring, and delivery colour
  descriptions with provenance and confidence. Probe keeps unknown values honest;
  editors and agents can inspect them and apply an undoable metadata override.
  SDR projects write explicit Rec.709 colour tags. HDR projects additionally
  support an HLG delivery target with Rec.2020 primaries and ten-bit samples.
- CC1 decodes supported integer SDR sources through an explicit managed conversion
  into `Rgba16Float`, applies the canonical primary pipeline without intermediate
  display-range clamping, and performs the monitoring/output transform only at the
  named boundary. Unsupported and unresolved profiles fail with typed recovery
  information rather than silently falling back to an implicit transform.
- The managed cache accounts for high-precision working bytes and returns an
  oversized current frame without retaining it beyond the configured bound.
- The primary node supplies exposure, temperature, tint, contrast, contrast
  pivot, blacks, shadows, highlights, whites, and saturation with stable defaults,
  limits, serialization, undo/redo, editor controls, agent planning, and proof
  manifests. There is no hue or midtone control yet; those belong to CC3.
- `primary_correction` nodes execute in serialized `clip.effects` order as an
  ordered node stack. Only the legacy display-coded effects, built-in looks, and
  `.cube` LUTs are still flattened into fixed compositor inputs; multiple creative
  LUT stages are therefore not a supported grading model until CC4.

Those limits determine the remaining implementation order. With CC2 scopes and
shot matching complete, CC3 expands the correction model with curves and wheels.

### Colour architecture principles

- Start with a correct, well-tested SDR Rec.709 workflow. Keep unknown metadata
  explicit. Do not silently label an unknown source Rec.709.
- Preserve source, project/working, monitoring, and delivery descriptions as
  distinct concepts, even when their values are initially the same.
- Use a high-precision intermediate before serious matching, curves, compositing,
  or HDR work. Clamping to display range must not occur between correction stages.
- Keep input transforms, corrections, creative looks, and output transforms
  separately inspectable and ordered.
- Compute scopes from a named stage of the managed pipeline and report which stage,
  resolution, range, and region they describe.
- Make a secondary matte belong to its correction node. Alpha masking a whole layer
  is a different compositing operation.
- Store imported LUTs as project-owned, content-hashed assets so a project remains
  reproducible after moving machines. Since CC4 they live in the project's
  `.kinewright-assets` sidecar store keyed by SHA-256; only the legacy
  `cube_lut` compatibility stage still resolves an external path.
- Keep transform definitions explicit. Avoid results that depend on undocumented
  FFmpeg/swscale defaults or one GPU backend.
- Agent proposals include confidence, assumptions, before/after proofs, and scope
  deltas. No silent automatic correction.

### Editor and agent workflows

#### 1. Inspect and classify

The editor selects a clip, group, or sequence and sees the interpreted source
description, working space, monitoring transform, delivery target, scopes, and any
unknown or conflicting metadata. The agent receives the same context and can flag
likely range, transfer, white-balance, clipping, or consistency problems without
changing the project.

Exit evidence: metadata provenance is visible; scopes identify their measurement
stage; unknown input produces a warning and an explicit override workflow.

#### 2. Make a primary correction

The editor adjusts exposure, white balance, contrast/pivot, tonal balance, and
saturation using controls and scopes. The agent may analyze a shot and propose a
revision-gated primary correction with a neutral reference and measured deltas.

Exit evidence: neutral charts and ramps behave within tolerance; controls are
stable at boundaries; before/after frames and scopes agree with the full render.

#### 3. Match a scene

The editor chooses a hero/reference shot and applies a starting match to a group,
then trims individual clips. The agent can identify outliers and propose per-shot
changes while retaining the reference and group relationship.

Exit evidence: a mixed-camera sequence has reduced objective exposure/white-balance
variance without flattening intentional differences; each adjustment remains
separately editable and undoable.

#### 4. Apply a creative look

Technical normalization and correction remain upstream. The editor auditions a
built-in or imported look at adjustable strength, compares it with bypass, and can
apply it to a clip or managed group. The agent may offer named alternatives and
describe their intended effect, but human review decides whether the look works.

Exit evidence: look assets are portable and hashed; ordering is explicit; bypass
is lossless; no display/output transform is mistaken for a creative LUT.

#### 5. Make a secondary correction

The editor creates an HSL qualifier or geometric window for a specific correction,
inspects the matte, refines/feathers it, and tracks or keyframes it through the
shot. The agent may propose the selection and tracking plan, with a manual fallback
when confidence is low.

Exit evidence: matte inspection matches the pixels affected by that correction;
tracking is revision-gated; skin/product fixtures show no unintended alpha change
or contamination outside the matte.

#### 6. QC and deliver

The editor checks gamut/legal limits, clipping, shot consistency, skin-tone
diagnostics where relevant, and the delivery transform. The agent can summarize
remaining exceptions and render full-resolution proof frames or a review segment.
The exported file is decoded again and compared with the managed render.

Exit evidence: output tags and transforms are explicit; decoded delivery is within
tolerance; warnings distinguish intentional creative excursions from accidental
technical failures.

### Staged implementation

Stages are dependency-ordered; they need not become new numbered product milestones.
CC0 explicitly covers probe/import, serialized project migration and fixture
constructors, compositor inputs, `ExportSettings`, and FFmpeg stream/container
metadata. Later stages cannot treat those surfaces as implicit or start before the
required earlier exit gate passes.

**Current status (2026-08-27): CC0, M41, CC1, M42, CC2, CC3, CC4, CC5, CC6, and CC7
are complete apart from the CC3–CC7 hands-on platform smoke gates and CC7's
real-harness eval run and blind review.** CC0's exit evidence
includes legacy project migration, known/partial/unknown and 10-bit probe fixtures,
visible human and agent inspection, an undoable source override, delivery rejection
outside the current contract, and an encoded file decoded again to verify its
representable Rec.709 tags. M41 then completed verified source identity, offline and
changed-media diagnosis, deterministic relink, and cache visibility. CC1 adds the
explicit high-precision managed SDR input/correction/output path, ten typed primary
controls, full-raster proofs with source/provenance manifests, verified-source export
preflight, objective ramp/chart/control/cache/delivery fixtures, and CPU/GPU parity
evidence. M42 adds independent Source/Program monitoring, explicit video/audio
patch destinations, atomic compound edits, and mandatory live source revalidation.
CC2 adds deterministic full-raster-aware scopes, ROI and temporal evidence, an
asynchronous human reference workflow, and revision-gated two-shot matching
proposals that expose exact operations without hidden changes. CC3 adds the
ordered wheels and curves nodes, the `grade709` grading encoding, the widened
GPU node-stack ABI, the wheel and curve-editor widgets, and evidence-only
wheel/curve planners. CC4 adds project-owned hashed LUT assets with a
relocatable sidecar store, the ordered technical/creative LUT nodes, the
built-in looks as generated assets, the human `.cube` workflow, and look
planners. CC5 adds node-owned mattes (windows, HSL qualifier, feather,
keyframes, tracking), matte inspection, and matte-scoped scopes with an
affected-pixel containment gate. CC6 adds the linear working-stage proof, the
colour QC engine (range, gamut, Y′CbCr legality, skin diagnostics, tag checks,
per-node attribution), the 10-bit H.264 delivery lane with typed rejection, and
decoded-output verification of every export. CC7 adds the scenario authority,
the lossless synthetic scenario sources, the per-scenario technical gates on
both CI operating systems, the scripted agent and person paths, the
`color-workflow-v6` suite, and the blinded review package; with it the colour
programme table below is complete.

| Stage | Deliverable | Exit gate |
| --- | --- | --- |
| CC0 — Colour contract | Typed `ColorDescription` for source, project, monitor, and delivery: primaries, transfer, matrix, range, white point, bit depth, confidence, and provenance | Round-trip/migration tests; known and unknown files inspect correctly; explicit override is undoable |
| CC1 — Managed SDR primary | Defined input → high-precision working → correction → output path; complete primary controls with stable units and defaults | Reference chart/ramp pixel tests; preview/proof/export parity on CPU/GPU/platform fixtures |
| CC2 — Scopes and matching | Full-resolution-aware waveform, RGB parade, vectorscope, geometric ROI scope, temporal sampling, reference-shot comparison | Analytic fixture tests plus a two-camera match with recorded deltas and no hidden auto-change |
| CC3 — Curves and wheels | Lift/gamma/gain or shadows/midtones/highlights, RGB/luma curves, channel controls, reset/bypass and keyframing policy | Identity/monotonicity/boundary tests; serialized, undoable human and agent operations |
| CC4 — Look management | Ordered technical transforms versus creative LUTs, adjustable mix, project-owned hashed LUT assets, later 1D shaper support | Relocatable project proof; consistent interpolation and ordering; missing asset has explicit recovery |
| CC5 — Secondaries | Grade-node matte architecture, HSL qualifier, windows, feathering, tracking/keyframes, matte inspection and matte-scoped scopes | Affected-pixel tests and tracked-shot proof; no misuse of final layer alpha |
| CC6 — QC and managed delivery | Gamut/legal checks, skin diagnostics, colour tags/transforms, high-quality full-resolution path, decoded-output comparison | Cross-platform encoded fixture passes tag, range, and visual-difference budgets |
| CC7 — Workflow evaluation | Mixed-camera interview, poor white balance/exposure, skin and product, log-like input, creative look, and tracked secondary | Technical gates pass independently; blind human review is limited to creative and workflow-quality questions |
| CC8 — Flexible colour + YouTube HLG | Per-project colour management (per-source interpretation, Rec.2020 scene-referred working space, configurable reference white/peak, named versioned intents, per-deliverable output targets); SDR insertion at reference white; `youtube_hlg` and `sdr_from_hdr` lanes; measured MaxCLL/MaxFALL; float HDR scopes; labelled SDR preview | EETF/OOTF/gamut vectors with wrong-transform controls; light-level fixtures; SDR byte-identity pre/post; tagged HLG export re-probes exact; YouTube accepts the upload (Riel); Windows + lavapipe + RTX 3090 budgets |
| CC9 — YouTube PQ/HDR10 | PQ lane with mastering-display provenance, consuming CC8's measurement and intent registry | Second accepted upload; re-measured light levels; mastering metadata declared or explicitly absent |

[CC8 editing and delivery](HDR-EDITING.md) supports HLG and PQ sources,
an SDR viewer and separate SDR and HLG exports. YouTube recognition and
the remaining hardware and precision checks are tracked in
[the exit gates](CC8-FLEXIBLE-COLOUR-AND-YOUTUBE-HDR.md#16-exit-gates).
PQ delivery belongs to CC9.

Camera RAW controls, ACES/OCIO integration, calibrated-monitor output, dynamic
HDR metadata, and advanced temporal noise reduction remain deliberate later
programmes.

### Agent surface direction

Exact tool names are fixed in each capability contract, but the intended separation
is:

- `get_color_context`: source/project/monitor/delivery descriptions and provenance.
- `get_video_scopes_v2`: named pipeline stage, region, temporal range, sampling
  resolution, waveform/parade/vectorscope/histogram data, and clipping/gamut data.
- `analyze_color_shot`: evidence-only diagnosis with confidence and assumptions.
- `plan_primary_correction`: a revision-gated, inspectable primary proposal.
- `plan_shot_match`: reference/group-aware per-shot proposal, not a flattened LUT.
- `inspect_grade_matte`: matte frame/statistics for a specific secondary node.
- `get_color_qc`: remaining range, gamut, tag, match, and delivery exceptions.
- `render_color_proof`: before/after or bypass proof from the full managed path.

Analysis tools do not mutate. Plan tools return the exact operations they intend to
apply and require the project revision they analyzed. Proof tools identify the
render stage and cannot substitute a proxy-only result for delivery verification.

### Colour evaluation matrix

| Fixture | Objective checks | Human question, if any |
| --- | --- | --- |
| Synthetic ramps, charts, range and transfer cases | Transform math, neutrality, clipping, bit-depth tolerance, scope accuracy | None |
| Mixed-camera interview | Per-shot balance deltas, reference retention, skin region statistics, render parity | Does the match preserve natural and intentional differences? |
| Wrong white balance / underexposure | Recovery behaviour, noise/clipping warnings, control limits | Is the proposed compromise acceptable? |
| Product and skin shots | Qualifier containment, hue stability, matte edges | Does attention remain on the intended subject? |
| Creative day/night or stylized look | Ordering, asset portability, bypass, gamut warnings | Does the look support the story? |
| Moving tracked secondary | Track confidence, matte containment over time, fallback behaviour | Are any visible corrections distracting? |
| Encoded delivery | Tags, decoded pixel/sample comparison, platform consistency | Only if a codec limitation creates a visible trade-off |

No single hero shot can establish colour capability. The suite must include diverse
lighting, skin tones, camera encodings, saturation, motion, and deliberate creative
exceptions.

Before implementation, every colour slice brief pins numeric thresholds for its
fixtures. At minimum, the evidence records first/median/99th luma percentiles,
neutral-patch channel spread (and Delta E 2000 once the working-space conversion is
defined), clipping in basis points, affected-pixel containment for mattes, and
max/P99/mean absolute channel differences for preview/proof/export comparisons.
Identity transforms target no more than one 8-bit output code value of difference;
lossy encoded-delivery tolerances are codec-specific and must be baselined rather
than reused as compositor tolerances. A phrase such as “within tolerance” is not an
exit gate until that slice's brief supplies the number and sampling method.

### Hands-on evidence

Riel's Omarchy desktop is the system that counts. Ubuntu CI remains useful generic Linux
coverage, but it is not evidence that the Omarchy desktop, GPU, audio, or packaging path
works. A change to native media, GPU, audio, or packaging behaviour records a manual
smoke test there, using the repository's `pacman` dependency path and bundled FFmpeg
setup: workspace build and tests, application launch, media import and playback, and a
fixture render and export, with the Omarchy snapshot, kernel and GPU driver, FFmpeg build
hash, and Rust version.

## Audio programme

### Product boundary

The audio programme makes Kinewright able to finish the sound of an ordinary edit
without leaving the application: balance dialogue, music, and effects tracks by
hand or by agent, shape and control dynamics with real controls, measure and meet
a delivery loudness target, repair common location problems, and prove that what
plays back is what exports. The focus is mixing sound for picture. Surround
delivery, MIDI, virtual instruments and third-party plug-in hosting remain
outside this programme.

### Current foundation and limits

The audio base was laid in M12 (multi-track playback mixing at export parity),
M20/M21 (transition ramps, per-clip gain and fades, the master peak meter), M33
(buses, fixed three-band EQ, peak compressor, sidechain ducking, hard limiter, and
project-frame automation on bus effects), and the analysis work that supplies
BS.1770 integrated loudness, silences, beats, and waveform peaks. One stateful
`AudioMixProcessor` sums clip-shaped per-track buffers through buses to master for
both playback and export, so the parity contract already exists at the sample
level; AU1 added the track stage to that processor and made its summation order
deterministic.

Before AU1 the limits were equally clear. There was no track-level mix state: a
track could not be muted, soloed, panned, or set to a level without touching every
clip on it or wrapping it in an agent-authored bus, and the only meter was the
master peak. AU1 closed that gap with per-track gain, pan, mute, and solo, a
deterministic track stage, per-track/bus/master meters, and a Mixer panel that
keeps playing while it is edited. AU2–AU5 added bus controls, dynamics, loudness
targets, decoded file checks, dialogue repair and envelopes.

For a cut between pictures, select a recording and choose
[**Edit in samples**](AU7-SAMPLE-EDITING.md) in the Inspector. Split, move,
slip or trim at 48 kHz. Picture edits stay on frame boundaries. The waveform
includes silence when a recording starts later than the picture.

For a short whistle, open [**Spectral repair**](AU8-SPECTRAL-REPAIR.md).
Select the sound in time and frequency, reduce the band and loop the cut.
Bypass the repair to check for changes to speech and room tone.

For a short effect, [place the hit on a cut](AGENT-EDITING-REVIEW.md#place-a-sound-effect-on-a-cut).
Import the sound into the bin, set the impact time in the file and use the
playhead to pick the target frame. Frame placement reports the timing
difference. Sample placement can align the impact exactly.

### Audio architecture principles

- **One mix graph, one evaluator.** Playback, proof, and export run the same
  `AudioMixProcessor` in the same stage order on the same 48 kHz stereo
  interleaved buffers. A control that cannot be applied identically in both
  paths is not a control.
- **Explicit, ordered stages.** Clip shaping (gain, fades, transition ramps) →
  track stage (mute/solo gate, gain, pan) → bus routing and bus effects in
  `effects` order → master sum → master limiter. Sidechains tap the post-track-
  stage signal. Each slice names where its stage sits.
- **Integer document controls with stable units.** Tenths of a decibel, integer
  pan positions, milliseconds, hundredths of a ratio, hundredths of a LUFS. Every
  control has a descriptor with minimum, maximum, and neutral, validated in the
  operation and again at document load.
- **Metering is telemetry, not state.** Meters read post-stage peaks through the
  same lock-free discipline as the master meter and never enter the document.
- **Measurement before change.** Agent tools measure through the real mix path
  and return exact revision-gated operations; nothing auto-applies.
- **Deliverable loudness is verified on the written file**, not inferred from the
  intermediate, in the same way CC6 verifies colour.

### Staged implementation

| Stage | Deliverable | Exit gate |
| --- | --- | --- |
| AU1 — Manual mix | Per-track gain, pan, mute, and solo as typed document state with one idempotent operation; a deterministic track stage (gate → gain → balance pan, centre an exact identity) in the shared processor; per-track, bus, and master post-stage peak meters; a Mixer panel with track, read-only bus, and master strips that keeps playing while it is edited, about one second behind the gesture; agent parity and `get_audio_levels`, a read-only level measurement tool | Track-stage algebra and the balance pan law are analytic tests; playback and export agree through the track stage on a generated fixture at 1e-6; mixer edits and agent edits reach the same operation; serialized defaults are omitted and hand-edited values are rejected on load |
| AU2 — EQ and dynamics | Parametric EQ nodes (low/high shelf, up to four peaking bands, high-pass) on biquads; RMS/peak compressor with soft knee and lookahead; gate/expander; true-peak limiter; bus and master control editing in the mixer; constant-power pan as a second law; spectrum evidence for the agent | Filter magnitude response matches the analytic transfer function at pinned frequencies; gain reduction and ceiling are measured on synthetic material; playback/export parity through every node |
| AU3 — Loudness and delivery | Momentary, short-term, integrated, LRA, and true-peak metering; per-profile loudness targets; normalization as an explicit export step; audio QC (`get_audio_qc`) with clipping, silence, channel-balance, and target checks; decoded verification of the written file's loudness and true peak | Encoded fixtures land within pinned LU/dBTP budgets on both CI operating systems; the QC report is integer-reported and evidence-only |
| AU4 — Clip envelopes and automation | Keyframed clip gain envelopes with a rubber-band editor on the clip, track gain and pan automation, bus automation editing in the mixer, audio-aware trim behaviour, agent planners that propose envelopes | Envelope evaluation is integer-exact and identical in both paths; edited envelopes survive split/trim/slip/speed operations under a stated policy |
| AU5 — Repair and room tone | Broadband noise reduction with a learned profile, hum removal, de-click, room-tone capture and fill for cut gaps, dialogue isolation where the model can measure improvement | Repair is measured on synthetic corruptions with pinned SNR gains; fills are seamless at 1e-4 across the join |
| AU6 — Workflow evaluation | Two-person interview with music bed, podcast with uneven voices, noisy location dialogue, event/multicam with a master audio track, and encoded delivery at two loudness targets | Technical gates pass independently; blind human review is limited to balance and intelligibility questions |
| AU7 — [Sample editing](AU7-SAMPLE-EDITING.md) | Edit a recording between picture boundaries, shape its gain and place a sound cue at an exact sample. | Verify stereo samples on the timeline, in nested shots, after seeks and before encoding. Reopen the project and undo the edit. |
| AU8 — [Spectral repair](AU8-SPECTRAL-REPAIR.md) | Reduce a frequency band in one part of a recording. Compare the result with the original and remove the repair. | Measure the selected band, adjacent tones and untouched samples through playback, splits, seeks and export. |
| AU9 — [Voice isolation](AU9-VOICE-ISOLATION.md) | Render a short line with an optional offline speech model and apply it as a separate take. | Compare noise, speech level and timing. Verify exact placement, save, reopen and undo in linked and Studio projects. |

**Current status (2026-09-14): AU1–AU6 are implemented. The audio
programme table AU1–AU6 is complete.** AU1–AU4 landed as before
(AU1 pending its hands-on platform smoke, AU2 Part B its smoke,
AU3 Part B its hands-on export, AU4 Part B its hands-on ride — a ride
drawn during playback without a re-cue, a bus curve edited in the
chain pane, one ducking plan committed and listened to). AU5 landed
in two parts on one contract (`docs/AU5-REPAIR-AND-ROOM-TONE.md`;
`4f25cba`, `039cde4`): Part A the repair nodes and measurement,
Part B the room-tone store, the three planners, the Mixer repair
cards and the timeline `Room tone` button. AU5 Part B still awaits
Riel's listening session (a profile learned on a noisy location
interview and heard, a hum notch checked against its comb, one
`plan_dialogue_repair` committed and listened to). AU6 landed in two
parts on one contract (`docs/AU6-WORKFLOW-EVALUATION.md`). Part A
discharges the five scenarios over the AU1–AU5 surface by ordinary
`cargo test`. Part B ships the seventh eval suite
(`audio-workflow-v7`), its audio evidence block and
`benchmarks/auto-edit/v7/`; the served surface does not move.
Pending a real-harness run. **What §13 leaves open** is Riel's two
AU6 sessions (delivery at the profile raster; the five-scenario
listen) plus the five earlier hands-on sessions named above — not
another audio slice.

Each slice writes its contract under `docs/AU<n>-<NAME>.md` before implementation
and records deferrals explicitly, as the colour slices did.

### Agent surface direction

- `get_audio_levels`: per-track, per-bus, and master peak and integrated loudness
  over a project range, measured through the real mix path (shipped in AU1).
- `get_audio_qc`: clipping, silence, balance, loudness-target, and true-peak
  exceptions for a delivery profile.
- `plan_track_mix`: a revision-gated balance proposal returning exact
  `set_track_mix` operations.
- `plan_audio_normalization`: existing; widens to true-peak and profile targets.
- `plan_dialogue_ducking`, `plan_audio_repair`: proposals over buses and clips,
  never applied without commit.

Analysis tools do not mutate. Plan tools return the exact operations they intend
to apply and require the project revision they analyzed.

## Motion and compositing programme

Programme design: [`MO0-MOTION-PROGRAMME.md`](MO0-MOTION-PROGRAMME.md) (promoted
2026-09-23; slices MO1–MO7). MO8 and MO9 were added here on 2026-12-21. MO8 added named
motion tracks. [MO9](MO9-PARTICLES.md) added particle clips ahead of native 3D models.

### Product boundary

The motion programme makes Kinewright able to finish the movement of an ordinary edit,
and to build its composites, without leaving the application: animate position, scale,
rotation, opacity, and crop on any clip by hand or by agent; composite ordered tracks
with blend modes, adjustment layers, and composite shots; ramp, reverse, hold, and blend
retimed footage; shape editorial mattes and keys; attach layers to tracked motion; and
build animated titles from vector-only templates.

Since 2026-12-21 the boundary includes shot-based compositing, which MO0 §1 left out. 3D
layers, cameras and particles are now wanted and have a place in the order. Behaviors
cover the common reasons for parameter expressions. Optical-flow retiming, motion blur,
and person mattes are wanted, with owners recorded below. Mesh warps, rotoscoping,
node-graph compositing, and custom shader authoring have no place in the order until Riel
wants one of them.

### Current foundation and limits

MO1, MO2 and PF1 are merged. The base is one typed integer-fixed-point curve
(`AutomationCurve`) shared by effects, transforms, opacity and the audio owners, with
single-key editing, timeline key lanes and auto-keying; a full `transform` with per-axis
scale, rotation and anchor; seven blend modes, adjustment and solid clips, stills, and
push, slide and wipe transitions; a GPU compositor on one shared preview/export path with
CPU-reference twins; and an agent tracker that prepares keyframe operations.

MO3 added composite shots. Layers can be grouped into one clip, reused, nested and opened
on their own. [Studio review](MO3-COMPOSITE-SHOTS.md#in-a-studio-version-review) follows repeated and
nested shots and checks the captions, titles and image cards inside them. Footage inside a
shot still needs visual review.

Masks, colour windows, reframing and graphic layers can follow motion.
Graphic tracking handles position, uniform scale and rotation. The editor
and agent can both correct a path before applying it and edit the resulting
keys. Named tracks keep the path and its linked targets in the project.

[Speed ramps](MO4-SPEED-RAMPS.md) let a clip change speed, freeze or run backwards.
A clip with a speed curve stays silent for its full duration, even where it plays
at 100%. Dialogue tools skip that clip.

Apply a motion preset to the whole title, reveal words in place or
[animate letters, words or lines](MO6-WORD-REVEAL.md).
[Left and right alignment](MO6-WORD-REVEAL.md#keep-a-name-in-place)
keep a lower third against the same safe margin when you change the name.
A title shot can serve as a template for independent copies with new text
and solid colours. Its author can name the fields that change with each use.
Depth and cameras are still planned.

### Motion architecture principles

- **One curve type for every animatable parameter.** Motion, colour,
  audio, and retime share `AutomationCurve`, its validation, its
  survival, and its per-frame resolution. New parameters are new owners,
  never a new representation.
- **Video and remap keys survive outside in/out.** Trim shifts, split
  copies, evaluation clamps; audio curves keep the AU4 rules.
- **Integer frames, owner-local keys, no sub-frame addressing.**
  Retiming maps integer project frames to integer milli-frame source
  positions through one `ClipTimeMap`; no call site scales itself.
- **Tracks stay the document model.** Compositor layers are per-frame
  artifacts; adjustment clips and composite shots are clip kinds with ranges,
  not a parallel hierarchy. A composite shot holds tracks of its own.
- **Adjustment affects below; compound effects see precomposed
  children.** The Premiere adjustment/nest conventions, on tracks.
- **Normal blends in the fixed-function pass;** anything else splits
  into a scene-linear sub-composite re-entering via the managed path,
  with a CPU-reference twin per feature and a pinned fps/VRAM budget.
- **Node mattes never touch alpha; layer masks only touch alpha.** CC5
  secondaries and MO5 mattes share the window vocabulary and the tracker,
  never an evaluation stage.
- **Frame blending is mix-only;** optical flow is deferred but intended.
  A speed curve mutes the clip, as does a constant speed other than 100%.
- **Templates are nested sequences** with typed editable fields —
  vector and code-generated only, no raster, no model-generated pixels.
- **Registry-only agent growth.** Add operations and capabilities through
  `invoke_capability`. Keep the served tool list stable and set a response
  budget for each planner.

### Staged implementation

| Stage | Deliverable | Exit gate |
| --- | --- | --- |
| MO1 — Keyframes, transform, stills, enable | Single-key upsert/remove; full `transform`; keep-outside video survival; per-effect `enabled` + clip enable; copy/paste attributes; keyframe editor with lanes and opacity rubber band; scale-to-frame; stills; motion planner; pure kernels with a stage-0 Kani probe | A push-in survives trim-in-then-out; split copies keys; Ken Burns renders (lavapipe); probe verdict recorded; served quad unchanged |
| MO2 — Blend, adjustment, transitions, solids, solo | Per-clip blend modes through the sub-composite pass; adjustment clips; push/slide/wipe transitions; solids; `preview_solo` as an image-returning registry capability; CPU-reference twins; fps/VRAM budget | Normal bit-identical on both lanes; other modes match CPU twins; adjustment equals the hand-computed stack; transitions resolve midpoints; adjustment solo is a before/after pair; served quad unchanged |
| **MO3 — Composite shots (built)**, designed as “compound clips” | `CompositeShot` table with unique IDs and cycle validation; opening a shot swaps its timeline into the document; nested frame mapping; audio mixdown; make/break with step in/out; multi-select on the timeline | No golden byte changes; a nest renders as its flat equivalent (both lanes); mixdown nulls; plays on the main timeline as smoothly as the flat equivalent, without a proxy; served quad unchanged |
| MO4 — Speed ramps and time remap | [Speed curves](MO4-SPEED-RAMPS.md) on the timeline, freezes, reverse playback, nearest-frame and blended sampling, and `plan_speed_ramp` | Trims retain keys outside the cut. Reverse plays the source pictures in reverse order. Curves stay within the source. Compare blended and nearest-frame output against reference frames. The served tool list stays unchanged. |
| MO5 — Mattes and keys | [Track mattes, multi-window masks and screen keying](MO5-MATTES-AND-KEYS.md). `track_mask_region` plans centre keys for an older single-shape mask or one named window. | Check matte boundaries on both render paths and compare track mattes against references. A window on a saved track holds its last trusted centre when the subject disappears. For a named window, the planner refuses a track with fewer than two reliable samples. The served tool list stays unchanged. |
| MO6 — Behaviors, titles and templates | Ready-made graphics, behaviours, motion and effect presets, entrances and exits that survive trims, Bézier handles, a whole-word typewriter move, title alignment and independent copies of title shots with named fields. Animate by letter, word or line. Export a clip or composite shot as a transparent PNG sequence. | Animated lower thirds render on both lanes. Templates preserve field bindings. Presets keep key values and fit timing on trims. Behaviours match their keyframed versions. Built-ins match pinned renders. The served tool list stays unchanged. |
| MO7 — Workflow evaluation | Scenario authority with synthetic sources, technical gates as ordinary tests on both CI operating systems, scripted agent and person paths, a motion-workflow eval suite with blinded review, the IN3 post-render cut-boundary self-check over every scenario output, and an adversarial critic pass with timecoded evidence | All gates green on both OSes with lanes named; every workflow completable by agent and by hand; budgets green; human reviewer left only creative questions |
| MO8 — Attach to a track | Editable position, scale, rotation and path corrections. Named tracks link graphics, masks and colour windows. | A rendered callout follows its subject through a zoom and turn. A correction updates all linked targets after reopening. Detached targets keep their keys. One undo restores the shot. |
| MO9 — Particles | [Dust, sparks, snow, confetti and embers](MO9-PARTICLES.md) with a draggable point or line emitter and keyed controls. | Compare seeks, trims, splits and Studio export to the uncut layer. Check all seven blends, HDR and the 4,096-particle limit. |

**Current status (2026-12-21): MO1 (2026-09-24), MO2 (2026-09-26) and PF1 (2026-10-17)
are merged. MO3 is built (`MO3-COMPOSITE-SHOTS.md`).** Decisions that carry forward: keys
are kept outside in/out; a composite shot is a full editable sequence with its sound mixed
down; blending is scene-linear. MO2 found preview limited by decoding at about 2 fps,
which PF1 fixed (`PF1-PLAYBACK-PERFORMANCE.md`, evidence in `PF1-EVIDENCE.md`). PF1 left
hardware decoding and GPU YUV conversion for later.

Each slice writes its design doc (≤ ~600 lines) before implementation
and records deferrals explicitly, as the colour and audio slices did.

The order of the remaining slices is in the [near-term sequence](#near-term-sequence).

Wanted later, each with an owner: optical-flow retiming (a future retiming-depth slice);
motion blur (after 3D and cameras, shutter-accurate only); person mattes (JA-2 for the
talking-head job, then a general matte slice); typed expressions (only if behaviors turn
out not to be enough).

### Agent surface direction

- `preview_solo`: one clip, compound, or adjustment rendered over its
  active window, returned as an image plus sampling-report JSON; an
  adjustment solo is a before/after pair (shipped in MO2).
- `plan_motion`, `plan_speed_ramp` and `track_mask_region` propose edits
  against a project revision. Review the proposal before applying it.
- `track_mask_region` returns the centre curves and a `prepared_edit_plan`.
  An older single-shape mask gets a key for every observation on each axis.
  A named window gets keys only for samples that meet the confidence threshold.
  Reducing the number of keys within a tracking tolerance remains future work.
- `set_title_animation` edits an entrance, exit or letter spacing. Like edits
  to individual keys, speed curves and masks, it goes through the existing
  operation interface.

Analysis leaves the project unchanged. Apply a plan only at the revision
it analyzed. Check which render stage a proof covers. Verify delivery
against the exported file.

### Motion evaluation matrix

| Fixture | Objective checks | Human question, if any |
| --- | --- | --- |
| Push-in / pull-out, Ken Burns still | Key survival, curve maths and proofs, lavapipe renders | Does the move feel intentional? |
| Picture-in-picture, adjustment look, nested edit | Blend/matte/precomp renders on both lanes, cycle rejections, mixdown null | Does the composite sit believably; does the look hold? |
| Speed ramp into freeze, reverse shot | Remap contracts and proofs, pinned blend diff | Does the ramp land on the moment? |
| Masked isolation, track matte | Containment renders, tracked sequence with occlusion | Are any matte edges or corrections visible? |
| Animated lower third from a template | Template round-trips, pinned built-in renders | Does the animation suit the story? |
| Agent-authored motion end to end | Scripted real-endpoint runs, token/tool-call budgets | Only the creative choices, never the mechanics |
| Encoded delivery of a motion-heavy timeline | Tags, decoded pixel comparison, platform consistency | Only if a codec limitation creates a visible trade-off |

Before implementation, every motion slice brief pins numeric thresholds
for its fixtures and names the render lane per gate. Results pass three
gates in order — structural, technical, creative — and passing the first
two is never grounds for calling a result excellent.

## Agent workbench programme

Programme design: [`AW0-AGENT-WORKBENCH.md`](AW0-AGENT-WORKBENCH.md) (promoted 2026-09-24;
slices AW1–AW4). Thesis: Kinewright is to video what a game engine is to games for
frontier models — an agent inside it does everything video-from-code can, and far
more, faster, with no bundled Node, Python or Chromium runtime.

### Product boundary

The agent workbench programme makes Kinewright the engine an agent
would rather drive than code around: any MCP client (Claude Desktop,
Claude Code, or any other) can drive a real project over stdio —
proxied to the GUI's live server when the project is open there,
headless otherwise — apply revision-gated plans, render proofs, and
hand the same file back to the GUI, while code stays a first-class clip
source with deterministic cached renders. It owns the headless CLI and
stdio mode; code-generated clips, which are native SVG plus
external-render clips with Remotion first (AW0 amendment A1,
2026-09-27: run out of process on the person's own installation, never
bundled); aggregate diagnostics, state diffs, frame
explanation, the sharing contract, the decision log, and the shipped
skill. It consumes the IN3 row (timeline view, post-render self-check,
cut defaults, capability packs); it is not a hosted service, not a
Python/JS SDK, not a sub-agent orchestrator, not generated raster or
video, and not audio generation or URL fetching.

### Current foundation and limits

The base is M36's compact seven-tool runtime (served quad pinned at
7 / 5,660 B / 3,510 B / 998 B for nineteen consecutive measurements)
with its per-instance allowlist, capability denylist, and destructive
confirmation broker; M31's agent branches with merge, cherry-pick, and
provenance; the validated `Operation` core with revision gating, undo,
and journal; the `.kinewright` JSON document with migration discipline;
the one shared `FrameRenderer` preview/export path that already runs
headless on lavapipe; and the `kinewright-eval` bin that already drives
Core, media engines, and real harnesses with no GUI.

At the start of AW0, the app handled project files internally. Undo and
branches lived in memory. The MCP server used an ephemeral HTTP port.
The workbench still needed a CLI, authentication, stdio support, project
locking, code clips, aggregate diagnostics, diffs, frame explanations,
a decision log, comparison sheets and skills.

### Agent workbench architecture principles

- **One runtime, every client.** The stdio mode serves the identical
  seven tools; transport is not surface. No full-surface server mode,
  ever again.
- **The served quad does not move.** New capabilities arrive through
  `invoke_capability`; richer errors ride capped response payloads.
  Served input schemas are frozen.
- **Headless inverts the sandbox.** The external host is outside our
  trust; destructive commits need per-call consent or the explicit
  flag, with a pre-commit snapshot; file scope is MCP roots.
- **Native code renders are pure functions.** `(source, params, frame)`
  in, pixels out: no IO, no clock, bounded resources, hashed fonts.
- **Integrate code renderers, do not imitate them (A1, Riel
  2026-09-27).** The native parity goal is withdrawn. Remotion runs as
  an external-render clip:
  - it uses the person's own install, never a bundled Node or
    Chromium;
  - it runs out of process, on demand, and never survives its render;
  - the person enables it per project, never an agent;
  - its frames are cached by hash as project-owned media, so a project
    plays and exports without Remotion installed.

  Native SVG keeps the live-scrubbed titles, callouts and charts.
  Lottie is import-only, later.
- **Memory and CPU are gated.** Every slice pins budgets (headless
  peak RSS, per-frame code-clip render cost, cache bounds); AW4
  measures them against the baseline's toolchain footprint.
- **Same bytes in, same pixels out.** Content-hash caching with the
  renderer version in the key; CLI proofs equal GUI proofs on the
  pinned adapter.
- **Proxy to the live writer.** The lockfile is discovery (endpoint +
  token), not exclusion; one writer, two clients; contention hands a
  validated plan across, never a surprise mutation.
- **Explanation is a view, never a second implementation.**
  `explain_frame` reads the data the renderer used.
- **Efficiency is gated against code.** Tokens, tool calls, wall time,
  and corrections per job are measured against the "video from code in
  Claude Desktop" baseline, not against our own past.

### Staged implementation

| Stage | Deliverable | Exit gate |
| --- | --- | --- |
| AW1 — Headless Kinewright | `kinewright` CLI (new/open/import/save/inspect/schema/apply plan/proof frame/strip/check/export/branch) plus proxy-first stdio with server auth; lockfile discovery; shared project-IO crate; lifecycle capabilities; destructive-consent plumbing; skill v1 + MCPB package | Headless: stdio client opens, splits, commits, proofs; the GUI opens the same file with the change and one CLI commit in provenance. GUI open: the same session proxies live and one GUI undo removes the edit. Destructive without consent refuses naming the flag; proofs equal on the pinned adapter; headless peak RSS inside budget; served quad unchanged |
| AW2 — Code-generated clips (re-scoped A1) | Opens with AW2-OBL-1. Part 1: `ClipContent::Code` with SVG, declared descriptors, typed bindings, hash-blob store, keyframable parameters, sandbox bounds and provenance; Typst/WGSL specified but deferred. Part 2: external-render clips with the Remotion adapter: zod props as typed parameters, hash-cached project-owned frames, a supervised child process, person-enabled per project | SVG lower third byte-identical across runs and both CI operating systems; SVG params survive trim-in-then-out; over-budget renders, unbound ids and ill-typed props fail closed; a Remotion clip renders, caches and plays, and the project still plays and exports without Remotion installed; no renderer process survives a finished, cancelled or failed render; external renders are off until the person enables them; Kinewright RSS, per-frame cost and cache bounds inside budget; served quad unchanged |
| AW3 — Aggregate diagnostics, state diffs, explain-frame | Aggregate `apply_batch` diagnostics with lenient plan parsing under a byte budget; `get_timeline_diff` over revision-indexed snapshots; two-tier `explain_frame`; per-frame hash; decision-log sidecar; comparison sheet with batch proofs | A 50-op plan with three seeded errors returns all three plus fixes in one call; a diff answers a cut-point question inside budget; tier-1 explanation names every stack contributor; two branches render one sheet with diffs, QA, batch proofs, and costs; diff/explain compute inside budget; served quad unchanged |
| AW4 — Workflow evaluation | Scenario authority with synthetic sources, scripted agent/person paths, the Claude Code `-p` both-arms comparison harness against a full-strength baseline (ffmpeg + Remotion/Manim + official skills) measuring tokens, time, corrections, and peak RSS, blinded review; no feature, no tool | All gates green on both OSes with lanes named; N runs per task per arm with setup time counted; engine wins tokens/time/corrections/RSS; human reviewer left only creative questions |

Each slice writes its design doc (≤ ~600 lines) before implementation
and records deferrals explicitly, as the colour, audio, and motion
slices did. Order is AW1 → AW2 → AW3 → AW4 (Riel 2026-09-25: code clips
move ahead of AW3 because both production videos need animated text,
shapes and diagrams; AW3 is agent-runtime-only and may run alongside):
external provability first, code clips on the settled content model
second, drivability third, measurement last. AW1 runs parallel with MO1 except the shared-crate
cutover, which serialises; AW3/MO2 landings at the registry pin sites
serialise; AW2 starts once MO1's content match arms are stable.

### Agent surface direction

- `open_project`, `save_project`, `undo`, `revert_to_revision`:
  project lifecycle through the unchanged compact runtime (AW1).
- `get_timeline_diff`: compact state change since revision N over
  revision-indexed snapshots, inside a pinned byte budget (AW3).
- `explain_frame`: tier-1 layer stack at frame t via the render path's
  own data; tier-2 per-region attribution (AW3).
- Per-frame hash over a range: the cheap "did anything change" (AW3).
- Aggregate plan diagnostics arrive inside the existing
  `prepare_edit_plan` response under a byte budget; the input schema is
  frozen (AW3).
- Code-clip mutators arrive as generated operations through the
  unchanged compact runtime (AW2).
- The comparison sheet is composed from diffs, QA, and batch proofs as
  registry capabilities plus CLI output (AW3).

Analysis tools do not mutate. Plan tools return the exact operations
they intend to apply and require the project revision they analyzed.
Proof tools identify the render stage and cannot substitute a proxy-only
result for delivery verification.

### Agent workbench evaluation matrix

Both arms run Claude Code `-p` stream-json; the baseline is full
strength (ffmpeg scripts plus Remotion/Manim with official skills).
Same tasks, same fixtures, same model; N runs per task per arm with
setup time counted; quality blinded. Desktop + MCPB is a manual smoke.

| Fixture | Objective checks | Human question, if any |
| --- | --- | --- |
| Silence-cut + captions on a podcast | Tokens, tool calls, corrections vs code; cut-default correctness | Does the pacing feel intentional? |
| Animated lower third over an interview | Wall time and iterations to accepted graphic; render determinism | Does the animation suit the story? |
| Reframe 16:9 to 9:16 with caption safety | Crop correctness, focal preservation, safe-area QA | Is the subject preserved; are captions readable? |
| Two-camera match + tagged delivery | Scope deltas, tag correctness, decoded-output verification | Does the match preserve intentional differences? |
| Revise after review on any of the above | Revision cost (one branch + plan + undo vs full re-run) | Only the creative judgement, never the mechanics |
| Agent-authored edit end to end | Scripted real-endpoint runs, token/tool-call budgets | Only the creative choices, never the mechanics |

Undoability, revision gating, explainability, and GUI-openability are
scored per task on both arms. Results pass structural, technical, then
creative review in order.

**Current status (2026-12-21): AW1's first stages (S0–S1: project lock, discovery and
journal identity) merged 2026-09-25.** The `kinewright` binary exists, but only as the
host and connection Studio uses; the command-line editing in AW1 is not built. AW2, AW3
and AW4 have not started. AW2 Part 1 (SVG clips) belongs to job A, and Part 2 (Remotion)
waits for a video that needs it.

## Investigator and harness programme

### Product boundary

The investigator and harness programme makes Kinewright usable by a person who has
not learned an NLE, without taking any power tool away from a person who has. Every
error, rejection, and technical dead end becomes a typed incident; an investigator
agent on a default model resolves what is safe to resolve, asks the person only
when a judgement is genuinely theirs, and explains the rest in plain language. The
same programme owns the harness itself: what the agents can see, how many tokens a
decision costs, how fast a job completes, and how often a correction is needed. It
is not a hosted service, not a replacement for MCP as the interoperability layer,
and not autonomy that hides changes: every investigator action is a typed
operation with provenance, an undo entry, and a visible card.

### Current foundation and limits

The foundation is M29's multi-harness control plane (Claude Code, Codex, Cursor
through one `SessionConfig` and `AgentDriver`), M31's agent branches, M36's
compact seven-tool runtime with measured schema bytes and provider token
telemetry, and the MCP server's confirmation broker that already gates destructive
tools with approve and reject. Core errors are typed where it matters: the colour
rejection carries a code, the field, observed and allowed values, and a recovery
action.

The limits are equally clear. The app flattens every error to a source label and a
string one layer before the person sees it; the error log has thirteen sources and
about eighty call sites and none of them carries a code or a recovery. No agent can
read the error log. Nothing consumes errors at all. Only ten agent-facing structured
error codes exist, and no policy says which recoveries are safe to apply without
asking. Model choice per harness exists for the chat agent but there is no default
investigator model, no budget per incident, and no fallback when no harness is
installed.

### Principles

- **Typed at the boundary.** An incident carries a stable code, a subject, the
  observed and allowed values, the project revision, a dedup key, and typed
  recovery actions that are exact operations or tool calls. Strings are for
  display only.
- **Policy is data.** Each code has a class — auto-apply, ask first, or explain —
  and an allowed action set, declared in core and tested without a model. The
  model decides within the policy; the policy is the guard.
- **Visible, attributed, reversible.** An auto-applied recovery is a typed
  operation with its own provenance value, a named undo entry, and a card. This
  is how a contract rule like CC1's "must not be *silently* treated as Rec.709"
  is honoured while the person is never asked.
- **Judgement questions only.** The person is asked when a choice is theirs
  (which file to relink to, whether to transcode, whether to change a delivery
  target), never how to recover from a technical state the system understands.
- **Never below the button.** With the investigator off or no harness installed,
  every incident still renders its typed recoveries as buttons on the card. The
  fallback is the same data the investigator uses.
- **Efficiency is gated.** Every investigator resolution and every eval task
  records tokens by category, tool calls, wall time, and corrections; each slice
  pins budgets and the runtime keeps M36's measured surface discipline.
- **Power stays reachable.** No panel, button, or operation is removed. Cards
  expose the typed fields on demand.

### Staged implementation

| Stage | Deliverable | Exit gate |
| --- | --- | --- |
| IN1 — Incidents and policy (contract: `IN1-INCIDENTS-AND-THE-COLOUR-CASE.md`) | `Incident` and `RecoveryAction` types in core; the per-code policy table as core data with the three classes; one incident log with dedup and suppression; `ColorProvenance::AgentAssumption` and `MediaAsset.assumed_from` behind the widened override guard; the incident card as a pure function with fallback buttons; `get_incidents` and `resolve_incident` reachable through the compact runtime's capability dispatcher with the served surface unchanged (serving them as tools would have cost +2 012 B, +35.5 %, of served bytes); the untagged-source colour case end to end. Part A: one error source, `Media` playback, end to end; Part B: every `record_error` path and three log-bypassing sinks emit a typed incident through one writer; `OpError::incident_family()` over 154 variants; eight incident subjects; a correlation token on revision-gated commands (contract: `IN1B-ERROR-MIGRATION.md`) | The policy table is exhaustive over declared codes and tested without a model; importing an untagged BT.709-shaped source and playing it opens zero ask-first incidents, zero recovery questions and exactly one auto-applied incident with a pinned headline on both CI operating systems; the served quad is unchanged in both pin sites; Part B: the four sink-gate counts read 0 / 0 / 1 / 1, `POLICY` is exhaustive over the measured code set, the badge counts open incidents, one test per label (17), both size constants re-measured, served quad unchanged in three pin sites |
| IN2 — Investigator sessions (contracts: `IN2-INVESTIGATOR-SESSIONS.md`, `IN2B-INCIDENT-PERSISTENCE.md`) | a default investigator harness and model in a per-user settings file with discovery, an off switch and per-project per-code mutes in the project document; headless sessions started per incident against the live project on a branch core, with turn, token and wall-time budgets, one per project, deduped by `(code, subject)`, capped at two app-wide, over a named **54**-code allowlist; typed proposals recorded by a new registry-only `propose_fix` capability from the session's own branch, rendered as **approval cards from typed proposals**, applied by the application on one approval through the live core with an undo entry; **the confirmation broker guards destructive tools** and is widened to all seven destructive operation variants; a production scripted driver; `IncidentState::Investigating`, with every end that is not a person's decision returning the incident to `Open` rather than silencing it; the first deterministic recoveries outside the three auto-apply rows. Part B: persistence, a cross-process timestamp, the older-reader gate, the panel-local sinks, the `Result<_, String>` seams, the subject label and the `media backend error: ` prefix | sessions start for at least six `Explain` codes and for none of the three auto-apply codes; at least three proposals are approved and applied with zero destructive operations and a measured zero confirmation requests beside one deliberately provoked and auto-rejected; each of the three budgets stops a scripted session at its own bound, reports its numbers on the incident and returns that incident to `Open` unsuppressed; **three** `Explain` codes gain a pressable recovery, so the no-harness fallback resolves **3 of 67** by button; the served quad is unchanged in all three value sites for the eighteenth consecutive measurement; Part B ([`IN2B-INCIDENT-PERSISTENCE.md`](IN2B-INCIDENT-PERSISTENCE.md) §12): fourteen clauses — sidecar round trip without save, prune, Investigating→Open with 0 sessions on load, stale proposals, version gate, seam-produced sessions over ≥2 newly reachable codes, nine panel notes + two modal notes, prefix gone, observed names, nineteenth served measurement, seven sidecar arms, unknown-code aggregate, loaded-open eligibility + 0 sessions for the seven new codes, injected wall origin |
| IN3 — Catalogue breadth and harness efficiency | Incident codes for offline and relink, unsupported codecs with a transcode proposal, export and delivery failures, loudness and QC failures, hostile media; task-scoped capability packs so a job loads only the schema it needs; efficiency telemetry on every completed job; **a range-scoped timeline view** (one image per time range: filmstrip, waveform, word labels and silence-gap cut candidates) as the agent's on-demand visual layer beside the word-level transcript, instead of frame dumps; **a post-render cut-boundary self-check** run on the rendered output before a result is presented (flash or jump at a cut, audio pop, caption hidden by an overlay, loudness and true peak measured), with a capped number of fix passes and any remainder reported to the person; **dialogue-cut correctness defaults** built into the cutting operations and planners — never cut inside a word, pad cut edges within a bounded window to absorb transcript drift, rank silence gaps by length as cut candidates, a short audio fade at every cut, captions composited last — each verified against existing M39/AU behaviour before it is added; transcripts kept verbatim at word level with fillers preserved | Each code has a pinned class and recovery; token, tool-call, and wall-time budgets per job are pinned and green; the M35/M36 delta is published; the timeline view answers a cut-point question in a pinned byte budget; the self-check catches each seeded defect (flash, pop, hidden caption, level jump) in a fixture and passes a clean render; each correctness default has a test that fails without it |
| IN4 — Workflow evaluation | A person with no NLE knowledge completes import, fix, cut, and deliver on unfamiliar footage; the model lane runs the same tasks on each supported harness | Zero recovery questions asked; judgement questions counted and reviewed; efficiency budgets green on every harness |

### Agent surface direction

- `get_incidents`: the open incidents for a project with their typed recoveries
  and policy classes, revision-stamped.
- `resolve_incident`: records an outcome (applied, approved, rejected, explained)
  against an incident and the operation or plan that discharged it.
- Investigator sessions run the unchanged compact runtime plus these two; they
  gain no privileged filesystem, shell, or network access.

**Current status (2026-09-16): programme opened; IN1 is complete on both
contracts. Its contract is promoted (`IN1-INCIDENTS-AND-THE-COLOUR-CASE.md`,
revision 2 after one brief critique, one contract critique and two probes) and
Part A landed (29fad67, d4ed8eb); IN1 lands in two parts on two contracts, IN1b
(`IN1B-ERROR-MIGRATION.md`) discharging IN1 §10 — Part A the incident model, the
policy, and the untagged-source colour case end to end (one error source
migrated), Part B the migration of the measured 129 error paths (124
literal-labelled call sites over 17 labels, 2 dynamic-source sites, 3 direct log
writes) plus 3 log-bypassing sinks. Part B landed 2026-09-16: 131 error paths
migrated through one writer with `record_error` deleted and the sink gate reading
0 / 0 / 1 / 1, 67 incident codes over 11 `OpError` families and 8 incident
subjects, and the served quad unchanged for the seventeenth consecutive
measurement in all three pin sites.** Two programme-level facts recorded by probe-1 that later
slices own: the Cursor ACP driver reports no cost categories and the Codex driver
reports categories but no dollar cost, so IN4's per-harness efficiency gate needs
driver work that IN3 owns; and the confirmation broker carries only a tool name
and a description, so approval cards with a typed incident payload are IN2's.
IN2 followed (both parts are merged; IN3 and IN4 are not scheduled). Its Part A contract
was promoted
(`IN2-INVESTIGATOR-SESSIONS.md`, revision 2 after one brief critique, one
contract critique and two probes) and landed in two parts on two contracts, Part B
(`IN2B-INCIDENT-PERSISTENCE.md`) drafted after Part A. **Part A landed
2026-09-16 in three stages — core (2410fd6), agent (fbaf52e) and the app
(branch `in2/stage-c`): the 54-code allowlist, headless sessions on a branch
core inside three visible budgets, `propose_fix` and the approval card applied
through the live core with an undo entry, the seven-variant destructive gate,
`ScriptedDriver`, `IncidentState::Investigating` with every non-person end
returning to `Open` unsuppressed, and three `Explain` codes resolvable by
button; the served quad is unchanged for the eighteenth consecutive
measurement.** The hand-run checklist (IN2 §11) against a real harness is
still owed. Part A merged as PR #17 at `04651e1`, and the Part B contract
is promoted 2026-09-22 ([`IN2B-INCIDENT-PERSISTENCE.md`](IN2B-INCIDENT-PERSISTENCE.md),
contract revision 1). **Part B landed 2026-09-23 in 23 commits on
`in2b/stage-a` (core/media, agent, app stages with three review rounds):
incident history survives reopen through the sidecar, newer-format projects
open read-safe behind the version gate, panel failures note typed incidents
through retyped seams, cards carry subject names, the `media backend error: `
prefix is gone, and project saves are atomic; the served quad is unchanged
for the nineteenth consecutive measurement.** The hands-on checklist
(IN2B §14) against a real harness is still owed to Riel.

## Programme scorecard

The roadmap is healthy when all of these improve, not merely the taste score of one
montage:

- Videos Riel makes and publishes per job, with Riel's own minutes per video
  (target 30–60) and invented facts reaching a render (target zero).
- Time from import to a credible first watchable cut.
- Time and number of interventions from first cut to accepted delivery.
- Number of valuable workflows completed end to end by both person and agent.
- Percentage of core operations with usable human and agent surfaces.
- Preview/proof/export parity and decoded-delivery error rates.
- Undo, revision-conflict, recovery, and portability failure rates.
- Playback, scope, and render performance on long realistic projects.
- Objective eval coverage versus subjective review time.
- Share of Riel's own footage that imports, plays, and exports without trouble.
- Recovery questions asked of the person per completed job (target: zero) and
  judgement questions asked, counted separately.
- Tokens by category, tool calls, wall time, and corrections per completed job,
  per harness.

Review this plan after each completed vertical slice. Update the portfolio and
near-term sequence based on the friction Riel hits, while keeping the outcome,
ownership boundary, and definition of done stable.

## Related documents

- [Product brief, October 2026](PRODUCT-BRIEF-2026-10.md) — first user, done bar,
  job order, and process (2026-10-20, revised 2026-12-21).
- [MO0: motion programme](MO0-MOTION-PROGRAMME.md) — keyframes, compositing, retiming and
  templates; composite shots are its §4 and slice MO3.
- [BL0: Blender programme](BL0-BLENDER-PROGRAMME.md) — agent-driven Blender and native 3D
  clips; design approved 2026-10-26, replaced in part by BL1.
- [BL1: 3D models and particles](BL1-3D-LAYERS.md) — particles, then models drawn by
  Kinewright, then Blender rendering; direction agreed 2026-12-25.
- [JA-1: Studio and orchestration](JA1-STUDIO-ORCHESTRATION.md) — job A single window,
  versions, pointing, Opus-led specialists and the durable run host; design accepted 2026-10-20.
- [JA-2: person separation](JA2-PERSON-SEPARATION.md) — job A background blur or
  replacement and face-aware look; design accepted 2026-10-20.
- [JA-4: take choice](JA4-TAKE-CHOICE.md) — job A script alignment, retake choice, mic/camera
  sync and durable take pins; design accepted 2026-10-20.
- [Job A S0 contracts](JA-S0-CONTRACTS.md) — the one v3 format change, owned inputs, editorial
  handoffs and the baseline harness shared by JA-1/JA-2/JA-4/AW2; accepted 2026-10-20.
- [Model-first editor](MODEL-FIRST-EDITOR.md) — architectural product thesis.
- [Current product position](PRODUCT-POSITION-M35-2026-08.md) — positioning and
  competitive boundary at M35.
- [M32 editorial credibility verification](M32-EDITORIAL-CREDIBILITY-VERIFICATION.md)
  — existing editorial mechanics and source-monitor baseline.
- [M33 parametric depth verification](M33-PARAMETRIC-DEPTH-VERIFICATION.md) —
  existing colour, audio, automation, and retiming primitives.
- [M40 generalization gauntlet](M40-GENERALIZATION-GAUNTLET.md) — current
  real-footage evaluation programme.
- [M41 offline/relink and cache visibility](M41-OFFLINE-RELINK-CACHE-VISIBILITY.md)
  — verified source identity, deterministic relink, and owned-cache contract.
- [M42 source/program patching and track targeting](M42-SOURCE-PROGRAM-PATCHING.md)
  — independent Source/Program workflow, explicit routes, and verified compound
  edits.
- [AU1 manual mix](AU1-MANUAL-MIX.md) — per-track mix state, the track stage,
  meters, and the Mixer panel.
- [Media policy](MEDIA-POLICY.md) — hostile-media behaviour and invariants.
- [Building Kinewright](BUILDING.md) — Linux, FFmpeg, and toolchain setup.
