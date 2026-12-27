# M39: Dialogue pacing

This document records the M39 assembly and independent benchmark evidence. Current measured dialogue editing is described in [the media report](reports/dq-media.md).

## Why this milestone exists

M38 moved the benchmark from a rejected 2.25/5 artifact to an accepted 4.08/5
cut. The remaining direct review note was pacing: some sentence transitions
had strange gaps, while others had almost none. Inspection of the accepted
timeline found four detected sentence gaps at 12, 7, 12, and 12 project frames.

M39 turns that feedback into a narrow, testable capability. It does not change
the accepted v3 benchmark or claim to solve general editorial rhythm.

## Agent-facing changes

`plan_dialogue_assembly` now accepts an optional
`maximum_filler_bridge_pause_source_frames` value. When a run of filler words sits
between clean dialogue, the planner:

1. protects the full bridge from ordinary silence and filler cuts;
2. removes the entire filler run with one central cut;
3. caps excessive acoustic silence without shortening a natural pause already
   below the cap;
4. caps each retained acoustic flank below the configured cuttable-silence
   threshold, so the pacing and readiness inspectors cannot contradict one
   another;
5. reports the available pause, configured maximum, per-flank maximum,
   retained pause, acoustic source range, and measurement mode.

Each selection reports only the bridges it uses. Both neighbouring words
must reach into the selection and the bridge must fit inside it. Adjacent
fillers can share a frame when their timestamps round to source frames.
The planner removes them together.

A neighbouring word can have its entire timestamp inside detected silence.
In that case the planner can cut through the timestamp. If the word extends
outside that silence and the cut would clip it, or another word falls anywhere
inside the bridge, the planner falls back to ordinary cleanup. This can leave
extra silence or filler audio. Review the cut before committing it.
With filler removal off, the bridge list is empty.

The deterministic dialogue and caption-correction planners now validate their
operations server-side and return an opaque `prepared_edit_plan` handle. The
agent inspects the compact preview and sends the handle straight to
`commit_edit_plan`; it no longer has to copy a large operation array through a
second planning call. Commit remains the revision and confirmation boundary.
This specifically removes a lossy, token-heavy loop observed during the
acoustic benchmark correction.

Human review of the first v4 artifact exposed a measurement defect. Its four
transcript gaps were all reported as 12 frames, but the rendered opening
contained about 47 frames of silence at the first transition and only about 9
at the second. The two later transitions felt natural. Filler-bridge planning
now retains pause from detected acoustic edges, and the default speech-silence
threshold is -35 dBFS so the measured endpoints better match what is audible.

## Independent scoring

The v4 evaluator calculates the same boundary facts from mapped final-timeline
silence rather than trusting the planner or inspector response. Its
`DialoguePauseBounds` assertion fails if any detected acoustic pause falls
outside 10 through 40 project frames. That calibrated range rejects the two
reviewed opening defects without rejecting the later natural pauses; it is a
quality bound, not a request to make every sentence break identical.

The published contract is
[`benchmarks/auto-edit/v4`](../benchmarks/auto-edit/v4/README.md). It preserves
the v3 fixture, story, caption, render, and delivery assertions while asking
the agent to cap removed filler bridges at 31 acoustic source frames and retain
9 frames around ordinary silence cuts. Source-ASR words located wholly inside
detected silence are excluded from timestamp-proxy assertions because the
independent rendered transcript is authoritative for audible content. The human
target rises to 4.5/5 for pacing, 4.0/5 overall, and 3.5/5 for every other
dimension.

## Exit contract

- Three of three Codex samples pass every machine assertion.
- At least two of three SHA-bound artifacts receive human acceptance.
- Mean human rating is at least 4.0/5.
- Pacing is at least 4.5/5 and every other dimension is at least 3.5/5.
- No audible filler or material caption error remains.

The corrected baseline passes 3/3 samples and 99/99 assertions with identical
33, 15, 23, and 16-frame acoustic gaps. Every sample uses 11 tool calls and the
mean reported token count is 159,109, down 36.1% from the superseded 249,112
mean. The run produced two valid SHA-distinct caption variants. Machine success
does not complete M39; both variants remain pending human review, which is
authoritative for whether the bounded pauses feel natural.
