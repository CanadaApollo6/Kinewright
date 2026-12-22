# Editing with Kinewright as the primary agent

Engineering assessment, December 2026. This is a proposed next step for the
[product brief](PRODUCT-BRIEF-2026-10.md). The first test is a talking-head edit
with a graphic, a sound edit and a revision from Riel.

## Where the editor stands

Kinewright already has an important property for professional work. A cut,
a grade and a composite shot remain editable by both the person and the
agent. The editor can show the change, undo it and reopen the project. Keep
the Rust document and renderer authoritative. An assistant that hands back
a flattened movie loses much of what makes this editor valuable.

My biggest limitation as the editor is judging the result in time. A contact
sheet can show that a reaction shot exists. Choosing whether to cut to it
before the last word, on the word or just after it takes the performance,
the surrounding silence and the picture together.

| What I can use today | Where I lose information |
| --- | --- |
| The ordinary agent can inspect source and timeline boards, frames, cut neighborhoods, transcripts, scopes and audio measurements. | The [cut inspector](../crates/kinewright-agent/src/server/storyboards.rs) delivers sampled pictures. It cannot play me the cut with its actual mix. |
| Studio keeps evidence tied to a revision, and its reviewer can request decoded stills from an output. | The Studio [source evidence reader](../crates/kinewright-agent/src/writer_host/task_context.rs) returns at most 2,048 bytes per frame or audio sample. For common YUV footage this is a prefix of the first plane. At 48 kHz stereo float it is about 5 ms of audio. These are useful decode checks. They cannot convey a performance. |
| Studio editors can build a shot, carry a grade into it and edit inside it. | [Version review](../crates/kinewright-agent/src/writer_host/review_expectations.rs) refuses a visible composite. [Timeline analysis](MO3-COMPOSITE-SHOTS.md) covers the open timeline. Grouping a sequence can therefore hide the words and beats I was using to edit it. |
| A prepared plan can be checked against a project revision and applied as one undo step. | I need to audition two timings against the same starting cut, then keep only the preferred version. A successful command alone says little about pacing. |

### What I verified locally

I used two synthetic recordings to make a three-second cut at 30 fps.
I linked each picture to its sound, overwrote the middle second of one
recording with the other, then saved both a flat timeline and a version
grouped into a shot. I reopened and exported each with `kinewright-eval`.
An independent FFmpeg decode found the intended picture and tone in all
90 frame intervals of each export. The two decoded mono mixes matched
sample for sample at 48 kHz. Each section was within 0.03 dB of its source.

That checks timing and audio routing for this edit. It leaves real-time
playback under load, the quality of a performance edit and the agent's
ability to receive that performance as separate questions. The
[overwrite tests](../crates/kinewright-core/tests/linked_sound_core.rs)
and [mix comparisons](../crates/kinewright-media/src/mo3_sound_fixtures.rs)
cover the underlying behavior in the workspace suite.

## The first workflow I would build

**Let me watch and hear a short range, try an edit, and watch it again.**
Use the same player, renderer and mixer that make the actual program.
Start with one primary editor and a real piece of footage.

1. **Inspect.** Request a source range or a program range with handles on
   both sides. Return synchronized picture and sound, the exact covered
   frame interval, rate, revision, contributing clip IDs and transcript
   words. Let me resolve an exact frame back to its source, including the
   path through any nested shot. Preserve the distinction between source
   sound, isolated dialogue and the final mix.
2. **Audition.** Render that same interval from a prepared edit without
   moving the live playhead or changing history. Give Riel a loop and an A/B
   switch in the native player. Let me compare the current cut and the
   proposed cut at the same point in the line. Keep exact frames available
   for checking flashes, masks and titles.
3. **Decide and revise.** Commit the chosen operations once. If a human edit
   changed the underlying revision, show what changed before asking for a
   fresh decision. A note on a frame should reopen that moment with context.
4. **Verify.** Trace picture and audible ranges through composite instances
   into the exported program. Respect trims, offsets, muted tracks, speed,
   repeated uses and the separate picture and sound routes. Reuse the
   renderer's timing rules. If coverage is incomplete, identify the
   unchecked interval. Keep the current refusal until review can account
   for what played.

The first integration test should establish what the selected agent
connection actually delivers. Send a short controlled sequence with a
visible change and a separate sound cue. Ask for their order and location
without supplying those answers in metadata. Repeat with the sound shifted
and the picture unchanged. A model might support video while its CLI or
tool transport strips the media. Report the capabilities observed for that
connection. When only stills and measurements reach me, label that limited
review explicitly. Never mark the whole performance as watched.

## A practical acceptance edit

Use a 60–90 second practice recording with a false start, two deliveries of
one line, a pause worth keeping and a gesture that motivates a graphic.
Give me the intended words and the source files. I should be able to choose
a take, keep the breath that sells the line, cover one join with a cutaway,
let the voice lead the picture, place an editable tracked label and duck
the music under speech.

Then give one note, “Leave the reaction a beat longer and bring the label in
on the hand movement.” The edit passes when the timing changes in the right
place, unrelated work stays put, and Riel can open the graphic, adjust it by
hand, undo, save, reopen and play the result. Compare the delivered file
against the timeline for sync, dropped words, doubled sound, flash frames
and caption boundaries. Record the first moment Riel needed to take over,
the reason, and the time spent correcting the result. Those observations
should determine the next development work.

## What I would prioritize after that

- **Premiere-style cutting.** Fast source selection, separate picture and
  sound trims, rolling a cut while looping it, and reliable scrubbing on a
  long dialogue timeline. Reproduce the [reported talk playback holds](PF1-PLAYBACK-PERFORMANCE.md)
  on the actual machine before trusting a timing comparison.
- **Resolve-style finishing.** Make matching adjacent shots, isolating a
  voice, listening to the full mix and verifying the encoded delivery part
  of one revision-aware review. Let me return to the exact range that failed.
- **HitFilm-style compositing.** Keep the graphic live in the edit. Build
  reusable motion and attach layers to existing tracking results. A tracked
  callout that stays editable through a revision is the first useful test.

I would judge each addition by the edit it lets us finish. The first
milestone is a practice cut Riel would keep, with every creative decision
still open to revision.
