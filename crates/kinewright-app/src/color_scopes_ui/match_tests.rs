use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};
use crate::graphic_copy_ui::tests::button;
use kinewright_core::{AssetId, ClipId, Command, Query, cc7_scenarios::Cc7Camera};
use kinewright_media::{
    cc7_sources::cc7_camera_source,
    probe_fixture_observed,
    test_support::{GeneratedMedia, TempDirectory, single_clip_document},
};
use std::time::{Duration, Instant};

struct Panel {
    app: KinewrightApp,
    ctx: egui::Context,
}

impl Panel {
    fn new(document: Document) -> Self {
        let (mut app, _) = in1_harness(document);
        in1_silence_media_events(&mut app);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        Self { app, ctx }
    }

    fn draw(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 1200.0),
                )),
                events,
                ..Default::default()
            },
            |ui| self.app.color_scopes_panel(ui),
        )
    }

    fn press_down(&mut self, label: &str) -> egui::Pos2 {
        let output = self.draw(vec![]);
        let at = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!("missing {label}: {:?}", crate::theme::painted_text(&output))
            });
        self.draw(vec![egui::Event::PointerMoved(at), button(at, true)]);
        at
    }

    fn press(&mut self, label: &str) {
        let at = self.press_down(label);
        self.draw(vec![button(at, false)]);
    }

    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.app.color_scopes.is_pending() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
            self.draw(vec![]);
        }
        self.app
            .focused()
            .core
            .request(Command::Query(Query::Document))
            .unwrap();
        self.app.poll_background(&self.ctx);
        self.app.take_timeline_step(&self.ctx);
    }

    fn sample(&mut self) -> u32 {
        self.press("Sample current frame");
        self.settle();
        let scopes = &self.app.color_scopes;
        let proof = scopes
            .current
            .as_ref()
            .unwrap_or_else(|| panic!("{:?}", scopes.error));
        assert!(proof.full_resolution);
        assert_eq!(proof.key.frame, self.app.focused().position);
        eprintln!(
            "frame {} {}×{} {} {} {:?}",
            proof.key.frame,
            proof.width,
            proof.height,
            proof.backend,
            proof.adapter,
            proof.evidence.statistics
        );
        proof.evidence.statistics.luma.mean
    }

    fn seek(&mut self, at: i64, clip: u64) {
        let session = self.app.focused_mut();
        session.position = TimeCode(at);
        session.selected_clip = Some(ClipId(clip));
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        in1_shutdown(&mut self.app);
    }
}

fn two_shots(camera: Cc7Camera) -> (Document, [GeneratedMedia; 2]) {
    let a = cc7_camera_source(Cc7Camera::A);
    let b = cc7_camera_source(camera);
    let mut document = single_clip_document(probe_fixture_observed(a.path(), &()).unwrap());
    let mut asset = probe_fixture_observed(b.path(), &()).unwrap();
    asset.id = AssetId(2);
    document.media_pool.push(asset);
    let mut clip = document.tracks[0].clips[0].clone();
    clip.id = ClipId(2);
    clip.asset = AssetId(2);
    clip.timeline_start = document.duration;
    document.duration.0 *= 2;
    document.tracks[0].clips.push(clip);
    document.validate().unwrap();
    (document, [a, b])
}

#[test]
fn match_to_reference_improves_render_and_round_trips_as_one_edit() {
    let (document, _files) = two_shots(Cc7Camera::B);
    let dir = TempDirectory::new("cc2-shot-match");
    let legacy = dir.path("unversioned.kinewright");
    std::fs::write(&legacy, serde_json::to_vec(&document).unwrap()).unwrap();
    let (loaded, version, _) = kinewright_project::load_document(&legacy).unwrap();
    assert_eq!(version, 1);
    assert_eq!(loaded, document);
    let mut panel = Panel::new(loaded);
    panel.seek(0, 1);
    let reference = panel.sample();
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    panel.seek(60, 2);
    let before = panel.sample();
    assert_eq!(*panel.app.focused().document, document);
    let revision = panel.app.focused().revision;
    let scopes = &panel.app.color_scopes;
    let operations = kinewright_agent::plan_measured_shot_match(
        &document,
        revision,
        panel.app.focused().analysis().as_ref(),
        (ClipId(1), &scopes.reference().unwrap().evidence),
        (ClipId(2), &scopes.current.as_ref().unwrap().evidence),
    )
    .unwrap();
    eprintln!("planned operations {operations:?}");
    let mut expected = document.clone();
    kinewright_core::apply_batch(&mut expected, &operations).unwrap();
    panel.press("Match to reference");
    panel.settle();
    let matched = panel.app.focused().document.clone();
    assert_eq!(
        panel.app.focused().revision.0,
        revision.0 + 1,
        "{} {:?}",
        panel.app.status,
        panel.app.color_scopes.error
    );
    assert_eq!(*matched, expected);
    assert_eq!(matched.tracks[0].clips[0], document.tracks[0].clips[0]);
    assert_eq!(matched.tracks[0].clips[1].effects.len(), 1);
    let after = panel.sample();
    eprintln!("luma mean (millionths) reference {reference}, before {before}, after {after}");
    assert!(reference.abs_diff(after) * 2 < reference.abs_diff(before));
    panel.press("Match to reference");
    assert!(
        !panel.app.color_scopes.is_pending(),
        "old reference is comparison-only after an edit"
    );
    assert!(panel.app.color_scopes.delta().is_some());
    panel.app.undo();
    panel.settle();
    assert_eq!(*panel.app.focused().document, document);
    panel.app.redo();
    panel.settle();
    assert_eq!(panel.app.focused().document, matched);
    let path = dir.path("match.kinewright");
    panel.app.write_project(&path).unwrap();
    let (reopened, _, _) = kinewright_project::load_document(&path).unwrap();
    assert_eq!(reopened, *matched);
}

