use std::time::Instant;

use kinewright_core::{
    ClipId, Command, DeliveryEncodeDepth, DeliveryProfile, DeliveryVerificationRequest, EffectId,
    Event, Export, ExportCancellation, MatteParams, apply_batch,
    cc7_scenarios::{
        Cc7Scenario, cc7_analytic_square_centre_basis_points, cc7_canonical_operations,
    },
};
use kinewright_media::{
    FfmpegMediaEngine, SessionMedia,
    cc7_sources::cc7_tracked_source,
    test_support::{TempDirectory, single_clip_document},
};
use kinewright_project::{
    bundle::BundleWriteAdmission, operation_actor::Core, write_project_document,
};

use super::*;
use crate::{
    app::motion_plan_apply_command,
    ix1_tests::{click_text, layout_text_position},
    theme,
};

fn target(document: Arc<Document>) -> Target {
    Target {
        session: 1,
        revision: TimelineRevision(0),
        selection: Selection::one(ClipId(1)),
        marker: None,
        node: MatteTarget::new(ClipId(1), EffectId(1)),
        window: 0,
        document,
    }
}

fn click(dialog: &mut Dialog, media: &Arc<SessionMedia>, label: &str) -> Action {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut action = Action::Stay;
    let mut draw = |ui: &mut egui::Ui| {
        action = dialog.show(ui, || media.clone());
    };
    let output = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let at = layout_text_position(&output, |text| text == label);
    let _ = click_text(&ctx, at, egui::PointerButton::Primary, draw);
    action
}

fn finish(dialog: &mut Dialog) -> Action {
    let deadline = Instant::now() + Duration::from_secs(90);
    while matches!(dialog.state, State::Busy(_)) {
        assert!(Instant::now() < deadline, "tracking stalled");
        let action = dialog.poll();
        if !matches!(action, Action::Stay) {
            return action;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Action::Stay
}

fn track(document: &Arc<Document>, media: &Arc<SessionMedia>) -> Dialog {
    let mut dialog = Dialog::new(target(Arc::clone(document)), TimeCode(9)).unwrap();
    assert_eq!((dialog.range.first, dialog.range.last), (0, 32));
    assert!(matches!(
        click(&mut dialog, media, "Start tracking"),
        Action::Stay
    ));
    assert!(matches!(finish(&mut dialog), Action::Stay));
    if let State::Failed(message) = &dialog.state {
        panic!("{message}");
    }
    let State::Review(review) = &mut dialog.state else {
        panic!("no review")
    };
    assert_eq!(review.proposal.samples.first().unwrap().local, TimeCode(0));
    assert_eq!(review.proposal.samples.last().unwrap().local, TimeCode(32));
    assert!(review.proposal.samples.last().unwrap().window.center_x_bp > 7300);
    // Scrub from the last frame to the first. The picture and outline
    // must refer to the same sample after the pointer moves.
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut left = egui::Pos2::ZERO;
    let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
        left = ui.next_widget_position() + egui::vec2(5.0, ui.spacing().interact_size.y / 2.0);
        review.preview(ui, document.resolution);
    });
    assert_eq!(review.index, review.proposal.samples.len() - 1);
    let _ = click_text(&ctx, left, egui::PointerButton::Primary, |ui| {
        review.preview(ui, document.resolution);
    });
    assert_eq!(review.index, 0);
    assert_eq!(review.texture.as_ref().unwrap().0, 0);
    dialog
}

