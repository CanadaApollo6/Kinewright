#![cfg(target_os = "linux")]
#![allow(
    clippy::too_many_lines,
    reason = "end-to-end witnesses retain one complete transition and its oracles"
)]
use super::*;
use crate::app::in1_tests::{in1_harness, in1_harness_with_engine, in1_shutdown};
use kinewright_core::{Command, Event, Operation, Playback, Track, TrackId, TrackKind};
use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
use kinewright_project::{
    bundle::{LoadedBundle, ProjectBundle},
    bundle_records::BranchCheckpoint,
    editing_session::Ja1EditingSession,
    receipts::{CommandId, ReceiptLookup, ReceiptResult},
    storage_budget::StorageLimits,
    studio_records::*,
};
use std::time::{Duration, Instant};

pub(crate) fn publish(bundle: &mut ProjectBundle) -> SnapshotKey {
    let envelope = MetadataEnvelope {
        id: CommandId {
            issuer: bundle.issue_metadata_issuer().unwrap(),
            sequence: 1,
        },
        project_id: bundle.project_id().clone(),
        target_branch: bundle.manual_branch_id().clone(),
        owner_epoch: bundle.store().owner_epoch(),
        expected_head: bundle.manual_head().cloned(),
    };
    let update = MetadataUpdate {
        expected_root_generation: bundle.root().unwrap().generation,
        change: MetadataChange::PublishSnapshot(PublishSnapshot {
            version: VersionId::fresh().unwrap(),
            expected_head: bundle.manual_head().unwrap().clone(),
            checkpoint_ref: bundle
                .checkpoint_reference(bundle.manual_branch_id())
                .unwrap(),
            parent_version: None,
            run_provenance: None,
            revision_refs: vec![],
        }),
    };
    let ReceiptLookup::Committed(receipt) = bundle
        .metadata_command(&envelope, MetadataScope::Snapshot, &update)
        .unwrap()
    else {
        panic!("snapshot committed")
    };
    let ReceiptResult::Metadata {
        result: MetadataResult::Snapshot(key),
    } = receipt.result
    else {
        panic!("snapshot result")
    };
    key
}
pub(crate) struct Fixtures {
    pub(crate) root: TempDirectory,
    pub(crate) owners: Vec<Ja1EditingSession>,
    pub(crate) contexts: Vec<Arc<FrozenContext>>,
}
pub(crate) fn fixtures() -> Fixtures {
    let root = TempDirectory::new_in(&workspace_target_dir(), "c2-frozen");
    let pair = kinewright_project::c0_fixtures::build_c2_fixture_pair(root.root()).unwrap();
    let media_bytes = pair
        .iter()
        .map(|fixture| {
            let path = fixture
                .path
                .with_extension("kinewright-assets")
                .join("studio/objects")
                .join(&fixture.media.entry.object.sha256);
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(
                kinewright_media::sha256_bytes(&bytes),
                fixture.media.entry.object.sha256
            );
            bytes
        })
        .collect::<Vec<_>>();
    let mut owners = Vec::new();
    let mut contexts = Vec::new();
    for (index, fixture) in pair.into_iter().enumerate() {
        let mut loaded = LoadedBundle::read(
            &fixture.path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
        .unwrap();
        let core = loaded.open_manual().unwrap();
        let inputs = loaded
            .manual_checkpoint()
            .unwrap()
            .input_manifest_ref
            .clone();
        let mut bundle = loaded.into_writer().unwrap();
        let alias = root.path(&format!("legacy-locator-{index}.mkv"));
        std::fs::write(&alias, &media_bytes[index]).unwrap();
        let asset = core.export_history().unwrap().history().document.media_pool[0].clone();
        assert!(matches!(
            core.request(Command::Do(Operation::RelinkAsset {
                asset: asset.id,
                candidate: crate::media_workflow::build_relink_candidate(alias, &asset),
                allow_unverified_source: false
            }))
            .unwrap(),
            Event::DocumentChanged { .. }
        ));
        let clip = core
            .export_history()
            .unwrap()
            .history()
            .document
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Video)
            .unwrap()
            .clips[0]
            .id;
        let mut parameters = std::collections::BTreeMap::new();
        parameters.insert(
            "lut_asset_id".into(),
            kinewright_core::ParamValue::Integer(1),
        );
        parameters.insert(
            "mix_basis_points".into(),
            kinewright_core::ParamValue::Integer(if index == 1 { 5000 } else { 10000 }),
        );
        assert!(matches!(
            core.request(Command::Do(Operation::AddEffect {
                clip,
                effect: kinewright_core::Effect {
                    id: kinewright_core::EffectId(1),
                    name: "creative_look".into(),
                    parameters,
                    keyframes: std::collections::BTreeMap::default(),
                    enabled: true,
                    enabled_curve: None
                }
            }))
            .unwrap(),
            Event::DocumentChanged { .. }
        ));
        if index == 1 {
            assert!(matches!(
                core.request(Command::Do(Operation::SetClipSpeed {
                    clip,
                    speed_percent: 200
                }))
                .unwrap(),
                Event::DocumentChanged { .. }
            ));
        }
        bundle.save(&core, &inputs).unwrap();
        let key = publish(&mut bundle);
        let context = Arc::new(bundle.frozen_context(&key).unwrap());
        println!(
            "C2_FIXTURE {}",
            serde_json::json!({"snapshot":key,"dependencies":context.snapshot.roots,"media":context.certified_input_leases[0].identity(),"document":kinewright_media::sha256_bytes(&serde_json::to_vec(&context.document).unwrap())})
        );
        contexts.push(context);
        owners.push(Ja1EditingSession::from_bundle(bundle, &core, inputs).unwrap());
    }
    // An external writer replaces both locators only after certification.
    // Correct playback must continue to read the pinned owned descriptors.
    for (index, context) in contexts.iter().enumerate() {
        std::fs::write(
            &context.document.media_pool[0].path,
            &media_bytes[1 - index],
        )
        .unwrap();
    }
    Fixtures {
        root,
        owners,
        contexts,
    }
}
pub(crate) fn attach(app: &mut KinewrightApp, owner: Ja1EditingSession) {
    app.projects[0].recovery.stop_for_studio();
    app.projects[0].ja1 = Some(crate::ja1_attachment::Ja1Attachment::new(owner).unwrap());
    app.projects[0].install_ja1_view();
}

#[test]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn ms_t10_studio_probe_timeout_keeps_the_project_editable() {
    let test = "studio::tests::ms_t10_studio_probe_timeout_keeps_the_project_editable";
    if let Some(marker) = ms_t10_silent_helper(test) {
        let mut fixture = fixtures();
        let context = &fixture.contexts[0];
        let path = &context.document.media_pool[0].path;
        let key = &context.snapshot.descriptor.key;
        let owner = fixture.owners.remove(0);
        owner
            .store()
            .unwrap()
            .clear_media_memo_for_fixture()
            .unwrap();
        let (mut app, _) = in1_harness(context.document.clone());
        attach(&mut app, owner);
        std::fs::write(&marker, []).unwrap();
        let error = app
            .focused_mut()
            .ja1
            .as_mut()
            .unwrap()
            .apply(Action::StudioSelect(key.clone()))
            .unwrap_err();
        std::fs::remove_file(marker).unwrap();

        assert!(
            matches!(
                &error,
                kinewright_project::bundle::BundleError::MediaProbeTimedOut { path: name, .. }
                if name == path
            ),
            "{error:?}"
        );
        app.sync_studio_selection();
        let message = app
            .focused()
            .studio
            .failure
            .as_ref()
            .unwrap()
            .message
            .as_str();
        assert!(
            message.starts_with(&format!(
                "Reading media “{}” did not finish in time. Try again.",
                path.file_name().unwrap().to_string_lossy()
            )),
            "{message}"
        );
        assert!(message.contains("phase=helper Forked"), "{message}");
        assert_eq!(app.plate_label().2, message);
        assert_eq!(app.projects.len(), 1);
        assert!(!app.focused().ja1.as_ref().unwrap().read_only());
        assert!(matches!(
            app.focused()
                .core
                .request(Command::Do(Operation::AddTrack {
                    track: Track {
                        id: TrackId(99),
                        kind: TrackKind::Audio,
                        name: None,
                        sync_lock: true,
                        clips: vec![],
                    }
                }))
                .unwrap(),
            Event::DocumentChanged { .. }
        ));
        // Only a new selection asks the helper to probe the same file again.
        app.focused_mut()
            .ja1
            .as_mut()
            .unwrap()
            .apply(Action::StudioSelect(key.clone()))
            .unwrap();
        in1_shutdown(&mut app);
    }
}

