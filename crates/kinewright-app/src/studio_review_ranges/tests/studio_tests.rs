//! Show, clicked in the Studio beside a sealed version.
use std::{collections::BTreeMap, sync::Arc};

use kinewright_core::{
    Command, DeliveryEncodeDepth, DeliveryProfile, Event, ExportCancellation, Operation,
    output_review::{CoverageProfileId, ReviewCutIdentity, ReviewSnapshotId, SealedReviewOutcome},
};
use kinewright_project::{
    bundle::{LoadedBundle, ProjectBundle},
    bundle_records::{HeadId, ObjectRef, ProjectId, RecordKind, SessionId},
    editing_session::Ja1EditingSession,
    owned_inputs::{OwnedInputEntry, OwnedInputManifest},
    review_job::{FrozenReviewKey, ReviewStatus, ReviewToken},
    studio_records::{SnapshotKey, VersionId},
};

use super::*;
use crate::{
    ja1_attachment::EditorialDetails,
    studio::{
        Mode,
        tests::{Fixtures, attach, publish},
    },
    studio_review::{OutputReview, ReviewRefresh},
};

const NAME_TRACK: TrackId = TrackId(70);

/// The inputs of `inputs` and the font every title is drawn in.
fn with_title_font(bundle: &mut ProjectBundle, inputs: &ObjectRef) -> ObjectRef {
    let font = kinewright_core::title_font_bytes();
    let object = ObjectRef {
        sha256: kinewright_media::sha256_bytes(font),
        byte_length: font.len() as u64,
        record_kind: RecordKind::OwnedFont,
    };
    let _kept = (bundle.store_mut().unwrap())
        .admit_blob(&mut &font[..], &object, &[])
        .unwrap();
    let mut entries = (bundle.store().read_input_manifest(inputs).unwrap())
        .entries
        .clone();
    entries.push(OwnedInputEntry {
        entry_id: "font:Inter".into(),
        object,
        dependencies: Vec::new(),
        selected_stream: None,
        time_base: None,
        origin: None,
        profile: None,
    });
    entries.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    let manifest = OwnedInputManifest {
        project_id: Some(bundle.project_id().clone()),
        session_id: None,
        owner_epoch: bundle.store().owner_epoch(),
        entries,
    };
    bundle.admit_inputs(&manifest).unwrap().reference.clone()
}

/// A project whose first version has a name over its picture, in one shot.
/// Returns the clip that shows the shot and the name inside it.
fn sealed_project() -> (Fixtures, Ja1EditingSession, SnapshotKey, [ClipId; 2]) {
    let root = kinewright_media::test_support::TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "review-show",
    );
    let [fixture, _] = kinewright_project::c0_fixtures::build_c2_fixture_pair(root.root()).unwrap();
    let mut loaded = LoadedBundle::read(
        &fixture.path,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap();
    let core = loaded.open_manual().unwrap();
    let inputs = (loaded.manual_checkpoint().unwrap())
        .input_manifest_ref
        .clone();
    let mut bundle = loaded.into_writer().unwrap();
    let inputs = with_title_font(&mut bundle, &inputs);
    let document = || core.export_history().unwrap().history().document.clone();
    let apply = |operation| {
        let event = core.request(Command::Do(operation)).unwrap();
        assert!(matches!(event, Event::DocumentChanged { .. }), "{event:?}");
    };
    let picture = (document().tracks.iter())
        .find(|track| track.kind == TrackKind::Video)
        .unwrap()
        .clips[0]
        .id;
    apply(Operation::AddTrack {
        track: track(NAME_TRACK.0, Vec::new()),
    });
    apply(Operation::AddTitle {
        track: NAME_TRACK,
        at: TimeCode::ZERO,
        duration: TimeCode(6),
        title: Title {
            text: "Jane Doe".into(),
            ..Title::default()
        },
    });
    let titles = document();
    let name = (titles.tracks.iter())
        .find(|track| track.id == NAME_TRACK)
        .unwrap()
        .clips[0]
        .id;
    apply(Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Lower third".into(),
        clips: vec![picture, name],
    });
    let shown = (document().tracks.iter())
        .flat_map(|track| &track.clips)
        .find(|clip| clip.content == ClipContent::Composite(CompositeId(1)))
        .unwrap()
        .id;
    bundle.save(&core, &inputs).unwrap();
    let key = publish(&mut bundle);
    let owner = Ja1EditingSession::from_bundle(bundle, &core, inputs).unwrap();
    let fixtures = Fixtures {
        root,
        owners: Vec::new(),
        contexts: Vec::new(),
    };
    (fixtures, owner, key, [shown, name])
}

