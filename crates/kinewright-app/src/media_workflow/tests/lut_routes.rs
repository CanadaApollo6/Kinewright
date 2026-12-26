use super::*;
use crate::app::in1_tests::{in1_drain_core, in1_harness, in1_shutdown};
use crate::ix1_tests::{click_text, layout_text_position};
use kinewright_core::{ColorContext, Event};

fn drop_files(app: &mut KinewrightApp, ctx: &egui::Context, paths: &[PathBuf]) {
    let input = egui::RawInput {
        dropped_files: paths
            .iter()
            .map(|path| egui::DroppedFile {
                path: Some(path.clone()),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |ui| app.handle_look_drop_input(ui.ctx()));
}

fn import_app(dir: &TempDirectory, hdr: bool) -> (KinewrightApp, egui::Context) {
    let mut document = import_document(vec![]);
    if hdr {
        document.color_context = ColorContext::hdr_rec2020();
    }
    app_with_store(dir, document)
}

fn app_with_store(dir: &TempDirectory, document: Document) -> (KinewrightApp, egui::Context) {
    let (mut app, _engine) = in1_harness(document);
    app.focused_mut().lut_store =
        Some(LutStore::for_project(&dir.path("shot.kinewright")).unwrap());
    let ctx = egui::Context::default();
    theme::install(&ctx);
    (app, ctx)
}

fn cube(dir: &TempDirectory, name: &str) -> PathBuf {
    let path = dir.path(name);
    std::fs::write(
        &path,
        "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n",
    )
    .unwrap();
    path
}

fn choose(app: &mut KinewrightApp, ctx: &egui::Context, name: &str, choice: &str) {
    let mut draw = |ui: &mut egui::Ui| app.show_lut_import_choice(ui.ctx());
    let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let output = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let labels = theme::painted_text(&output);
    assert!(labels.iter().any(|line| line.contains(name)), "{labels:?}");
    let at = layout_text_position(&output, |text| text == choice);
    click_text(ctx, at, egui::PointerButton::Primary, draw);
}

use tests::finish;

#[test]
fn hdr_drop_waits_for_a_choice_before_starting_a_worker() {
    let dir = TempDirectory::new("hdr-lut-drop");
    let (mut app, ctx) = import_app(&dir, true);
    drop_files(
        &mut app,
        &ctx,
        &[cube(&dir, "one.cube"), cube(&dir, "two.CUBE")],
    );
    assert_eq!(app.lut_worker_pending, 0);
    choose(&mut app, &ctx, "one.cube", "Authored in Rec.709");
    choose(&mut app, &ctx, "two.CUBE", "Cancel");
    assert_eq!(app.lut_worker_pending, 0);
    assert!(!app.focused().lut_store.as_ref().unwrap().root().exists());
    assert!(
        app.focused()
            .core
            .export_history()
            .unwrap()
            .history()
            .undo
            .is_empty()
    );
    in1_shutdown(&mut app);
}

#[test]
fn mixed_drop_preserves_spaces_and_order_with_one_undo() {
    let dir = TempDirectory::new("hdr-lut-mixed");
    let (mut app, ctx) = import_app(&dir, true);
    app.focused_mut().selected_clip = Some(ClipId(10));
    let before = Arc::clone(&app.focused().document);
    drop_files(
        &mut app,
        &ctx,
        &[cube(&dir, "one.cube"), cube(&dir, "two.CUBE")],
    );
    choose(&mut app, &ctx, "one.cube", "Authored in Rec.2020");
    choose(&mut app, &ctx, "two.CUBE", "Authored in Rec.709");
    let after = finish(&mut app);
    after.validate().unwrap();
    let assets = &after.lut_assets;
    assert_eq!(assets.len(), 2, "{}", app.status);
    assert_eq!(assets[0].authored_space, WorkingSpace::Hdr2020);
    assert_eq!(assets[1].authored_space, WorkingSpace::Sdr709);
    assert_ne!(assets[0].id, assets[1].id);
    assert_eq!(assets[0].sha256, assets[1].sha256);
    let nodes = &after.clip(ClipId(10)).unwrap().effects;
    assert_eq!(nodes.len(), 2);
    for (asset, effect) in assets.iter().zip(nodes) {
        assert_eq!(asset.id, LutNodeParams::from_effect(effect).lut_asset_id);
    }
    let Event::DocumentChanged { doc, .. } = app.focused().core.request(Command::Undo).unwrap()
    else {
        panic!("Undo failed");
    };
    assert_eq!(doc, before);
    in1_shutdown(&mut app);
}

#[test]
fn sdr_drop_without_selection_registers_709_immediately() {
    let dir = TempDirectory::new("sdr-lut-drop");
    let (mut app, ctx) = import_app(&dir, false);
    drop_files(&mut app, &ctx, &[cube(&dir, "one.cube")]);
    let after = finish(&mut app);
    assert_eq!(after.lut_assets[0].authored_space, WorkingSpace::Sdr709);
    assert!(after.clip(ClipId(10)).unwrap().effects.is_empty());
    in1_shutdown(&mut app);
}

#[test]
fn immediate_undo_does_not_stall_the_next_look_import() {
    let dir = TempDirectory::new("lut-immediate-undo");
    let (mut app, ctx) = import_app(&dir, false);
    drop_files(&mut app, &ctx, &[cube(&dir, "first.cube")]);
    assert_eq!(finish(&mut app).lut_assets.len(), 1);
    assert!(app.lut_import_reservation.is_some());
    let reply = app.focused().core.request(Command::Undo).unwrap();
    assert!(matches!(reply, Event::DocumentChanged { .. }));
    app.poll_background(&ctx);
    assert!(app.focused().document.lut_assets.is_empty());
    assert!(app.lut_import_reservation.is_none());
    drop_files(&mut app, &ctx, &[cube(&dir, "second.cube")]);
    poll_until(&mut app, &ctx, |app| {
        app.focused().document.lut_assets.len() == 1
    });
    assert_eq!(
        app.focused()
            .core
            .export_history()
            .unwrap()
            .history()
            .undo
            .len(),
        1
    );
    in1_shutdown(&mut app);
}

#[test]
fn a_stale_hdr_choice_cannot_import_into_a_new_context() {
    let dir = TempDirectory::new("hdr-lut-cancel");
    let (mut app, ctx) = import_app(&dir, true);
    let path = cube(&dir, "one.cube");
    for change in 0..3 {
        app.focused_mut().selected_clip = Some(ClipId(10));
        drop_files(&mut app, &ctx, std::slice::from_ref(&path));
        match change {
            0 => app.focused_mut().selected_clip = None,
            1 => app.focused_mut().id += 1,
            _ => {
                let changed = app
                    .focused()
                    .core
                    .request(Command::Do(Operation::SetClipEnabled {
                        clip: ClipId(10),
                        enabled: false,
                    }))
                    .unwrap();
                assert!(matches!(changed, Event::DocumentChanged { .. }));
                in1_drain_core(&mut app, 0);
            }
        }
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.show_lut_import_choice(ui.ctx());
        });
        assert!(theme::painted_text(&output).is_empty());
        assert!(app.lut_import_choice.is_none());
        assert_eq!(app.lut_worker_pending, 0);
    }
    in1_shutdown(&mut app);
}