#[test]
fn match_samples_the_new_shot_and_leaves_identical_shots_alone() {
    let (document, _files) = two_shots(Cc7Camera::A);
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    panel.sample();
    panel.press("Capture reference shot");
    panel.press("Match to reference");
    assert!(
        !panel.app.color_scopes.is_pending(),
        "the reference cannot be a target"
    );
    panel.seek(60, 2);
    let revision = panel.app.focused().revision;
    panel.press("Match to reference");
    panel.settle();
    assert_eq!(
        panel
            .app
            .color_scopes
            .delta()
            .unwrap()
            .statistics
            .luma
            .mean
            .delta,
        0
    );
    assert_eq!(panel.app.focused().revision, revision);
    assert_eq!(*panel.app.focused().document, document);
    assert_eq!(panel.app.status, "No correction proposed");
}

#[test]
fn a_completed_match_cannot_follow_a_changed_selection_or_playback() {
    let (document, files) = two_shots(Cc7Camera::B);
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    panel.sample();
    panel.press("Capture reference shot");
    panel.seek(61, 2);
    let at = panel.press_down("Match to reference");
    panel.seek(60, 2);
    panel.draw(vec![button(at, false)]);
    assert!(
        !panel.app.color_scopes.is_pending(),
        "the button changed target while held"
    );
    panel.sample();
    let revision = panel.app.focused().revision;
    for play in [false, true] {
        panel.press("Match to reference");
        assert!(panel.app.color_scopes.is_pending());
        let deadline = Instant::now() + Duration::from_secs(30);
        while panel.app.color_scopes.worker_is_running() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        if play {
            panel.app.playing = true;
        } else {
            panel.app.focused_mut().selected_clip = Some(ClipId(1));
        }
        panel.draw(vec![]);
        panel.app.playing = false;
        panel.seek(60, 2);
        panel.settle();
        assert_eq!(panel.app.focused().revision, revision);
        assert_eq!(*panel.app.focused().document, document);
    }
    panel.app.undo();
    assert!(panel.app.focused().history_pending());
    panel.press("Match to reference");
    assert!(!panel.app.color_scopes.is_pending());
    panel.settle();
    panel.sample();
    drop(files);
    panel.press("Match to reference");
    panel.settle();
    assert_eq!(panel.app.focused().revision, revision);
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn match_refuses_multiple_visible_layers_even_with_a_selected_clip() {
    let (mut document, _files) = two_shots(Cc7Camera::B);
    let mut overlay = document.tracks[0].clone();
    overlay.id = kinewright_core::TrackId(2);
    overlay.clips.remove(0);
    overlay.clips[0].id = ClipId(3);
    document.tracks.push(overlay);
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    panel.sample();
    panel.press("Capture reference shot");
    panel.seek(60, 2);
    panel.press("Match to reference");
    assert!(!panel.app.color_scopes.is_pending());
    panel.settle();
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn one_click_updates_the_existing_grade_and_refuses_an_intervening_edit() {
    use kinewright_core::{Effect, EffectId, Operation, ParamValue, TrackId};

    let (mut document, _files) = two_shots(Cc7Camera::B);
    let id = EffectId(8);
    let exposure = "exposure_milli_stops";
    document.tracks[0].clips[1].effects.push(Effect {
        id,
        name: "primary_correction".into(),
        enabled: true,
        enabled_curve: None,
        parameters: [(exposure.into(), ParamValue::Integer(-200))].into(),
        keyframes: std::collections::BTreeMap::new(),
    });
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    panel.sample();
    panel.press("Capture reference shot");
    panel.seek(60, 2);
    panel.press("Match to reference");
    assert!(panel.app.color_scopes.is_pending());
    // Core advances before the editor drains either reply.
    panel.app.send_operation(Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    });
    panel.settle();
    document.tracks[0].sync_lock = false;
    assert_eq!(*panel.app.focused().document, document);
    panel.seek(0, 1);
    panel.sample();
    panel.press("Capture reference shot");
    panel.seek(60, 2);
    panel.press("Match to reference");
    panel.settle();
    let effects = &panel.app.focused().document.tracks[0].clips[1].effects;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].id, id);
    assert!(effects[0].static_integer_parameter(exposure).unwrap() > -200);
    panel.app.undo();
    panel.settle();
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn match_never_takes_a_reference_from_another_timeline_with_the_same_low_bits() {
    use kinewright_core::{CompositeId, CompositeShot, TrackId};
    let (mut document, _files) = two_shots(Cc7Camera::B);
    let id = CompositeId(1_u64 << 32);
    let mut nested = document.tracks[0].clone();
    nested.id = TrackId(3);
    nested.clips[0].id = ClipId(3);
    nested.clips[1].id = ClipId(4);
    document.composites.push(CompositeShot {
        id,
        name: "Other timeline".to_owned(),
        tracks: vec![nested],
        markers: vec![],
        audio_mix: kinewright_core::AudioMix::default(),
        fps: document.fps,
        duration: document.duration,
        resolution: document.resolution,
        template_fields: kinewright_core::TemplateFields::default(),
    });
    document.validate().unwrap();
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    panel.sample();
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    panel.app.open_shot(id);
    panel.app.take_timeline_step(&panel.ctx);
    assert_eq!(panel.app.focused().open_timeline(), id);
    panel.seek(60, 4);
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.has_reference());
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn match_uses_whole_frame_evidence_after_the_matte_section_closes() {
    let (document, _files) = two_shots(Cc7Camera::B);
    let mut panel = Panel::new(document);
    panel.seek(0, 1);
    let target = MatteTarget::new(ClipId(1), kinewright_core::EffectId(8));
    panel.app.matte_overlay.report_expanded(target);
    panel.press("Matte-scoped");
    assert!(panel.app.color_scopes.is_matte_scoped());
    // The Inspector reports an open section on each frame until it closes.
    panel.app.matte_overlay.expire_unreported();
    panel.app.matte_overlay.expire_unreported();
    panel.draw(vec![]);
    assert_eq!(panel.app.color_scopes.matte_target(), None);
    panel.sample();
    assert!(panel.app.color_scopes.matte_scope_requested());
    assert!(!panel.app.color_scopes.is_matte_scoped());
    panel.press("Capture reference shot");
    panel.seek(60, 2);
    panel.press("Match to reference");
    panel.settle();
    assert_eq!(
        panel.app.focused().document.tracks[0].clips[1]
            .effects
            .len(),
        1
    );
}