#[test]
#[cfg_attr(
    all(target_os = "linux", not(feature = "slow-tests")),
    ignore = "slow tier: cargo test --features slow-tests"
)]
fn ms_t10_colour_timeout_names_the_asset() {
    let test = "studio::tests::ms_t10_colour_timeout_names_the_asset";
    if let Some(marker) = ms_t10_silent_helper(test) {
        let mut fixture = fixtures();
        let mut asset = fixture.contexts[0].document.media_pool[0].clone();
        asset.color_description.provenance = kinewright_core::ColorProvenance::UserOverride;
        let mut owner = fixture.owners.remove(0);
        std::fs::write(&marker, []).unwrap();
        let error = owner.apply_owned_media_interpretation(&asset).unwrap_err();
        std::fs::remove_file(marker).unwrap();
        assert!(
            matches!(&error, kinewright_project::bundle::BundleError::MediaProbeTimedOut { path, .. }
                if *path == asset.path),
            "{error:?}"
        );
        owner.apply_owned_media_interpretation(&asset).unwrap();
    }
}

#[test]
fn ms_t10_unavailable_version_keeps_its_status_prefix() {
    let (mut app, _) = in1_harness(Document::default());
    app.focused_mut().studio.failure = Some(String::from("version unavailable").into());
    assert_eq!(
        app.plate_label().2,
        "Damaged or unavailable · version unavailable"
    );
    in1_shutdown(&mut app);
}

fn ms_t10_silent_helper(test: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    const FIXTURE: &str = "KINEWRIGHT_MS_T10_FIXTURE";
    if let Some(directory) = std::env::var_os(FIXTURE) {
        return Some(std::path::Path::new(&directory).join("stall"));
    }
    let directory = TempDirectory::new_in(&workspace_target_dir(), "ms-t10-silent-helper");
    let binaries = std::env::var_os("KINEWRIGHT_MS2_TEST_BIN_DIR")
        .map_or_else(
            || workspace_target_dir().join("debug"),
            std::path::PathBuf::from,
        )
        .canonicalize()
        .unwrap();
    for (name, link) in [
        ("kinewright-media-helper", "normal"),
        ("kinewright-media-helper-witness", "witness"),
        ("kinewright-media-supervisor", "kinewright-media-supervisor"),
    ] {
        assert!(binaries.join(name).is_file(), "missing test binary {name}");
        symlink(binaries.join(name), directory.path(link)).unwrap();
    }
    let wrapper = directory.path("kinewright-media-helper");
    std::fs::write(
        &wrapper,
        "#!/bin/sh\ndir=${0%/*}\nif [ -e \"$dir/stall\" ]; then\n    exec \"$dir/witness\" \"$@\" silent\nfi\nexec \"$dir/normal\" \"$@\"\n",
    ).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--include-ignored", "--nocapture"])
        .env(FIXTURE, directory.root())
        .env("KINEWRIGHT_MS2_TEST_BIN_DIR", directory.root())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{stderr}"
    );
    for line in stderr
        .lines()
        .filter(|line| line.starts_with("MS_T10_PROBE_PHASES "))
    {
        eprintln!("{line}");
    }
    None
}

pub(crate) fn wait_frame(
    app: &mut KinewrightApp,
    context: &egui::Context,
    key: &SnapshotKey,
    at: TimeCode,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.poll_background(context);
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            app.finalize_preview(ui.ctx());
        });
        if app.presenter.bound().is_some_and(|cell| {
            !cell.stale
                && cell.at == at
                && cell.context.as_ref().is_some_and(|c| c.snapshot == *key)
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "C2_FRAME_DEADLINE: expected {at:?} for {:?}, latest {:?}, position {:?}, bound {:?}, failure {:?}",
            key.version,
            app.playback.stamp(),
            app.program_position(),
            app.presenter.bound().map(|cell| (
                cell.at,
                cell.stamp,
                cell.stale,
                cell.context.as_ref().map(|c| c.snapshot.version.clone())
            )),
            app.focused().studio.failure
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn center(frame: &kinewright_core::FrameTexture) -> [u8; 4] {
    let index = ((frame.height / 2 * frame.width + frame.width / 2) * 4) as usize;
    frame.rgba[index..index + 4].try_into().unwrap()
}

#[test]
fn s3_frozen_selection_survives_background_copy_and_reopen() {
    let mut retire = tests::Retire::default();
    let mut fixtures = fixtures();
    let context = Arc::clone(&fixtures.contexts[0]);
    let key = context.snapshot.descriptor.key.clone();
    let expected = serde_json::to_vec(&context.document).unwrap();
    let (mut app, engine) = in1_harness(context.document.clone());
    retire.arm(&engine);
    app.frames = engine.controls().frames();
    app.media_events = engine.controls().events();
    attach(&mut app, fixtures.owners.remove(0));
    app.install_studio_context(Arc::clone(&context)).unwrap();
    let ctx = egui::Context::default();
    wait_frame(&mut app, &ctx, &key, TimeCode::ZERO);
    assert!(matches!(
        app.focused()
            .core
            .request(Command::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(99),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![]
                }
            }))
            .unwrap(),
        Event::DocumentChanged { .. }
    ));
    app.poll_background(&ctx);
    assert_eq!(
        app.focused()
            .studio
            .selection
            .as_ref()
            .unwrap()
            .snapshot
            .descriptor
            .key,
        key,
        "C2_BACKGROUND_SELECTION"
    );
    assert_eq!(
        serde_json::to_vec(app.program_document()).unwrap(),
        expected,
        "C2_BACKGROUND_DOCUMENT"
    );
    assert_ne!(*app.focused().document, context.document);
    app.active_thread_mut().input = "draft still belongs to the original".into();
    app.focused_mut().studio.draft_snapshot = Some(key.clone());
    app.seek_to(TimeCode(4));
    wait_frame(&mut app, &ctx, &key, TimeCode(4));
    let attachment = app.focused_mut().ja1.as_mut().unwrap();
    attachment
        .apply(Action::StudioEditCopy(key.clone()))
        .unwrap();
    app.focused_mut().install_ja1_view();
    app.sync_studio_selection();
    assert!(
        app.focused().studio.selection.is_none(),
        "C2_EDIT_COPY_ACTIVATED"
    );
    assert!(app.focused().ja1_job.is_some());
    let pending = engine.controls().stamp();
    app.play_program_from(app.program_position());
    app.toggle_playback();
    assert_eq!(engine.controls().stamp(), pending, "C2_PENDING_AUDIO_OWNER");
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.focused().ja1.is_none() || app.focused().studio.manual_inputs.is_none() {
        app.poll_background(&ctx);
        assert!(Instant::now() < deadline, "C2_MANUAL_CERTIFIED_COPY");
        std::thread::sleep(Duration::from_millis(5));
    }

    let core = app.focused().core.clone();
    assert!(matches!(
        core.request(Command::Do(Operation::AddTrack {
            track: Track {
                id: TrackId(100),
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: vec![]
            }
        }))
        .unwrap(),
        Event::DocumentChanged { .. }
    ));
    core.request(Command::Undo).unwrap();
    core.request(Command::Redo).unwrap();
    let copy = fixtures.root.path("copy.kinewright");
    app.focused_mut()
        .ja1
        .as_mut()
        .unwrap()
        .apply(Action::SaveAs(copy.clone()))
        .unwrap();
    let original = app
        .focused()
        .ja1
        .as_ref()
        .unwrap()
        .studio_context(&key)
        .unwrap();
    assert_eq!(
        serde_json::to_vec(&original.document).unwrap(),
        expected,
        "C2_SUCCESSOR_ISOLATION"
    );
    assert_eq!(
        original.snapshot.descriptor, context.snapshot.descriptor,
        "C2_ORIGINAL_REFS"
    );
    drop(original);
    app.return_to_original_version();
    wait_frame(&mut app, &ctx, &key, TimeCode(4));
    assert_eq!(
        app.active_thread().input,
        "draft still belongs to the original"
    );
    in1_shutdown(&mut app);
    drop(app);
    drop(engine);
    retire.wait();
    let reopened = LoadedBundle::read(
        &copy,
        &kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        ),
    )
    .unwrap()
    .into_writer()
    .unwrap();
    let original = reopened.frozen_context(&key).unwrap();
    assert_eq!(
        serde_json::to_vec(&original.document).unwrap(),
        expected,
        "C2_REOPEN_ORIGINAL"
    );
    let checkpoint = reopened
        .store()
        .read_record::<BranchCheckpoint>(&original.snapshot.descriptor.checkpoint_ref)
        .unwrap();
    assert_ne!(
        reopened.manual_branch_id(),
        &checkpoint.branch_id,
        "C2_COPY_BRANCH_DISTINCT"
    );
    let prior = reopened.checkpoint(&checkpoint.branch_id).unwrap();
    let prior_document = reopened
        .store()
        .read_record::<Document>(&prior.document_ref)
        .unwrap();
    assert!(
        prior_document.tracks.iter().any(|t| t.id == TrackId(99)),
        "C2_PRIOR_WORK_RETAINED"
    );
    assert!(
        !prior_document.tracks.iter().any(|t| t.id == TrackId(100)),
        "C2_COPY_ISOLATED_FROM_PRIOR_WORK"
    );
    let copy_checkpoint = reopened.checkpoint(reopened.manual_branch_id()).unwrap();
    let copy_document = reopened
        .store()
        .read_record::<Document>(&copy_checkpoint.document_ref)
        .unwrap();
    assert!(
        copy_document.tracks.iter().any(|t| t.id == TrackId(100)),
        "C2_COPY_EDIT_REOPENED"
    );
    assert_eq!(
        original.certified_input_leases[0]
            .identity()
            .entry
            .dependencies,
        context.certified_input_leases[0]
            .identity()
            .entry
            .dependencies
    );
}

