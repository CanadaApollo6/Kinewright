---
name: verify-voice-retry
description: Check retries, cancellation and publication after changes to saved voice transcription, inference jobs or the writer's voice queue.
---

# Verify saved voice transcription

If a recognizer fails, the editor can retry the same recording. A cancelled result must stay out of the note. Successful words must survive a busy project until the owner accepts them once.

From a Linux checkout with the dependencies in `docs/BUILDING.md`, run the following commands.

```bash
source scripts/setup-ffmpeg.sh
heavy="$HOME/.agents/skills/p3-mode/scripts/heavy"
"$heavy" -m 4 cargo test --locked -p kinewright-media --lib -- only_delivered_successes_keep_the_job_for_publication s3_voice_job_identity --test-threads=1
"$heavy" -m 5 cargo build --locked -p kinewright-media-helper -p kinewright-media-supervisor -p kinewright-agent --bin kinewright --bin kinewright-media-helper --bin kinewright-media-supervisor
"$heavy" -m 4 cargo test --locked -p kinewright-agent --lib -- failed_inference_can_retry_the_same_saved_note c8_completed_asr_kept_on_unsettled choosing_text_supersedes_unpublished_words_and_model_prompts --test-threads=1
```

Expect two Media tests and three Agent tests to pass. The host tests use generated recordings and local fixtures. If a helper cannot start, check the build and loader paths before interpreting a failure as a lost transcript.

## Coverage record

Checked at `a1f878866f19c14ae66743fb13ba519d32075e12`. Follow the handoff across these paths under `crates/`.

- In `kinewright-media/src/voice_note.rs`, compare the task in `only_delivered_successes_keep_the_job_for_publication` with `spawn_voice_transcription`. Both must share the job's cancellation token and use a single-result channel. The test enumerates 25 cases after an empty poll. For words, silence, a missing model, an error and a disconnected channel, it either abandons the result, cancels while queued, cancels after receipt, cancels after dropping the task or lets publication proceed. Only a received success without cancellation may leave `VoiceJob::is_active` true. The separate `s3_voice_job_identity` test checks that `VoiceJob::accept` rejects a stale key and a second attempt to accept the same result.
- In `kinewright-project/src/voice_store.rs`, check the active-job guard in `start_job` and when `accept_asr` takes the transcript. If `VoiceTask::try_complete` disarms cancellation on error, dropping the task leaves the failed job active. The writer then refuses the next attempt on that note.
- In `kinewright-agent/src/writer_host/voice.rs`, trace `Job::poll` and `Job::submit_pending` through `retry_voice` and `accept_voice_asr`. The tests in `voice_tests.rs` check a fresh attempt with the same audio and playhead log, one publication despite contention at both calls, and a choice of manual text before a result arrives. Neither late words nor a missing-model prompt should replace that choice.

These checks cover a single worker result and one retry. They inject delivery events at channel boundaries. They exclude recognition quality, live model loading, arbitrary thread schedules and crash recovery.

## Check a change

In a scratch copy, make `VoiceTask::try_complete` clear `cancel_on_drop` on every completion. The Media test should expose an active job after an error. Restore it, then leave cancellation armed even on success. The same test should report a lost result. Restore it again. In `Job::poll`, replace a pending result with `Inference::Failed` when `retry_voice` returns an error. Restore the code and try discarding an untaken completion in `submit_pending`. The contention test should fail at `C8_COMPLETION_RETRIED`. To test a late result, reinsert the job on `Ok(false)` in `poll_voice`. The editor should now see a stale saving or model prompt.

Undo each fault and rerun the checks. If a fault passes, compare the test channel, worker construction and ownership transfer with the changed code. Update the cases for any new outcome or cancellation point. Move the recorded commit forward only after verifying that the checks cover the current handoff.