fn token(snapshot: &SnapshotKey) -> ReviewToken {
    ReviewToken {
        project: snapshot.project.clone(),
        job: SessionId::fresh().unwrap(),
        generation: 1,
        snapshot: snapshot.clone(),
    }
}

/// The seal of `snapshot`, with one checked range.
fn sealed(snapshot: &SnapshotKey, document: &Document, clips: Vec<ClipId>) -> EditorialDetails {
    let record = &snapshot.input_manifest_ref;
    let stream = kinewright_media::ReviewOutputStream {
        index: 0,
        decoder: "h264".into(),
        time_base: (1, 90_000),
        start_pts: 0,
        duration_pts: 0,
    };
    let key = FrozenReviewKey {
        snapshot: snapshot.clone(),
        identity: ReviewCutIdentity {
            snapshot: ReviewSnapshotId([1; 32]),
            input_manifest_sha256: [2; 32],
            export_settings_sha256: [3; 32],
        },
        request_ref: record.clone(),
        document_ref: record.clone(),
        input_manifest_ref: record.clone(),
        expectations_ref: record.clone(),
        annotations_ref: record.clone(),
        rulebook_ref: None,
        audit_ref: None,
        settings: DeliveryProfile::SourceMaster.export_settings(
            document,
            DeliveryEncodeDepth::Eight,
            ExportCancellation::default(),
        ),
        profile: CoverageProfileId::OutputReviewV1,
        artifact_ref: record.clone(),
        media_ref: record.clone(),
        output: kinewright_media::ReviewOutputTiming {
            decoder_version: 1,
            video: stream,
            audio: None,
            video_first_pts: 0,
            video_pts_step: Some(1),
            video_frames: 1,
        },
        configuration_sha256: [4; 32],
        reviewer_attempt: SessionId::fresh().unwrap(),
    };
    // From the second frame of the cut to its fourth.
    let micros = |frame: u64| {
        let fps = document.fps;
        frame * 1_000_000 * u64::from(fps.denominator()) / u64::from(fps.numerator())
    };
    let range = ReviewedRange {
        start_micros: micros(1),
        end_micros: micros(3),
        result: ReviewRowResult::Pass,
        what: "Title “Jane Doe” in “Lower third”".into(),
        clips,
        reason: String::new(),
    };
    let receipt = ReviewReceipt {
        token: token(snapshot),
        command: SessionId::fresh().unwrap(),
        key_sha256: key.sha256().unwrap(),
        key,
        rows: BTreeMap::new(),
        outcome: SealedReviewOutcome::Delivered,
        ranges: BTreeMap::from([(RequiredReviewRow::OverlayVerification, vec![range])]),
    };
    EditorialDetails {
        project: snapshot.project.clone(),
        version: Some(snapshot.clone()),
        audit: None,
        proposal: None,
        annotations: None,
        receipt: Some(receipt),
    }
}

fn frame(
    app: &mut KinewrightApp,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Pos2)> {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 1000.0),
        )),
        events,
        ..Default::default()
    };
    texts(&ctx.run_ui(input, |ui| app.studio_layout(ui)))
}

/// Click a label once the window has settled where it is.
fn press(app: &mut KinewrightApp, ctx: &egui::Context, label: &str) {
    for _ in 0..3 {
        frame(app, ctx, Vec::new());
    }
    let drawn = frame(app, ctx, Vec::new());
    let at = (drawn.iter())
        .find(|(text, _)| text == label)
        .unwrap_or_else(|| panic!("{label} is drawn: {drawn:?}"))
        .1;
    for pressed in [true, false] {
        let button = egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(app, ctx, vec![egui::Event::PointerMoved(at), button]);
    }
}

/// The Studio with the sealed version selected and Versions open.
fn studio(clips: impl Fn([ClipId; 2]) -> Vec<ClipId>) -> (KinewrightApp, Fixtures, [ClipId; 2]) {
    let (fixtures, owner, key, layers) = sealed_project();
    let context = Arc::new(owner.frozen_context(&key).unwrap());
    let (mut app, _engine) = in1_harness(context.document.clone());
    in1_silence_media_events(&mut app);
    attach(&mut app, owner);
    app.install_studio_context(Arc::clone(&context)).unwrap();
    app.focused_mut().studio.mode = Mode::Studio;
    assert_eq!(app.studio_selected_key(), Some(key.clone()));
    let studio = &mut app.focused_mut().studio;
    studio.editorial = Some(sealed(&key, &context.document, clips(layers)));
    studio.versions_open = true;
    (app, fixtures, layers)
}