#[test]
fn review_discard_and_apply_the_moving_secondary_as_one_edit() {
    let source = cc7_tracked_source();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut document = single_clip_document(media.probe(source.path()).unwrap());
    document.tracks[0].clips[0].timeline_start = TimeCode(9);
    document.tracks[0].clips[0].source_range.end = TimeCode(33);
    document.duration = TimeCode(42);
    let bare = Arc::new(document.clone());
    let canonical = cc7_canonical_operations(Cc7Scenario::TrackedSecondary);
    apply_batch(&mut document, &canonical[..1]).unwrap();
    let original = Arc::new(document);
    let mut rejected = track(&original, &media);
    assert!(matches!(
        click(&mut rejected, &media, "Discard"),
        Action::Discard
    ));
    drop(rejected);
    assert!(original.tracks[0].clips[0].effects[0].keyframes.is_empty());

    let mut accepted = track(&original, &media);
    assert!(matches!(
        click(&mut accepted, &media, "Apply"),
        Action::Stay
    ));
    let Action::Apply(operations) = finish(&mut accepted) else {
        panic!("not accepted")
    };
    assert_eq!(operations.len(), 2);
    let core = Core::for_test((*original).clone()).unwrap();
    let command = motion_plan_apply_command(accepted.target.revision, operations);
    let Event::DocumentChanged { doc: applied, .. } = core.request(command.clone()).unwrap() else {
        panic!("the accepted proposal should commit");
    };
    assert!(matches!(
        core.request(command).unwrap(),
        Event::RevisionConflict { .. }
    ));
    let Event::DocumentChanged { doc: undone, .. } = core.request(Command::Undo).unwrap() else {
        panic!("expected an undo");
    };
    assert_eq!(undone, original);
    let Event::DocumentChanged { doc: redone, .. } = core.request(Command::Redo).unwrap() else {
        panic!("expected a redo");
    };
    assert_eq!(redone, applied);
    let directory = TempDirectory::new("tracked-secondary");
    let path = directory.path("track.kinewright");
    write_project_document(&redone, &path, None).unwrap();
    let reopened = Arc::new(
        BundleWriteAdmission::read(&path)
            .unwrap()
            .legacy_document()
            .unwrap(),
    );
    assert_eq!(reopened, applied);
    check_pixels(&media, &bare, &reopened);
    check_delivery(&media, &reopened, &directory);

    let mut replace = track(&reopened, &media);
    assert!(matches!(click(&mut replace, &media, "Apply"), Action::Stay));
    let State::Review(review) = &replace.state else {
        panic!("must confirm replacement")
    };
    let count = review.proposal.replaced_keys;
    assert!(count > 0);
    let _ = click(
        &mut replace,
        &media,
        &format!("Replace {count} centre keys"),
    );
    drop(source);
    let _ = click(&mut replace, &media, "Apply");
    assert!(matches!(finish(&mut replace), Action::Stay));
    assert!(matches!(replace.state, State::Failed(ref reason) if reason.contains("offline")));
}

fn check_pixels(media: &SessionMedia, bare: &Arc<Document>, graded: &Arc<Document>) {
    let clip = &graded.tracks[0].clips[0];
    let mut worst = (0, 0);
    for local in 0..=32 {
        let matte = MatteParams::from_effect(&clip.effects[0].evaluated_at(TimeCode(local)));
        let window = matte.windows[0];
        let (x, y) = cc7_analytic_square_centre_basis_points(local);
        worst.0 = worst.0.max((window.center_x_bp - x).abs());
        worst.1 = worst.1.max((window.center_y_bp - y).abs());
        if ![0, 8, 16, 24, 32].contains(&local) {
            continue;
        }
        let at = clip.timeline_start.checked_add(TimeCode(local)).unwrap();
        let before = media
            .monitor_proof_for_document(Arc::clone(bare), at)
            .unwrap()
            .image;
        let after = media
            .monitor_proof_for_document(Arc::clone(graded), at)
            .unwrap();
        let coverage = media
            .matte_proof_for_document(Arc::clone(graded), at, clip.id, clip.effects[0].id)
            .unwrap()
            .coverage;
        assert_eq!(before.pixels.len(), after.image.pixels.len());
        assert_eq!(before.pixels.len(), coverage.pixels.len());
        let mut changed = 0;
        let mut leaks = 0;
        for ((old, new), mask) in before
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.image.pixels.as_chunks::<4>().0)
            .zip(coverage.pixels.as_chunks::<4>().0)
        {
            assert_eq!(old[3], new[3]);
            if old != new {
                changed += 1;
                if mask[0] == 0 {
                    leaks += 1;
                }
            }
        }
        println!(
            "local={local} project={at} subject=({x},{y}) centre=({},{}) changed={changed} outside={leaks} backend={}",
            window.center_x_bp, window.center_y_bp, after.metadata.adapter
        );
        assert!(changed >= 100);
        assert_eq!(leaks, 0);
    }
    println!("33 frames, maximum centre error in basis points {worst:?}");
    assert!(worst.0 <= 375 && worst.1 <= 667);
}

