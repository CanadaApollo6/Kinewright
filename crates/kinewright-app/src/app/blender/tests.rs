use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{Action, KinewrightApp, Output, Render, Start};
use eframe::egui;
use kinewright_core::{
    AssetId, BlenderScene, BlenderSceneId, MediaAsset, MediaKind, Operation, TimeCode,
};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::blender::{Engine, SceneInfo};

use crate::{graphic_copy_ui::tests::Bench, shapes_ui::tests::project};

mod lifecycle;
mod setup;

#[test]
fn blend_import_requires_a_saved_local_project_before_probing() {
    let mut bench = Bench::on(project());
    let before = bench.document();
    bench.app.import_media_path("Camera.BLEND".into());
    assert!(bench.app.status.contains("Save"), "{}", bench.app.status);
    bench.settle();
    assert_eq!(bench.document(), before);
}

pub(super) type Responder = std::sync::Arc<
    dyn Fn(&super::Request, super::Start, &dyn Fn() -> bool) -> Result<super::Output, String>
        + Send
        + Sync,
>;

fn saved(dir: &TempDirectory) -> Bench {
    let mut bench = Bench::on(project());
    bench
        .app
        .write_project(&dir.path("test.kinewright"))
        .unwrap();
    bench
}

fn scene() -> BlenderScene {
    BlenderScene {
        id: BlenderSceneId(1),
        title: "Sculpture".into(),
        sha256: "a".repeat(64),
        byte_len: 4096,
        source_path: "/synthetic/Sculpture.blend".into(),
    }
}

fn info() -> SceneInfo {
    SceneInfo {
        scene: "Scene".into(),
        cameras: vec!["Front".into(), "Top".into()],
        camera: Some("Front".into()),
        start: -3,
        end: 22,
        samples: 24,
        width: 160,
        height: 90,
        fps_num: 30,
        fps_den: 1,
        view: "Standard".into(),
        engine: "eevee".into(),
        scripts: false,
        blocked: false,
        unpacked: vec![],
    }
}

fn asset(path: &Path) -> Box<MediaAsset> {
    Box::new(MediaAsset {
        id: AssetId(1),
        path: path.to_owned(),
        remote_locator: None,
        name: "Sculpture".into(),
        duration: TimeCode(26),
        fps: kinewright_core::Rational::new(30, 1).unwrap(),
        kind: MediaKind::Video,
        resolution: Some((160, 90)),
        color_description: kinewright_core::ColorDescription::default(),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    })
}

fn dialog(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    app.show_blender(ui.ctx());
}