#[test]
fn show_from_a_sealed_version_ends_in_the_editor_on_the_layer() {
    let (mut app, _fixtures, [shown, name]) = studio(|layers| layers.to_vec());
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    ctx.global_style_mut(|style| style.animation_time = 0.0);
    press(&mut app, &ctx, "All checked and skipped parts");
    press(&mut app, &ctx, "Show");

    assert_eq!(app.focused().studio.mode, Mode::Editor);
    assert!(app.focused().studio.selection.is_none(), "the working edit");
    assert!(!app.focused().studio.versions_open);
    assert_eq!(app.focused().selection.main(), Some(shown));
    app.take_timeline_step(&ctx);
    assert_eq!(app.focused().open_timeline(), CompositeId(1));
    assert_eq!(app.focused().selection.main(), Some(name));
    assert_eq!(app.focused().position, TimeCode(1));
    assert!(app.show_material_strip, "the timeline is on screen");
    in1_shutdown(&mut app);
}

#[test]
fn the_note_about_a_lost_layer_goes_when_versions_is_closed() {
    let note = "The working edit no longer has that layer. It was at 0:00.0.";
    let (mut app, _fixtures, _) = studio(|[shown, _]| vec![shown, ClipId(999)]);
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    ctx.global_style_mut(|style| style.animation_time = 0.0);
    let noted = |app: &mut KinewrightApp| {
        (frame(app, &ctx, Vec::new()).iter()).any(|(text, _)| text == note)
    };
    press(&mut app, &ctx, "All checked and skipped parts");
    press(&mut app, &ctx, "Show");
    assert!(noted(&mut app));
    assert_eq!(app.focused().studio.mode, Mode::Studio, "it stays");
    app.focused_mut().studio.versions_open = false;
    assert!(!noted(&mut app));
    app.focused_mut().studio.versions_open = true;
    assert!(!noted(&mut app), "an old note does not come back");
    in1_shutdown(&mut app);
}

fn other_version(key: &SnapshotKey) -> SnapshotKey {
    SnapshotKey {
        version: VersionId::fresh().unwrap(),
        ..key.clone()
    }
}

#[test]
fn the_note_about_a_lost_layer_goes_with_its_version_and_project() {
    let key = SnapshotKey {
        project: ProjectId::fresh().unwrap(),
        version: VersionId::fresh().unwrap(),
        head: HeadId::fresh().unwrap(),
        document_hash: "0".repeat(64),
        input_manifest_ref: ObjectRef {
            sha256: "0".repeat(64),
            byte_length: 1,
            record_kind: RecordKind::InputManifest,
        },
    };
    let other = other_version(&key);
    let ctx = egui::Context::default();
    let noted = |review: &mut OutputReview, selected: Option<&SnapshotKey>| {
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            review.show(ui, None, selected, None);
        });
        (texts(&output).iter()).any(|(text, _)| text == "gone")
    };
    let status = |snapshot: &SnapshotKey| {
        ReviewRefresh(Some(ReviewStatus {
            token: token(snapshot),
            phase: ReviewPhase::Stopped,
            stop_pending: false,
        }))
    };
    let mut review = OutputReview::default();
    let project = Some(&key.project);
    review.refresh(Some(status(&key)), project, None);
    review.note_place("gone".into(), Some(&key));
    assert!(noted(&mut review, Some(&key)));
    // The same review reported again changes nothing.
    review.refresh(Some(status(&key)), project, None);
    assert!(noted(&mut review, Some(&key)));
    // Another version selected, and then the first one again.
    assert!(!noted(&mut review, Some(&other)));
    assert!(!noted(&mut review, Some(&key)));
    // Another version under review.
    review.note_place("gone".into(), Some(&key));
    review.refresh(Some(status(&other)), project, None);
    assert!(!noted(&mut review, Some(&key)));
    // Another project, with nothing selected in either.
    let mut review = OutputReview::default();
    review.refresh(None, project, None);
    review.note_place("gone".into(), None);
    assert!(noted(&mut review, None));
    review.refresh(None, Some(&ProjectId::fresh().unwrap()), None);
    assert!(!noted(&mut review, None));
}
