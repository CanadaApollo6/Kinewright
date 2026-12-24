//! The unsaved Studio copy's modal: leaving it, closing it and naming its file.
use super::*;
use crate::{
    ix1_tests::{click_text, layout_text_position},
    ja1_attachment::{Action, tests::painted_text},
};
use kinewright_core::Title;
use kinewright_media::test_support::{TempDirectory, workspace_target_dir};

/// The prompts and the Studio modal, in the order the app draws them.
fn draw(app: &mut KinewrightApp, ui: &egui::Ui) {
    app.show_unsaved_confirmation(ui.ctx());
    app.show_export_close_confirmation(ui.ctx());
    app.show_ja1(ui.ctx());
}

/// Enough frames for new windows to take their place.
fn screen(ctx: &egui::Context, app: &mut KinewrightApp) -> egui::FullOutput {
    for _ in 0..3 {
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| draw(app, ui));
    }
    ctx.run_ui(egui::RawInput::default(), |ui| draw(app, ui))
}

/// A real pointer click, which a modal over the button would swallow.
fn click(ctx: &egui::Context, app: &mut KinewrightApp, label: &str) {
    let output = screen(ctx, app);
    let at = layout_text_position(&output, |text| text.starts_with(label));
    let _ = click_text(ctx, at, egui::PointerButton::Primary, |ui| draw(app, ui));
}

fn modal_open(ctx: &egui::Context, app: &mut KinewrightApp) -> bool {
    let _ = screen(ctx, app);
    ctx.memory(egui::Memory::top_modal_layer).is_some()
}

fn settle(ctx: &egui::Context, app: &mut KinewrightApp) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while app.studio_copy.is_some()
        || app
            .projects
            .iter()
            .any(|project| project.ja1_job.is_some() || project.ja1_activation.is_some())
    {
        assert!(Instant::now() < deadline, "{}", app.status);
        app.poll_ja1(ctx);
        std::thread::yield_now();
    }
}

/// An ordinary tab at `edit.kinewright` with an unsaved title, and its open
/// Studio copy in the focused second tab.
fn with_studio_copy(
    name: &str,
    check: impl FnOnce(&egui::Context, &mut KinewrightApp, &TempDirectory),
) {
    let temp = TempDirectory::new_in(&workspace_target_dir(), name);
    let path = temp.path("edit.kinewright");
    let recovery = temp.path("recovery");
    std::fs::create_dir(&recovery).unwrap();
    let document = Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    };
    let bytes = kinewright_project::serialize_project_document(&document).unwrap();
    std::fs::write(&path, bytes).unwrap();
    crate::recovery::with_ja_directory(recovery, || {
        let (mut app, engine) = in2b_tests::in2b_harness(document, Some(path));
        app.focused()
            .core
            .request(Command::Do(Operation::AddTitle {
                track: TrackId(1),
                at: TimeCode(0),
                duration: TimeCode(30),
                title: Title::default(),
            }))
            .unwrap();
        in1_tests::in1_drain_core(&mut app, 0);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        app.enable_ja1();
        settle(&ctx, &mut app);
        assert_eq!((app.projects.len(), app.focused_project), (2, 1));
        assert!(app.focused().studio_copy_note().is_some());

        check(&ctx, &mut app, &temp);

        for project in &mut app.projects {
            if let Some(attachment) = &mut project.ja1 {
                assert!(attachment.close(), "{}", attachment.message);
            }
        }
        in2b_tests::in2b_quiesce_engine(&engine);
        in1_tests::in2_cleanup(&mut app);
    });
}

