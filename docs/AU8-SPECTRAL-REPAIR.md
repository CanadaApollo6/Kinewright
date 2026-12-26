# Reduce a whistle on a recording

Select the recording or its linked picture. If the Inspector still shows **Edit in samples**, [convert the recording](AU7-SAMPLE-EDITING.md) first. Pause playback and open **Spectral repair**.

1. Find the sound in the waveform and choose **At cursor**. The plot shows time from left to right and frequency from low to high. A steady whistle usually makes a narrow horizontal line. The plot shows the louder of the two source channels at each frequency.
2. Use **+** or **−** to change the time span. Use **‹** and **›** to page through the recording. Drag a box around the line, then drag an edge to refine the selection. For a precise cut, enter the two **Source** sample positions and the frequency range in **Hz**.
3. Enter a positive reduction in **Cut dB** and choose **Apply**. For example, try 12 dB around 3,000 Hz. Reducing a wider band can dull nearby speech.
4. Choose **Go to selection**, then **Loop** to hear the saved edit in the timeline mix. The plot stays hidden until you choose **Stop loop**. Use **Bypass** or **Enable**, then loop again to compare.
5. **Remove** clears the repair. Undo restores it. The original recording stays unchanged.

Each clip holds one repair. **Bypass** and **Enable** affect the saved repair and keep your new box, cut, and zoom. Choose **Apply** to replace the saved settings.

A selection can span up to 30 seconds at 48 kHz. The source end is exclusive. Frequency bounds run from 0 to 24,000 Hz. Reduction runs from 0 to 120 dB in tenths. At zero or on bypass the sound passes through unchanged.

## Across edits

The repair follows the original samples when you move the clip. Trimming or slipping can hide some or all of the selection. Restoring the original source range reveals it again. Both sides of a split keep a copy of the full selection. You can edit either side independently. To join the pieces again, their source ranges must meet and their settings must match.

Playback and export process both channels separately before clip levels, fades and mixing. The reduction fades in and out over 5 ms at interior edges. Very short selections may never reach the full reduction. Analysis uses 2,048-sample windows spaced 512 samples apart. The frequency spacing is about 23.4 Hz and the reduction tapers beyond the selected band. A single frequency box cannot separate two voices sharing that band.

The editor reads the whole local recording to verify its identity. For analysis, it decodes the visible interval and surrounding samples.

A failed read leaves the selection in place. Restore access to the recording. If it still appears offline, choose **Refresh** in the Media Bin. Choose **Retry spectrum** if the plot still shows an error.