#[test]
fn changing_selection_or_revision_before_worker_results_refuses_the_edit() {
    let dir = TempDirectory::new("hdr-lut-stale");
    let (mut app, ctx) = import_app(&dir, true);
    for change_selection in [true, false] {
        app.focused_mut().selected_clip = Some(ClipId(10));
        drop_files(&mut app, &ctx, &[cube(&dir, "one.cube")]);
        choose(&mut app, &ctx, "one.cube", "Authored in Rec.2020");
        if change_selection {
            app.focused_mut().selected_clip = None;
        } else {
            let changed = app
                .focused()
                .core
                .request(Command::Do(Operation::SetColorContext {
                    color_context: ColorContext::sdr_rec709(),
                }))
                .unwrap();
            assert!(matches!(changed, Event::DocumentChanged { .. }));
        }
        assert!(finish(&mut app).lut_assets.is_empty());
        assert_eq!(app.lut_import_reservation.is_some(), !change_selection);
        poll_until(&mut app, &ctx, |app| app.lut_import_reservation.is_none());
    }
    drop_files(&mut app, &ctx, &[cube(&dir, "retry.cube")]);
    poll_until(&mut app, &ctx, |app| {
        app.focused().document.lut_assets.len() == 1 && app.lut_import_reservation.is_none()
    });
    assert_eq!(app.focused().document.lut_assets[0].title, "retry");
    in1_shutdown(&mut app);
}