#[test]
fn s3_bound_ab_identity() {
    use crate::presenter::paint_support::{Painted, Pass, SIDE};
    let mut retire = tests::Retire::default();
    let fixtures = fixtures();
    let a = Arc::clone(&fixtures.contexts[0]);
    let b = Arc::clone(&fixtures.contexts[1]);
    let (mut app, engine) = in1_harness(a.document.clone());
    retire.arm(&engine);
    app.frames = engine.controls().frames();
    app.media_events = engine.controls().events();
    let ctx = egui::Context::default();
    // Queue a real refusal, then switch before the UI drains it. The old
    // document's error must not suspend the newly certified A monitor.
    let previous = Arc::clone(&app.focused().document);
    engine
        .unadmitted_media(Arc::clone(&previous))
        .set_document(previous);
    app.install_studio_context(Arc::clone(&a)).unwrap();
    wait_frame(&mut app, &ctx, &a.snapshot.descriptor.key, TimeCode::ZERO);
    let first = app.presenter.bound().unwrap();
    let audio_a = first
        .context
        .as_ref()
        .unwrap()
        .inputs
        .test_audio_samples()
        .unwrap();
    assert!(
        (audio_frequency(&audio_a) - 440.0).abs() < 30.0,
        "C2_AUDIO_A_LANDMARK"
    );
    let a_pixels = center(app.focused().studio.cpu_frame.as_ref().unwrap());
    assert!(
        u16::from(a_pixels[0]) > u16::from(a_pixels[2]) + 80,
        "C2_RED_DECODED_LANDMARK {a_pixels:?}"
    );
    app.capture_studio_still(0, &ctx);
    // A new owner namespace is not ready yet. Even a genuine completion from
    // the old PF1 scene must stay under the prior stale display cell.
    app.presenter.suspend();
    engine.controls().request_frame(TimeCode::ZERO);
    let deadline = Instant::now() + Duration::from_secs(10);
    let completion = loop {
        if let Ok(frame) = app.frames.try_recv() {
            break frame;
        }
        assert!(Instant::now() < deadline, "C2_PENDING_REAL_COMPLETION");
        std::thread::sleep(Duration::from_millis(5));
    };
    app.presenter.collect(completion);
    app.finalize_preview(&ctx);
    assert_eq!(
        app.presenter.bound().unwrap().frame_id,
        first.frame_id,
        "C2_PENDING_NAMESPACE_FENCE"
    );
    assert!(app.presenter.bound().unwrap().stale);
    app.install_studio_context(Arc::clone(&b)).unwrap();
    app.finalize_preview(&ctx);
    let stale = app.presenter.bound().unwrap();
    assert!(stale.stale);
    assert_eq!(
        stale.context.as_ref().unwrap().snapshot,
        a.snapshot.descriptor.key,
        "C2_STALE_IDENTITY"
    );
    app.seek_to(TimeCode(4));
    wait_frame(&mut app, &ctx, &b.snapshot.descriptor.key, TimeCode(4));
    let audio_b = app
        .presenter
        .bound()
        .unwrap()
        .context
        .unwrap()
        .inputs
        .test_audio_samples()
        .unwrap();
    assert!(
        (audio_frequency(&audio_b) - 880.0).abs() < 30.0,
        "C2_AUDIO_B_LANDMARK"
    );
    let b_pixels = center(app.focused().studio.cpu_frame.as_ref().unwrap());
    assert!(
        b_pixels[0] > 130
            && b_pixels[0] < 230
            && b_pixels[1] > 230
            && b_pixels[2] > 130
            && b_pixels[2] < 230,
        "C2_TIMED_LUT_LANDMARK {b_pixels:?}"
    );
    app.capture_studio_still(1, &ctx);
    assert_eq!(
        app.focused().studio.stills[0].as_ref().unwrap().cell,
        first,
        "C2_STILL_IDENTITY"
    );
    assert_ne!(
        app.focused().studio.stills[0]
            .as_ref()
            .unwrap()
            .image
            .image()
            .0,
        app.focused().studio.stills[1]
            .as_ref()
            .unwrap()
            .image
            .image()
            .0
    );
    let mut paint = Painted::new();
    let whole = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(SIDE, SIDE));
    paint.pass(
        &app.presenter,
        &|| app.paint_clock(),
        whole,
        whole,
        Pass::Rendered,
    );
    let painted = app.presenter.paint_mark_for_test().unwrap();
    assert_eq!(
        painted.cell.context.as_ref().unwrap().snapshot,
        b.snapshot.descriptor.key,
        "C2_PAINTED_IDENTITY"
    );
    assert_eq!(painted.cell.at, TimeCode(4));
    let applied = engine.test_applied_scene().unwrap();
    assert_eq!(
        applied["document_sha256"], b.snapshot.descriptor.key.document_hash,
        "C2_APPLIED_DOCUMENT"
    );
    let identity = b.certified_input_leases[0]
        .certified_source()
        .unwrap()
        .identity();
    assert_eq!(
        applied["certified_sources"],
        serde_json::json!([{
            "asset": 1, "source_length": identity.source_length,
            "source_sha256": identity.source_sha256, "table_sha256": identity.table_sha256,
        }]),
        "C2_APPLIED_SOURCE_AND_TABLE"
    );
    println!(
        "C2_BOUND {}",
        serde_json::json!({"requested":b.snapshot.descriptor.key,"applied":applied,"bound":app.presenter.bound().unwrap().context.as_ref().unwrap().snapshot,"painted":painted.cell.context.as_ref().unwrap().snapshot,"frame":painted.cell.at,"A_rgba":a_pixels,"B_rgba":b_pixels,"A_audio_hz":audio_frequency(&audio_a),"B_audio_hz":audio_frequency(&audio_b)})
    );
    in1_shutdown(&mut app);
}

fn audio_frequency(samples: &[f32]) -> f64 {
    let mono = samples.iter().step_by(2).copied().collect::<Vec<_>>();
    let rising = mono
        .windows(2)
        .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
        .count();
    f64::from(u32::try_from(rising).unwrap()) * 48_000.0
        / f64::from(u32::try_from(mono.len()).unwrap())
}

#[test]
fn the_timestamp_keeps_the_note_field_and_clock_still() {
    let fps = kinewright_core::Rational::new(30, 1).unwrap();
    for themed in [true, false] {
        let ctx = egui::Context::default();
        if themed {
            theme::install(&ctx);
        }
        let mut reference = None;
        for (second, label) in [
            (0, "00:00"),
            (671, "11:11"),
            (1356, "22:36"),
            (2097, "34:57"),
            (2939, "48:59"),
        ] {
            let mut note = 0.0;
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.horizontal(|ui| {
                    time_chip(ui, TimeCode(second * 30), fps, Some('B'));
                    note = ui.cursor().left();
                });
                timecode_block(ui, label, "00", "of 59:59");
            });
            let width = |text: &str| {
                output
                    .shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::epaint::Shape::Text(t) if t.galley.text() == text => {
                            Some(t.galley.size().x)
                        }
                        _ => None,
                    })
                    .expect("visible timestamp")
            };
            let layout = [
                note,
                width(&format!("@ {label} on B")),
                width(&format!("{label}:00")),
            ]
            .map(f32::to_bits);
            assert_eq!(layout, *reference.get_or_insert(layout), "{label}");
        }
    }
}

#[test]
fn s3_layout_roundtrip() {
    let mut retire = tests::Retire::default();
    let fixtures = fixtures();
    let selected = Arc::clone(&fixtures.contexts[0]);
    let (mut app, engine) = in1_harness(selected.document.clone());
    retire.arm(&engine);
    app.frames = engine.controls().frames();
    app.media_events = engine.controls().events();
    app.install_studio_context(Arc::clone(&selected)).unwrap();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    app.seek_to(TimeCode(4));
    wait_frame(
        &mut app,
        &ctx,
        &selected.snapshot.descriptor.key,
        TimeCode(4),
    );
    app.active_thread_mut().input = "unfinished note on old snapshot".into();
    app.focused_mut().studio.draft_snapshot = Some(selected.snapshot.descriptor.key.clone());
    for (width, mode) in [
        (1232.0, Mode::Studio),
        (1600.0, Mode::Studio),
        (600.0, Mode::Studio),
        (1232.0, Mode::Editor),
        (600.0, Mode::Editor),
        (1232.0, Mode::Studio),
    ] {
        app.focused_mut().studio.mode = mode;
        let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 1000.0));
        let layout = Layout::new(view, mode == Mode::Editor);
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(view),
                ..Default::default()
            },
            |ui| app.studio_layout(ui),
        );
        assert!(layout.picture.bottom() <= layout.plate.top());
        assert!(layout.plate.bottom() <= layout.composer.top());
        if !layout.narrow {
            assert!(layout.picture.right() < layout.rail.left());
            assert!(layout.timeline.top() > layout.composer.bottom());
        }
        assert_eq!(app.program_position(), TimeCode(4));
        assert_eq!(app.active_thread().input, "unfinished note on old snapshot");
        assert_eq!(
            app.focused()
                .studio
                .selection
                .as_ref()
                .unwrap()
                .snapshot
                .descriptor
                .key,
            selected.snapshot.descriptor.key
        );
        assert_eq!(
            app.focused().studio.draft_snapshot,
            Some(selected.snapshot.descriptor.key.clone())
        );
    }
    in1_shutdown(&mut app);
}

