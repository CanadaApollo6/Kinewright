//! MO4: how often the preview's readers go back while a clip plays backwards.

use super::*;
use crate::mo4_fixtures::{BACKWARDS, SIZE, alternating_cuts, counting, running_back};

/// Play every frame of `document`, letting the readers finish what they were
/// asked for before the clock goes on. Returns how often they went back.
fn played(document: &Arc<Document>) -> u64 {
    let clock = Arc::new(SharedClock::new());
    let (mut preview, frames) = test_preview(Arc::clone(&clock));
    preview.faults.step_hold.store(true, Ordering::Release);
    let lane = Arc::clone(&preview.lane);
    clock.set_fps(document.fps);
    let playback = JobKind::Playback { from: TimeCode(0) };
    lane.post(Some(job(document, playback, stamp(2, 2))));
    let Some(Work::Playback(job, version)) = preview.next_work(false) else {
        panic!("the playback attempt");
    };
    let scale = RenderScale::Proxy {
        max_width: monitor_max_width(document.resolution),
    };
    let resolution = scale.output_resolution(document.resolution);
    let mut reference = FrameRenderer::legacy_preview_fixture(fallback_gpu().context());
    let deadline = Instant::now() + Duration::from_secs(45);
    for at in 0..document.duration.0 {
        loop {
            // A lead of one frame, however long a frame took here.
            preview.render_ewma_ms = 0.0;
            match preview.run_playback(&job, version) {
                Attempt::Published => break,
                Attempt::Pending => clock.set_frame(TimeCode(at)),
                _ => assert!(Instant::now() < deadline, "frame {at} never came"),
            }
        }
        let shown = frames.try_recv().expect("published");
        assert_eq!(shown.at, TimeCode(at));
        let expected = reference.render_live(
            document,
            TimeCode(at),
            resolution,
            scale,
            DecodeStrategy::Seek,
        );
        assert!(
            shown.texture.rgba == expected.expect("reference").rgba,
            "frame {at} differs"
        );
        wait_until(&lane, |state| {
            let have = |slot: &crate::sched::Slot<_>| {
                let times = state.readers.ring_times(&slot.key);
                let mut wanted = slot.plan.required.iter().chain(&slot.plan.lookahead);
                wanted.all(|time| times.contains(time))
            };
            !decoding(state) && state.readers.slots.iter().all(have)
        });
    }
    let (_, peak) = lane.lock().readers.live();
    assert!(
        (1..=FRAME_CACHE_BYTE_BUDGET).contains(&peak),
        "{peak} bytes"
    );
    lane.counters().stats.reader_seeks
}

#[test]
fn mo4_the_preview_seeks_once_for_a_run_of_frames_at_any_speed() {
    let _ = crate::initialize_ffmpeg();
    let (_media, asset) = counting(SIZE, 240, 240);
    for (speed, blend) in BACKWARDS {
        let document = Arc::new(running_back(&asset, speed, blend));
        let seeks = played(&document);
        let shown = document.duration.0;
        println!("MO4_PREVIEW_SEEKS -{speed}% blend={blend} frames={shown} seeks={seeks}");
        // Runs of eight frames, or of four that mix two each.
        let most = shown.unsigned_abs() / if blend { 3 } else { 6 } + 4;
        assert!(seeks <= most, "-{speed}% {blend}: {seeks} for {shown}");
    }
}

#[test]
fn mo4_the_preview_plays_alternating_reverse_sources() {
    let _ = crate::initialize_ffmpeg();
    let (_media, cuts) = alternating_cuts();
    let seeks = played(&Arc::new(cuts));
    println!("MO4_PREVIEW_ALTERNATING_SEEKS {seeks}");
}
