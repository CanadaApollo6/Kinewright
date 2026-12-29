use std::{
    fs,
    time::{Duration, Instant},
};

use eframe::egui;
use kinewright_core::{CompositeId, ModelCamera, ModelScreen, Operation, TimeCode};
use kinewright_media::{ModelStore, model_camera_fixture, test_support::TempDirectory};

use super::screen_tests::{bind_picture, picture, viewer};
use crate::{
    app::KinewrightApp,
    graphic_copy_ui::tests::Bench,
    inspector_ui::model_tests::{MODEL, enter, key, model, model_project},
    shapes_ui::tests::PLATE,
};

pub(super) const DEMO: CompositeId = CompositeId(1);
const INSERT: CompositeId = CompositeId(2);

pub(super) fn camera_bench(dir: &TempDirectory, legacy: bool, nested: bool) -> (Bench, String) {
    camera_scene(dir, legacy, nested, |_| {})
}

pub(super) fn camera_scene(
    dir: &TempDirectory,
    legacy: bool,
    nested: bool,
    prepare: impl FnOnce(&mut kinewright_core::Document),
) -> (Bench, String) {
    let path = dir.path("edit.kinewright");
    let source = dir.path("Display.glb");
    fs::write(&source, model_camera_fixture()).unwrap();
    let store = ModelStore::for_project(&path).unwrap();
    let mut doc = model_project();
    let asset = &mut doc.model_assets[0];
    *asset = store.import(&source, asset.id).unwrap();
    fs::remove_file(source).unwrap();
    let camera = asset.cameras.as_ref().unwrap()[0].clone();
    let part = asset.parts.as_ref().unwrap()[0].clone();
    if legacy {
        asset.cameras = None;
    }
    Operation::MakeComposite {
        composite: DEMO,
        name: "Demo".into(),
        clips: vec![PLATE],
    }
    .apply(&mut doc)
    .unwrap();
    Operation::SetModelScreen {
        clip: MODEL,
        screen: Some(ModelScreen { part, shot: DEMO }),
    }
    .apply(&mut doc)
    .unwrap();
    if nested {
        Operation::MakeComposite {
            composite: INSERT,
            name: "Insert".into(),
            clips: vec![MODEL],
        }
        .apply(&mut doc)
        .unwrap();
    }
    prepare(&mut doc);
    fs::write(
        &path,
        kinewright_project::serialize_project_document(&doc).unwrap(),
    )
    .unwrap();
    let bench = open_camera_scene(dir, nested);
    assert_eq!(*bench.document(), doc);
    (bench, camera)
}

pub(super) fn open_camera_scene(dir: &TempDirectory, nested: bool) -> Bench {
    let mut bench = Bench::on(crate::shapes_ui::tests::project());
    bench.app.open_project(&dir.path("edit.kinewright"));
    bench.settle();
    if nested {
        bench.app.open_shot(INSERT);
        bench.settle();
    }
    bench.app.focused_mut().select_clip(MODEL);
    bench.app.focused_mut().position = TimeCode(30);
    bench.screen.y = 2500.;
    bind_picture(&mut bench);
    bench
}

pub(super) fn choose_dolly(bench: &mut Bench) {
    let before = bench.document();
    bench.press("model_camera", KinewrightApp::inspector);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        bench.settle();
        bench.frame(Vec::new(), KinewrightApp::inspector);
        if bench.shows("Dolly") {
            break;
        }
        assert!(Instant::now() < deadline, "{}", bench.app.status);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(before, bench.document());
    bench.press("model_camera_file:0", KinewrightApp::inspector);
    bench.settle();
}