#[test]
fn s3_still_import_and_manual_placement() {
    use kinewright_media::test_support::GeneratedMedia;
    let root = TempDirectory::new_in(&workspace_target_dir(), "c2-still-placement");
    for codec in ["png", "mjpeg"] {
        let mut retire = tests::Retire::default();
        let suffix = if codec == "png" { "png" } else { "jpg" };
        let media = GeneratedMedia::ffmpeg(
            "c2-still",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=32x24",
                "-frames:v",
                "1",
                "-c:v",
                codec,
            ],
            suffix,
        );
        let (mut app, engine) = in1_harness(Document {
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            }],
            ..Document::default()
        });
        retire.arm(&engine);
        app.frames = engine.controls().frames();
        app.media_events = engine.controls().events();
        let mut owner =
            Ja1EditingSession::new(root.root(), &app.focused().core, StorageLimits::default())
                .unwrap();
        let path = root.path(&format!("{codec}.kinewright"));
        owner.first_save(&path, StorageLimits::default()).unwrap();
        let probed = app.focused().analysis().probe(media.path()).unwrap();
        let Operation::SetAssetColorDescription {
            mut color_description,
            ..
        } = kinewright_core::assume_rec709_operation(probed.id, &probed.color_description)
        else {
            unreachable!()
        };
        color_description.provenance = kinewright_core::ColorProvenance::UserOverride;
        let (asset, _) = owner
            .import_owned_media_with_color(media.path(), Some(color_description))
            .unwrap();
        let attachment = crate::ja1_attachment::Ja1Attachment::new(owner).unwrap();
        assert_eq!(
            asset.kind,
            kinewright_core::MediaKind::Image,
            "C2_STILL_ADMITTED"
        );
        app.focused_mut().ja1 = Some(attachment);
        app.focused_mut().install_ja1_view();
        app.add_asset_to_timeline(asset.id);
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.focused().document.tracks[0].clips.is_empty() {
            app.poll_background(&ctx);
            assert!(Instant::now() < deadline, "still placement");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            app.focused().document.duration.0 > 1,
            "C2_STILL_MANUAL_DURATION"
        );
        while app.focused().ja1.is_none()
            || app.focused().studio.manual_inputs.is_none()
            || app.focused().studio.cpu_frame.is_none()
        {
            app.poll_background(&ctx);
            app.finalize_preview(&ctx);
            assert!(
                app.focused().studio.failure.is_none(),
                "C2_STILL_PLAYBACK_FAILURE {:?}",
                app.focused().studio.failure
            );
            assert!(Instant::now() < deadline, "C2_STILL_PLAYBACK_PREPARE");
            std::thread::sleep(Duration::from_millis(5));
        }
        let pixel = center(app.focused().studio.cpu_frame.as_ref().unwrap());
        assert!(
            pixel[0] > 180 && u16::from(pixel[0]) > u16::from(pixel[2]) + 80,
            "C2_STILL_PF1_PIXELS {pixel:?}"
        );

        app.focused_mut()
            .ja1
            .as_mut()
            .unwrap()
            .apply(Action::Save)
            .unwrap();
        let loaded = LoadedBundle::read(
            &path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
        .unwrap();
        assert_eq!(
            loaded.admission().inspection_document().unwrap().media_pool[0].kind,
            kinewright_core::MediaKind::Image
        );
        in1_shutdown(&mut app);
        drop(app);
        drop(engine);
    }
}

#[test]
fn s3_bound_ab_gpu_identity() {
    let mut retire = tests::Retire::default();
    let fixtures = fixtures();
    let a = Arc::clone(&fixtures.contexts[0]);
    let b = Arc::clone(&fixtures.contexts[1]);
    let (mut app, engine, _gpu, ctx, _root) = crate::app::s3a_tests::display_app();
    retire.arm(&engine.engine());
    // Installing a Studio context revokes the session's legacy grant, so the
    // transport goes through the engine's controls.
    let transport = engine.engine().controls();
    app.install_studio_context(Arc::clone(&a)).unwrap();
    wait_frame(&mut app, &ctx, &a.snapshot.descriptor.key, TimeCode::ZERO);
    assert!(app.presenter.using_gpu());
    crate::app::s3a_tests::r71::rendered(&mut app, &ctx);
    app.capture_studio_still(0, &ctx);
    transport.play(TimeCode::ZERO);
    let deadline = Instant::now() + Duration::from_secs(10);
    while engine.test_audio_owner_counts()[2] == 0 {
        app.poll_background(&ctx);
        assert!(Instant::now() < deadline, "C2_AUDIO_A_STARTED");
        std::thread::sleep(Duration::from_millis(5));
    }
    app.install_studio_context(Arc::clone(&b)).unwrap();
    app.seek_to(TimeCode(4));
    wait_frame(&mut app, &ctx, &b.snapshot.descriptor.key, TimeCode(4));
    let pixels = crate::app::s3a_tests::r71::rendered(&mut app, &ctx);
    let offset = (32 * 64 + 32) * 4;
    let pixel = &pixels[offset..offset + 4];
    assert!(
        pixel[0] > 130 && pixel[0] < 230 && pixel[1] > 230 && pixel[2] > 130 && pixel[2] < 230,
        "C2_GPU_TIMED_LUT_LANDMARK {pixel:?}"
    );
    app.capture_studio_still(1, &ctx);
    let a_still = app.focused().studio.stills[0].as_ref().unwrap();
    let b_still = app.focused().studio.stills[1].as_ref().unwrap();
    assert_eq!(
        a_still.cell.context.as_ref().unwrap().snapshot,
        a.snapshot.descriptor.key,
        "C2_GPU_A_BOUND"
    );
    assert_eq!(
        b_still.cell.context.as_ref().unwrap().snapshot,
        b.snapshot.descriptor.key,
        "C2_GPU_B_BOUND"
    );
    let (a_image, b_image) = (a_still.image.image().0, b_still.image.image().0);
    let kept_a = crate::app::s3a_tests::r71::rendered_still(&mut app, &ctx, a_image);
    let kept_b = crate::app::s3a_tests::r71::rendered_still(&mut app, &ctx, b_image);
    let (a_pixel, b_pixel) = (&kept_a[offset..offset + 4], &kept_b[offset..offset + 4]);
    let format = app.native_display.as_ref().unwrap().renderer.target_format;
    let red = match format {
        eframe::wgpu::TextureFormat::Rgba8Unorm | eframe::wgpu::TextureFormat::Rgba8UnormSrgb => 0,
        eframe::wgpu::TextureFormat::Bgra8Unorm | eframe::wgpu::TextureFormat::Bgra8UnormSrgb => 2,
        other => panic!("unexpected native readback format {other:?}"),
    };
    assert!(
        a_pixel[red] > 230 && a_pixel[2 - red] < 30,
        "C2_GPU_ORIGINAL_STILL_PIXELS {a_pixel:?}"
    );
    assert!(
        b_pixel[0] > 130 && b_pixel[0] < 230 && b_pixel[1] > 230 && b_pixel[2] > 130,
        "C2_GPU_SUCCESSOR_STILL_PIXELS {b_pixel:?}"
    );
    println!("C2_GPU_STILLS format={format:?} A={a_pixel:?} B={b_pixel:?}");
    let painted = app.presenter.paint_mark_for_test().unwrap();
    assert_eq!(
        painted.cell.context.unwrap().snapshot,
        b.snapshot.descriptor.key,
        "C2_GPU_PAINTED"
    );
    transport.play(TimeCode::ZERO);
    let deadline = Instant::now() + Duration::from_secs(10);
    while engine.test_audio_owner_counts()[2] < 2 {
        app.poll_background(&ctx);
        assert!(Instant::now() < deadline, "C2_AUDIO_B_STARTED");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(engine.test_audio_owner_counts()[1], 1, "C2_ONE_AUDIO_OWNER");
    transport.pause();
    in1_shutdown(&mut app);
}

#[test]
fn s3_failed_edit_copy_keeps_frozen_selection() {
    let mut retire = tests::Retire::default();
    let mut fixtures = fixtures();
    let selected = Arc::clone(&fixtures.contexts[0]);
    let (mut app, engine) = in1_harness(selected.document.clone());
    retire.arm(&engine);
    app.frames = engine.controls().frames();
    app.media_events = engine.controls().events();
    attach(&mut app, fixtures.owners.remove(0));
    app.install_studio_context(Arc::clone(&selected)).unwrap();
    let before = app.focused().core.actor_identity();
    let mut wrong = selected.snapshot.descriptor.key.clone();
    wrong.version = VersionId::fresh().unwrap();
    assert!(
        app.focused_mut()
            .ja1
            .as_mut()
            .unwrap()
            .apply(Action::StudioEditCopy(wrong))
            .is_err()
    );
    app.sync_studio_selection();
    assert!(
        app.focused().studio.selection.is_some(),
        "C2_FAILED_COPY_FROZEN"
    );
    assert_eq!(app.focused().core.actor_identity(), before);
    assert!(
        app.focused_mut()
            .send_manual_command(Command::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(99),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![]
                }
            }))
            .is_err(),
        "C2_FAILED_COPY_NO_MANUAL_AUTHORITY"
    );
    in1_shutdown(&mut app);
}

