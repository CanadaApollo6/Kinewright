# Grade an HDR project and export HLG or SDR

Use an HDR project when you want to keep highlights above reference white while you edit. You can make an HLG movie and an SDR version from the same grade. The viewer shows an SDR rendering. Use the scopes to check highlights that the display cannot show.

## Set the project and check each source

1. Open the **Media Bin**. Choose **Project color · SDR**, then **HDR Rec.2020**. Start with **Reference white** at 203 nits and **Peak** at 1,000 nits. Leave the **SDR preview**, **SDR delivery** and **YouTube HLG** settings on their defaults for a first comparison. Choose **Apply**.
2. Select the recording in the bin and open **Interpret footage**. Use **Auto** for correctly tagged footage. Check the source summary against the recording settings. If you know the transfer was misidentified, choose **HLG** or **PQ** and apply the change. The original file and probe information stay intact. Select **Auto** again to release the override.
3. A locked source keeps its own white and peak when the project reference changes. If the editor reports a mismatch, check the source reference before grading. Correcting a source changes every use of that asset. You can undo the operation.
4. For an SDR insert, start with **Preserve appearance**. This keeps an ordinary white card near the project’s reference white. Use **Match scene** when the SDR shot should follow the scene lighting. Compare faces and midtones with the adjacent shot.
5. When importing a cube, select the space the author used for the look. A Rec.709 look remains Rec.709 even inside an HDR project. In an animated look, **Change** edits the active Hold key. A missing base look can still need repair for export while a different key is visible.

A source with unresolved colour information may need a correction before export. If a legacy effect blocks an HDR export, inspect the named clip and the keys in the export range. Disable the effect or recreate the adjustment with the managed grading controls.

## Inspect a frame

- Open **Scopes**, capture a reference and compare a second frame. In HDR, the waveform, RGB parade, histogram and statistics use the graded image before the SDR preview. Changing the preview should leave those readings unchanged. When you select a region and a matte together, the readings cover their intersection.
- In the Inspector, use the qualifier’s nits values to isolate a highlight above reference white. The SDR skin preset and automatic SDR shot match are unavailable for HDR.
- Open **View → Colour QC…**. Pick **YouTube HLG · 10-bit**, **SDR · 8-bit** or **SDR · 10-bit**, then **Measure current frame**. The result estimates that delivery for the chosen frame and region. Measurements at individual grading nodes cover the full picture. If a node appears several times through a shot, the counts can include more than one evaluation.
- With clipping display enabled, blue marks negative working channels and red marks values clipped by the selected tone transform. Blue takes priority where both occur. Switching the QC delivery changes this check independently of the export choice.
- If you keep an SDR project and bring in HDR footage, inspect the input clipping counts. They refer to decoded source channels before crop, resize or compositing. The report lists up to 64 distinct source pictures and indicates when more contributed. A highlight clipped on input cannot be recovered by reducing a later grade.

Studio can display a frozen version while an edit is open. Return to the manual edit before measuring it. A stale picture or a replacement mask does not identify the current preview transform.

## Export and verify

In **File → Export**, give the HLG and SDR movies different names. Choose **YouTube HLG · High 10** for a 10-bit H.264 movie with Rec.2020 primaries, HLG transfer, Rec.2020 non-constant-luminance matrix and limited range. For a Rec.709 copy choose **SDR · 8-bit** or **SDR · 10-bit**. The export uses its own target, so changing preview brightness does not change the movie.

Check decoded output verification in the export window. **MaxCLL** is the brightest channel across the programme. **MaxFALL** is the highest frame average of each pixel’s brightest channel. The weighted mean luminance is a separate measurement. These values come from a complete render of the active picture area. Decoded verification inspects the encoded file separately. A one-frame estimate cannot establish either programme maximum.

**Colour QC** can show programme values after a matching export in the same media engine. Changing the edit, render settings or source files can make those values unavailable. A separate Studio review process does not supply that history.

## Current limits

Local decoding confirmed the HLG tags and picture values in a 72-frame test. YouTube recognition still needs an unlisted upload and an HDR-capable player check. Keep the SDR copy for comparison. The viewer does not drive a calibrated HDR display. PQ is an input option. HDR10 export is a separate roadmap item.

Extremely dark values can lose precision in 16-bit floating-point storage. In one test, the first legal 10-bit HLG step above black returned the original code even though the intermediate signal missed the precision target. See the [technical results](CC8-FLEXIBLE-COLOUR-AND-YOUTUBE-HDR.md#16-exit-gates) for the measured limits.
