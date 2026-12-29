use std::{
    fs,
    time::{Duration, Instant},
};

use eframe::egui;
use kinewright_core::{CompositeId, MAIN_TIMELINE, ModelScreen, Operation, TimeCode};
use kinewright_media::{ModelStore, model_screen_fixture, test_support::TempDirectory};

use crate::{
    app::KinewrightApp,
    graphic_copy_ui::tests::{Bench, button},
    inspector_ui::model_tests::{MODEL, model, model_project},
    shapes_ui::tests::PLATE,
};

const DEMO: CompositeId = CompositeId(1);
const PHONE: CompositeId = CompositeId(2);

fn display(dir: &TempDirectory, legacy: bool, nested: bool) -> (Bench, String) {
    let source = dir.path("Phone.glb");
    fs::write(&source, model_screen_fixture()).unwrap();
    let path = dir.path("edit.kinewright");
    let store = ModelStore::for_project(&path).unwrap();
    let mut doc = model_project();
    doc.resolution = (160, 90);
    let asset = &mut doc.model_assets[0];
    *asset = store.import(&source, asset.id).unwrap();
    let part = asset.parts.as_ref().unwrap()[0].clone();
    if legacy {
        asset.parts = None;
    }
    fs::remove_file(source).unwrap();
    Operation::MakeComposite {
        composite: DEMO,
        name: "Demo".into(),
        clips: vec![PLATE],
    }
    .apply(&mut doc)
    .unwrap();
    if nested {
        Operation::MakeComposite {
            composite: PHONE,
            name: "Insert".into(),
            clips: vec![MODEL],
        }
        .apply(&mut doc)
        .unwrap();
    }
    fs::write(
        &path,
        kinewright_project::serialize_project_document(&doc).unwrap(),
    )
    .unwrap();
    let mut bench = Bench::on(crate::shapes_ui::tests::project());
    bench.app.open_project(&path);
    bench.settle();
    assert_eq!(*bench.document(), doc);
    if nested {
        bench.app.open_shot(PHONE);
        bench.settle();
    }
    bench.app.focused_mut().select_clip(MODEL);
    bench.app.focused_mut().position = TimeCode(30);
    bench.screen.y = 2000.0;
    bind_picture(&mut bench);
    (bench, part)
}

pub(super) fn bind_picture(bench: &mut Bench) {
    bench.show_picture([640, 360]);
    let stamp = bench.app.playback.stamp();
    let at = bench.app.focused().position;
    let presenter = &mut bench.app.presenter;
    presenter.clear();
    presenter.collect(kinewright_core::PreviewFrame {
        at,
        stamp,
        texture: kinewright_core::FrameTexture {
            width: 640,
            height: 360,
            rgba: std::sync::Arc::new(vec![128; 640 * 360 * 4]),
        },
    });
    assert!(presenter.finalize(|| (stamp, None), |_| ()).is_some());
}

pub(super) fn viewer(app: &mut KinewrightApp, ui: &mut egui::Ui) {
    app.end_shape_gestures(ui.ctx());
    app.program_viewer(ui, 420.);
}

pub(super) fn picture(bench: &mut Bench) -> egui::Rect {
    bench.frame(Vec::new(), viewer);
    bench.rect("program_picture").unwrap()
}

fn pick(bench: &mut Bench) {
    let center = picture(bench).center();
    bench.drag(center, center, viewer);
    finish_pick(bench);
    assert!(bench.shows("Show on this part"), "{}", bench.app.status);
    assert!(bench.shows("Display"));
}

fn assign(bench: &mut Bench) {
    bench.press("model_show", KinewrightApp::inspector);
    bench.frame(Vec::new(), KinewrightApp::inspector);
    assert!(bench.rect("model_shot:2").is_none());
    bench.press("model_shot:1", KinewrightApp::inspector);
    bench.settle();
}

#[test]
fn model_screen_click_assigns_and_clears_in_one_undo_per_edit() {
    for nested in [false, true] {
        for legacy in [false, true] {
            let dir = TempDirectory::new("screen-edit");
            let (mut bench, part) = display(&dir, legacy, nested);
            let before = bench.document();
            pick(&mut bench);
            assert_eq!(bench.document(), before);
            assign(&mut bench);
            let shown = bench.document();
            assert_eq!(bench.app.focused().selection.main(), Some(MODEL));
            assert_eq!(
                bench.app.focused().open_timeline(),
                if nested { PHONE } else { MAIN_TIMELINE }
            );
            assert_eq!(
                model(&bench).content.model_screen(),
                Some(&ModelScreen {
                    part: part.clone(),
                    shot: DEMO
                })
            );
            let mut expected = before.model_assets[0].clone();
            expected.parts = Some(vec![part]);
            assert_eq!(shown.model_assets, [expected]);
            if nested {
                assert_eq!(shown.tracks, before.tracks);
            }
            bench.app.undo();
            bench.settle();
            assert_eq!(bench.document(), before);
            bench.app.redo();
            bench.settle();
            assert_eq!(bench.document(), shown);
            bench.frame(Vec::new(), KinewrightApp::inspector);
            assert!(bench.shows("Demo") && bench.shows("Display"));
            bench.press("model_clear", KinewrightApp::inspector);
            bench.settle();
            assert!(model(&bench).content.model_screen().is_none());
            assert_eq!(bench.document().model_assets, shown.model_assets);
            bench.app.undo();
            bench.settle();
            assert_eq!(bench.document(), shown);
        }
    }
}

