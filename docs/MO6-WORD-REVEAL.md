# MO6: whole-word title reveal

This is the typewriter slice of [MO0 §6](MO0-MOTION-PROGRAMME.md#6-titles-and-graphics-templates).
A title clip can show its words one after another, on ordinary keys that a person or an agent edits.
More fonts are separate work. For titles that move letter by letter, see
[Move the text a letter, word or line at a time](#move-the-text-a-letter-word-or-line-at-a-time).

## Keep a name in place

Select a title in the Inspector. For a lower third, set the position to
**lower third** and choose **Left** or **Right** under **Align**. The padded
block stays against that side of the title-safe area as you change the name.
Each line shares the chosen edge. A word reveal uses the layout of the full
text, so the words already on screen stay put.

Titles default to **Center**. Applying a caption preset restores centered
alignment. Choosing a different alignment clears the preset and its automatic
wrapping. Add line breaks where you want them.

Agents can use `set_title_param` with `alignment` set to `left`, `center` or
`right`. The separate `position` parameter controls vertical placement.
Projects omit centered alignment when saved. Older versions cannot read
a project that uses left or right alignment.

## Bold and larger text

The size list in the Inspector has four bold steps after the regular ones:
**Bold**, **Bold display**, **Bold headline** and **Bold statistic**. Agents
set `font_size_token` from 3 to 6 with `set_title_param`. The
[built-in graphics](AGENT-EDITING-REVIEW.md#add-a-ready-made-graphic) use them.
Titles in the regular sizes are saved and drawn as before. Older versions
cannot read a project that uses a bold size.

## Move the text a letter, word or line at a time

Select a title and pick a move beside **In** or **Out** under **Text move** in the Inspector. The
viewer shows it at once. There are seven: Rise, Fade, Scale, Spread, Slide, Tumble and Type. An exit
carries on the way its entrance came, so text that rises in also rises out.

A picked move has four more settings:

- the unit: letters, words or lines
- the order: forwards, backwards or from the center of each line
- the delay between one unit and the next, in frames
- the length of each unit's own move, in frames

**Letter spacing** opens or closes the letters. It is in thousandths of the font size, from -200 to
1000, and can have keys.

An agent uses `set_title_animation` with one of `entrance`, `exit` or `letter_spacing`, and `null`
to remove it. A move also takes its own offsets for position, scale, rotation, opacity and spread, so
an agent can make moves that are not in the list. The limits of every setting are in the tool's
description. `set_title_param` with `letter_spacing` sets a fixed spacing.

### Timing

- **Trims and new lengths.** The entrance starts with the clip and the exit ends with it. Both stay
  whole when the clip is trimmed or its text changes.
- **Too little time.** When both moves do not fit with a frame of still text between them, they play
  faster by the same amount until they do. A clip too short even for that shows plain text.
- **Splits.** Both halves show what they showed before, even when the cut is in the middle of a move.
  Removing words or pauses also splits titles on tracks that follow the cut.
  `hidden_before` and `hidden_after` hold the frames of the moves that the cut took away. Setting a move
  again plays it whole from the clip's own end. A half loses a move only if the cut
  removes all of it at normal speed in every layout the editor allows for. Both halves keep
  accelerated moves to preserve their pace. An agent sees the hidden frames as `frames_cut_before` and `frames_cut_after`.
- **Edits after a split.** A trim, roll or slide that moves the start of a half plays its entrance from
  the new start, and one that moves the end plays its exit up to the new end. An insert or an overwrite
  that cuts a title does the same at the ends it makes. The other end keeps what the split hid, unless the
  moves no longer fit. Then both play as they do in an uncut title of that length.
  A split can keep a hidden move or a trim can restart both moves even if the current layout has room. For a caption animated by line,
  the editor allows for a change in picture size by counting up to one line per letter. For a title
  animated from the centre, it counts across lines even when each line starts at its own centre.
- **Copies of a graphic.** The still part starts after the last unit arrives and ends before the first one
  leaves, worked out with the copy's own words and the lines they make at the size of the shot. A longer
  name takes longer to arrive.

### Drawing

- A unit moves around its own middle, from where the layout puts it. A title without a move is drawn as
  it was before moves were added. A letter that has arrived is drawn exactly as in the plain title.
- A unit fades as one picture, so letters that overlap do not show through each other.
- Lettering keeps a letter and its accents or the parts of an emoji together. When you add a move or
  letter spacing to a caption, an overlong word can wrap differently to keep a whole letter on one line.
  The lines stay in place when the move ends and when you split the clip. Captions without lettering
  keep the original line breaks, even where a long word wrapped inside an emoji.
- Only the part of a letter inside the picture is drawn, so a very large or far away letter takes no more
  memory than the picture.
- The title font is Inter, laid out one character after another from left to right. It does not join or
  reorder letters, so Arabic, Hebrew and Indic text is not set correctly, and characters that Inter lacks
  show as empty boxes. Moves keep each cluster together but do not change that.
- With letter spacing keys, the font size and the scrim leave room for the widest and the tightest key, so
  the block stays still while the letters move. The scrim does not move with the text.
- Preview, export and the agent's pictures all draw the title that `Title::evaluated_at` returns for the
  frame. A moving title is drawn again for each frame, and only the latest frame is kept. Frames between
  the moves all use one picture.
- The version review follows the letters as they move. It includes the scrim in the area to check,
  but a frame showing only the scrim gives no evidence that the letters appeared. Just outside a cue,
  review looks for the most visible title, preferring settled letters on a tie. It also checks the
  moving letters when there is enough contrast, even if they stay inside a fixed scrim.
  The safe area check uses the text at rest.

### Saved files

`Title.lettering` holds the spacing, the two moves and the frames a cut hid. A title without them saves as
it did before. A cut can leave an empty `lettering` object to keep a caption's line breaks when all of
the motion was on the other side of the cut. Projects with lettering need project format 2.

## Contract

- **Data.** `Title.words_revealed` sets a fixed count. Zero hides every word and the default of 256
  shows them all. An optional `words_revealed_curve` overrides the count in clip-local frames.
  Saved files omit the default count and any absent curve, so old projects load, draw and save as before.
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
- Media tests export titles with each of the seven moves, with and without a scrim, and run the version
  review on them. Exports with the letters still, missing or in another place on the way fail it.
- App tests cover the timeline diamonds, deleting a key and the dialog's list of moves.