fn check_delivery(media: &SessionMedia, document: &Arc<Document>, directory: &TempDirectory) {
    let settings = DeliveryProfile::SourceMaster.export_settings(
        document,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let output = directory.path("tracked.mp4");
    let (send, _recv) = crossbeam_channel::unbounded();
    media
        .export_document(Arc::clone(document), &output, settings.clone(), send)
        .unwrap();
    let request = DeliveryVerificationRequest::new(
        DeliveryEncodeDepth::Eight,
        settings.delivery_color.clone(),
    );
    let delivery = media
        .verify_delivery_output(Arc::clone(document), &output, &settings, request)
        .unwrap();
    println!(
        "decoded {} frames {:?}, PSNR (dB × 100) {:?}",
        delivery.decoded_pixel_format,
        delivery.comparison.frames,
        delivery.comparison.psnr_db_hundredths
    );
    assert!(
        delivery.comparison.within_budgets,
        "{:?}",
        delivery.exceptions
    );
    if let Some(dir) = std::env::var_os("KINEWRIGHT_WINDOW_PROOF_DIR") {
        std::fs::copy(
            output,
            std::path::Path::new(&dir).join("tracked-secondary.mp4"),
        )
        .unwrap();
    }
}

fn waiting(
    target: Target,
) -> (
    Dialog,
    Arc<TrackingProgress>,
    mpsc::SyncSender<Result<Reply, String>>,
) {
    let progress = Arc::new(TrackingProgress::default());
    let (send, receive) = mpsc::sync_channel(1);
    let range = Range {
        first: 0,
        last: 20,
        step: 5,
    };
    let dialog = Dialog {
        title: String::new(),
        target,
        duration: TimeCode(30),
        range,
        state: State::Busy(Worker {
            progress: Arc::clone(&progress),
            checking: true,
            range,
            receive,
        }),
    };
    (dialog, progress, send)
}

#[test]
fn reselecting_during_work_cancels_the_old_worker_even_if_the_selection_returns() {
    let original = target(Arc::new(Document::default()));
    let altered = |change: fn(&mut Target)| {
        let mut live = original.clone();
        change(&mut live);
        Some(live)
    };
    for live in [
        None, // closed card, read-only project or pending history
        altered(|t| t.session += 1),
        altered(|t| t.revision.0 += 1),
        altered(|t| t.document = Arc::new((*t.document).clone())),
        altered(|t| t.selection = Selection::of([ClipId(1), ClipId(2)])),
        altered(|t| t.marker = Some(MarkerId(1))),
        altered(|t| t.node.effect = EffectId(2)),
        altered(|t| t.node.clip = ClipId(2)),
        altered(|t| t.window = 1),
    ] {
        let (dialog, progress, old_worker) = waiting(original.clone());
        assert!(dialog.for_target(live.as_ref()).is_none());
        assert!(progress.is_cancelled());
        let (mut again, _, _current_worker) = waiting(original.clone());
        assert!(old_worker.send(Ok(Reply::Apply(vec![]))).is_err());
        assert!(matches!(again.poll(), Action::Stay));
    }
}

#[test]
fn cancel_and_range_changes_discard_even_a_queued_reply() {
    for cancel in [false, true] {
        let (mut dialog, progress, send) = waiting(target(Arc::new(Document::default())));
        send.send(Ok(Reply::Apply(vec![]))).unwrap();
        if cancel {
            progress.cancel();
        } else {
            dialog.range.step += 1;
        }
        assert!(matches!(dialog.poll(), Action::Stay));
        assert!(matches!(dialog.state, State::Setup));
        assert!(progress.is_cancelled());
    }
}

fn two_windows_until_twenty() -> (Document, kinewright_media::test_support::GeneratedMedia) {
    use kinewright_core::{AutomationCurve, Keyframe, KeyframeInterpolation, ParamValue};
    let source = cc7_tracked_source();
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let mut document = single_clip_document(media.probe(source.path()).unwrap());
    let operations = cc7_canonical_operations(Cc7Scenario::TrackedSecondary);
    apply_batch(&mut document, &operations[..1]).unwrap();
    let effect = &mut document.tracks[0].clips[0].effects[0];
    effect
        .parameters
        .insert("matte_window_count".into(), ParamValue::Integer(2));
    let count = AutomationCurve {
        motion: None,
        keyframes: [(0, 2), (20, 1)]
            .into_iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    };
    effect.keyframes.insert("matte_window_count".into(), count);
    document.validate().unwrap();
    (document, source)
}

fn window_one_keys_through_fifteen() -> Vec<Operation> {
    let mut keys = kinewright_core::cc7_scenarios::cc7_track_keyframe_operations();
    for op in &mut keys {
        let Operation::SetEffectKeyframes { name, curve, .. } = op else {
            unreachable!()
        };
        *name = name.replace("window0", "window1");
        curve.keyframes.retain(|key| key.at.0 <= 15);
        assert!(curve.keyframes.len() >= 2);
    }
    keys
}

#[test]
fn tracking_off_clip_uses_the_first_frame_when_the_last_window_disappears() {
    use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};
    let (mut document, _source) = two_windows_until_twenty();
    document.tracks[0].clips[0].timeline_start = TimeCode(10);
    document.duration.0 += 10;
    document.validate().unwrap();
    let end = document.duration;
    let (mut app, _engine) = in1_harness(document.clone());
    in1_silence_media_events(&mut app);
    let node = MatteTarget::new(ClipId(1), EffectId(1));
    app.focused_mut().selected_clip = Some(node.clip);
    app.matte_overlay.report_expanded(node);
    app.matte_overlay.select_window(1, 2);
    for position in [TimeCode::ZERO, end] {
        app.focused_mut().position = position;
        app.open_window_tracking(node, 1);
        let dialog = app
            .window_tracking
            .take()
            .expect("W1 is active at local zero");
        assert_eq!(dialog.target.window, 1);
        assert_eq!(dialog.range.first, 0);
    }
    let mut expected = document.clone();
    let keys = window_one_keys_through_fifteen();
    apply_batch(&mut expected, &keys).unwrap();
    assert!(
        expected.tracks[0].clips[0].effects[0]
            .keyframes
            .contains_key("matte_window1_center_x_basis_points")
    );
    let (mut dialog, _progress, reply) = waiting(app.window_target().unwrap());
    reply.send(Ok(Reply::Apply(keys))).unwrap();
    dialog.range.last = 15;
    let State::Busy(worker) = &mut dialog.state else {
        unreachable!()
    };
    worker.range = dialog.range;
    app.window_tracking = Some(dialog);
    let ctx = egui::Context::default();
    let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
        app.show_window_tracking(ui.ctx());
    });
    app.focused()
        .core
        .request(Command::Query(kinewright_core::Query::Document))
        .unwrap();
    app.poll_background(&ctx);
    app.take_timeline_step(&ctx);
    assert_eq!(*app.focused().document, expected, "{}", app.status);
    in1_shutdown(&mut app);
}

