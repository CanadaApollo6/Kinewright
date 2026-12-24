# Local recognition

Asset transcription and voice notes default to **Cohere Transcribe 2** (2.15B
when a hardware Vulkan GPU with at least 4 GiB memory is available, or **Cohere
Transcribe 2 Nano** 456M on CPU-only machines) through an isolated native
`cohere_v2_c` library built from pinned CrispASR and ggml sources (Vulkan GPU
with automatic AVX2 CPU fallback). Additional European language hints outside
Cohere Transcribe 2's 14 languages use NVIDIA Parakeet TDT 0.6B v3 through
NVIDIA NeMo-Speech.cpp 0.3.0 on the CPU. Both native runtimes are built
separately from pinned source; `source scripts/setup-ffmpeg.sh` (Linux) or
`scripts/setup-ffmpeg.ps1` (Windows) provisions both before cargo. See
[BUILDING.md](BUILDING.md). AVX2, FMA, F16C, BMI2 and SSE4.2 are required on
x86-64. Unsupported CPUs receive a typed error before model creation.

## Models and licences

No language hint, an empty hint, English (`en`, `eng`, `english`, including
regional tags), or any of Cohere Transcribe 2's 14 supported languages (`ar`,
`de`, `el`, `en`, `es`, `fr`, `it`, `ja`, `ko`, `nl`, `pl`, `pt`, `vi`, `zh`)
uses **Cohere Transcribe 2 (2B)** when a hardware Vulkan GPU with at least
4 GiB total memory is available, otherwise **Cohere Transcribe 2 Nano (456M)**.
An empty or omitted language hint runs automatic language detection across all
14 languages; explicit language tags pass the normalized ISO 639-1 code to the
decoder prompt. Both models run in verbatim mode with punctuation and dedicated
10 ms word-boundary alignment heads.

- **Cohere Transcribe 2 (2B)** (`recognizer::COHERE_2B_MODEL`): 2,313,732,064-byte
  Q8_0 GGUF pinned to `cstr/cohere-transcribe-2.0-GGUF` revision
  `2965d8452a2b9f951439f66bc287ec469a4118af`, SHA-256
  `4f9e7fa9b5af1f4f993d6984f2218ffa38502a8578dc821f99aecefbea561820`.
- **Cohere Transcribe 2 Nano (456M)** (`recognizer::COHERE_NANO_MODEL`):
  504,498,240-byte Q8_0 GGUF pinned to `cstr/cohere-transcribe-2.0-nano-GGUF`
  revision `9a191d6b52e9f34aeb69411cb801c0ec4931f857`, SHA-256
  `190d17c4cc5eb57cea55d4b8dae41ec1c033c6f7e8a7bd1efcd526d0cc4e9037`.

Both checkpoints are licensed by Cohere and Cohere Labs under
[Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0). Runtime MIT notices
are in `LICENSES/cohere-v2/`; model attribution is in
`LICENSES/Cohere-models-NOTICE.txt`.