fn until(bench: &mut Bench, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        bench.settle();
        bench.frame(Vec::new(), dialog);
        if bench.shows(text) {
            return;
        }
        let session = bench.app.focused();
        assert!(
            Instant::now() < deadline,
            "Missing {text:?}: {}, {:?}",
            bench.app.status,
            session.blender.error
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn import(bench: &mut Bench, responder: Responder) {
    bench.app.focused_mut().blender.responder = Some(responder);
    bench.app.import_media_path(scene().source_path.into());
    until(bench, "Test frame");
}

#[test]
fn install_and_script_decisions_are_explicit_and_bound_to_the_original_request() {
    let dir = TempDirectory::new("blender-setup");
    let mut bench = saved(&dir);
    let ui_thread = std::thread::current().id();
    let selected = serde_json::json!({
        "path": "/synthetic/blender", "version": {"version":"5.2.6", "build":"abcdef012345"},
        "digest": "b".repeat(64)
    });
    bench.app.focused_mut().blender.responder = Some(Arc::new(move |request, start, _| {
        assert_ne!(std::thread::current().id(), ui_thread);
        if let Action::Scripts(_, allow) = request.action {
            return Ok(Output::Scripts(allow));
        }
        let Action::Import(path, id) = &request.action else {
            panic!("Unexpected job")
        };
        assert_eq!(*id, scene().id);
        assert_eq!(path, Path::new(&scene().source_path));
        match start {
            Start::Discover(None) => Ok(Output::Setup(Err("Choose Blender".into()))),
            Start::Discover(Some(path)) => {
                assert_eq!(path, Path::new("/synthetic/blender"));
                Ok(Output::Setup(Ok(
                    serde_json::from_value(selected.clone()).unwrap()
                )))
            }
            Start::Approve(installation) => {
                assert_eq!(serde_json::to_value(installation).unwrap(), selected);
                Ok(Output::Scene(
                    scene(),
                    SceneInfo {
                        scripts: true,
                        blocked: true,
                        ..info()
                    },
                    None,
                ))
            }
        }
    }));
    bench.app.import_media_path(scene().source_path.into());
    until(&mut bench, "Choose Blender");
    bench.press("Choose Blender…", |app, ui| {
        app.show_blender_jobs(ui.ctx(), |_, _| unreachable!(), || None);
    });
    bench.frame(Vec::new(), dialog);
    assert!(bench.shows("Choose Blender…"));
    assert!(!bench.shows("Cancel"));
    bench.press("Choose Blender…", |app, ui| {
        let ui_thread = std::thread::current().id();
        app.show_blender_jobs(
            ui.ctx(),
            |_, _| unreachable!(),
            || {
                assert_eq!(std::thread::current().id(), ui_thread);
                Some("/synthetic/blender".into())
            },
        );
    });
    until(&mut bench, "Use this Blender");
    for text in ["5.2.6", "abcdef012345", "/synthetic/blender"] {
        assert!(bench.shows(text));
    }
    assert!(bench.document().blender_scenes.is_empty());
    bench.press("Use this Blender", dialog);
    until(&mut bench, "Render without them");
    assert!(bench.shows("Run scripts in the sandbox for this project?"));
    assert!(bench.shows("Scripts blocked"));
    assert!(!bench.shows("Test frame"));
    assert_eq!(bench.document().blender_scenes, [scene()]);
    bench.press("Render without them", dialog);
    until(&mut bench, "Test frame");
    bench.press("Allow scripts…", dialog);
    bench.press("Allow scripts", dialog);
    until(&mut bench, "Disable scripts");
    bench.app.undo();
    bench.settle();
    assert!(bench.document().blender_scenes.is_empty());
}

#[test]
fn test_frame_previews_only_and_cached_and_fresh_takes_are_single_bin_edits() {
    let dir = TempDirectory::new("blender-render");
    let mut bench = saved(&dir);
    let first = dir.path("first.mov");
    let second = dir.path("fresh.mov");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let paths = [first.clone(), second.clone()];
    import(
        &mut bench,
        Arc::new(move |request, _, _| match &request.action {
            Action::Import(..) => Ok(Output::Scene(scene(), info(), None)),
            Action::Render(_, settings, mode, scripts) => {
                assert!(!scripts);
                seen.lock().unwrap().push((*mode, settings.clone()));
                Ok(match mode {
                    Render::Test => {
                        return Output::preview(
                            &kinewright_core::RgbaImage {
                                width: 512,
                                height: 288,
                                pixels: vec![0; 512 * 288 * 4],
                            },
                            true,
                        );
                    }
                    Render::Normal => Output::Asset(asset(&paths[0]), true, false),
                    Render::Fresh => Output::Asset(asset(&paths[1]), false, false),
                })
            }
            _ => panic!("Unexpected job"),
        }),
    );
    let imported = bench.document();
    bench.press("Cycles CPU", dialog);
    for name in [
        "First frame",
        "Last frame",
        "Samples",
        "Blender width",
        "Blender height",
    ] {
        let from = bench.rect(name).unwrap().center();
        let step = if name == "Last frame" { -8.0 } else { 8.0 };
        bench.drag(from, from + egui::vec2(step, 0.0), dialog);
    }
    bench.press("Test frame", dialog);
    until(&mut bench, "Scripts blocked");
    let panel = bench.app.focused().blender.panel.as_ref().unwrap();
    assert_eq!(panel.preview.as_ref().unwrap().size(), [512, 288]);
    assert_eq!(bench.document(), imported);
    bench.press("Render", dialog);
    until(&mut bench, "Using cached render");
    let rendered = bench.document();
    assert_eq!(rendered.media_pool.len(), 1);
    assert_eq!(rendered.media_pool[0].path, first);
    assert_eq!(rendered.media_pool[0].id, AssetId(1));
    assert_eq!(rendered.tracks, imported.tracks);
    let revision = bench.app.focused().revision;
    bench.press("Render", dialog);
    until(&mut bench, "Using cached render");
    assert_eq!(bench.app.focused().revision, revision);
    bench.press("Re-render", dialog);
    until(&mut bench, "Test frame");
    assert_eq!(bench.document().media_pool.len(), 2);
    assert_eq!(bench.document().media_pool[1].path, second);
    assert_eq!(bench.document().media_pool[1].id, AssetId(2));
    assert_eq!(bench.document().tracks, imported.tracks);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].0, Render::Test);
    let settings = &calls[1].1;
    assert_eq!(calls[0].1.start, settings.start);
    assert_eq!(calls[0].1.end, settings.start);
    assert_eq!(calls[0].1.engine, Engine::CyclesCpu);
    assert!(settings.start > -3 && settings.end < 22 && settings.end > settings.start);
    assert!(settings.samples > 24 && settings.width > 160 && settings.height > 90);
    assert_eq!(calls[3].0, Render::Fresh);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), rendered);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), imported);
}