pub(crate) use tests::Retire;

#[allow(
    clippy::module_inception,
    reason = "test boundary excludes teardown waits from production source scans"
)]
#[cfg(test)]
mod tests {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    #[derive(Default)]
    pub(crate) struct Retire {
        done: Option<crossbeam_channel::Receiver<()>>,
        gpu: Option<kinewright_media::GpuContext>,
    }
    impl Retire {
        pub(crate) fn arm(&mut self, engine: &Arc<kinewright_media::FfmpegMediaEngine>) {
            self.done = Some(engine.teardown_observer());
            self.gpu = Some(engine.test_gpu());
        }
        pub(crate) fn wait(&mut self) {
            if let Some(done) = self.done.take() {
                let retired = !matches!(
                    done.recv_timeout(Duration::from_secs(30)),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout)
                );
                if !std::thread::panicking() {
                    assert!(retired, "C2 engine retirement deadline");
                }
            }
            if let Some(gpu) = self.gpu.take() {
                let deadline = Instant::now() + Duration::from_secs(30);
                while gpu.ledger().live_bytes() != 0 && Instant::now() < deadline {
                    let _ = gpu.device.poll(eframe::wgpu::PollType::Poll);
                    std::thread::sleep(Duration::from_millis(5));
                }
                if !std::thread::panicking() {
                    assert_eq!(gpu.ledger().live_bytes(), 0, "C2 released GPU allocations");
                }
            }
        }
    }
    impl Drop for Retire {
        fn drop(&mut self) {
            self.wait();
        }
    }
}

#[test]
fn s3_current_edit_refreshes_trim_while_frozen() {
    let mut retire = tests::Retire::default();
    let mut fixtures = fixtures();
    let frozen = Arc::clone(&fixtures.contexts[0]);
    let key = frozen.snapshot.descriptor.key.clone();
    let (mut app, engine) = in1_harness(frozen.document.clone());
    retire.arm(&engine);
    app.frames = engine.controls().frames();
    app.media_events = engine.controls().events();
    attach(&mut app, fixtures.owners.remove(0));
    app.install_studio_context(Arc::clone(&frozen)).unwrap();
    let ctx = egui::Context::default();
    wait_frame(&mut app, &ctx, &key, TimeCode::ZERO);
    app.focused_mut().studio.manual_inputs = Some(frozen.playback_inputs().unwrap());
    let clip = app
        .focused()
        .document
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .unwrap()
        .clips[0]
        .clone();
    assert!(matches!(
        app.focused()
            .core
            .request(Command::Do(Operation::TrimClip {
                clip: clip.id,
                new_source: TimeCode(2)..clip.source_range.end,
            }))
            .unwrap(),
        Event::DocumentChanged { .. }
    ));
    app.poll_background(&ctx);
    assert_eq!(
        app.program_document(),
        &frozen.document,
        "C6A_FROZEN_PICTURE_UNCHANGED"
    );
    assert_eq!(
        app.focused()
            .studio
            .manual_inputs
            .as_ref()
            .unwrap()
            .document(),
        &*app.focused().document,
        "C6A_MANUAL_TRIM_REFRESHED"
    );
    app.return_to_current_edit();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.poll_background(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.finalize_preview(ui.ctx());
        });
        if app
            .presenter
            .bound()
            .is_some_and(|cell| !cell.stale && cell.context.is_none())
        {
            break;
        }
        assert!(Instant::now() < deadline, "C6A_CURRENT_EDIT_PAINTED");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.program_document()
            .clip(clip.id)
            .unwrap()
            .source_range
            .start,
        TimeCode(2)
    );
    in1_shutdown(&mut app);
    drop(app);
    drop(engine);
    retire.wait();
}

#[test]
fn s3_retire_media_after_studio_revokes_legacy_grant() {
    let mut retire = tests::Retire::default();
    let (mut app, engine) = in1_harness(Document::default());
    retire.arm(&engine);
    let results = app.focused().analysis().visual_asset_results();
    assert!(matches!(
        results.try_recv(),
        Err(crossbeam_channel::TryRecvError::Empty)
    ));
    app.focused_mut()
        .set_source_admission(kinewright_project::bundle::BundleWriteAdmission::new_document());
    assert!(
        matches!(
            results.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ),
        "C6A_REPLACED_SOURCE_CHANNEL_RETIRED"
    );
    let results = app.focused().analysis().visual_asset_results();
    app.focused().source_admission.revoke_legacy_media();
    app.focused().retire_media();
    assert!(
        matches!(
            results.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ),
        "C6A_REVOKED_PROJECT_CHANNEL_RETIRED"
    );
    in1_shutdown(&mut app);
    drop(app);
    drop(engine);
    retire.wait();
}

#[test]
fn s3_rapid_focus_round_trip_rebinds_visual_cache() {
    let mut retire = tests::Retire::default();
    let fixtures = fixtures();
    let document = fixtures.contexts[0].document.clone();
    let asset = document.media_pool[0].clone();
    let (mut app, engine) = in1_harness(document);
    retire.arm(&engine);
    let ctx = egui::Context::default();
    let media = app.focused().analysis();
    assert!(app.visual_cache.poll_scoped(&ctx, &*media).is_empty());
    drop(media);
    app.new_project();
    assert_eq!(app.projects.len(), 2);
    app.focus_project(0);
    let media = app.focused().analysis();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(app.visual_cache.poll_scoped(&ctx, &*media).is_empty());
        if app.visual_cache.waveform(&*media, &asset).is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "C6A_FOCUS_ROUND_TRIP_DELIVERS_VISUAL_RESULT"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(media);
    in1_shutdown(&mut app);
    drop(app);
    drop(engine);
    retire.wait();
}

#[test]
fn c9_host_attached_frozen_version_selects_and_plays() {
    let mut retire = Retire::default();
    let mut fixture = fixtures();
    let key = fixture.contexts[0].snapshot.descriptor.key.clone();
    fixture.contexts.clear();
    let mut attachment =
        crate::ja1_attachment::Ja1Attachment::new(fixture.owners.remove(0)).unwrap();
    attachment
        .launch_host(
            "c9-frozen-playback".into(),
            kinewright_agent::writer_host::SessionRoots {
                read: vec![fixture.root.root().into()],
                write: vec![fixture.root.root().into()],
            },
        )
        .unwrap();
    assert!(attachment.host_attached());
    let result = attachment.studio_context(&key);
    if let Err(error) = &result {
        assert!(attachment.close(), "baseline child reaped");
        panic!("C9_ATTACHED_FROZEN_VERSION_OPENS: {error}");
    }
    let context = Arc::new(result.unwrap());
    let gpu = kinewright_media::FfmpegMediaEngine::test_gpu_context().unwrap();
    let engine = Arc::new(
        kinewright_media::FfmpegMediaEngine::new_with_paced_test_audio(
            gpu,
            fixture.root.path("media-cache"),
        )
        .unwrap(),
    );
    let (mut app, engine) = in1_harness_with_engine(context.document.clone(), engine);
    retire.arm(&engine);
    app.frames = engine.controls().frames();
    app.media_events = engine.controls().events();
    app.focused_mut().ja1 = Some(attachment);
    app.focused_mut().install_ja1_view();
    app.install_studio_context(context).unwrap();
    let ctx = egui::Context::default();
    wait_frame(&mut app, &ctx, &key, TimeCode::ZERO);
    app.play_program_from(TimeCode::ZERO);
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.playback.position() < TimeCode(3) {
        app.poll_background(&ctx);
        assert!(
            app.focused().studio.failure.is_none() && Instant::now() < deadline,
            "C9_ATTACHED_FROZEN_VERSION_PLAYS position={:?} stamp={:?} stats={:?} studio={:?} status={}",
            app.playback.position(),
            app.playback.stamp(),
            app.playback.stats(),
            app.focused().studio.failure,
            app.status,
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    app.playback.pause();
    assert!(
        app.focused_mut().ja1.as_mut().unwrap().close(),
        "C9_PLAYBACK_CLOSE_REAPS_HOST"
    );
    in1_shutdown(&mut app);
    drop(app);
    drop(engine);
    retire.wait();
}

/// Finish the attachment job the last button started, then take its replies.
fn c7f2_settle(app: &mut KinewrightApp, ctx: &egui::Context) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.focused().ja1_job.is_some() || app.focused().ja1.is_none() {
        app.poll_background(ctx);
        assert!(Instant::now() < deadline, "C7F2_JOB_SETTLES");
        std::thread::sleep(Duration::from_millis(5));
    }
    app.sync_studio_selection();
}

/// `None`: no details; `Some(None)`: details read for no version.
#[allow(
    clippy::option_option,
    reason = "no details and details of no version are different states"
)]
fn c7f2_details_version(app: &KinewrightApp) -> Option<Option<SnapshotKey>> {
    app.focused()
        .studio
        .editorial
        .as_ref()
        .map(|details| details.version.clone())
}

