//! MO4: curves the line did not draw itself, clips linked to a changed one,
//! and drags the timeline changes under.

use super::super::super::super::{clip_speed_operations, speed_ramps};
use super::super::super::State;
use super::*;
use kinewright_core::{AutomationCurve, Keyframe, KeyframeInterpolation, TimeRemap};

fn remap(keys: &[(i64, i64, KeyframeInterpolation)], lasts: i64) -> TimeRemap {
    let keyframes = keys.iter().map(|(at, frame, interpolation)| Keyframe {
        at: TimeCode(*at),
        value: frame * kinewright_core::MILLI_FRAMES,
        interpolation: *interpolation,
        tangent_in: 0,
        tangent_out: 0,
    });
    TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes: keyframes.collect(),
            motion: None,
        },
        duration: TimeCode(lasts),
        sampling: FrameSampling::Nearest,
    }
}

/// The shot with clip 1 and its sound playing `remap`.
fn playing(remap: &TimeRemap) -> Document {
    let mut document = shot();
    for clip in [ClipId(1), ClipId(2)] {
        let remap = remap.clone();
        Operation::SetClipTimeRemap { clip, remap }
            .apply(&mut document)
            .unwrap();
    }
    document
}

fn eased() -> TimeRemap {
    remap(
        &[
            (0, 100, KeyframeInterpolation::EaseInOut),
            (60, 160, KeyframeInterpolation::Linear),
        ],
        60,
    )
}

impl Bench {
    fn is_dragging(&self) -> bool {
        let id = egui::Id::new(super::super::super::MEMORY_ID);
        self.ctx.data(|data| data.get_temp::<State>(id)).is_some()
    }

    /// Everything the timeline writes, or the inspector.
    fn painted(&mut self, inspector: bool) -> Vec<String> {
        let app = &mut self.app;
        // Tall enough for the whole inspector: what is out of sight is skipped.
        let height = if inspector { 4_000.0 } else { 420.0 };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1_800.0, height),
            )),
            ..Default::default()
        };
        let output = self.ctx.run_ui(input, |ui| {
            if inspector {
                app.inspector(ui);
            } else {
                app.timeline(ui);
            }
        });
        crate::theme::painted_text(&output)
    }
}

#[test]
fn an_eased_curve_is_drawn_and_labelled_as_it_plays() {
    let document = playing(&eased());
    let clip = document.clip(ClipId(1)).unwrap();
    let line = SpeedLine::of(&document, clip).unwrap();
    assert_eq!(speed_span(&document, clip).unwrap(), "5% to 150%");
    let parts = speed_ramps::parts(&line);
    assert_eq!(parts.len(), 1);
    assert!(!parts[0].level, "it is not one speed");

    let mut bench = Bench::with_speed(document);
    assert!(
        !bench.painted(false).iter().any(|text| text == "5%"),
        "so no speed is written on it"
    );
    bench.app.focused_mut().show_speed = false;
    let painted = bench.painted(false);
    assert!(
        painted.iter().any(|text| text == "5% to 150%"),
        "{painted:?}"
    );
}

#[test]
fn a_curve_that_eases_backwards_leaves_room_below_a_standstill() {
    let backwards = remap(
        &[
            (0, 159, KeyframeInterpolation::EaseInOut),
            (60, 100, KeyframeInterpolation::Linear),
        ],
        60,
    );
    let document = playing(&backwards);
    let line = SpeedLine::of(&document, document.clip(ClipId(1)).unwrap()).unwrap();
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 60.0));
    let scale = Scale::new(rect, &line);
    let (low, high) = line.speed_range();
    assert!(low < -REAL_TIME && high <= 0, "{low} to {high}");
    assert!(rect.shrink(1.0).y_range().contains(scale.y(low)));
    assert!((scale.y(0) - rect.center().y).abs() < 1.0);
    // Faster than the scale reaches stays on the clip.
    for speed in [i64::MIN, -5_000_000, 5_000_000, i64::MAX] {
        assert!(rect.y_range().contains(scale.y(speed)), "{speed}");
    }
}