#[test]
fn look_menu_and_browser_import_the_declared_space() {
    for browser in [false, true] {
        let dir = TempDirectory::new("hdr-lut-picker");
        let (mut app, ctx) = import_app(&dir, true);
        let path = cube(&dir, "picked.cube");
        let pick = || Some(path.clone());
        if browser {
            app.focused_mut().selected_clip = Some(ClipId(10));
            app.open_look_browser(ClipId(10), None);
        }
        let mut draw = |ui: &mut egui::Ui| {
            if browser {
                app.look_browser(ui.ctx(), pick);
            } else {
                app.look_menu(ui, pick);
            }
            app.show_lut_import_choice(ui.ctx());
        };
        let labels = if browser {
            &["Import LUT…"][..]
        } else {
            &["Look", "Import LUT…"][..]
        };
        for label in labels {
            let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
            let output = ctx.run_ui(egui::RawInput::default(), &mut draw);
            let pos = layout_text_position(&output, |text| text == *label);
            click_text(&ctx, pos, egui::PointerButton::Primary, &mut draw);
        }
        assert_eq!(app.lut_worker_pending, 0);
        choose(&mut app, &ctx, "picked.cube", "Authored in Rec.2020");
        let after = finish(&mut app);
        assert_eq!(after.lut_assets[0].authored_space, WorkingSpace::Hdr2020);
        assert_eq!(
            after.clip(ClipId(10)).unwrap().effects.len(),
            usize::from(browser)
        );
        in1_shutdown(&mut app);
    }
}

#[test]
fn an_sdr_default_cannot_cross_an_hdr_switch() {
    for drain in [false, true] {
        let dir = TempDirectory::new("sdr-lut-switch");
        let (mut app, ctx) = import_app(&dir, false);
        drop_files(&mut app, &ctx, &[cube(&dir, "one.cube")]);
        let changed = app
            .focused()
            .core
            .request(Command::Do(Operation::SetColorContext {
                color_context: ColorContext::hdr_rec2020(),
            }))
            .unwrap();
        assert!(matches!(changed, Event::DocumentChanged { .. }));
        if drain {
            in1_drain_core(&mut app, 0);
        }
        let after = finish(&mut app);
        assert_eq!(after.color_context, ColorContext::hdr_rec2020());
        assert!(after.lut_assets.is_empty());
        assert_eq!(app.lut_import_reservation.is_some(), !drain);
        poll_until(&mut app, &ctx, |app| app.lut_import_reservation.is_none());
        in1_shutdown(&mut app);
    }
}