#[test]
fn ja1_s5a_c7_fix2_studio_buttons_load_the_selected_review() {
    let mut fixtures = fixtures();
    let context = Arc::clone(&fixtures.contexts[0]);
    let key = context.snapshot.descriptor.key.clone();
    let (mut app, _engine) = in1_harness(context.document.clone());
    attach(&mut app, fixtures.owners.remove(0));
    let ctx = egui::Context::default();
    app.install_studio_context(Arc::clone(&context)).unwrap();
    assert_eq!(app.studio_selected_key(), Some(key.clone()));
    // Project-level details are on screen: the stale read the buttons used.
    let stale = |app: &mut KinewrightApp| {
        app.start_ja1(Action::StudioEditorial(None));
        c7f2_settle(app, &ctx);
        assert_eq!(c7f2_details_version(app), Some(None), "C7F2_STALE_DETAILS");
    };
    stale(&mut app);
    app.open_studio_versions();
    c7f2_settle(&mut app, &ctx);
    assert_eq!(
        c7f2_details_version(&app),
        Some(Some(key.clone())),
        "C7F2_VERSIONS_LOADS_THE_SELECTION"
    );
    stale(&mut app);
    let refresh = app.refresh_studio_versions();
    app.start_ja1(refresh);
    c7f2_settle(&mut app, &ctx);
    assert_eq!(
        c7f2_details_version(&app),
        Some(Some(key.clone())),
        "C7F2_REFRESH_LOADS_THE_SELECTION"
    );
    stale(&mut app);
    app.select_studio_version(key.clone());
    c7f2_settle(&mut app, &ctx);
    assert_eq!(
        c7f2_details_version(&app),
        Some(Some(key.clone())),
        "C7F2_SELECT_LOADS_ITS_REVIEW"
    );
    // Refresh review with no host attached says why and shows what is stored.
    app.start_ja1(Action::StudioReview(Box::new(
        crate::studio_review::ReviewAction {
            control: kinewright_project::review_job::ReviewControl::Status,
            version: Some(key.clone()),
        },
    )));
    c7f2_settle(&mut app, &ctx);
    assert!(
        app.focused().studio.failure.is_none(),
        "C7F2_NO_HOST_REFRESH_IS_NOT_A_FAILURE: {:?}",
        app.focused().studio.failure.as_ref().map(|f| &f.message)
    );
    assert_eq!(
        app.focused().ja1.as_ref().unwrap().message,
        crate::studio_review::NO_HOST_REFRESH,
        "C7F2_NO_HOST_REFRESH_MESSAGE"
    );
    assert_eq!(c7f2_details_version(&app), Some(Some(key)));
    in1_shutdown(&mut app);
}

/// JA-1 S6 C4: a sealed version as the list reports it.
fn s6c4_sealed(
    key: &SnapshotKey,
    number: u32,
    digest: &str,
) -> kinewright_project::review_job::delivery::SealedVersion {
    kinewright_project::review_job::delivery::SealedVersion {
        key: key.clone(),
        number,
        outcome: kinewright_core::output_review::SealedReviewOutcome::Delivered,
        key_sha256: digest.into(),
    }
}

/// Another version of the same project, which no bundle holds.
fn s6c4_other(key: &SnapshotKey) -> SnapshotKey {
    SnapshotKey {
        version: VersionId::fresh().unwrap(),
        ..key.clone()
    }
}

#[test]
fn ja1_s6_c4_ready_line_names_the_newest_sealed_version() {
    let fixtures = fixtures();
    let key = fixtures.contexts[0].snapshot.descriptor.key.clone();
    let older = s6c4_other(&key);
    assert_eq!(ready_line(&[]), None, "S6C4_NOTHING_SEALED_NO_LINE");
    // Listed out of order: the highest number wins, not the last listed.
    let line = ready_line(&[s6c4_sealed(&key, 3, "a"), s6c4_sealed(&older, 2, "b")]).unwrap();
    assert_eq!(line.key, key, "S6C4_READY_NEWEST");
    assert_eq!(line.text, "Ready: v3, Delivered", "S6C4_READY_WORDS");
    // Two receipts for one number: the last one.
    let line = ready_line(&[s6c4_sealed(&older, 3, "a"), s6c4_sealed(&key, 3, "b")]).unwrap();
    assert_eq!(line.key, key, "S6C4_READY_LAST_RECEIPT");
}

#[test]
fn ja1_s6_c4_ready_line_show_selects_it_and_dismiss_hides_it_for_the_session() {
    let mut fixtures = fixtures();
    let context = Arc::clone(&fixtures.contexts[0]);
    let key = context.snapshot.descriptor.key.clone();
    let older = s6c4_other(&key);
    let sealed = vec![s6c4_sealed(&older, 1, "a"), s6c4_sealed(&key, 2, "b")];
    let (mut app, _engine) = in1_harness(context.document.clone());
    attach(&mut app, fixtures.owners.remove(0));
    let ctx = egui::Context::default();
    let offer = |app: &mut KinewrightApp| {
        app.focused_mut().ja1.as_mut().unwrap().studio_sealed_ready = Some(sealed.clone());
        app.sync_studio_selection();
    };
    offer(&mut app);
    assert_eq!(
        app.focused().studio.ready.as_ref().map(|ready| &ready.key),
        Some(&key),
        "S6C4_READY_ON_OPEN"
    );
    assert_eq!(
        app.studio_selected_key(),
        None,
        "S6C4_READY_SELECTS_NOTHING_ALONE"
    );
    // Opening starts the current edit's playback job: Show waits for it.
    if app.focused().ja1_job.is_some() {
        app.show_ready_version();
        assert!(
            app.focused().studio.ready.is_some(),
            "S6C4_BUSY_SHOW_KEEPS_THE_LINE"
        );
    }
    c7f2_settle(&mut app, &ctx);
    app.show_ready_version();
    c7f2_settle(&mut app, &ctx);
    assert_eq!(
        app.studio_selected_key(),
        Some(key.clone()),
        "S6C4_SHOW_SELECTS: {:?} {}",
        app.focused().studio.failure,
        app.status,
    );
    assert_eq!(
        app.focused().studio.ready,
        None,
        "S6C4_SHOW_RETIRES_THE_LINE"
    );
    // The same session never offers it again, nor after a dismiss.
    offer(&mut app);
    assert_eq!(app.focused().studio.ready, None, "S6C4_ONCE_PER_SESSION");
    app.return_to_current_edit();
    app.focused_mut().studio.ready_done = false;
    offer(&mut app);
    assert!(app.focused().studio.ready.is_some(), "S6C4_OFFERED_AGAIN");
    app.dismiss_ready_line();
    assert_eq!(app.focused().studio.ready, None, "S6C4_DISMISS_HIDES");
    assert!(
        app.focused().ja1_job.is_none(),
        "S6C4_DISMISS_SELECTS_NOTHING"
    );
    offer(&mut app);
    assert_eq!(app.focused().studio.ready, None, "S6C4_DISMISS_LASTS");
    assert_eq!(
        app.studio_selected_key(),
        None,
        "S6C4_DISMISS_KEEPS_CURRENT_EDIT"
    );
}

#[test]
fn ja1_s6_c4_a_click_selects_only_its_exact_receipt() {
    use crate::ja1_attachment::notification_target;
    use kinewright_agent::writer_host::NotificationSelect;
    let fixtures = fixtures();
    let key = fixtures.contexts[0].snapshot.descriptor.key.clone();
    let newer = s6c4_other(&key);
    let sealed = vec![
        s6c4_sealed(&key, 1, "digest-1"),
        s6c4_sealed(&newer, 2, "digest-2"),
    ];
    let click = |version: &SnapshotKey, digest: &str| NotificationSelect {
        nonce: 1,
        version: version.clone(),
        key_sha256: digest.into(),
    };
    assert_eq!(
        notification_target(&sealed, &click(&key, "digest-1")),
        Some(key.clone()),
        "S6C4_EXACT_CLICK_SELECTS"
    );
    // A digest that is another version's, or no receipt's, selects nothing,
    // and never falls back to the newest.
    assert_eq!(
        notification_target(&sealed, &click(&key, "digest-2")),
        None,
        "S6C4_WRONG_DIGEST"
    );
    assert_eq!(
        notification_target(&sealed, &click(&key, "unknown")),
        None,
        "S6C4_NO_RECEIPT"
    );
    let foreign = s6c4_other(&key);
    assert_eq!(
        notification_target(&sealed, &click(&foreign, "digest-1")),
        None,
        "S6C4_FOREIGN_VERSION"
    );
}

