---
name: verify-muse-turns
description: Check fast Muse completion, closed pipes and retries after changes to Muse turn submission, terminal notifications or ACP writes.
---

# Verify Muse turn completion

A host can reply or close its pipe before the sender sees the write result. A successful turn ends once. A rejected write must leave the session idle without announcing a completed turn.

Run in a Linux checkout with the build dependencies installed. Clear the fixture variable so the driver test starts its own local fake host.

```bash
source scripts/setup-ffmpeg.sh
unset KW_MUSE_TURN_LOG
~/.agents/skills/p3-mode/scripts/heavy -m 4 cargo test --locked -p kinewright-agent --lib -- muse::tests::muse_turn_ drivers::tests::muse_session_uses_default_send_user_turn_without_driver_changes --test-threads=2
```

Expect four tests to pass.

- The ordering test tries `turn/completed` and `turn/unqueued` during and after the write, then repeats each before the next turn. The early reader checks that it cannot observe the running flag during the write. A missing or duplicate `Done` points to the handoff between sender and reader.
- The closed-pipe host closes stdin before it reports readiness. After `write_closed` and fault handling, the turn count and event queue must stay empty. A stray `Done` means the fault handler treated a rejected write as an active turn.
- The encoding test exceeds the wire budget with escaped text. Retry must receive the reply and `Done` before the one-turn limit refuses another request.
- The driver test sends three turns over real pipes. The outer test prints the child’s captured output on failure. For a timeout, check child startup and event delivery separately.

## Coverage record

Checked at `227461d4b16c48d655d5afdbc940354f59730422` under `crates/kinewright-agent/src`. In `muse.rs`, trace `MuseSession::send_user_message`, `MuseTurn::begin`, `MuseTurn::finish`, `translate_muse_notification` and the fault path in `spawn_muse_incoming`. In `acp.rs`, check `begin_request_with_budget`, `write_frames`, `wait_write` and `write_failed`. The writer progresses independently of the turn lock. The sender releases that lock before starting the acknowledgement worker.

The checks assume one active turn and an open event channel. They sample pipe failure and enumerate the two notification orders. They exclude stale notifications across turns, cancellation races, partial writes and acknowledgement worker startup failures.

When these paths change, check that the writer can still progress and that every terminal signal is covered. In a scratch copy, replace the body of `MuseTurn::begin` with `*self.running.lock().unwrap() = true; write()`. The early reader, retry and closed-pipe tests should fail. Restore the implementation and rerun all four checks before updating the recorded commit.