#[test]
fn a_bad_second_cube_reports_the_failure_and_keeps_the_others() {
    let dir = TempDirectory::new("hdr-lut-bad");
    let (mut app, ctx) = import_app(&dir, true);
    let bad = dir.path("bad.cube");
    std::fs::write(&bad, "LUT_3D_SIZE 2\n").unwrap();
    let before = Arc::clone(&app.focused().document);
    drop_files(
        &mut app,
        &ctx,
        &[cube(&dir, "one.cube"), bad, cube(&dir, "third.cube")],
    );
    choose(&mut app, &ctx, "one.cube", "Authored in Rec.2020");
    choose(&mut app, &ctx, "bad.cube", "Authored in Rec.709");
    choose(&mut app, &ctx, "third.cube", "Authored in Rec.709");
    let after = finish(&mut app);
    assert_eq!(after.lut_assets.len(), 2);
    assert_eq!(after.lut_assets[0].authored_space, WorkingSpace::Hdr2020);
    assert_eq!(after.lut_assets[1].authored_space, WorkingSpace::Sdr709);
    assert!(app.status.contains("1 failed"));
    let [failure] = app.pending_observations.as_slice() else {
        panic!("expected one look import failure");
    };
    assert!(failure.observed.contains("bad.cube"));
    assert!(matches!(
        failure.evidence,
        IncidentEvidence::MediaError { .. }
    ));
    app.route_incidents();
    assert_eq!(app.open_incident_count(), 1);
    let Event::DocumentChanged { doc, .. } = app.focused().core.request(Command::Undo).unwrap()
    else {
        panic!("Undo failed");
    };
    assert_eq!(doc, before);
    in1_shutdown(&mut app);
}

fn poll_until(app: &mut KinewrightApp, ctx: &egui::Context, done: impl Fn(&KinewrightApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.poll_background(ctx);
        if done(app) {
            return;
        }
        assert!(Instant::now() < deadline, "{}", app.status);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_second_drop_while_choosing_keeps_both_cubes() {
    let dir = TempDirectory::new("hdr-lut-second");
    let (mut app, ctx) = import_app(&dir, true);
    drop_files(&mut app, &ctx, &[cube(&dir, "one.cube")]);
    drop_files(&mut app, &ctx, &[cube(&dir, "two.cube")]);
    choose(&mut app, &ctx, "one.cube", "Authored in Rec.2020");
    choose(&mut app, &ctx, "two.cube", "Authored in Rec.709");
    let after = finish(&mut app);
    assert_eq!(after.lut_assets.len(), 2);
    in1_shutdown(&mut app);
}

#[test]
fn a_png_published_before_choosing_does_not_cancel_a_generic_cube() {
    let dir = TempDirectory::new("hdr-lut-mixed-png");
    let mut document = import_document(vec![]);
    document.color_context = ColorContext::hdr_rec2020();
    document.media_pool.clear();
    document.tracks[0].clips.clear();
    document.duration = TimeCode::ZERO;
    let (mut app, ctx) = app_with_store(&dir, document);
    for (index, name) in ["one", "two"].into_iter().enumerate() {
        let png = dir.path(&format!("{name}.png"));
        let color = if index == 0 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        };
        image::RgbaImage::from_pixel(32, 32, image::Rgba(color))
            .save(&png)
            .unwrap();
        drop_files(&mut app, &ctx, &[png, cube(&dir, &format!("{name}.cube"))]);
        poll_until(&mut app, &ctx, |app| {
            app.focused().document.tracks[0].clips.len() == index + 1
        });
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.show_lut_import_choice(ui.ctx());
        });
        assert!(
            app.lut_import_choice.is_some(),
            "PNG {name} cancelled the pending cube"
        );
    }
    let before = Arc::clone(&app.focused().document);
    assert_eq!(before.media_pool.len(), 2);
    choose(&mut app, &ctx, "one.cube", "Authored in Rec.2020");
    choose(&mut app, &ctx, "two.cube", "Authored in Rec.709");
    poll_until(&mut app, &ctx, |app| {
        app.focused().document.lut_assets.len() == 2 && app.lut_import_reservation.is_none()
    });
    let project = app.focused();
    let assets = &project.document.lut_assets;
    assert_eq!(assets[0].authored_space, WorkingSpace::Hdr2020);
    assert_eq!(assets[1].authored_space, WorkingSpace::Sdr709);
    assert_eq!(project.lut_library.len(), 2);
    for asset in assets {
        assert!(project.lut_library.get(asset.id).is_some());
        assert_eq!(
            project.lut_availability[&asset.id].kind,
            kinewright_core::LutAvailabilityKind::Verified
        );
    }
    assert_eq!(project.document.tracks, before.tracks);
    let Event::DocumentChanged { doc, .. } = project.core.request(Command::Undo).unwrap() else {
        panic!("Undo failed");
    };
    assert_eq!(doc, before);
    in1_shutdown(&mut app);
}

