# Edit a recording in samples

Select a recording on an audio track or its linked picture. Open **Inspector** and choose **Edit in samples**. Clips start in frames. The editor measures the recording and keeps the portion that falls inside the clip, including a partial last frame. **Cancel** stops a pending measurement or source check. Speed changes, frame fades, transitions and frame automation can prevent conversion. The editor leaves those settings intact.

**Timeline** and **Source** count stereo samples at 48 kHz, starting at zero. Each end is exclusive. A range of `3203..3204` contains one sample. Source positions refer to the recording. Timeline positions refer to the open timeline. The picture stays in place.

For sound in a movie, source zero is the start of the picture. A recording that starts 200 ms later has 9,600 silent samples at the front. Sound before the first picture falls outside the editable range. The waveform, edits and export use that same timing. Conversion can change what you hear if the original frame clip played from the first audio packet or rounded the end of a resampled recording.

The editor treats small jumps in audio timestamps as recorder jitter. The tolerance is 20 ms plus one timestamp tick, with at least 1 ms allowed for the tick. For example, on a millisecond clock a 10 ms jump keeps the sound continuous. A 30 ms gap adds 1,440 silent samples. If a short pause must survive a cut, use recorded silence or leave space between clips.

A first seek may need the recording index. If playback cannot confirm the position, wait for indexing to finish and try again. Overlapping audio timestamps can leave two different sounds at the same position. The editor refuses a cut through an overlap it detects.

## Split on a picture frame

You can split a clip on the timeline even when the recording and project use different frame rates. For example, frame 37 on a 24 fps timeline falls at sample 74,000 at 48 kHz. That point is 400 samples into frame 46 of a 30 fps recording that starts at zero. Playback and export continue at sample 74,000 across the cut.

This works for sound in a movie, an audio clip or a composite shot. The pieces must play at normal speed, touch on the same track and use consecutive frames of the same source. Each keeps its own gain and fades. Splitting during a mute set by keyframes preserves the timing of the sound on either side.

Moving, removing or disabling a piece can change which samples you hear at the cut. Changing its source range can have the same effect. To keep control over individual samples after separating the pieces, convert the recording before splitting it.

## Find and edit a cut

- Click or drag on the waveform to set **Cursor**, type a timeline sample, or step by one sample with **−1** and **+1**. Use **−** and **+** to zoom and **‹** and **›** to page. The cursor moves independently of the transport.
- **Split** cuts inside the clip. **Prev** and **Next** select neighboring clips on the audio track, even when several cuts share a picture frame. **Join next** rejoins matching pieces that touch in both the source and timeline.
- Enter the timeline **Start** and choose **Move**, or shift one sample with **← 1** and **1 →**. Movement stays on the same track.
- Enter source **In** and **Out** and choose **Trim** to change the edges while keeping the surviving sound in sync. **Slip to in** uses only **In** and keeps the timeline position and length.
- **Loop** opens Loop Cut around the picture frame containing the cursor. At the exclusive end it uses the last sample. Adjust the handles in Loop Cut and choose **Stop loop** to resume editing. Audition plays the timeline mix.

## Find a spoken word

In the transcript panel, choose **Selected asset** and click the word you want to hear. If the same recording appears more than once, select the cut first. The editor uses the word’s position in the recording, so repeated words can lead to different points in the same cut.

After a trim, captions follow the retained words. For example, if the sound starts 200 ms after the picture, trimming the first 9,600 silent samples keeps the first spoken word. Caption creation stops if a recording needs timing information that the editor could not verify. You can still jump to a word in another clip with verified timing.

## Set levels

Enter fade lengths in samples and choose **Set fades**. Enter dB in tenths and choose **Gain** for a constant level. **Set key** writes the level at the cursor. Use **Prev key**, **Next key** and **Delete key** to adjust the envelope. Keys override the constant level until the last key is removed.

Cutting or trimming a shaped clip preserves the original envelope and its offset. Rejoin or restore the full range before changing its keys or fades. Undo and redo work for each accepted edit, including conversion.

The waveform shows up to one second of source audio before clip gain, fades and mixing. The display uses 16-bit stereo review audio with separate left and right traces. A failed read can be retried with **Retry waveform**. Edits require a writable timeline, verified source access and paused playback.

The editor checks the recording before and after reading each waveform page. It checks again before sending an edit, including conversion. Studio uses its admitted recording. Keep linked files in place while editing. A page already on screen can show the previous samples until the next check. The editor cannot detect a file replacement between the final check and the edit.