#[test]
fn update_keeps_the_selected_camera_or_refuses_to_replace_the_scene() {
    let dir = TempDirectory::new("blender-camera");
    let mut bench = saved(&dir);
    let mut changed = scene();
    changed.sha256 = "b".repeat(64);
    let after = changed.clone();
    let first = std::sync::atomic::AtomicBool::new(true);
    import(
        &mut bench,
        Arc::new(move |request, _, _| match request.action {
            Action::Import(..) | Action::Inspect(_) => Ok(Output::Scene(scene(), info(), None)),
            Action::Update(_) => {
                let mut replacement = info();
                if first.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    replacement.cameras.pop();
                }
                Ok(Output::Scene(after.clone(), replacement, None))
            }
            _ => panic!("Unexpected job"),
        }),
    );
    let before = bench.document();
    bench.press("Camera", dialog);
    bench.frame(Vec::new(), dialog);
    let top = bench.rects("Blender camera")[1].center();
    bench.drag(top, top, dialog);
    bench.frame(Vec::new(), dialog);
    assert!(bench.shows("Top"));
    let sources = &mut bench.app.focused_mut().blender.sources;
    sources.newer.push(scene());
    sources.next = Some(Instant::now() + Duration::from_secs(60));
    bench.press("Update", KinewrightApp::media_bin);
    assert!(bench.shows("Newer file found"));
    until(&mut bench, "Missing camera");
    assert!(bench.shows("Top"));
    assert_eq!(bench.document(), before);
    bench.press("Update", KinewrightApp::media_bin);
    until(&mut bench, "Test frame");
    assert!(bench.shows("Top"));
    assert_eq!(bench.document().blender_scenes, [changed]);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
    bench.press("Blender…", KinewrightApp::media_bin);
    until(&mut bench, "Test frame");
    assert!(bench.shows("Top"));
}