#[test]
fn a_new_project_never_inherits_the_previous_drop() {
    let dir = TempDirectory::new("hdr-lut-first-project");
    let other_dir = TempDirectory::new("hdr-lut-next-project");
    let (mut app, ctx) = import_app(&dir, true);
    let (mut other, _) = import_app(&other_dir, true);
    other.focused_mut().id = app.focused().id + 1;
    app.projects.push(other.projects.pop().unwrap());
    drop_files(&mut app, &ctx, &[cube(&dir, "before.cube")]);
    app.focused_project = 1;
    drop_files(&mut app, &ctx, &[cube(&other_dir, "after.cube")]);
    assert!(app.status.contains("cancelled"), "{}", app.status);
    choose(&mut app, &ctx, "after.cube", "Authored in Rec.709");
    let after = finish(&mut app);
    assert_eq!(after.lut_assets.len(), 1);
    assert_eq!(after.lut_assets[0].title, "after");
    assert!(!app.projects[0].lut_store.as_ref().unwrap().root().exists());
    in1_shutdown(&mut app);
}

#[test]
fn a_png_and_later_cube_keep_the_original_selected_media_clip() {
    let dir = TempDirectory::new("hdr-lut-selected-png");
    let mut document = import_document(vec![]);
    document.color_context = ColorContext::hdr_rec2020();
    document.media_pool[0].id = AssetId(77);
    document.tracks[0].clips[0].asset = AssetId(77);
    let (mut app, ctx) = app_with_store(&dir, document);
    app.focused_mut().selected_clip = Some(ClipId(10));
    let png = dir.path("sibling.png");
    image::RgbaImage::new(32, 32).save(&png).unwrap();
    drop_files(&mut app, &ctx, &[png, cube(&dir, "one.cube")]);
    poll_until(&mut app, &ctx, |app| {
        app.focused().document.tracks[0].clips.len() == 2
    });
    let before = Arc::clone(&app.focused().document);
    assert_eq!(app.selected_media_clip(), Some(ClipId(10)));
    // Drop again after publication, before the pending modal draws that frame.
    drop_files(&mut app, &ctx, &[cube(&dir, "two.cube")]);
    choose(&mut app, &ctx, "one.cube", "Authored in Rec.2020");
    choose(&mut app, &ctx, "two.cube", "Authored in Rec.709");
    poll_until(&mut app, &ctx, |app| {
        app.focused().document.lut_assets.len() == 2
    });
    let project = app.focused();
    let assets = &project.document.lut_assets;
    let effects = &project.document.clip(ClipId(10)).unwrap().effects;
    assert_eq!(effects.len(), 2);
    assert_eq!(assets[0].authored_space, WorkingSpace::Hdr2020);
    assert_eq!(assets[1].authored_space, WorkingSpace::Sdr709);
    for (effect, asset) in effects.iter().zip(assets) {
        assert_eq!(LutNodeParams::from_effect(effect).lut_asset_id, asset.id);
        assert!(project.lut_library.get(asset.id).is_some());
    }
    assert_eq!(
        project.document.tracks[0].clips[1],
        before.tracks[0].clips[1]
    );
    let Event::DocumentChanged { doc, .. } = project.core.request(Command::Undo).unwrap() else {
        panic!("Undo failed");
    };
    assert_eq!(doc, before);
    in1_shutdown(&mut app);
}

