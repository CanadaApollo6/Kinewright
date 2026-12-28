---
name: verify-muse-turns
description: Check fast completion and retry after changes to Muse turn submission, terminal notifications or ACP pipe writes.
---

# Verify Muse turn completion

A fast Muse host can answer while the caller is waiting for a pipe write. Each accepted turn must emit one `Done` and leave the session ready. A request rejected during encoding must leave the turn budget available for retry.

Run from the Linux checkout with the build dependencies installed. Clear the fixture variable so the test launches its own local fake host.

```bash
source scripts/setup-ffmpeg.sh
unset KW_MUSE_TURN_LOG
~/.agents/skills/p3-mode/scripts/heavy -m 4 cargo test --locked -p kinewright-agent --lib -- muse::tests::muse_turn_ drivers::tests::muse_session_uses_default_send_user_turn_without_driver_changes --test-threads=2
```

Expect three tests to pass. `muse_turn_finishes_once_on_either_side_of_the_write_return` enumerates both orders of write return and terminal notification using the Rust functions that start and finish turns. It covers `turn/completed` and `turn/unqueued`, each followed by a duplicate before the next turn. `muse_turn_can_retry_after_an_encoded_request_is_refused` sends a prompt that exceeds the wire budget only after JSON encoding and retries with a one-turn limit. The driver fixture sends three turns over real pipes to a fake host.

An empty queue for an early completion means the reader may have seen an idle turn. Check that the running flag is set before the host can receive the request. A busy or exhausted retry points to the error path. For a timeout in the pipe test, run it alone with `--nocapture` and check host startup and delivery separately.

## Coverage record

Checked at `dd8f6289bf4b36f9876557b00da9f215fbe363dc` under `crates/kinewright-agent/src`. In `muse.rs`, follow `MuseSession::send_user_message` through `begin_muse_turn` and `translate_muse_notification`. In `acp.rs`, compare `begin_request_with_budget`, `write_frames`, `wait_write` and `send_done`. The worker can expose the request before the caller resumes. The check assumes one active turn and an open event channel. It excludes stale notifications from earlier turns, cancellation races and transport failure after a partial write.

If these paths change, check that the two orders still cover the delivery boundary. Add a case for any new boundary or terminal signal. Confirm that moving the running flag update past the write fails the early case, restore the code and rerun the checks before advancing the recorded commit.