#[test]
fn studio_version_switch_caches_changed_spans_and_clears_when_identical() {
    let fixtures = fixtures();
    let (mut app, _) = in1_harness(Document::default());
    let first = Arc::clone(&fixtures.contexts[0]);
    let second = Arc::clone(&fixtures.contexts[1]);

    // Switching from an empty Current edit to a populated version populates version_diff.
    app.install_studio_context(Arc::clone(&first)).unwrap();
    let diff_from_current = app
        .focused()
        .studio
        .version_diff
        .clone()
        .expect("switching from empty Current edit to a populated version records changes");
    assert_eq!(diff_from_current.base_label, "Current edit");
    assert!(!diff_from_current.spans.is_empty());

    // Re-installing the exact same version preserves the cached diff instead of erasing it.
    app.install_studio_context(Arc::clone(&first)).unwrap();
    assert_eq!(
        app.focused().studio.version_diff.as_ref(),
        Some(&diff_from_current)
    );

    // Switching to another version whose document differs records the base version label.
    app.install_studio_context(Arc::clone(&second)).unwrap();
    if let Some(diff) = &app.focused().studio.version_diff {
        assert_eq!(
            diff.base_label,
            KinewrightApp::studio_version_label(Some(&first))
        );
        assert_eq!(
            diff.spans,
            crate::edit_diff::changed_project_spans(&first.document, &second.document)
        );
    }

    // Returning to Current edit diffs against the previously viewed version.
    app.return_to_current_edit();
    let diff_back = app.focused().studio.version_diff.as_ref();
    let expected =
        crate::edit_diff::changed_project_spans(&second.document, &app.focused().document);
    assert_eq!(
        diff_back.map(|diff| diff.spans.as_slice()),
        (!expected.is_empty()).then_some(expected.as_slice())
    );

    // Mutating Current edit invalidates cached version_diff marks instead of leaving stale chips.
    assert!(app.focused().studio.version_diff.is_some());
    app.focused_mut()
        .studio
        .update_manual_document(Arc::new(Document::default()));
    assert_eq!(app.focused().studio.version_diff, None);

    // Entering Editor while viewing a frozen version also clears its cached version_diff.
    app.install_studio_context(Arc::clone(&first)).unwrap();
    assert!(app.focused().studio.version_diff.is_some());
    app.enter_editor_from_studio();
    assert_eq!(app.focused().studio.version_diff, None);
    in1_shutdown(&mut app);
}

#[test]
fn end_of_program_diff_mark_draws_inward_with_visible_width() {
    let content = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(200.0, 20.0));
    let span = crate::edit_diff::ChangedSpan {
        start: TimeCode(200),
        end: TimeCode(200),
        kinds: crate::edit_diff::ChangeKinds::REMOVED,
    };
    let rect = version_diff_mark_rect(content, content, 200, span);
    assert!(rect.width() >= 4.0, "expected >= 4 px width, got {rect:?}");
    assert!(rect.left() >= content.left());
    assert!(rect.right() <= content.right());
}

#[test]
fn the_compact_composer_preserves_decision_input_and_shows_local_results() {
    use crate::graphic_copy_ui::tests::Bench;
    let dir = kinewright_media::test_support::TempDirectory::new("compact-decisions");
    let mut editor = Bench::on(crate::shapes_ui::tests::project());
    editor.screen = egui::vec2(810., 52.);
    editor
        .app
        .write_project(&dir.path("cut.kinewright"))
        .unwrap();
    editor.app.focused_mut().studio.tab = Tab::Notes;
    let draw = KinewrightApp::studio_composer;
    let multiline = "/decisions choice One\nTwo";
    editor.write_in("compact-input", multiline, draw);
    editor.press("compact-send", draw);
    assert_eq!(editor.app.active_thread().input, multiline);
    assert!(
        editor
            .app
            .focused()
            .standing_decisions()
            .unwrap()
            .is_empty()
    );
    assert_eq!(editor.app.focused().studio.tab, Tab::Commentary);
    assert!(
        matches!(editor.app.active_thread().chat.last(),Some(crate::chat_ui::ChatEntry::Decisions(Err(message))) if message.contains("Use one line"))
    );
    let enter = |modifiers| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    editor.write_in("compact-input", "/decisions choice Hold", draw);
    editor.frame(vec![enter(egui::Modifiers::SHIFT)], draw);
    assert_eq!(editor.app.active_thread().input, "/decisions choice Hold\n");
    editor.write_in("compact-input", "/decisions choice Keep the pause", draw);
    editor.frame(vec![enter(egui::Modifiers::NONE)], draw);
    assert!(editor.app.active_thread().input.is_empty());
    let history = editor.app.focused().standing_decisions().unwrap();
    assert_eq!(history.standing()[0]["text"], "Keep the pause");
    editor.write_in("compact-input", "/decisions style Sentence case", draw);
    editor.press("compact-send", draw);
    assert_eq!(editor.app.focused().standing_decisions().unwrap().len(), 2);

    editor.write_in("compact-input", "Shorten this", draw);
    editor.frame(vec![enter(egui::Modifiers::NONE)], draw);
    editor.frame(vec![egui::Event::Text(" ".into())], draw);
    assert_eq!(editor.app.active_thread().input, "Shorten this");
}

#[test]
fn studio_buttons_keep_visible_focus_until_pointer_input() {
    use egui::{Key, Modifiers, PointerButton};
    let key = |key, pressed| egui::Event::Key {
        key,
        pressed,
        physical_key: None,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    for draw in [
        (|ui: &mut egui::Ui| seg_item(ui, "A", true, Seg::Version))
            as fn(&mut egui::Ui) -> egui::Response,
        |ui| round_button(ui, Icon::Play, "Play", "Space", 36.0, Round::Tinted, true),
    ] {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        egui_extras::install_image_loaders(&ctx);
        let frame = |events| {
            let mut response = None;
            let output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    response = Some(draw(ui));
                },
            );
            (response.unwrap(), output.shapes)
        };
        frame(vec![]);
        let (r, idle) = frame(vec![]);
        let pos = r.rect.center();
        frame(vec![key(Key::Tab, true)]);
        let (r, focused) = frame(vec![key(Key::Tab, false)]);
        assert!(r.has_focus());
        assert_ne!(idle, focused);
        for activation in [Key::Enter, Key::Space] {
            assert!(frame(vec![key(activation, true)]).0.clicked());
            let (r, still_focused) = frame(vec![key(activation, false)]);
            assert!(!r.clicked() && r.has_focus());
            assert_eq!(still_focused, focused);
        }
        let right = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Secondary,
            modifiers: Modifiers::NONE,
        };
        let (r, _) = frame(vec![
            egui::Event::PointerMoved(pos),
            right(true),
            right(false),
        ]);
        assert!(r.secondary_clicked() && !r.clicked());
        let (r, after) = frame(vec![egui::Event::PointerMoved(egui::pos2(200., 80.))]);
        assert!(!r.has_focus());
        assert_eq!(after, idle);
    }
}

