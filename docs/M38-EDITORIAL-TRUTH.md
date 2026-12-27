# M38 - Editorial truth

M37 passed 32 machine assertions and failed human review at 2.25/5. M38 turns
that disagreement into a stronger benchmark and a shorter correction loop. It
does not claim that the editor is now human-acceptable. It makes the next result
much harder to misread.

## What changed

The `editorial-cut-v3` suite replaces the arbitrary M37 names and color bars
with one authored neighborhood-garden story. Five local takes are generated:
three form a coherent beginning, middle, and result; two are factual or delivery
mistakes. Each take has a semantically distinct 9:16 motion-graphic scene.

The checked-in ground truth owns:

- accepted take order;
- exact intended dialogue and captions;
- rejected facts and filler words;
- the SAPI performance and visual role for every source.

The fixture is still generated and redistributable. It is more legible than
color bars, but it is not a substitute for a future licensed real-footage suite.
In particular, it cannot prove professional shot selection, camera continuity,
or photoreal compositing taste.

## Independent score layers

Source Whisper timestamps guide the edit and prove that every recognized
selected word remains while every recognized `um` range is gone. The fixture
refuses to start unless the pinned recognizer actually heard its authored
fillers, so a missing source token cannot become a false pass.

The finished MP4 is then probed and transcribed as a new asset. Its ordered word
error rate against authored dialogue must be at most 15%. This is intentionally
not exact string equality: punctuation, compound-word segmentation, and small
recognizer variations are not editorial errors. Generated caption text remains
an exact normalized ordered-word comparison, which catches the M37
`Map Steady the Exped` defect deterministically.

Human review stays separate and SHA-bound. The published exit target is three
machine-passing samples, at least two human accepts, a mean rating of at least
3.5, no dimension below 3.0, no material caption error, and no audible filler.

## Agent correction surfaces

`get_captions` returns bounded pages of cue ids, text, presets, and exact ranges.
It keeps ordinary timeline state compact while making every generated word
reviewable. `plan_caption_corrections` validates up to 100 caption-only text
replacements against an exact revision and returns one atomic prepared plan.
It never mutates the timeline by itself.

`plan_dialogue_assembly` now accepts two explicit pacing controls:

- `retained_pause_source_frames` preserves a chosen amount of natural silence
  across each detector cut;
- `filler_padding_source_frames` removes a small boundary around a recognized
  filler so the audible onset or tail is not stranded.

The plan reports both settings and the source ranges it keeps for each
selection. Filler padding stops at the next word the editor wants to keep.
The planner joins nearby cuts across an unspoken gap up to the requested
retained pause. For example, in "he um waits uh then", the two cuts must
leave "waits" intact even if that word takes fewer frames than the pause
setting. With filler removal off, the planner also protects "um" and "uh".

`get_transcripts` inspects up to 32 ordered assets, with one shared timing-line
budget of 24 KiB per page. A single oversized timing line can use its own page.
Both source transcript tools accept a half-open `source_range` in source frames
and return total word counts. Pass `next_cursor` as `cursor` with the same assets
and range to continue. Restart without a cursor if the transcript results change.
The final `get_editorial_readiness` proof combines transcript-safe silence clearance,
technical QA, delivery conformance, and a real delivery-profile storyboard.
This replaces nine repeated transcript/proof round trips in the benchmark's
common path. Silence duration is measured after transcript protection and the
cut margin, so a deliberately retained six-frame pause cannot fail a 20-frame
dead-air gate merely because it came from a longer raw detector span.

## Transcription reliability found during preparation

The full fixture smoke test exposed a bug in `whisper-rs` 0.16's safe abort
callback: the wrapper stores an erased closure but invokes it through a
different concrete pointer type. On Windows this intermittently aborts healthy
encoder and decoder graphs with errors `-6` and `-9`.

Kinewright no longer installs that callback. Cancellation is still observed
before decoding, before inference, immediately after inference, and before
cache publication. A cancellation requested during the synchronous Whisper
call becomes terminal at the next boundary rather than corrupting inference.
The eval path also supplies the known English language hint, avoiding an
unnecessary language-detection pass while normal application requests remain
multilingual by default.

## Local verification

The generated fixture gate spends no model-session quota:

```powershell
& .\scripts\setup-ffmpeg.ps1
cargo test -p kinewright-agent --bin kinewright-eval `
  v3_fixture_builds_with_authored_and_recognized_truth -- --ignored
```

It renders all five sources, transcribes fresh authored speech, runs silence
analysis, verifies the portrait project contract, and reconciles the recognized
and authored truth sets. Ordinary workspace formatting, tests, build, and
strict Clippy remain required before a live sample.

## Live run

The subscription-backed model run is explicit:

```powershell
& .\scripts\setup-ffmpeg.ps1
$env:KINEWRIGHT_EVAL = '1'
cargo run -p kinewright-agent --bin kinewright-eval -- `
  --suite editorial-cut-v3 `
  --harness codex `
  --only f2 `
  --samples 3
```

Machine green still does not mean accepted. The exact MP4s must be watched with
audio and scored through their generated human-review file.

## Published baseline

The 2026-08-13 Codex run on revision `f232e35` passed all three independent
samples and all 93 assertions. The samples used 17, 17, and 16 tool calls and
251,345, 250,215, and 236,336 reported tokens. All three produced the same
602-frame 1080x1920 MP4 with SHA-256
`650ff8df011890db87a1a1b759e6fdb3b678b8cb7bff19acfcabffde91a3a1a8` and
2.39% rendered-dialogue word error rate.

The repeated output is useful evidence of deterministic execution. Human review
then accepted the artifact with a 4.08/5 mean: story 4.0, pacing 4.0, visual
finish 3.5, audio finish 4.0, captions 5.0, and delivery readiness 4.0. The
review found no audible filler or material caption error. Because every sample
had the same SHA-256, one viewing was applied transparently to all three
SHA-bound rows.

M38 therefore passes its full exit contract. The remaining pacing feedback is
specific: occasionally strange gaps, or insufficient gaps, between sentences.
That is a diagnostic target for the next iteration rather than a reason to
rewrite this successful baseline. See the exact record in
[`benchmarks/auto-edit/v3/baseline.json`](../benchmarks/auto-edit/v3/baseline.json).
