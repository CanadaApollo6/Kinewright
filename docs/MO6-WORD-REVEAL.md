# MO6: whole-word title reveal

This is the typewriter slice of [MO0 §6](MO0-MOTION-PROGRAMME.md#6-titles-and-graphics-templates).
A title clip can show its words one after another, on ordinary keys that a person or an agent edits.
Templates, more fonts and per-character animation are separate work.

## Contract

- **Data.** `Title` gains `words_revealed` (a fixed number of words) and `words_revealed_curve` (an
  `AutomationCurve` in clip-local frames). While the curve is set, it decides. With neither, every word
  shows. Both are left out of the file when unset, so an old project loads, draws and saves as before.
- **Words** are the runs of text between whitespace. Key values count words from 0 to 256, which covers
  the longest title. A value past the last word shows the whole title.
- **Drawing.** Layout always uses the full text. Words appear in place and nothing reflows. The
  background scrim covers the full block from the first frame. A title with no words showing and no scrim
  draws nothing.
- **One evaluation.** `Title::evaluated_at` turns the curve into a fixed count for one frame.
  `visual_layers_at` calls it, and preview and export both draw from those layers. The title cache holds
  one raster for each count, not one for each frame.
- **Edits.** `SetTitleRevealCurve { clip, curve }` replaces the curve, and `null` clears it. `SetTitleParam`
  sets the fixed count, where 256 means every word. Each call is one undo step.
- **Clip edits.** Keys follow the rules of other video keys. A trim shifts them and keeps those outside
  the clip. A split leaves both halves showing what they showed before. Auto-fit timing is refused.
- **Text edits.** If the reveal used to finish and the new text has more words, the keys at the highest
  value rise to the new count, so the reveal still finishes. Shorter text changes no keys.
- **Authoring.** The `typewriter` move in `plan_motion` and in the Motion dialog writes two linear keys,
  from 0 to the word count. It takes 250 ms a word, up to the clip's length, unless a range is given. It
  applies to titles only and needs Replace to overwrite existing keys. The title inspector lists the keys.
  The timeline shows them as diamonds, and Delete removes the one under the pointer.
- **Studio review.** The text inventory lists the entire title even when the last key leaves some
  words hidden. The picture check uses the words revealed on each sampled frame. Check the final
  frame in the viewer if you need every word to appear.

## Verification

- Core tests cover evaluation, limits, old files, undo, history replay, split, trim and text edits.
- Media tests compare a revealed raster with the full one, resolve layers for each frame, and compare an
  exported frame with its preview.
- Agent tests cover the planned keys, refusals, the timeline text and the operation schema.
- App tests cover the timeline diamonds, deleting a key and the dialog's list of moves.