#[test]
fn unsaved_studio_copy_can_be_left_and_discarded_after_a_failed_save() {
    with_studio_copy("studio-copy-leave", |ctx, app, temp| {
        let path = temp.path("edit.kinewright");
        let original = std::fs::read(&path).unwrap();
        // The host refuses an occupied name, reached here without its extension.
        let taken = temp.path("taken.kinewright");
        std::fs::write(&taken, &original).unwrap();
        app.start_ja1(Action::FirstSave(temp.path("taken")));
        assert!(app.focused().ja1_job.is_some(), "{}", app.status);
        settle(ctx, app);
        assert!(app.focused().project_path.is_none());
        assert_eq!(std::fs::read(&taken).unwrap(), original);
        assert!(!temp.path("taken").exists());

        // The reason outlives the attachment's own message.
        let reason = app.focused().ja1.as_ref().unwrap().message.clone();
        app.focused_mut().ja1.as_mut().unwrap().message = "Host status".into();
        assert!(painted_text(&screen(ctx, app)).contains(&reason));

        // Back to the original, which still edits and saves.
        click(ctx, app, "Go to edit");
        assert_eq!(app.focused_project, 0);
        assert!(!modal_open(ctx, app));
        assert!(!app.focused().ja1_read_only());
        assert!(app.save_project(false), "{}", app.status);
        let saved = std::fs::read(&path).unwrap();
        assert_ne!(saved, original);

        // The copy is still held behind its first save.
        app.focus_project(1);
        assert!(modal_open(ctx, app));
        assert!(app.refuse_ja1_manual_edit());

        // Close asks first, and nothing covers the question.
        click(ctx, app, "Close this copy…");
        assert!(matches!(
            app.pending_project_action,
            Some(ProjectAction::CloseProject(_))
        ));
        assert!(!modal_open(ctx, app));
        assert!(app.refuse_ja1_manual_edit(), "the prompt grants no edit");
        click(ctx, app, "Cancel");
        assert!(app.pending_project_action.is_none());
        assert_eq!(app.projects.len(), 2);
        assert!(modal_open(ctx, app));

        // So does Quit.
        app.request_exit(ctx);
        assert!(app.exit_waits_for_choice());
        assert_eq!(app.focused_project, 1);
        assert!(!modal_open(ctx, app));
        click(ctx, app, "Cancel");
        assert!(!app.exit_waits_for_choice() && !app.exit_allowed());
        assert!(modal_open(ctx, app));

        // Discard may wait for the host, and then Close is offered again.
        let deadline = Instant::now() + Duration::from_secs(60);
        while app.projects.len() > 1 {
            assert!(Instant::now() < deadline, "{}", app.status);
            click(ctx, app, "Close this copy…");
            assert!(app.pending_project_action.is_some(), "{}", app.status);
            click(ctx, app, "Discard");
            assert!(app.pending_project_action.is_none());
            app.poll_ja1(ctx);
        }
        assert!(app.focused().studio_copy_of.is_none());
        assert!(!modal_open(ctx, app));
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    });
}

#[test]
fn studio_copy_file_name_never_reaches_its_original() {
    with_studio_copy("studio-copy-names", |ctx, app, temp| {
        let path = temp.path("edit.kinewright");
        let original = std::fs::read(&path).unwrap();
        let assets = temp.path("edit.kinewright-assets");
        std::os::unix::fs::symlink(temp.root(), temp.path("alias")).unwrap();
        let refused = |app: &mut KinewrightApp, action: Action| {
            app.focused_mut().ja1_job_notice = None;
            app.status.clear();
            app.start_ja1(action);
            assert!(app.focused().ja1_job.is_none());
            assert!(
                app.status.contains("Choose another file name"),
                "{}",
                app.status
            );
            assert_eq!(std::fs::read(&path).unwrap(), original);
        };
        for make_assets in [false, true] {
            if make_assets {
                std::fs::create_dir(&assets).unwrap();
            }
            for name in [
                "edit",
                "edit.kinewright",
                "edit.json",
                "edit.v2",
                "alias/edit",
                "alias/edit.json",
            ] {
                refused(app, Action::FirstSave(temp.path(name)));
                let text = painted_text(&screen(ctx, app));
                assert!(text.contains("Choose another file name"), "{name}: {text}");
            }
        }

        app.start_ja1(Action::FirstSave(temp.path("studio")));
        settle(ctx, app);
        let saved = temp.path("studio.kinewright");
        assert_eq!(
            app.focused().project_path.as_ref(),
            Some(&saved),
            "{}",
            app.status
        );
        assert!(saved.is_file() && !temp.path("studio").exists());
        assert!(!app.focused().ja1_read_only(), "{}", app.status);
        assert!(!modal_open(ctx, app));

        // A saved copy still may not move onto its original's media folder.
        refused(app, Action::SaveAs(temp.path("edit.json")));
        assert_eq!(std::fs::read_dir(&assets).unwrap().count(), 0);
    });
}