#[test]
fn a_label_is_never_written_over_the_name() {
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 100.0), egui::vec2(300.0, 60.0));
    for y in [100.0, 104.0, 110.0, 118.0, 130.0, 160.0] {
        let top = speed_ramps::label_top(rect, y, 10.0);
        assert!((119.0..=150.0).contains(&top), "{y} puts it at {top}");
    }
}

/// A curve can hold its first and last frames. Those parts read 0% and take an
/// edit as the others do.
#[test]
fn a_held_end_is_pulled_into_motion() {
    let held = remap(
        &[
            (10, 100, KeyframeInterpolation::Linear),
            (40, 130, KeyframeInterpolation::Linear),
        ],
        60,
    );
    let mut bench = Bench::with_speed(playing(&held));
    let before = shown(&bench.open(), 1);
    assert!(bench.painted(false).iter().any(|text| text == "0%"));
    let (at, scale) = bench.on_line(1, 50);
    assert!((at.y - scale.y(0)).abs() < 0.5, "it stands still there");
    bench.drag(at, egui::vec2(0.0, scale.y(REAL_TIME) - at.y));
    let after = shown(&bench.open(), 1);
    assert_eq!(after[..40], before[..40]);
    assert_eq!(after[40..44], [130, 131, 132, 133]);
}

#[test]
fn starting_playback_lets_go_of_every_drag() {
    for target in ["clip", "edge", "marker", "speed"] {
        let mut bench = Bench::with_speed(shot());
        let from = match target {
            "clip" => bench.clip_rect(1).left_center() + egui::vec2(20.0, 20.0),
            "edge" => bench.clip_rect(1).right_center() - egui::vec2(2.0, 0.0),
            "marker" => {
                let start = bench.clip_rect(1).left() - bench.frames(60);
                let ruler = bench.rect("timeline_track:3").top() - 12.0;
                egui::pos2(start + bench.frames(20) + 3.0, ruler)
            }
            _ => bench.on_line(1, 30).0,
        };
        let to = from + egui::vec2(bench.frames(-10), 12.0);
        bench.press(from);
        bench.glide(from, to);
        assert!(bench.is_dragging(), "{target}");
        bench.app.play_program_from(TimeCode::ZERO);
        bench.frame(Vec::new());
        assert!(!bench.is_dragging(), "{target}");
        bench.release(to);
        bench.app.playback.pause();
        assert_eq!(bench.open(), shot(), "{target}");
        assert_eq!(bench.revision(), 0, "{target}");
    }
}

/// Another project can have a clip of the same number at the same revision.
#[test]
fn opening_another_project_or_shot_lets_go_of_a_drag() {
    for project in [true, false] {
        let mut bench = Bench::with_speed(shot());
        let (from, _) = bench.on_line(1, 30);
        let to = from + egui::vec2(0.0, 15.0);
        bench.press(from);
        bench.glide(from, to);
        assert!(bench.is_dragging());
        if project {
            let document = Arc::clone(&bench.app.focused().document);
            bench.app.new_project();
            assert_eq!(bench.app.focused_project, 1);
            assert_eq!(bench.revision(), 0);
            bench.app.focused_mut().document = document;
        } else {
            bench.app.drawn_timeline = Some((bench.app.focused().id, CompositeId(9)));
        }
        bench.frame(Vec::new());
        assert!(!bench.is_dragging());
        bench.frame(vec![bench.button(to, false)]);
        assert!(!bench.is_dragging());
        for session in &bench.app.projects {
            assert_eq!(session.revision, TimelineRevision(0));
        }
    }
}