#[test]
fn tracking_discards_the_review_if_the_viewer_loses_its_window() {
    use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};
    let (document, _source) = two_windows_until_twenty();
    let (mut app, _engine) = in1_harness(document.clone());
    in1_silence_media_events(&mut app);
    let node = MatteTarget::new(ClipId(1), EffectId(1));
    app.focused_mut().selected_clip = Some(node.clip);
    app.focused_mut().position = TimeCode(0);
    app.matte_overlay.report_expanded(node);
    app.matte_overlay.select_window(1, 2);
    app.open_window_tracking(node, 1);
    let original = app.window_tracking.take().expect("track W1").target;
    assert_eq!(original.window, 1);
    app.focused_mut().position = TimeCode(15);
    assert!(original.current(&app.window_target().unwrap()));
    let (mut pending, progress, reply) = waiting(original);
    pending.range.last = 15;
    let State::Busy(worker) = &mut pending.state else {
        unreachable!()
    };
    worker.range = pending.range;
    reply
        .send(Ok(Reply::Apply(window_one_keys_through_fifteen())))
        .unwrap();
    app.window_tracking = Some(pending);
    app.focused_mut().position = TimeCode(20);
    let seen = MatteParams::from_effect(
        &document.tracks[0].clips[0].effects[0].evaluated_at(TimeCode(20)),
    );
    assert_eq!(seen.window_count, 1);
    assert_eq!(
        app.matte_overlay.selected_window(seen.window_count),
        Some(0)
    );
    let status = app.status.clone();
    let ctx = egui::Context::default();
    let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
        app.show_window_tracking(ui.ctx());
    });
    assert!(app.window_tracking.is_none());
    assert_eq!(app.status, status, "a hidden window received an edit");
    assert_eq!(app.window_target().unwrap().window, 0);
    assert!(progress.is_cancelled());
    assert_eq!(*app.focused().document, document);
    in1_shutdown(&mut app);
}

