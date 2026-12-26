---
name: verify-mask-history
description: Check mask drags, Undo, Redo and typed returns when changing the viewer, history replies or Studio edit queue.
---

# Verify mask edits across Undo and Redo

The viewer must never write through a pending Undo or Redo to a replacement effect with the same ID. A rejected request must let later edits through. The last value of a new gesture or typed edit wins, even when it matches the displayed value.

Run from the Linux repository root with the project dependencies installed.

```bash
source scripts/setup-ffmpeg.sh
~/.agents/skills/p3-mode/scripts/heavy -m 4 cargo test --locked -p kinewright-app --bin kinewright-app -- mask_handles_tests manual_gesture_tests manual_value_tests viewer_tool --test-threads=2
```

The Rust tests exercise the real egui controls, Core actor and Studio queue. In `crates/kinewright-app/src/preview_ui/mask_handles_tests.rs`, `a_mask_drag_cannot_write_through_undo_or_redo` enumerates all eight combinations of history direction, a new or held drag, and movement or release before the UI processes history. A Core document query orders events before the test drains them. The journal test covers both refusal directions. The Studio tests hold back acknowledgement, interrupt a gesture and return a later edit to the displayed value. The numeric tests cover five control families with and without a queued Undo.

These are finite input sequences. They do not cover arbitrary worker schedules or every chain of shortcuts. For a failure, run the named test alone with `--nocapture`, check the queued command and the resulting document, and confirm the fixture reached the intended wait or refusal. A timeout before that point needs investigation separately. Keep the failing sequence when fixing a bug. For an intentional change, update the invariant and the expected document together.

## Coverage record

Checked at `4a4fa2e0118123690789d6d707a84e93a35b76c7`. Compare later edits to the following paths before relying on the results.

- `crates/kinewright-app/src/preview_ui.rs` and `viewer_tool.rs` gate writes and invalidate replaced targets.
- `crates/kinewright-app/src/project.rs` tracks the latest reply in `send_manual_value` and `pending_core_events`. `install_ja1_view` replaces the receiver.
- `crates/kinewright-project/src/operation_actor.rs` orders events before the reply.
- `crates/kinewright-app/src/manual_edits.rs` and `app.rs` handle submissions, gesture boundaries and history. The Studio tests are in `manual_value_tests.rs`. The numeric cases are in `crates/kinewright-app/tests/unit/manual_gesture.rs`.

Removing the pending-history check let a handle submit its position to the restored mask. Applying the stale release check to every command left the matte at 100 after typing 100 and then 0. Recheck the tests against the changed code and a deliberately broken local variant before updating the recorded commit. Restore only the deliberate change.