/// The last picture of a blended clip mixes with nothing, so it needs no frame
/// more than an unblended one.
#[test]
fn a_blended_clip_slips_right_up_to_the_end_of_its_source() {
    let mut document = shot();
    document.media_pool[0].duration = TimeCode(170);
    // Halfway between two frames, so the last picture mixes in one more.
    let halfway = [
        (0, 0, KeyframeInterpolation::Linear),
        (60, 60, KeyframeInterpolation::Linear),
    ];
    let mut halfway = remap(&halfway, 60);
    halfway.sampling = FrameSampling::Blend;
    for key in &mut halfway.curve.keyframes {
        key.value += 100_500;
    }
    Operation::SetClipTimeRemap {
        clip: ClipId(1),
        remap: halfway,
    }
    .apply(&mut document)
    .unwrap();
    let range = &document.clip(ClipId(1)).unwrap().source_range;
    assert_eq!(range.end, TimeCode(161));
    let mut bench = Bench::new(document);
    bench.app.timeline_tool = TimelineTool::Slip;
    let from = bench.clip_rect(1).center();
    bench.drag(from, egui::vec2(-bench.frames(11), 0.0));
    assert_eq!(
        bench.app.status, "Clip 2 has only 10 frames of source after its out point.",
        "the sound, which plays whole frames, is the first to run out"
    );
    let from = bench.clip_rect(1).center();
    bench.drag(from, egui::vec2(-bench.frames(10), 0.0));
    let slipped = bench.open();
    assert_eq!(shown(&slipped, 1)[59], 169);
    assert_eq!(shown(&slipped, 2)[59], 169, "the sound follows");
}

/// The sound is on a track of its own that does not ripple, with a clip right
/// after it. The picture has nothing after it to make room for.
#[test]
fn every_linked_clip_gets_room_on_its_own_track() {
    let mut document = shot();
    document.tracks[1].sync_lock = false;
    document.tracks[1].clips.push(clip(4, 200..230, 125, None));
    document.validate().unwrap();
    let start = |document: &Document, id| document.clip(ClipId(id)).unwrap().timeline_start;
    let slowed = {
        let mut slowed = document.clone();
        let operations = clip_speed_operations(&slowed, ClipId(1), 50).unwrap();
        apply_batch(&mut slowed, &operations).unwrap();
        slowed
    };
    let mut bench = Bench::with_speed(document.clone());
    let (at, scale) = bench.on_line(1, 30);
    bench.drag(at, egui::vec2(0.0, scale.y(REAL_TIME / 2) - at.y));
    for after in [&slowed, &bench.open()] {
        assert_eq!(after.clip(ClipId(2)).unwrap().speed_percent, 50);
        assert_eq!(start(after, 4), TimeCode(185));
        assert_eq!(start(after, 3), TimeCode(180), "it had room enough");
    }
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.open(), document, "in one step");
}

#[test]
fn a_clip_with_a_curve_shows_no_constant_speed() {
    let mut document = shot();
    for clip in [ClipId(1), ClipId(2)] {
        Operation::SetClipSpeed {
            clip,
            speed_percent: 50,
        }
        .apply(&mut document)
        .unwrap();
        Operation::SetClipTimeRemap {
            clip,
            remap: eased(),
        }
        .apply(&mut document)
        .unwrap();
    }
    assert_eq!(document.clip(ClipId(1)).unwrap().speed_percent, 50);
    let mut bench = Bench::new(document);
    let painted = bench.painted(false);
    assert!(!painted.iter().any(|text| text == "0.50x"), "{painted:?}");
}

#[test]
fn muted_is_shown_only_for_a_clip_whose_sound_is_muted() {
    let muted = |document: Document| {
        let mut bench = Bench::new(document);
        bench.app.focused_mut().selected_clip = Some(ClipId(1));
        let painted = bench.painted(true);
        assert!(!painted.iter().any(|text| text.contains("1.00x ")));
        painted.iter().any(|text| text == "Muted")
    };
    let slow = |mut document: Document| {
        Operation::SetClipSpeed {
            clip: ClipId(1),
            speed_percent: 50,
        }
        .apply(&mut document)
        .unwrap();
        document
    };
    let mut silent = shot();
    silent.tracks[0].clips[0].picture_only = true;
    let mut silent_curve = playing(&eased());
    silent_curve.tracks[0].clips[0].picture_only = true;
    assert!(!muted(shot()));
    assert!(muted(slow(shot())));
    assert!(muted(playing(&eased())));
    assert!(!muted(slow(silent)), "it has no sound of its own");
    assert!(!muted(silent_curve));
}

#[test]
fn a_still_has_no_frames_to_blend() {
    let mut document = shot();
    assert!(speed_ramps::can_blend(
        &document,
        document.clip(ClipId(1)).unwrap()
    ));
    document.media_pool[0].kind = MediaKind::Image;
    assert!(!speed_ramps::can_blend(
        &document,
        document.clip(ClipId(1)).unwrap()
    ));
}