A supported European language hint outside Cohere Transcribe 2's 14 languages
(`bg`, `hr`, `cs`, `da`, `et`, `fi`, `hu`, `lv`, `lt`, `mt`, `ro`, `sk`, `sl`,
`sv`, `ru`, `uk`) uses **NVIDIA Parakeet TDT 0.6B v3**, offline on the CPU via
NeMo-Speech.cpp. Its [pinned model card](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3/blob/541d1f99c6b0c3cd0b11a95167540bb8edefd82b/README.md)
lists 25 languages. The primary subtag is compared without ASCII case after
splitting on `-` or `_`. Other separators and unsupported codes return
`UnsupportedLanguage` before any download or inference. Its 713,975,456-byte Q8
GGUF is pinned to NVIDIA revision `541d1f99c6b0c3cd0b11a95167540bb8edefd82b`,
SHA-256 `e3880d0aaaaf2c308ea2c35016b2b895c423eb3fda924c1b463d1c19b7f4d32e`.
The file, attribution and [CC-BY-4.0 licence](https://creativecommons.org/licenses/by/4.0/)
are described in `recognizer::PARAKEET_MODEL` and `LICENSES/NVIDIA-models-NOTICE.txt`.

**NVIDIA Nemotron Speech Streaming EN 0.6B** (`recognizer::ENGLISH_MODEL`)
remains available in `kinewright-media` for legacy/streaming NeMo tests. Its
699,872,960-byte Q8 GGUF is pinned to NVIDIA revision
`ebe59e5a817142986528bbbee5dba8db7b38ed50`, SHA-256
`d9a01898d2a611c8764e23a1c2f45e70bbd5a425dc4de93692ac951dd603812d`, licensed
under the [NVIDIA Open Model License](https://www.nvidia.com/en-us/agreements/enterprise-software/nvidia-open-model-license/).
Runtime Apache-2.0 and third-party notices are in `LICENSES/nemo-speech/`;
model notices and the AMI test-clip attribution are in `LICENSES/`.

Models, media caches, recordings, investigator settings, recovery journals and
feedback captures share one root. Linux data lives in `$XDG_DATA_HOME/kinewright`
when `XDG_DATA_HOME` is absolute,
otherwise `$HOME/.local/share/kinewright`. The root is owned by the current user
and created with mode 0700. A linked or foreign-owned root is refused. Windows
uses `%LOCALAPPDATA%/Kinewright`. Missing home configuration is a typed error;
there is no temporary-directory fallback or migration from old temporary data.

Weights are installed under the selected data directory's
`models/<model-id>/`. Installation exclusively creates an unpredictable partial file,
checks its size and SHA-256, then renames it atomically. Failed and cancelled
installs remove their partial file. A successful verification receipt records
file identity, length, modification time and native change time. An unchanged
file reuses that receipt without hashing 700 MB on every start. Changed metadata
forces a new hash; missing, short or altered weights are refused before native
loading. Replacing them needs the same approval as a first download, described
below. Windows retains a handle that excludes writes and deletion while the
weights are loaded. Linux retains the verified inode and checks its stamp and pathname before each session; the
private model cache must not be edited during inference.

### Downloads need the person's approval

Recognition never downloads weights by itself. Opening a project, importing media,
showing a panel and an agent's request all check for a verified local model first.
Cached transcripts need no model. When the weights are missing or altered, the job
stops at `TranscriptStatus::AwaitingModel` with the model's id, name and download
size. It creates no `models/` directory and makes no network request. An installed
model is used without network access.

The app offers the download where a transcript is needed: the Transcript panel,
and a Studio spoken note that reported `AwaitingModel`. Settings always has the
same offer. It names the model and its size. **Download** approves one attempt for
that model. **Not now** folds the offer to one line for the session. Progress,
**Cancel download** and a failure's reason appear in the same place. A failed or
cancelled download is never retried without another press. The approval is not
saved, because a finished download no longer needs one.

`FfmpegMediaEngine::speech_models` returns the `SpeechModels` handle behind that
offer. It downloads on its own thread, so queued recognition with an installed
model continues. While it runs, waiting transcripts report `DownloadingModel`.
When the weights at the model's path change, a waiting transcript returns to
`NotRequested`. This also covers weights another engine or process installed. After
a download finishes, the app requests the released transcripts again and retries
the open spoken note.

Agents see `status=awaiting-model` and are told to ask the person. The analysis
job reports `unavailable` with the reason. No MCP tool can approve a download.
`kinewright-eval` and the opt-in real-model tests have nobody to ask, so their
engine calls `SpeechModels::allow_unattended_downloads`. The app never does.
`recognizer::provision` remains the explicit installer for tools.

## Sessions, clocks and memory

The public `Recognizer` creates a borrowed `Session`: feed finite mono 16 kHz
samples, step, commit at the fed source-clock position, then finish and drain.
Feeds contain at most 2,560 samples (160 ms). Cohere Transcribe 2 (2B and Nano)
runs offline on bounded pause-delimited pieces up to 35 seconds (`target_us =
32.5 s`, `search_us = 2.5 s`, matching the model's 35-second window and 5-second
quiet-split search), reusing one loaded model across language hints without
reloading weights. Parakeet uses the same offline session interface with a
65-second rolling pause window (`target_us = 60 s`, `search_us = 5 s`).
Nemotron EN uses explicit lookahead 13, verbatim output, punctuation and at most
four CPU threads. All adapters share the same configured feed size and exact
source clock.

A private pause finder measures 10 ms mean-square levels and chooses the quietest
300 ms span inside the search window. The streaming adapter normalises native
stream-global times to window-relative times; offline adapters return
piece-relative times. The session adds the window epoch exactly once. A commit
never resets the source clock. Word times and audio progress are integer
microseconds. Cohere Transcribe 2 recognition is tagged `WordBoundaryAlignment`
(10 ms CTC + dilated-convolution word boundary head); NeMo recognition is tagged
`DecoderTokenEstimates`. Acoustic `SoundProfile` evidence still governs safe
dialogue cut edges regardless of neural timing source. No confidence or speaker
information is invented by the recogniser.

A process-wide serial worker serves assets and voice notes. Queued work reuses
one resident recogniser. Switching models drops the old model before loading
the next one. Same-model reuse also requires the same identity and a valid file.
When the queue is empty, it destroys its stream and model before delivering the last result, then waits without
loaded weights. A recognition job panic returns a typed failure, discards the model and
allows the next queued job to run. The transcript job worker also fails a panicking
job and continues with its queued successor. The
process retains its idle worker, transcript words, allocator capacity and native
thread-pool state; sample and model mappings are released. Cancellation and media
authority revocation are checked between steps and close the stream. A native
step already in progress completes before cancellation can be observed. For
Parakeet this can be the entire roughly 60-second piece; cancellation is checked
again before its result is published.

## Cache and voice notes

Exact microsecond recognition and its timing source are stored under
`transcripts/v8` and `voice-transcripts/v8`. Keys include source SHA-256, frame
rate, duration, language request and the full recogniser identity: model id and
file hash, runtime version, native build key, compute backend (`vulkan` or
`cpu`), threads, lookahead, feed size, punctuation/verbatim settings and pause
policy. The identity records the fixed
four-thread configuration; only the native call clamps it to machine capacity.
Changing the requested model replaces a ready result and cancels an older request.
Live request entries are retained until the worker finishes them. Only completed
statuses count toward the 4,096-entry eviction cap; unknown tokens cannot publish.
Earlier derived transcripts are
recomputed. Only the editor adapter converts words to source frames (floor start,
ceil end). Original spelling is displayed; comparisons normalise case and
punctuation through `normalize_transcript_word`.

Voice notes use the same worker and cache recipe. They remain bounded by the
existing recording limits. Silence needs no model. Missing or altered weights
return `AwaitingModel`; an approved download uses the same installer. Inference
does not download a model while handling a voice note. Native word intervals may
overlap; voice validation requires ordered starts and ends and valid bounds.

## Real-model verification

The fast tier runs scripted sessions, queue ordering, cache and provisioning
witnesses without downloading weights. Explicit real tests are ignored by
default and registered in `ci/ignored-tests.txt`. Set `KINEWRIGHT_ASR_MODEL_DIR`
to the directory containing the pinned GGUF, then run:

```sh
cargo test -p kinewright-media --lib recognizer::real::dq1_real_ami_short_keeps_um_and_known_words -- --exact --ignored --nocapture
```

The committed 12-second AMI clip must keep known words and “um”; selected starts
allow 800 ms across builds. The slow CI recognition job runs it and a 72-second repetition that crosses a
commit on Linux and Windows, with hash-checked, cached EN weights. CI keeps the
second model out of the 30-minute job. The matching Parakeet short-clip witness
uses `KINEWRIGHT_PARAKEET_MODEL_DIR` and is explicitly invoked on demand. Additional on-demand tests take
`KINEWRIGHT_ASR_AMI8` and `KINEWRIGHT_ASR_AMI30` and compare whole versus committed
recognition within one build, measure steps, and check cancellation and release.

For Parakeet, run `recognizer::real::dq1_real_parakeet_ami_short_keeps_um_and_known_words`
with `--exact --ignored --nocapture`. Its AMI8 and AMI30 measurement tests use the
same fixture variables above. For Cohere Transcribe 2, set
`KINEWRIGHT_COHERE_NANO_MODEL_DIR` or `KINEWRIGHT_COHERE_2B_MODEL_DIR` and run
`recognizer::real::cohere_real_nano_` or
`recognizer::real::cohere_real_2b_vulkan_ami_short_keeps_um_and_word_boundaries`
with `--ignored --nocapture --test-threads=1`. These tests always use explicit
model and fixture paths and temporary verification receipts.

Links above the chosen data or explicit model root are resolved through its parent;
the root itself and entries below it must be real entries, never links or reparse points.
The containing directory is trusted; Kinewright defends the root and its children.
On Linux, missing parents are created 0700 and existing parents keep their modes;
the application data root and its child directories must belong to the user and are
made 0700, including existing directories.

Recovery journals use `recovery/`, recordings use `recordings/<project>/`, and
investigator settings use `investigator.json` under that root. The app reuses the
media engine's resolved root. Missing storage stops a recording with a readable
error; unavailable investigator storage keeps settings in memory with a notice.
Cache reads, writes, inventory and clear check their original root and every
created directory component again, including after a family directory is replaced.
No data is read or migrated from the former temporary locations.

## Acoustic evidence

For media with a completed content identity, the transcript background job also
builds a Core `SoundProfile`. It streams every source-rate sample and channel
through `ProfileBuilder` for 10 ms peak and RMS hops, before downmixing. Earshot
1.2.2 receives the decoder's same 16 kHz mono chunks as recognition, in 256-sample
frames. A score greater than 0.5 marks that frame as voiced; every overlapping
profile hop is voiced. Only the detector's final frame is zero-padded, and its
interval ends at the real recording duration. An unavailable or failed detector
is `NoVoiceInformation`, never a profile claiming no voice. Job cancellation,
panics and status use the transcript worker's existing boundaries.

Profiles live under `derived-analysis/v1/sound-profiles/v2/` in the application
data root. The existing derived-analysis inventory and scoped clear include them. Their keys
include the content SHA-256 and byte length, selected audio stream, source-level
measurement version, Core hop, detector version, rate, frame size and threshold.
They contain no recogniser identity. A transcript cache hit fills a missing
profile without loading a model; switching recognition models reuses the profile.
Media without a completed content hash is not measured. The stream selector is
shared with recognition, export and the live mixer.

The implementation holds hop output, voice intervals, one decoded frame and a
256-sample detector carry, rather than the recording's PCM. Earshot's network is
built into its pinned Rust crate, with no separate model download. Its MIT licence
is included in [LICENSES/earshot-MIT.txt](../LICENSES/earshot-MIT.txt).

Opening audio at source zero preserves the codec's initial packets, including AAC
preroll. Word caches use version 5 and sound profiles version 2 so results from
the former zero-seek decoder are recomputed.

The dialogue measurement adapter reads exact cached recognizer word times, or
registered authored source-frame words, together with the source sound profile.
Missing words request the ordinary transcript job. When only the profile is
missing, the same worker measures it without loading a recognizer or replacing
authored words. Requests return queued, running with optional progress, or failed
with a reason limited to 128 characters. They never run inference inline.

All MCP endpoints share one 64 MiB least-recently-used cache. Its accounting includes
profile arrays, words, text, provenance and conservative capacity for derived
intervals. Values held by a running tool cannot be evicted. Reloading the same
cache evidence yields the same binding. The dialogue-tool switch remains off
until the final media stage is authorized.