fn finish_pick(bench: &mut Bench) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while bench.app.focused().models.picking.is_some() {
        bench.settle();
        assert!(Instant::now() < deadline, "{}", bench.app.status);
        std::thread::sleep(Duration::from_millis(10));
    }
    bench.settle();
    bench.frame(Vec::new(), KinewrightApp::inspector);
}

#[test]
fn model_screen_a_drag_or_press_alone_never_starts_a_pick() {
    let dir = TempDirectory::new("screen-gesture");
    let (mut bench, _) = display(&dir, false, false);
    let picture = picture(&mut bench);
    let center = picture.center();
    let before = bench.document();
    bench.frame(vec![egui::Event::PointerMoved(center)], viewer);
    bench.frame(vec![button(center, true)], viewer);
    assert!(bench.app.focused().models.picking.is_none());
    let to = center + egui::vec2(picture.width() / 8., 0.);
    bench.frame(vec![egui::Event::PointerMoved(to)], viewer);
    bench.frame(vec![button(to, false)], viewer);
    assert!(bench.app.focused().models.picking.is_none());
    bench.settle();
    assert_ne!(bench.document(), before);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document(), before);
    let outside = picture.min - egui::vec2(5., 0.);
    bench.drag(outside, outside, viewer);
    assert!(bench.app.focused().models.picking.is_none());
}

#[test]
fn model_screen_a_miss_supersedes_a_blocked_hit_and_a_missing_file_reports_an_error() {
    let dir = TempDirectory::new("screen-miss");
    let (mut bench, _) = display(&dir, true, false);
    let before = bench.document();
    let image = picture(&mut bench);
    let hold = bench.app.focused().legacy_media().unwrap().hold_work();
    bench.drag(image.center(), image.center(), viewer);
    assert!(bench.app.focused().models.picking.is_some());
    hold.wait(1);
    let corner = image.min + egui::Vec2::splat(3.);
    bench.drag(corner, corner, viewer);
    drop(hold);
    finish_pick(&mut bench);
    assert!(!bench.shows("Show on this part"));
    assert_eq!(before, bench.document());
    let store = ModelStore::for_project(&dir.path("edit.kinewright")).unwrap();
    fs::remove_file(store.path_for(&before.model_assets[0].sha256).unwrap()).unwrap();
    bench.drag(image.center(), image.center(), viewer);
    finish_pick(&mut bench);
    assert!(!bench.shows("Show on this part"));
    assert_eq!(before, bench.document());
    assert!(
        bench
            .app
            .focused()
            .incidents
            .read()
            .unwrap()
            .all()
            .any(|incident| incident.observed.to_lowercase().contains("model"))
    );
}

#[test]
fn model_screen_pending_pick_cannot_follow_a_changed_view_or_grant() {
    let dir = TempDirectory::new("screen-stale");
    let (mut bench, _) = display(&dir, true, false);
    for change in [
        "selection",
        "frame",
        "size",
        "revision",
        "update",
        "timeline",
        "project",
        "grant",
    ] {
        bind_picture(&mut bench);
        let center = picture(&mut bench).center();
        let hold = bench.app.focused().legacy_media().unwrap().hold_work();
        bench.drag(center, center, viewer);
        assert!(bench.app.focused().models.picking.is_some());
        hold.wait(1);
        let index = bench.app.focused_project;
        match change {
            "selection" => bench.app.focused_mut().selection = crate::selection::Selection::Empty,
            "frame" => bench.app.focused_mut().position = TimeCode(35),
            "size" => {
                let fps = bench.document().fps;
                bench.app.send_operation(Operation::SetProjectFormat {
                    resolution: (320, 180),
                    fps,
                    keep_shapes: false,
                });
            }
            "revision" => bench.add_marker(),
            "update" => {
                let path = dir.path("Replacement.glb");
                fs::write(&path, kinewright_media::model_fixture()).unwrap();
                let store = ModelStore::for_project(&dir.path("edit.kinewright")).unwrap();
                let old = &bench.document().model_assets[0];
                let asset = store.import(&path, old.id).unwrap();
                assert_ne!(asset.sha256, old.sha256);
                bench
                    .app
                    .send_operation(Operation::UpdateModelAsset { asset });
            }
            "timeline" => bench.app.open_shot(DEMO),
            "project" => bench.app.focus_project(0),
            "grant" => bench.app.focused().source_admission.revoke_legacy_media(),
            _ => unreachable!(),
        }
        bench.settle();
        if change == "size" {
            assert_eq!(bench.document().resolution, (320, 180));
            bench.app.undo();
            bench.settle();
        }
        if change == "update" {
            assert!(bench.document().model_assets[0].parts.is_some());
            bench.app.undo();
            bench.settle();
        }
        if change == "timeline" {
            bench.app.leave_shots();
            bench.settle();
        }
        if change == "project" {
            bench.app.focus_project(index);
        }
        bench.app.focused_mut().select_clip(MODEL);
        bench.app.focused_mut().position = TimeCode(30);
        drop(hold);
        finish_pick(&mut bench);
        assert!(!bench.shows("Show on this part"), "{change}");
        assert!(bench.document().model_assets[0].parts.is_none());
        assert!(model(&bench).content.model_screen().is_none());
    }
}