#[test]
fn opening_a_document_never_starts_blender_or_authorizes_an_original_path() {
    let dir = TempDirectory::new("blender-open");
    let mut bench = Bench::on(project());
    let path = dir.path("private.blend");
    std::fs::write(&path, b"not the original").unwrap();
    let mut supplied = scene();
    supplied.source_path = path.display().to_string();
    let mut document = project();
    document.blender_scenes.push(supplied);
    let saved_path = dir.path("received.kinewright");
    std::fs::write(
        &saved_path,
        kinewright_project::serialize_project_document(&document).unwrap(),
    )
    .unwrap();
    bench.app.open_project(&saved_path);
    assert_eq!(bench.app.focused().project_path.as_ref(), Some(&saved_path));
    assert!(bench.app.focused().blender.pending.is_none());
    let before = bench.document();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let runs = Arc::clone(&calls);
    bench.app.focused_mut().blender.responder = Some(Arc::new(move |request, _, _| {
        runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Action::Inspect(scene) = &request.action else {
            panic!("Unexpected job")
        };
        Ok(Output::Scene(
            scene.clone(),
            SceneInfo {
                scripts: true,
                ..info()
            },
            Some(false),
        ))
    }));
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    drop(std::mem::take(&mut bench.app.media_workers));
    bench.frame(Vec::new(), KinewrightApp::media_bin);
    assert!(bench.shows("Sculpture"));
    assert!(!bench.shows("Newer file found"));
    assert!(!bench.shows("No media imported"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    bench.press("Blender…", KinewrightApp::media_bin);
    until(&mut bench, "Test frame");
    assert!(bench.shows("Allow scripts…"));
    assert!(!bench.shows("Render without them"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(bench.document(), before);
    bench.app.enable_ja1();
    assert!(bench.app.status.contains("Studio does not support Blender"));
}

#[test]
fn cancellation_discards_even_a_success_already_in_the_reply_queue() {
    let dir = TempDirectory::new("blender-cancel");
    let mut bench = saved(&dir);
    let path = dir.path("cancel.mov");
    import(
        &mut bench,
        Arc::new(move |request, _, _| match request.action {
            Action::Import(..) => Ok(Output::Scene(scene(), info(), None)),
            Action::Render(..) => Ok(Output::Asset(asset(&path), false, false)),
            _ => panic!("Unexpected job"),
        }),
    );
    let before = bench.document();
    bench.press("Render", dialog);
    drop(std::mem::take(&mut bench.app.media_workers));
    bench.press("Cancel", dialog);
    until(&mut bench, "cancelled");
    assert_eq!(bench.document(), before);
}

#[test]
fn unrelated_edits_can_land_during_render_but_updated_scenes_reject_old_results() {
    let dir = TempDirectory::new("blender-stale");
    let mut bench = saved(&dir);
    let path = dir.path("stale.mov");
    import(
        &mut bench,
        Arc::new(move |request, _, _| match request.action {
            Action::Import(..) => Ok(Output::Scene(scene(), info(), None)),
            Action::Render(..) => Ok(Output::Asset(asset(&path), false, false)),
            _ => panic!("Unexpected job"),
        }),
    );
    bench.press("Render", dialog);
    let mut unrelated = scene();
    unrelated.id = BlenderSceneId(2);
    unrelated.sha256 = "c".repeat(64);
    bench.app.send_operation(Operation::SetBlenderScene {
        scene: unrelated,
        previous_sha256: None,
    });
    until(&mut bench, "Test frame");
    assert_eq!(bench.document().media_pool.len(), 1);
    assert_eq!(bench.document().blender_scenes.len(), 2);
    bench.press("Re-render", dialog);
    let mut replacement = scene();
    replacement.sha256 = "d".repeat(64);
    bench.app.send_operation(Operation::SetBlenderScene {
        scene: replacement.clone(),
        previous_sha256: Some(scene().sha256),
    });
    until(&mut bench, "scene changed");
    assert_eq!(bench.document().blender_scenes[0], replacement);
    assert_eq!(bench.document().media_pool.len(), 1);
}

#[test]
fn a_revoked_grant_or_save_as_cannot_publish_a_late_scene() {
    for save_as in [true, false] {
        let dir = TempDirectory::new("blender-scope");
        let mut bench = saved(&dir);
        let before = bench.document();
        bench.app.focused_mut().blender.responder =
            Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
        bench.app.import_media_path(scene().source_path.into());
        drop(std::mem::take(&mut bench.app.media_workers));
        if save_as {
            bench
                .app
                .write_project(&dir.path("copy.kinewright"))
                .unwrap();
        } else {
            bench.app.focused().source_admission.revoke_legacy_media();
        }
        bench.settle();
        assert_eq!(bench.document(), before);
        assert!(bench.app.focused().blender.panel.is_none());
        assert!(bench.app.focused().blender.pending.is_none());
    }
}

fn chat_job(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    let (owner, progress) = app.focused().blender.active_job.unwrap();
    assert_ne!(owner, app.focused().legacy_media().unwrap().identity());
    let mut cancelled = None;
    app.show_blender_jobs(
        ui.ctx(),
        |id, job| {
            cancelled = Some((id, job));
            true
        },
        || unreachable!(),
    );
    if let Some(cancelled) = cancelled {
        assert_eq!(cancelled, (owner, progress.id));
        app.status = "cancel sent".into();
    }
}

#[test]
fn a_chat_branch_started_before_save_reports_progress_and_cancels_the_exact_job() {
    let dir = TempDirectory::new("blender-agent");
    let mut bench = Bench::on(project());
    let owner = bench.app.focused().legacy_media().unwrap().identity();
    bench
        .app
        .write_project(&dir.path("test.kinewright"))
        .unwrap();
    bench.app.focused_mut().blender.active_job = Some((
        owner,
        super::Progress {
            id: 71,
            completed: 7,
            total: 48,
        },
    ));
    bench.press("Cancel", chat_job);
    assert!(bench.shows("7 / 48"));
    assert_eq!(bench.app.status, "cancel sent");
}

#[test]
fn unpacked_resources_are_named_and_do_not_register_a_scene() {
    let dir = TempDirectory::new("blender-unpacked");
    let mut bench = saved(&dir);
    bench.app.focused_mut().blender.responder = Some(Arc::new(|_, _, _| {
        Ok(Output::Scene(
            scene(),
            SceneInfo {
                unpacked: vec!["Sky.hdr".into(), "Leaves.png".into()],
                ..info()
            },
            None,
        ))
    }));
    bench.app.import_media_path(scene().source_path.into());
    until(&mut bench, "Pack Resources");
    assert!(bench.shows("Sky.hdr") && bench.shows("Leaves.png"));
    assert!(bench.document().blender_scenes.is_empty());
}

#[test]
fn saving_to_the_same_path_preserves_a_pending_import() {
    let dir = TempDirectory::new("blender-save");
    let mut bench = saved(&dir);
    bench.app.focused_mut().blender.responder =
        Some(Arc::new(|_, _, _| Ok(Output::Scene(scene(), info(), None))));
    bench.app.import_media_path(scene().source_path.into());
    let original = bench.app.focused().legacy_media().unwrap().identity();
    bench
        .app
        .write_project(&dir.path("test.kinewright"))
        .unwrap();
    assert_ne!(
        original,
        bench.app.focused().legacy_media().unwrap().identity()
    );
    assert!(bench.app.focused().blender.pending.is_some());
    until(&mut bench, "Test frame");
    assert_eq!(bench.document().blender_scenes, [scene()]);
}

#[test]
fn a_bad_preview_leaves_the_scene_usable_and_the_bin_unchanged() {
    let dir = TempDirectory::new("blender-preview");
    let mut bench = saved(&dir);
    import(
        &mut bench,
        Arc::new(|request, _, _| match request.action {
            Action::Import(..) => Ok(Output::Scene(scene(), info(), Some(true))),
            Action::Render(_, _, Render::Test, true) => Output::preview(
                &kinewright_core::RgbaImage {
                    width: 40,
                    height: 30,
                    pixels: vec![0; 10],
                },
                false,
            ),
            _ => panic!("Unexpected job"),
        }),
    );
    let before = bench.document();
    bench.press("Test frame", dialog);
    until(&mut bench, "Invalid Blender preview");
    assert!(bench.shows("Test frame"));
    assert!(bench.shows("Disable scripts"));
    assert_eq!(bench.document(), before);
}

#[test]
fn allowing_scripts_clears_inspection_warnings_but_keeps_actual_render_warnings() {
    let dir = TempDirectory::new("blender-warnings");
    let mut bench = saved(&dir);
    import(
        &mut bench,
        Arc::new(|request, _, _| {
            let blocked = SceneInfo {
                scripts: true,
                blocked: true,
                ..info()
            };
            Ok(match request.action {
                Action::Import(..) => Output::Scene(scene(), blocked, Some(true)),
                Action::Inspect(_) => Output::Scene(scene(), blocked, Some(false)),
                Action::Scripts(_, allow) => Output::Scripts(allow),
                Action::Render(_, _, Render::Test, true) => {
                    Output::Preview(egui::ColorImage::filled([2, 2], egui::Color32::BLACK), true)
                }
                _ => panic!("Unexpected job"),
            })
        }),
    );
    assert!(bench.shows("Disable scripts"));
    assert!(!bench.shows("Scripts blocked"));
    bench.press("Disable scripts", dialog);
    until(&mut bench, "Allow scripts…");
    bench.app.start_blender(Action::Inspect(scene()));
    until(&mut bench, "Scripts blocked");
    bench.press("Allow scripts…", dialog);
    bench.press("Allow scripts", dialog);
    until(&mut bench, "Disable scripts");
    assert!(!bench.shows("Scripts blocked"));
    bench.press("Test frame", dialog);
    until(&mut bench, "Scripts blocked");
    assert!(bench.shows("Disable scripts"));
}
