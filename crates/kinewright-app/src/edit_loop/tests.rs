use super::*;
use crate::app::in1_tests::{in1_drain_until_revision, in1_harness, in1_shutdown};
use kinewright_core::{
    Clip, ClipContent, ClipId, Operation, Rational, SolidColor, Track, TrackId, TrackKind,
};
use std::time::Instant;

fn cuts() -> Document {
    let solid = |id, start, r| {
        Clip::showing(
            ClipId(id),
            ClipContent::Solid(SolidColor { r, g: 0, b: 0 }),
            TimeCode::ZERO..TimeCode(12),
            TimeCode(start),
        )
    };
    Document {
        fps: Rational::new(6, 1).unwrap(),
        resolution: (160, 90),
        tracks: vec![Track {
            id: TrackId(1),
            name: None,
            sync_lock: true,
            kind: TrackKind::Video,
            clips: vec![solid(1, 0, 0), solid(2, 12, 255), solid(3, 24, 0)],
        }],
        duration: TimeCode(36),
        ..Document::default()
    }
}

fn ready(app: &mut KinewrightApp, ctx: &egui::Context) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.update_edit_loop(ctx);
        match &app.edit_loop {
            Some(EditLoop {
                state: State::Ready(..),
                ..
            }) => return,
            Some(_) => assert!(Instant::now() < deadline, "loop did not load"),
            None => panic!("loop stopped: {}", app.status),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn player(app: &mut KinewrightApp) -> &mut ComparisonPlayer {
    let State::Ready(p, _) = &mut app.edit_loop.as_mut().unwrap().state else {
        panic!()
    };
    p
}

#[test]
fn loop_auditions_the_committed_roll_and_undo_without_moving_the_edit_playhead() {
    let mut retire = crate::studio::tests::Retire::default();
    let (mut app, engine) = in1_harness(cuts());
    retire.arm(&engine);
    let ctx = egui::Context::default();
    app.seek_to(TimeCode(10));
    let original = app.focused().revision;
    app.toggle_edit_loop();
    ready(&mut app, &ctx);
    let p = player(&mut app);
    assert_eq!(p.range(), TimeCode(6)..TimeCode(18));
    p.test_output(48_000);
    assert_eq!(p.position(), TimeCode(11));
    assert!(p.picture().unwrap().rgba[0] < 40);
    app.edit_loop_key(KeyAction::StepForward);
    assert!(!player(&mut app).playing());
    assert_eq!(player(&mut app).position(), TimeCode(12));
    assert!(player(&mut app).picture().unwrap().rgba[0] > 200);
    assert_eq!(app.focused().revision, original);
    app.send_operations(vec![Operation::RollEdit {
        left_clip: ClipId(1),
        right_clip: ClipId(2),
        to: TimeCode(15),
    }]);
    in1_drain_until_revision(&mut app, 0, original);
    ready(&mut app, &ctx);
    let p = player(&mut app);
    assert!(!p.playing());
    assert_eq!(p.position(), TimeCode(15));
    assert_eq!(p.range(), TimeCode(9)..TimeCode(21));
    p.seek(TimeCode(12));
    assert!(p.picture().unwrap().rgba[0] < 40);
    app.edit_loop_key(KeyAction::PlayForward);
    let rolled = app.focused().revision;
    app.undo();
    in1_drain_until_revision(&mut app, 0, rolled);
    ready(&mut app, &ctx);
    let p = player(&mut app);
    assert!(p.playing());
    assert_eq!(p.range(), TimeCode(6)..TimeCode(18));
    p.test_output(48_001);
    assert!(p.picture().unwrap().rgba[0] > 200);
    app.toggle_edit_loop();
    assert_eq!(app.program_position(), TimeCode(10));
    assert_eq!(*app.focused().document, cuts());
    in1_shutdown(&mut app);
}

#[test]
fn switching_edits_discards_unclaimed_audio_and_seeking_cancels_the_replacement() {
    let mut retire = crate::studio::tests::Retire::default();
    let (mut app, engine) = in1_harness(cuts());
    retire.arm(&engine);
    let ctx = egui::Context::default();
    app.toggle_edit_loop();
    app.update_edit_loop(&ctx);
    let Some(EditLoop {
        state: State::Loading(load),
        ..
    }) = &app.edit_loop
    else {
        panic!()
    };
    let first = load.cancel.clone();
    app.edit_loop_key(KeyAction::NextEdit);
    assert!(first.is_cancelled());
    app.edit_loop_key(KeyAction::Pause);
    ready(&mut app, &ctx);
    let p = player(&mut app);
    assert!(!p.playing());
    assert_eq!(p.range(), TimeCode(18)..TimeCode(30));
    app.edit_loop_key(KeyAction::PreviousEdit);
    app.update_edit_loop(&ctx);
    app.seek_to(TimeCode(27));
    app.update_edit_loop(&ctx);
    assert!(app.edit_loop.is_none());
    assert_eq!(app.program_position(), TimeCode(27));
    in1_shutdown(&mut app);
}

#[test]
fn independent_handles_stop_at_the_sequence_edges_at_fractional_rates() {
    let mut retire = crate::studio::tests::Retire::default();
    let mut doc = cuts();
    doc.fps = Rational::new(30_000, 1001).unwrap();
    let (mut app, engine) = in1_harness(doc);
    retire.arm(&engine);
    app.toggle_edit_loop();
    let review = app.edit_loop.as_mut().unwrap();
    review.before = Handle::Two;
    review.after = Handle::Half;
    assert_eq!(review.range(), TimeCode(0)..TimeCode(27));
    app.edit_loop_key(KeyAction::NextEdit);
    let review = app.edit_loop.as_mut().unwrap();
    review.before = Handle::Half;
    review.after = Handle::Two;
    assert_eq!(review.range(), TimeCode(9)..TimeCode(36));
    review.seek(TimeCode(40));
    assert_eq!(review.position(), TimeCode(35));
    in1_shutdown(&mut app);
}

#[test]
fn a_changed_source_blocks_only_the_cut_that_uses_it() {
    use kinewright_core::{MediaAsset, MediaAvailabilityKind, MediaAvailabilityStatus, MediaKind};
    let mut retire = crate::studio::tests::Retire::default();
    let mut doc = cuts();
    let asset = MediaAsset {
        id: AssetId(11),
        name: "Interview".into(),
        path: "interview.mov".into(),
        remote_locator: None,
        kind: MediaKind::Video,
        resolution: Some(doc.resolution),
        fps: doc.fps,
        duration: TimeCode(12),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
        source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
    };
    doc.media_pool.push(asset.clone());
    let clip = &mut doc.tracks[0].clips[2];
    clip.content = ClipContent::Media;
    clip.asset = asset.id;
    clip.picture_only = true;
    let (mut app, engine) = in1_harness(doc);
    retire.arm(&engine);
    let project = app.focused().id;
    let request = app.media_statuses.begin_forced(project, &asset);
    let changed = MediaAvailabilityStatus {
        kind: MediaAvailabilityKind::Changed,
        observed_fingerprint: None,
        reason: None,
    };
    assert!(app.media_statuses.finish(
        project,
        asset.id,
        request,
        asset.path,
        asset.source_fingerprint,
        changed
    ));
    app.toggle_edit_loop();
    app.recheck_loop_sources();
    assert!(app.edit_loop.is_some());
    app.edit_loop_key(KeyAction::NextEdit);
    app.update_edit_loop(&egui::Context::default());
    assert!(app.edit_loop.is_none());
    assert!(app.status.contains("Relink"), "{}", app.status);
    in1_shutdown(&mut app);
}

#[test]
fn escape_leaves_a_text_field_before_closing_the_loop() {
    let mut retire = crate::studio::tests::Retire::default();
    let (mut app, engine) = in1_harness(cuts());
    retire.arm(&engine);
    app.toggle_edit_loop();
    let ctx = egui::Context::default();
    let paint = |app: &mut KinewrightApp, focus: bool| {
        let mut input = egui::RawInput::default();
        if !focus {
            for pressed in [true, false] {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
        }
        let _ = ctx.run_ui(input, |ui| {
            let field = ui.text_edit_singleline(&mut String::new());
            if focus {
                field.request_focus();
            }
            app.finish_edit_loop_frame(ui.ctx());
        });
    };
    paint(&mut app, true);
    assert!(ctx.egui_wants_keyboard_input());
    paint(&mut app, false);
    assert!(!ctx.egui_wants_keyboard_input());
    assert!(app.edit_loop.is_some());
    paint(&mut app, false);
    assert!(app.edit_loop.is_none());
    in1_shutdown(&mut app);
}