#[test]
fn model_screen_a_completed_click_survives_moving_the_viewer_to_reach_the_inspector() {
    let dir = TempDirectory::new("screen-scroll");
    let (mut bench, part) = display(&dir, false, false);
    let original = picture(&mut bench);
    let hold = bench.app.focused().legacy_media().unwrap().hold_work();
    bench.drag(original.center(), original.center(), viewer);
    assert!(bench.app.focused().models.picking.is_some());
    hold.wait(1);
    bench.screen.x += 40.;
    assert_ne!(picture(&mut bench), original);
    drop(hold);
    finish_pick(&mut bench);
    assert!(bench.shows("Show on this part"));
    bench.screen.x -= 40.;
    picture(&mut bench);
    assign(&mut bench);
    assert_eq!(
        model(&bench).content.model_screen(),
        Some(&ModelScreen { part, shot: DEMO })
    );
}

#[test]
fn model_screen_click_on_the_playing_handle_keeps_the_frame_it_pauses() {
    let dir = TempDirectory::new("screen-pause");
    let (mut bench, part) = display(&dir, false, false);
    let center = picture(&mut bench).center();
    let frame = bench.app.focused().position;
    bench.frame(vec![egui::Event::PointerMoved(center)], viewer);
    bench.app.playing = true;
    bench.frame(vec![button(center, true)], viewer);
    assert!(!bench.app.playing);
    assert_eq!(bench.app.focused().position, frame);
    bench.frame(vec![button(center, false)], viewer);
    finish_pick(&mut bench);
    assert!(bench.shows("Show on this part"));
    assign(&mut bench);
    assert_eq!(
        model(&bench).content.model_screen(),
        Some(&ModelScreen { part, shot: DEMO })
    );
}

#[test]
fn model_screen_a_replaced_picture_cannot_accept_a_press_at_the_same_frame() {
    let dir = TempDirectory::new("screen-epoch");
    let (mut bench, _) = display(&dir, false, false);
    let point = picture(&mut bench).center();
    let at = bench.app.focused().position;
    bench.app.seek_to(at);
    let shown = bench.app.presenter.bound().unwrap();
    assert!(!shown.stale && shown.at == at);
    assert_ne!(shown.stamp.epoch, bench.app.playback.stamp().epoch);
    bench.drag(point, point, viewer);
    assert!(bench.app.focused().models.picking.is_none());
    bench.app.presenter.clear();
    bench.drag(point, point, viewer);
    assert!(bench.app.focused().models.picking.is_none());
    bind_picture(&mut bench);
    pick(&mut bench);
}

#[test]
fn model_screen_batch_refusal_shows_the_part_name_without_the_digest() {
    let dir = TempDirectory::new("screen-rejection");
    let (mut bench, _) = display(&dir, false, false);
    let before = bench.document();
    let expected = bench.app.focused().revision;
    let command = kinewright_core::Command::DoBatchIfRevision {
        expected,
        operations: vec![Operation::SetModelScreen {
            clip: MODEL,
            screen: Some(ModelScreen {
                part: format!("Gone#{}", "a".repeat(32)),
                shot: DEMO,
            }),
        }],
    };
    bench
        .app
        .focused_mut()
        .send_manual_to(MAIN_TIMELINE, command, None)
        .unwrap();
    bench.settle();
    assert_eq!(bench.document(), before);
    assert!(
        bench
            .app
            .focused()
            .incidents
            .read()
            .unwrap()
            .all()
            .any(|event| event.observed
                == format!("Edit 1 failed. Missing model part “Gone” on clip {MODEL}."))
    );
}