#[test]
fn model_camera_file_and_reset_keep_screen_and_shutter_on_both_timelines() {
    for nested in [false, true] {
        for legacy in [false, true] {
            let dir = TempDirectory::new("camera-edit");
            let (mut bench, camera) = camera_bench(&dir, legacy, nested);
            bench.press("model_shutter", KinewrightApp::inspector);
            bench.settle();
            enter(&mut bench, "shutter_degrees", "120");
            key(&mut bench, "shutter_degrees");
            bench.press("model_floor", KinewrightApp::inspector);
            bench.settle();
            let before = bench.document();
            let previous = model(&bench).clone();
            choose_dolly(&mut bench);
            assert_eq!(
                model(&bench).content.model_camera(),
                Some(&ModelCamera::File {
                    key: camera.clone()
                })
            );
            let selected = bench.document();
            let mut updated = before.model_assets[0].clone();
            updated.cameras = Some(vec![camera]);
            assert_eq!(selected.model_assets, [updated]);
            assert_eq!(
                model(&bench).content.model_screen(),
                previous.content.model_screen()
            );
            assert_eq!(model(&bench).effects, previous.effects);
            if nested {
                assert_eq!(selected.tracks, before.tracks);
            }
            bench.app.undo();
            bench.settle();
            assert_eq!(bench.document(), before);
            bench.app.redo();
            bench.settle();
            assert_eq!(bench.document(), selected);
            bench.frame(Vec::new(), KinewrightApp::inspector);
            assert!(bench.shows("Dolly"));
            assert!(bench.rect("lens_mm").is_none());
            assert!(bench.rect("tilt_tenths").is_some());
            bench.press("model_camera", KinewrightApp::inspector);
            bench.press("model_camera_fitted", KinewrightApp::inspector);
            bench.settle();
            assert_eq!(model(&bench), &previous);
            bench.app.undo();
            bench.settle();
            assert_eq!(bench.document(), selected);
        }
    }
}

#[test]
fn model_camera_clip_copy_preserves_camera_screen_and_keyed_shutter() {
    let dir = TempDirectory::new("camera-copy");
    let (mut bench, _) = camera_bench(&dir, false, true);
    bench.press("model_shutter", KinewrightApp::inspector);
    bench.settle();
    enter(&mut bench, "shutter_degrees", "90");
    key(&mut bench, "shutter_degrees");
    choose_dolly(&mut bench);
    let before = bench.document();
    let source = model(&bench).clone();
    assert!(bench.app.copy_selected_clips(&egui::Context::default()));
    bench.app.focused_mut().position = TimeCode(65);
    bench
        .app
        .paste_clips_at_playhead(kinewright_core::ThreePointMode::Overwrite);
    bench.settle();
    let view = bench.app.focused().view();
    let copy = view
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.id != MODEL && clip.content.model_asset().is_some())
        .unwrap();
    assert_eq!(copy.content, source.content);
    assert_eq!(copy.effects, source.effects);
    assert_eq!(bench.document().tracks, before.tracks);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
}