#[test]
fn tracking_never_uses_an_isolated_black_frame_from_a_removed_matte() {
    use kinewright_core::{MatteChannel, TrackId, TrackMatte};
    let source = cc7_tracked_source();
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let mut document = single_clip_document(media.probe(source.path()).unwrap());
    let mut matte = document.tracks[0].clone();
    matte.id = TrackId(2);
    matte.clips[0].id = ClipId(2);
    document.tracks.push(matte);
    let operations = cc7_canonical_operations(Cc7Scenario::TrackedSecondary);
    apply_batch(&mut document, &operations[..1]).unwrap();
    document.tracks[0].clips[0].track_matte = Some(TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    });
    document.validate().unwrap();
    let proposal = matte_tracking::plan(
        &document,
        &media,
        ClipId(1),
        EffectId(1),
        0,
        Range {
            first: 0,
            last: 32,
            step: 4,
        },
        &TrackingProgress::default(),
    );
    match proposal {
        Ok(plan) => panic!(
            "fitted masked footage to centres {:?}",
            plan.samples
                .iter()
                .map(|s| (s.window.center_x_bp, s.confidence))
                .collect::<Vec<_>>()
        ),
        Err(error) => assert!(error.to_lowercase().contains("track matte"), "{error}"),
    }
}

#[test]
fn portrait_window_defaults_fit_the_thumbnail_review_budget() {
    let source = cc7_tracked_source();
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let mut document = single_clip_document(media.probe(source.path()).unwrap());
    let operations = cc7_canonical_operations(Cc7Scenario::TrackedSecondary);
    apply_batch(&mut document, &operations[..1]).unwrap();
    document.media_pool[0].duration = TimeCode(596);
    document.duration = TimeCode(596);
    document.tracks[0].clips[0].source_range.end = document.duration;
    document.resolution = (1080, 2400);
    document.validate().unwrap();
    let dialog = Dialog::new(target(Arc::new(document)), TimeCode::ZERO).unwrap();
    assert_eq!((dialog.range.first, dialog.range.last), (0, 595));
    assert!(
        dialog.range.samples() * 256 * 568 * 4 <= 64 * 1024 * 1024,
        "default captures {} thumbnails",
        dialog.range.samples()
    );
    assert_eq!(dialog.range.step, 6);
}

impl KinewrightApp {
    pub(crate) fn assert_tracking_setup(&self, node: MatteTarget, window: u8) {
        let dialog = self
            .window_tracking
            .as_ref()
            .expect("the Inspector opened tracking");
        assert_eq!(dialog.target.node, node);
        assert_eq!(dialog.target.window, window);
        assert!(matches!(dialog.state, State::Setup));
    }
}
