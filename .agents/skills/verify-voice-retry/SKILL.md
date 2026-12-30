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
"$heavy" -m 4 cargo test --locked -p kinewright-agent --lib -- failed_inference_can_retry_the_same_saved_note failed_spawn_preserves_the_chosen_transcript c8_completed_asr_kept_on_unsettled choosing_text_ replaying_a_choice_keeps_the_later_explicit_retry --test-threads=1
"$heavy" -m 5 cargo test --locked -p kinewright-app --bin kinewright-app -- recording::feedback_capture::tests:: studio_voice::tests:: --test-threads=1
```

Expect two Media tests and eight Agent tests to pass. The App filter holds the direct tests of `VoiceNoteHandle::start_job` and the Studio retry after a model download. Its real-model cases return early without a model root. The host tests use generated recordings and local fixtures. If a helper cannot start, check the build and loader paths before interpreting a failure as a lost transcript.

## Coverage record

Checked at `c9875ddd65bca701d46961f24b69ff478fb25461`. Follow the handoff across these paths under `crates/`.

- In `kinewright-media/src/voice_note.rs`, compare the task in `only_delivered_successes_keep_the_job_for_publication` with `spawn_voice_transcription`. Both must share the job's cancellation token and use a single-result channel. The test enumerates 25 cases after an empty poll. For words, silence, a missing model, an error and a disconnected channel, it either abandons the result, cancels while queued, cancels after receipt, cancels after dropping the task or lets publication proceed. Only a received success without cancellation may leave `VoiceJob::is_active` true. The separate `s3_voice_job_identity` test checks that `VoiceJob::accept` rejects a stale key and a second attempt to accept the same result.
- In `kinewright-project/src/voice_store.rs`, check the guard in `prepare_job` and when `accept_asr` takes the transcript. The writer calls `start_transcription`, which prepares the job, starts the worker and records the job under one note lock. A refused start must leave the previous attempt or the chosen text as it was. If `VoiceTask::try_complete` disarms cancellation on error, dropping the task leaves the failed job active. The writer then refuses the next attempt on that note.
- Read `snapshot_with_attempt` together with `choose_voice_transcript` in `kinewright-project/src/voice_ingress.rs`. The note and its attempt flag must come from the same locked state. A committed choice clears the attempt even when the text is identical. Replaying an old receipt must preserve any later attempt.
- In `kinewright-agent/src/writer_host/voice.rs`, trace `Job::poll` and `Job::submit_pending` through `retry_voice` and `accept_voice_asr`. The tests in `voice_tests.rs` retry the same recording and playhead log, then check that the writer publishes words once despite contention at either call. They choose text while the worker is running, after delivery and while recognized words wait for storage. The reply and subsequent polls must show the chosen words without a stale error or model prompt.
- `StartTranscription` in the same file moves a superseded worker to `retiring_voice_tasks`. The worker counts toward the two slots until it exits, its result is never submitted, and nothing waits for it. `poll_voice` drops finished ones. `choosing_text_allows_an_immediate_retry_while_the_old_worker_finishes` holds a worker that already has words, chooses text, is refused once for lack of decoder memory, retries, replays the choice and asks for a third job. It then repeats this with the same words.

These checks inject events at the channel and publication boundaries. They exclude recognition quality, live model loading, arbitrary thread schedules and crash recovery.

## Check a change

In a scratch copy, introduce one fault at a time and restore the code between runs.

1. Make `VoiceTask::try_complete` clear `cancel_on_drop` on every completion. The Media test should expose an active job after an error. Leave cancellation armed even on success to expose a lost result.
2. In `Job::poll`, replace a pending result with `Inference::Failed` when `retry_voice` returns an error. The busy assertion in `hold_completed_transcript` should fail because the next call returns `Ok(true)` while the slot is locked.
3. Discard an untaken completion in `submit_pending`. The contention test should fail at `C8_COMPLETION_RETRIED`.
4. In `voice_status`, treat every note with chosen text as ready. The explicit retry should lose its model prompt. Instead, ignore the chosen text when reporting progress. A superseded attempt should now leak its progress into the choice reply.
5. In `start_transcription`, record the job before starting the worker. Both refused-start checks should report "Audio saved".
6. Leave `retiring_voice_tasks` out of the count in `require_voice_slot`. The third request should fail with the recognizer's own message instead of `storage_backpressure`.
7. Stop dropping finished tasks in `poll_voice`. The second pass should run out of slots.
8. Drop a superseded worker in `StartTranscription` instead of retiring it. The writer should then wait out the 30 second hold, so the start that should be refused goes through.
9. Submit a retiring worker's words with its own key. The tests should still pass because `VoiceJob::accept` rejects the key. Accept any key as well, and the old words should reach the note.

Undo each fault and rerun the checks. If a fault passes, compare the test channel, worker construction and ownership transfer with the changed code. Update the cases for any new outcome or cancellation point. Move the recorded commit forward only after verifying that the checks cover the current handoff.
