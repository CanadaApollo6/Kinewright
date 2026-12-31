---
name: verify-audio-stop
description: Check Kinewright playback when a stop races the first audio callback. Use after changes to Worker stop, stream ownership, error reporting or device timing.
---

# Stopping audio before its first sample

A stop must retire the stream without asking an output device that is still starting to pause. Losing a device fault can leave the editor silent. A false device fault can instead stop picture updates.

## Run the bounded check

From a Linux checkout with the dependencies in `docs/BUILDING.md`, run the following. The tests use a stepped output device. The last run used Rust 1.99.0 and the locked CPAL 0.18.1.

```sh
source scripts/setup-ffmpeg.sh
~/.agents/skills/p3-mode/scripts/heavy -m 6 cargo test --locked -p kinewright-media --lib --features blood-smear -- stopping_before_the_first_sample_preserves_output_faults a_callback_racing_a_transition_still_registers_its_frame --test-threads=2
```

Expect two tests to pass. The first starts the real worker and enumerates six cases before the simulated device consumes any samples. Pause, terminal stop and a tick that has detected a device fault each run with and without an extra fault at `on_quiesce`. The retired device cannot advance. There must be one error event if either fault occurred and none otherwise. The second test advances a callback at the same boundary during pause, a playing seek and document replacement. The worker must count the last frame consumed.

For a negative control, work on a disposable copy. In `Worker::quiesce` invert `report_failure` at the final error check. The pause case must fail with zero errors instead of one. Restore the code and rerun. A passing negative control means the check no longer covers this path.

## Confirm the device path

Follow the [Blood build and recording instructions](../../../experiments/blood-editor/README.md). With a fresh release build, run `experiments/blood-editor/record --release --verify-edits` through the same heavy wrapper. It uses a private X server, software Vulkan and virtual audio. Check the saved player log for a click resuming playback at frame 55 followed by Home and Right. An immediate ALSA pause once returned errno 77 here. Check all nine saved edits and the original. A missing resume leaves this reproduction unproven even if the files match.

## Keep the check current

Reviewed at `416f6c7f`. Compare that commit with:

- `crates/kinewright-media/src/engine.rs` in `Worker::{tick, pause_through, stop_at_end, start_playback, quiesce}` and the two tests above.
- `crates/kinewright-media/src/audio.rs` in `AudioRuntime` and the output error callback, plus `audio/simulated.rs` in `SimulatedOutput::drop`.
- `experiments/blood-editor/verify_edits.py` in `edit`.

Check that dropping the output still joins its callback thread before reading samples and faults. The check assumes one stream, room in the event queue and a single boolean for all faults on that stream. An outgoing stream replaced by a playing seek does not report its old fault into the new playback. The tests do not exhaust actual device schedules, verify physical output latency or cover an overflowing event queue. Distinguish changed driver semantics from an implementation regression before adjusting expectations. Advance the reference commit only after the positive and negative controls agree with the code.
