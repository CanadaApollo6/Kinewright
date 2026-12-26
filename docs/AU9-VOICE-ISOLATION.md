# Isolate dialogue in a separate take

Use **Voice isolation** for a short line with background noise. The original recording remains available. Try **Mix** at 50% first. Higher settings can remove quiet consonants and room sound. The filter cannot reliably separate two people speaking at once.

## Set up the offline model

On x86-64 Linux, use the file `deep-filter-0.5.6-x86_64-unknown-linux-musl` from the [DeepFilterNet 0.5.6 release](https://github.com/Rikorose/DeepFilterNet/releases/tag/v0.5.6). It includes the speech model. Kinewright checks the file size of 36,417,296 bytes and the following SHA-256 before processing.

```text
70775e251eee44c0f2451a1e833326cf8bcbbe304d3e7cd12851e6fce72ef7da
```

Set `KINEWRIGHT_DEEP_FILTER` to the absolute path of the file itself. For example, if you saved the release in your Downloads folder, start the editor from the same shell after running this command.

```sh
export KINEWRIGHT_DEEP_FILTER="$HOME/Downloads/deep-filter-0.5.6-x86_64-unknown-linux-musl"
```

Processing requires Bubblewrap at `/usr/bin/bwrap` with permission to create private namespaces. The model runs offline with its input and output WAV files. Kinewright does not download a model or run a substitute if these checks fail.

## Render and compare

1. Save the project. Pause playback and select an audio clip or its linked picture. Choose [**Edit in samples**](AU7-SAMPLE-EDITING.md) in the Inspector.
2. Split or trim the clip to the line you want to treat, between 100 ms and 30 seconds. Remove any [spectral repair](AU8-SPECTRAL-REPAIR.md) on that cut, even if bypassed. If Studio asks you to save changes, save before rendering.
3. Open **Voice isolation**, choose the mix and press **Render**. You can cancel while processing or **Discard** the finished take. Changing the cut or mix requires a fresh render.
4. Choose **Apply take**, then play the cut. Use **Undo** to hear the original and **Redo** to hear the new take. The linked picture, timeline position, fades and gain stay in place.

The filter can read up to two seconds before the cut and 100 ms after it for context. The take contains exactly the selected samples. The mix fades in and out over 10 ms. With no following audio, the final 40 ms stay dry to protect the end of the line.

Studio stores the take in the project. For a linked project such as `Interview.kinewright`, keep `Interview.kinewright-assets/voice/` alongside the project when moving it. Playback of the saved stereo WAV needs no speech model. Undo the replacement if you need the original recording beyond the cut or want to reshape a gain envelope that extended outside it.