#[test]
fn story_timeline_shows_only_admitted_frames_at_project_time() {
    use kinewright_core::{Clip, ClipContent, ClipId, LinkId, Rational};
    use kinewright_media::test_support::GeneratedMedia;

    let file = GeneratedMedia::ffmpeg(
        "studio-story",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=red:s=64x32:r=30:d=2",
            "-f",
            "lavfi",
            "-i",
            r"aevalsrc=if(between(t\,0.95\,1.12)\,0.75*sin(2*PI*440*t)\,0):s=48000:d=2",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let mut retire = Retire::default();
    let (mut app, engine) = in1_harness(Document::default());
    retire.arm(&engine);
    let mut asset = app.focused().analysis().probe(file.path()).unwrap();
    asset.name = "Take.mkv".to_owned();
    let track = |id, kind, start| {
        let mut clip = Clip::showing(
            ClipId(id),
            ClipContent::Media,
            TimeCode(15)..TimeCode(45),
            TimeCode(start),
        );
        clip.asset = asset.id;
        clip.picture_only = kind == TrackKind::Video;
        Track {
            id: TrackId(id),
            kind,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }
    };
    let doc = Document {
        tracks: vec![
            track(1, TrackKind::Video, 0),
            track(2, TrackKind::Audio, 24),
        ],
        fps: Rational::new(24, 1).unwrap(),
        duration: TimeCode(48),
        media_pool: vec![asset.clone()],
        ..Document::default()
    };
    doc.validate().unwrap();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 112.0));
    let empty = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ui| app.studio_timeline(ui, screen),
    );
    assert!(
        !empty
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text()=="00:00:01")),
        "empty timeline reports a one-frame duration"
    );
    app.focused_mut().adopt_document(Arc::new(doc.clone()));
    let draw = |app: &mut KinewrightApp, events| {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ui| app.studio_timeline(ui, screen),
        );
        let tiles = output
            .shapes
            .iter()
            .filter(|s| s.shape.texture_id() != egui::TextureId::default())
            .map(|s| s.shape.visual_bounding_rect().intersect(s.clip_rect))
            .collect::<Vec<_>>();
        assert!(tiles.len() <= 32);
        let audio_label = output.shapes.iter().any(|s| {
            matches!(&s.shape,
                egui::Shape::Text(t) if t.pos.y >= 76.0 && t.galley.job.text == "Take"
            )
        });
        let mut tone = Rect::NOTHING;
        for shape in &output.shapes {
            if let egui::Shape::Mesh(mesh) = &shape.shape {
                for vertex in &mesh.vertices {
                    if (78.0..85.0).contains(&vertex.pos.y) {
                        tone.extend_with(vertex.pos);
                    }
                }
            }
        }
        (tiles, tone, audio_label)
    };

    let paint = |app: &mut KinewrightApp| {
        let (tiles, tone, _) = draw(app, vec![]);
        (tiles.into_iter().fold(Rect::NOTHING, Rect::union), tone)
    };
    assert!(draw(&mut app, vec![]).2, "standalone audio keeps its name");
    assert!(
        !app.visual_cache.has_pending(),
        "wait for source verification"
    );
    app.queue_media_status_checks_for_project(0);
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.media_statuses.has_pending() {
        app.poll_media_workflow(&ctx);
        assert!(
            Instant::now() < deadline,
            "media verification did not finish"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    app.playing = true;
    assert_eq!(paint(&mut app), (Rect::NOTHING, Rect::NOTHING));
    assert!(
        !app.visual_cache.has_pending(),
        "cold playback must not start decoding"
    );
    app.playing = false;
    let at = |x| egui::pos2(x, 48.0);
    let button = |x, pressed| egui::Event::PointerButton {
        pos: at(x),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    draw(
        &mut app,
        vec![egui::Event::PointerMoved(at(40.0)), button(40.0, true)],
    );
    draw(&mut app, vec![egui::Event::PointerMoved(at(300.0))]);
    assert!(
        !app.visual_cache.has_pending(),
        "scrubbing started a cold request"
    );
    draw(&mut app, vec![button(300.0, false)]);
    assert!(
        app.visual_cache.has_pending(),
        "paused Studio should request source visuals"
    );
    let settle = |app: &mut KinewrightApp| {
        let deadline = Instant::now() + Duration::from_secs(30);
        let analysis = app.focused().analysis();
        loop {
            assert!(app.visual_cache.poll_scoped(&ctx, &*analysis).is_empty());
            let photos = paint(app);
            if !app.visual_cache.has_pending() {
                break photos;
            }
            assert!(Instant::now() < deadline, "the strip did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let (photos, tone) = settle(&mut app);
    assert!((photos.left() - 16.0).abs() < 3.0, "{photos:?}");
    assert!(
        (photos.right() - 416.0).abs() < 3.0,
        "30 source frames end at project frame 24: {photos:?}"
    );
    let audio_start = 416.0;
    let trimmed_seconds = 0.5;
    let source_x = |seconds: f32| audio_start + (seconds - trimmed_seconds) * 400.0;
    assert!((tone.left() - source_x(0.95)).abs() < 5.0, "{tone:?}");
    assert!((tone.right() - source_x(1.12)).abs() < 5.0, "{tone:?}");
    app.playing = true;
    assert_eq!(paint(&mut app), (photos, tone));
    app.playing = false;
    app.focused_mut().studio.neutral = true;
    assert_eq!(paint(&mut app), (Rect::NOTHING, tone));
    app.focused_mut().studio.neutral = false;

    let mut dense = doc.clone();
    dense.duration = TimeCode(800);
    dense.fps = asset.fps;
    let mut unverified = asset.clone();
    unverified.id = kinewright_core::AssetId(asset.id.0 + 1);
    dense.media_pool.push(unverified.clone());
    for track in &mut dense.tracks {
        let template = track.clips.pop().unwrap();
        for index in 0..240 {
            let mut clip = template.clone();
            clip.id = ClipId(track.id.0 * 1000 + index);
            clip.link = Some(LinkId(index + 1));
            if (60..90).contains(&index) {
                clip.asset = unverified.id;
            }
            let start = i64::try_from(index).unwrap() * 3;
            clip.timeline_start = TimeCode(if index < 120 { start } else { start + 80 });
            let source = if index < 180 { 0 } else { 30 };
            clip.source_range = TimeCode(source)..TimeCode(source + 3);
            track.clips.push(clip);
        }
    }
    dense.validate().unwrap();
    app.focused_mut().adopt_document(Arc::new(dense));
    let (dense_photos, dense_tone) = settle(&mut app);
    assert!(
        dense_photos.left() < 20.0 && dense_photos.right() > 812.0,
        "dense edit should show pictures across both runs: {dense_photos:?}"
    );
    assert!(
        (dense_tone.left() - (16.0 + 540.0 + 80.0)).abs() < 5.0 && dense_tone.right() > 812.0,
        "only the final sixty clips contain the tone: {dense_tone:?}"
    );
    let (tiles, _, label) = draw(&mut app, vec![]);
    let unverified_take = 180.0..270.0;
    let gap = 360.0..440.0;
    for excluded in [unverified_take, gap] {
        assert!(
            tiles
                .iter()
                .all(|r| r.right() <= 16.0 + excluded.start || r.left() >= 16.0 + excluded.end),
            "{tiles:?}"
        );
    }
    assert!(
        tiles.iter().map(Rect::width).sum::<f32>() > 600.0,
        "{tiles:?}"
    );
    assert!(!label, "linked picture already identifies this recording");
    let (hover_tiles, _, _) = draw(&mut app, vec![egui::Event::PointerMoved(at(783.0))]);
    assert_eq!(hover_tiles, tiles);
    assert!(
        !app.visual_cache.has_pending(),
        "hover should reuse settled pictures"
    );
    let verified = std::mem::take(&mut app.media_statuses);
    assert_eq!(paint(&mut app), (Rect::NOTHING, Rect::NOTHING));
    app.media_statuses = verified;

    let mut layered = doc.clone();
    layered.tracks.truncate(1);
    layered.fps = asset.fps;
    layered.duration = TimeCode(798);
    let mut overlay = layered.tracks[0].clone();
    overlay.id = TrackId(3);
    let template = overlay.clips.pop().unwrap();
    for index in 0..40 {
        let mut clip = template.clone();
        clip.id = ClipId(index + 10);
        clip.source_range = TimeCode(0)..TimeCode(18);
        clip.timeline_start = TimeCode(i64::try_from(index).unwrap() * 20);
        overlay.clips.push(clip);
    }
    let mut spaced = overlay.clone();
    spaced.id = TrackId(4);
    spaced.kind = TrackKind::Audio;
    for clip in &mut spaced.clips {
        clip.id = ClipId(clip.id.0 + 100);
        clip.picture_only = false;
    }
    layered.tracks.push(spaced);
    layered.tracks.push(overlay);
    layered.validate().unwrap();
    app.focused_mut().adopt_document(Arc::new(layered));
    let (visible, _) = settle(&mut app);
    assert!(
        visible.left() < 50.0 && visible.right() > 812.0,
        "spaced cuts share the picture budget through the end: {visible:?}"
    );
    let spaced = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ui| app.studio_timeline(ui, screen),
    );
    for i in 0..40_u16 {
        let x = screen.left() + 16.0 + 800.0 * (f32::from(i) * 20.0 + 9.0) / 798.0;
        assert!(spaced.shapes.iter().any(|s|
            matches!(&s.shape, egui::Shape::Mesh(m) if m.calc_bounds().intersect(s.clip_rect).contains(egui::pos2(x,87.0)))
        ),"missing waveform at cut {i}");
    }

    app.focused_mut().adopt_document(Arc::new(doc));
    app.visual_cache.block_path(&asset.path);
    assert_eq!(paint(&mut app), (Rect::NOTHING, Rect::NOTHING));
    assert!(!app.visual_cache.has_pending());

    draw(
        &mut app,
        vec![egui::Event::PointerMoved(at(416.0)), button(416.0, true)],
    );
    draw(&mut app, vec![button(416.0, false)]);
    assert_eq!(app.program_position(), TimeCode(24));
    draw(&mut app, vec![button(416.0, true)]);
    draw(&mut app, vec![egui::Event::PointerMoved(at(830.0))]);
    assert_eq!(app.program_position(), TimeCode(47));
    draw(&mut app, vec![button(830.0, false)]);
    in1_shutdown(&mut app);
}