#[test]
fn a_new_selection_cannot_receive_the_previous_clips_drop() {
    let dir = TempDirectory::new("hdr-lut-next-clip");
    let mut document = import_document(vec![]);
    document.color_context = ColorContext::hdr_rec2020();
    let mut second = document.tracks[0].clips[0].clone();
    second.id = ClipId(11);
    second.timeline_start = TimeCode(24);
    document.tracks[0].clips.push(second);
    document.duration = TimeCode(48);
    let (mut app, ctx) = app_with_store(&dir, document);
    app.focused_mut().selected_clip = Some(ClipId(10));
    drop_files(&mut app, &ctx, &[cube(&dir, "previous.cube")]);
    app.focused_mut().selected_clip = Some(ClipId(11));
    drop_files(&mut app, &ctx, &[cube(&dir, "next.cube")]);
    assert!(app.status.contains("cancelled"), "{}", app.status);
    choose(&mut app, &ctx, "next.cube", "Authored in Rec.2020");
    let after = finish(&mut app);
    assert_eq!(after.lut_assets.len(), 1);
    assert_eq!(after.lut_assets[0].title, "next");
    assert!(after.clip(ClipId(10)).unwrap().effects.is_empty());
    assert_eq!(after.clip(ClipId(11)).unwrap().effects.len(), 1);
    in1_shutdown(&mut app);
}