#[test]
fn match_cannot_use_measurements_from_a_temporary_replacement() {
    for changed in [0, 1] {
        let (document, files) = two_shots(Cc7Camera::B);
        let mut panel = Panel::new(document.clone());
        let revision = panel.app.focused().revision;
        let wrong = std::fs::read(files[1 - changed].path()).unwrap();
        let original = std::fs::read(files[changed].path()).unwrap();
        assert_ne!(wrong, original);

        panel.seek(0, 1);
        if changed == 0 {
            std::fs::write(files[0].path(), &wrong).unwrap();
        }
        panel.sample();
        panel.press("Capture reference shot");
        panel.seek(60, 2);
        if changed == 1 {
            std::fs::write(files[1].path(), &wrong).unwrap();
        }
        panel.press("Match to reference");
        panel.settle();
        assert_eq!(*panel.app.focused().document, document);
        assert_eq!(panel.app.focused().revision, revision);

        assert!(
            matches!(
                panel.app.color_scopes.error,
                Some(crate::error_ui::WorkerError::Media(_))
            ),
            "replaced pixels reached the match planner: {:?}, {}",
            panel.app.color_scopes.error,
            panel.app.status
        );
        std::fs::write(files[changed].path(), original).unwrap();
        panel.press("Match to reference");
        panel.settle();
        if changed == 0 {
            assert_eq!(*panel.app.focused().document, document);
            assert_eq!(panel.app.status, "Reference changed. Capture it again.");
            panel.seek(0, 1);
            panel.sample();
            panel.press("Capture reference shot");
            panel.seek(60, 2);
            panel.press("Match to reference");
            panel.settle();
        }
        assert_eq!(
            panel.app.focused().revision.0,
            revision.0 + 1,
            "{}",
            panel.app.status
        );
        assert_eq!(
            panel.app.focused().document.tracks[0].clips[1]
                .effects
                .len(),
            1
        );
    }
}

mod hdr;