#[test]
fn model_camera_legacy_discovery_drops_a_result_after_selection_revision_or_grant_changes() {
    for change in ["selection", "revision", "grant"] {
        let dir = TempDirectory::new("camera-stale");
        let (mut bench, _) = camera_bench(&dir, true, false);
        let hold = bench.app.focused().legacy_media().unwrap().hold_work();
        bench.press("model_camera", KinewrightApp::inspector);
        bench.frame(Vec::new(), KinewrightApp::inspector);
        assert!(bench.app.focused().models.discovering.is_some());
        hold.wait(1);
        match change {
            "selection" => bench.app.focused_mut().selection = crate::selection::Selection::Empty,
            "revision" => bench.add_marker(),
            "grant" => bench.app.focused().source_admission.revoke_legacy_media(),
            _ => unreachable!(),
        }
        bench.settle();
        let before = bench.document();
        drop(hold);
        let deadline = Instant::now() + Duration::from_secs(10);
        while bench.app.focused().models.discovering.is_some() {
            bench.settle();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(bench.app.focused().models.cameras.is_none());
        assert!(before.model_assets[0].cameras.is_none());
        assert_eq!(bench.document(), before);
        assert!(model(&bench).content.model_camera().is_none());
    }
}

#[test]
fn model_camera_matched_ring_turns_room_y_and_light_changes_only_the_dragged_angle() {
    use kinewright_core::{MatchedCamera, ModelLook, model_effect};
    for nested in [true, false] {
        let dir = TempDirectory::new("camera-handles");
        let (mut bench, _) = camera_bench(&dir, false, nested);
        bench.press("model_floor", KinewrightApp::inspector);
        bench.settle();
        bench.app.send_operation(Operation::SetModelCamera {
            clip: MODEL,
            camera: Some(ModelCamera::Matched(MatchedCamera {
                lens_um: 36_000,
                tilt_mdeg: 23_000,
                yaw_mdeg: 37_000,
                roll_mdeg: 8_000,
                center_x_ppm: 500_000,
                center_y_ppm: 500_000,
            })),
        });
        bench.settle();
        bench.frame(Vec::new(), KinewrightApp::inspector);
        assert!(bench.shows("Matched"));
        assert!(bench.rect("lens_mm").is_none());
        assert!(bench.rect("tilt_tenths").is_none());
        key(&mut bench, "light_elevation_tenths");
        bench.app.focused_mut().position = TimeCode(35);
        bind_picture(&mut bench);
        let before = bench.document();
        picture(&mut bench);
        let ring = bench.rect("model_ring").unwrap();
        bench.drag(ring.right_center(), ring.center_top(), viewer);
        bench.settle();
        let turned = bench.document();
        assert_eq!(
            ModelLook::at(model(&bench), TimeCode(15)),
            ModelLook {
                rotation_y_tenths: 900,
                ..ModelLook::default()
            }
        );
        picture(&mut bench);
        let light = bench.rect("model_light").unwrap().center();
        bench.drag(light, light + egui::vec2(-8., 0.), viewer);
        bench.settle();
        let look = ModelLook::at(model(&bench), TimeCode(15));
        assert!(look.light_azimuth_tenths < ModelLook::default().light_azimuth_tenths);
        assert_eq!(
            model_effect(model(&bench)).unwrap().keyframes["light_elevation_tenths"]
                .keyframes
                .len(),
            1
        );
        for expected in [turned, before] {
            bench.app.undo();
            bench.settle();
            assert_eq!(bench.document(), expected);
        }
    }
}

#[test]
fn model_camera_legacy_discovery_refuses_a_modified_saved_glb() {
    let dir = TempDirectory::new("camera-digest");
    let (mut bench, _) = camera_bench(&dir, true, false);
    let before = bench.document();
    let store = ModelStore::for_project(&dir.path("edit.kinewright")).unwrap();
    let path = store.path_for(&before.model_assets[0].sha256).unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(path, kinewright_media::model_screen_fixture()).unwrap();
    bench.press("model_camera", KinewrightApp::inspector);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        bench.settle();
        bench.frame(Vec::new(), KinewrightApp::inspector);
        if bench.shows("Retry") {
            break;
        }
        assert!(Instant::now() < deadline, "{}", bench.app.status);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(bench.rect("model_camera_file:0").is_none());
    assert_eq!(bench.document(), before);
}

#[test]
fn model_camera_fast_light_click_never_requests_a_surface_pick() {
    use crate::graphic_copy_ui::tests::button;
    let dir = TempDirectory::new("camera-click");
    let (mut bench, _) = camera_bench(&dir, false, false);
    let before = bench.document();
    picture(&mut bench);
    let light = bench.rect("model_light").unwrap().center();
    bench.frame(vec![egui::Event::PointerMoved(light)], viewer);
    bench.frame(vec![button(light, true), button(light, false)], viewer);
    assert!(bench.app.focused().models.picking.is_none());
    assert!(bench.app.focused().models.pick.is_none());
    bench.settle();
    assert_eq!(bench.document(), before);
}