#[test]
fn a_finished_worker_requires_the_same_target_across_published_revisions() {
    for change_target in [false, true] {
        let dir = TempDirectory::new("hdr-lut-worker-target");
        let (mut app, ctx) = import_app(&dir, true);
        app.focused_mut().selected_clip = Some(ClipId(10));
        drop_files(&mut app, &ctx, &[cube(&dir, "one.cube")]);
        choose(&mut app, &ctx, "one.cube", "Authored in Rec.709");
        let operation = if change_target {
            Operation::SetClipEnabled {
                clip: ClipId(10),
                enabled: false,
            }
        } else {
            let mut asset = app.focused().document.media_pool[0].clone();
            asset.id = AssetId(2);
            asset.path = dir.path("sibling.mov");
            Operation::AddAsset { asset }
        };
        let changed = app.focused().core.request(Command::Do(operation)).unwrap();
        assert!(matches!(changed, Event::DocumentChanged { .. }));
        in1_drain_core(&mut app, 0);
        let after = finish(&mut app);
        let clip = after.clip(ClipId(10)).unwrap();
        assert_eq!(clip.enabled, !change_target);
        assert_eq!(after.lut_assets.len(), usize::from(!change_target));
        assert_eq!(clip.effects.len(), usize::from(!change_target));
        in1_shutdown(&mut app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn finish(app: &mut KinewrightApp) -> Arc<Document> {
        let response = app
            .lut_import_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        app.handle_lut_import_response(response);
        let history = app.focused().core.export_history().unwrap();
        assert_eq!(app.lut_worker_pending, 0);
        Arc::clone(&history.history().document)
    }

    #[test]
    fn locate_and_replace_keep_the_declared_space_without_prompting() {
        let dir = TempDirectory::new("hdr-lut-repair");
        let (mut app, ctx) = import_app(&dir, true);
        app.focused_mut().selected_clip = Some(ClipId(10));
        let path = cube(&dir, "wide.cube");
        drop_files(&mut app, &ctx, std::slice::from_ref(&path));
        choose(&mut app, &ctx, "wide.cube", "Authored in Rec.2020");
        let first = finish(&mut app);
        in1_drain_core(&mut app, 0);
        app.poll_lut_workers();
        let original = &first.lut_assets[0];
        let empty_store = LutStore::for_project(&dir.path("moved.kinewright")).unwrap();
        app.focused_mut().lut_store = Some(empty_store.clone());
        app.start_lut_restore(original, path);
        let restored = app
            .lut_restore_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert!(restored.result.is_ok());
        app.handle_lut_restore_response(restored);
        assert!(app.lut_import_choice.is_none());
        assert!(empty_store.path_for(&original.sha256).unwrap().is_file());
        let before = app.focused().core.export_history().unwrap();
        assert_eq!(before.history().document, first);
        let effect = &first.clip(ClipId(10)).unwrap().effects[0];
        let target = LutReplacement::sample(ClipId(10), effect, TimeCode::ZERO);
        let replacement = cube(&dir, "replacement.cube");
        app.start_lut_import(
            replacement,
            LutImportIntent::Retarget {
                target,
                expected: app.focused().revision,
            },
        );
        assert!(app.lut_import_choice.is_none());
        let after = finish(&mut app);
        assert_eq!(after.lut_assets.len(), 2);
        assert_eq!(&after.lut_assets[0], original);
        assert_eq!(after.lut_assets[1].authored_space, WorkingSpace::Hdr2020);
        let effect = &after.clip(ClipId(10)).unwrap().effects[0];
        assert_eq!(
            LutNodeParams::from_effect(effect).lut_asset_id,
            after.lut_assets[1].id
        );
        in1_shutdown(&mut app);
    }

    fn drop_while_placing_a_sibling(hdr: bool, placement_committed: bool) {
        let dir = TempDirectory::new("lut-png-queued");
        let mut document = import_document(vec![]);
        if hdr {
            document.color_context = ColorContext::hdr_rec2020();
        }
        document.media_pool[0].id = AssetId(77);
        document.tracks[0].clips[0].asset = AssetId(77);
        let (mut app, ctx) = app_with_store(&dir, document);
        app.focused_mut().selected_clip = Some(ClipId(10));
        let png = dir.path("sibling.png");
        image::RgbaImage::new(32, 32).save(&png).unwrap();
        drop_files(&mut app, &ctx, &[cube(&dir, "one.cube")]);
        if hdr {
            choose(&mut app, &ctx, "one.cube", "Authored in Rec.2020");
        }
        let ready = app
            .lut_import_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        let still = app.focused().analysis().probe(&png).unwrap();
        let asset_id = still.id;
        app.focused_mut().pending_timeline_adds.push(asset_id);
        app.focused_mut()
            .send_manual_command(Command::Do(Operation::AddAsset { asset: still }))
            .unwrap();

        // Hold the look result until the actor has committed the sibling, while the
        // editor still shows the revision immediately before that publication.
        let barrier = app.focused().core.export_history().unwrap();
        assert!(barrier.history().document.asset(asset_id).is_some());
        assert!(app.focused().document.asset(asset_id).is_none());
        if placement_committed {
            app.poll_background(&ctx);
            let placed = app.focused().core.export_history().unwrap();
            assert_eq!(placed.history().document.tracks[0].clips.len(), 2);
            assert_eq!(app.focused().document.tracks[0].clips.len(), 1);
        }
        app.lut_import_tx.send(ready).unwrap();
        poll_until(&mut app, &ctx, |app| {
            app.lut_worker_pending == 0
                && app.lut_import_reservation.is_none()
                && app.focused().document.tracks[0].clips.len() == 2
        });
        let project = app.focused();
        let after = &project.document;
        assert_eq!(after.lut_assets.len(), 1, "{}", app.status);
        let space = if hdr {
            WorkingSpace::Hdr2020
        } else {
            WorkingSpace::Sdr709
        };
        assert_eq!(after.lut_assets[0].authored_space, space);
        let effects = &after.clip(ClipId(10)).unwrap().effects;
        assert_eq!(effects.len(), 1);
        assert_eq!(
            LutNodeParams::from_effect(&effects[0]).lut_asset_id,
            after.lut_assets[0].id
        );
        let Event::DocumentChanged { doc, .. } = project.core.request(Command::Undo).unwrap()
        else {
            panic!("Undo failed");
        };
        assert!(doc.lut_assets.is_empty());
        assert!(doc.clip(ClipId(10)).unwrap().effects.is_empty());
        assert_eq!(doc.tracks[0].clips[1], after.tracks[0].clips[1]);
        in1_shutdown(&mut app);
    }

    #[test]
    fn sdr_drop_survives_an_undrained_sibling_placement() {
        drop_while_placing_a_sibling(false, true);
    }

    #[test]
    fn hdr_drop_survives_an_undrained_sibling_placement() {
        drop_while_placing_a_sibling(true, true);
    }

    #[test]
    fn hdr_drop_waits_for_the_automatic_placement_after_adding_a_sibling() {
        drop_while_placing_a_sibling(true, false);
    }
}
