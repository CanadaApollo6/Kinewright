# Dialogue cleanup and Foley

`sound` cleans a dialogue WAV or renders a sound effect as a WAV. Import the results into the Blood editor with Ctrl+I. It uses [blood-sound](https://github.com/anomalyco/blood-sound), runs offline and is built separately from the editor.

## Build

You need Git, Python 3, Bubblewrap, flock and Clang 16 or later. Download these two packages.

- The [Blood 0.0.29 Linux x86-64 SDK](https://github.com/anomalyco/blood/releases/tag/v0.0.29), unpacked. Its archive has the SHA-256 `9b79537d6096747979ea1d63d92a14aacd4a041ab8e1b4c6e8e74329ab421083`. The editor still needs Blood 0.0.26, so keep both.
- A blood-sound checkout at commit `d3fc09dfab26c4670f48fbea5712dce90874d855`.

```sh
BLOOD_SOUND_SDK=/path/to/blood-0.0.29 BLOOD_SOUND_SRC=/path/to/blood-sound \
    ./experiments/blood-editor/sound build
```

The offline build writes to `target/blood-sound`. It uses optimization level 1 because Blood warns about a loop optimization in Clang 23.1.4.

## Clean dialogue

```sh
./experiments/blood-editor/sound clean interview.wav interview-sound
```

The output names follow the filename you supply, even when it’s a symbolic link. For `interview.wav`, the new `interview-sound` folder contains these files.

- `interview-clean.wav` is the cleaned take.
- `interview-removed-clicks.wav`, `interview-removed-ess.wav` and `interview-removed-breaths.wav` hold what those stages took out. If you hear words in one, the cleanup is too strong. A file is left out when its stage found nothing.
- `interview-report.json` has the loudness, peaks and counts.

Import the cleaned take and each removed sound, then audition them in Source. The files share a sample rate and frame count. Use the same start time if you compare them on a timeline.

The `deep_natural` preset skips breath removal. Hiss, hum and reverb reduction, tone and loudness changes have no removed file. Compare the cleaned take with the original to judge those.

The default preset is `institute`. Use `--preset room_rescue` for a noisy room or `--preset narrator` for narration. The default loudness target is -16.1 LUFS. Change it with `--lufs`. See [all presets and flags](https://github.com/anomalyco/blood-sound/blob/d3fc09dfab26c4670f48fbea5712dce90874d855/skills/blood-sound/references/foley-and-voice.md#voice-repair).

Use a mono or stereo WAV, 16, 24 or 32-bit, at 16 to 192 kHz. The take must last 0.25 seconds to 15 minutes. The cleaner rejects takes below −60 LUFS measured as dual mono. The output is mono. Each processing stage can hold a full take in memory, so try a short excerpt first. For a video source, extract the dialogue first.

```sh
ffmpeg -n -i interview.mov -vn -c:a pcm_s24le interview.wav
```

## Render Foley

```sh
./experiments/blood-editor/sound foley --list --category footstep
./experiments/blood-editor/sound foley gravel step-1.wav --seed 1
./experiments/blood-editor/sound foley gravel step-2.wav --seed 2
```

The same preset, flags and seed give the same file. Change the seed for a variation. The default output is stereo at 48 kHz. See [all presets and flags](https://github.com/anomalyco/blood-sound/blob/d3fc09dfab26c4670f48fbea5712dce90874d855/skills/blood-sound/references/sfx-pack.md).

`sound` refuses an existing destination for both cleanup and Foley.
