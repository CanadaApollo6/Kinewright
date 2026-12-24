use super::*;
use crate::app::{in1_tests, in2b_tests};
use crate::ja1_attachment::Action;
use kinewright_core::{
    AttachmentState, Command, Document, LutAssetId, Operation, TimeCode, Title, Track, TrackId,
    TrackKind,
};
use kinewright_media::{
    BuiltinLook,
    test_support::{TempDirectory, workspace_target_dir},
};
use std::time::Instant;

fn settle(app: &mut KinewrightApp) {
    let ctx = eframe::egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(120);
    while app.studio_copy.is_some()
        || app
            .projects
            .iter()
            .any(|project| project.ja1_job.is_some() || project.ja1_activation.is_some())
    {
        assert!(Instant::now() < deadline, "{}", app.status);
        app.poll_ja1(&ctx);
        std::thread::yield_now();
    }
}

fn journals(directory: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().contains("journal"))
        })
        .collect();
    paths.sort();
    paths
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one ordinary tab and its Studio copy share the real App and host"
)]
fn studio_copy_saves_elsewhere_and_the_ordinary_project_keeps_working() {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "studio-copy-app");
    let path = temp.path("edit.kinewright");
    let saved = temp.path("studio.kinewright");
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
        lut_assets: vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(1))],
        ..Document::default()
    };
    std::fs::write(
        &path,
        kinewright_project::serialize_project_document(&document).unwrap(),
    )
    .unwrap();
    let original = std::fs::read(&path).unwrap();
    crate::recovery::with_ja_directory(recovery.clone(), || {
        let (mut app, engine) = in2b_tests::in2b_harness(document, Some(path.clone()));
        let core = app.focused().core.clone();
        core.request(Command::Do(Operation::AddTitle {
            track: TrackId(1),
            at: TimeCode(0),
            duration: TimeCode(30),
            title: Title::default(),
        }))
        .unwrap();
        in1_tests::in1_drain_core(&mut app, 0);
        let edit = Arc::clone(&app.focused().document);
        // Keep the identity, not an `export_history` snapshot: a held snapshot
        // reserves a whole history, like another open project.
        let history = core.snapshot_identity().unwrap();
        let journals_before = journals(&recovery);

        let held = core.export_history().unwrap();
        app.enable_ja1();
        assert!(app.studio_copy.is_none());
        assert!(app.status.contains("History memory"), "{}", app.status);
        drop(held);

        assert!(app.focused().opens_as_studio_copy());
        app.enable_ja1();
        assert!(app.studio_copy.is_some(), "{}", app.status);
        app.enable_ja1();
        assert!(app.status.contains("already being prepared"));
        app.request_exit(&eframe::egui::Context::default());
        assert!(!app.exit_allowed(), "exit waits for the copy");
        settle(&mut app);

        assert_eq!(app.projects.len(), 2, "{}", app.status);
        assert_eq!(app.focused_project, 1);
        let copy = app.focused();
        assert!(copy.ja1.is_some(), "{}", app.status);
        assert!(copy.project_path.is_none());
        assert!(copy.ja1_read_only(), "the copy needs its own file first");
        assert!(!copy.opens_as_studio_copy());
        assert!(copy.studio_copy_note().unwrap().contains("edit.kinewright"));
        assert_eq!(copy.document, edit, "the copy includes the unsaved title");
        assert_eq!(
            journals(&recovery).len(),
            journals_before.len() + 1,
            "the copied unsaved title is recoverable without its original"
        );
        let unchanged = |app: &KinewrightApp| {
            assert!(app.projects[0].ja1.is_none());
            assert!(app.projects[0].recovery.writer().is_some());
            assert_eq!(core.attachment_state(), Ok(AttachmentState::Live));
            assert_eq!(core.snapshot_identity().unwrap(), history);
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert!(!temp.path("edit.kinewright-assets").exists());
        };
        unchanged(&app);

        // Opening it again shows the same copy.
        app.focus_project(0);
        app.enable_ja1();
        assert_eq!((app.projects.len(), app.focused_project), (2, 1));
        assert!(app.status.contains("already open"), "{}", app.status);

        // The copy cannot save over the project it came from.
        app.start_ja1(Action::FirstSave(path.clone()));
        assert!(app.focused().ja1_job.is_none());
        assert!(app.status.contains("is the original"), "{}", app.status);
        unchanged(&app);

        app.start_ja1(Action::FirstSave(saved.clone()));
        settle(&mut app);
        assert_eq!(app.focused().project_path.as_ref(), Some(&saved));
        assert!(!app.focused().ja1_read_only(), "{}", app.status);
        assert!(app.focused().studio_copy_note().is_none());
        assert_eq!(
            journals(&recovery),
            journals_before,
            "the copy's own file replaces its recovery journal"
        );
        unchanged(&app);
        let admission = BundleWriteAdmission::read(&saved).unwrap();
        assert!(admission.is_studio());
        assert_eq!(admission.inspection_document(), Some(&*edit));

        // The ordinary tab still saves its own edit in its own format.
        app.focus_project(0);
        assert!(app.save_project(false), "{}", app.status);
        assert_eq!(core.snapshot_identity().unwrap(), history);
        let (reopened, ..) = kinewright_project::load_document(&path).unwrap();
        assert_eq!(reopened, *edit);

        assert!(app.projects[1].ja1.as_mut().unwrap().close());
        in2b_tests::in2b_quiesce_engine(&engine);
        in1_tests::in2_cleanup(&mut app);
        app.focused_mut().stop_threads("Studio copy witness");
    });
}

/// One ordinary tab, saved at `path`, with an unsaved title.
fn ordinary_tab(path: &Path) -> (KinewrightApp, Arc<kinewright_media::FfmpegMediaEngine>) {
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
    std::fs::write(
        path,
        kinewright_project::serialize_project_document(&document).unwrap(),
    )
    .unwrap();
    let (mut app, engine) = in2b_tests::in2b_harness(document, Some(path.to_path_buf()));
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
    (app, engine)
}

#[test]
fn studio_copy_refuses_an_imported_look_before_copying_media() {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "studio-copy-imported-look");
    let path = temp.path("edit.kinewright");
    let mut look = BuiltinLook::Warm.to_lut_asset(LutAssetId(1));
    look.source = kinewright_core::LutAssetSource::Imported {
        source_path: "grade.cube".into(),
    };
    let document = Document {
        lut_assets: vec![look],
        ..Document::default()
    };
    let bytes = kinewright_project::serialize_project_document(&document).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let recovery = temp.path("recovery");
    std::fs::create_dir(&recovery).unwrap();
    crate::recovery::with_ja_directory(recovery, || {
        let (mut app, engine) = in2b_tests::in2b_harness(document, Some(path.clone()));
        app.enable_ja1();
        assert!(app.studio_copy.is_none());
        assert!(app.status.contains("imported look"), "{}", app.status);
        assert_eq!(std::fs::read(&path).unwrap(), bytes.as_bytes());
        in2b_tests::in2b_quiesce_engine(&engine);
        in1_tests::in2_cleanup(&mut app);
    });
}

/// Close a tab with unsaved work and choose Discard.
fn discard(app: &mut KinewrightApp, index: usize) {
    let id = app.projects[index].id;
    app.request_close_project(index);
    assert!(app.pending_project_action.take().is_some());
    let revision = app.projects[index].revision;
    app.discarded_close_revisions.insert(id, revision);
    let deadline = Instant::now() + Duration::from_secs(60);
    while app.projects.iter().any(|project| project.id == id) {
        assert!(Instant::now() < deadline, "{}", app.status);
        app.close_project(id);
        std::thread::yield_now();
    }
}

#[test]
fn unsaved_studio_copy_is_recoverable_after_its_original_is_discarded() {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "studio-copy-crash");
    let path = temp.path("edit.kinewright");
    let recovery = temp.path("recovery");
    std::fs::create_dir(&recovery).unwrap();
    crate::recovery::with_ja_directory(recovery.clone(), || {
        let (mut app, engine) = ordinary_tab(&path);
        let original = std::fs::read(&path).unwrap();
        let original_journals = journals(&recovery);
        let edit = Arc::clone(&app.focused().document);
        app.enable_ja1();
        settle(&mut app);
        assert_eq!(app.projects.len(), 2, "{}", app.status);

        discard(&mut app, 0);
        let left = journals(&recovery);
        let [journal] = left.as_slice() else {
            panic!("only the copy's journal remains: {left:?}");
        };
        assert!(!original_journals.contains(journal));
        let held = kinewright_project::legacy_io::LockedJournal::open_for_removal(journal);
        assert!(
            held.is_err_and(
                |error| kinewright_project::legacy_io::journal_removal_contended(&error)
            ),
            "another Kinewright cannot discard the open copy's journal"
        );

        // The app ends with neither Save nor Discard for the copy.
        in2b_tests::in2b_quiesce_engine(&engine);
        in1_tests::in2_cleanup(&mut app);
        drop(app);

        let core =
            kinewright_project::operation_actor::Core::for_test(Document::default()).unwrap();
        let mut startup = crate::recovery::Recovery::start(&core, None);
        startup.retire_untouched(|_| Some(Document::default()));
        let offered = startup.pending_restore_for_test(journal);
        assert_eq!(offered.document, *edit);
        assert_eq!(
            offered.project_path, None,
            "restoring never targets the original"
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(startup.close_legacy(true));
    });
}

#[test]
fn discarded_or_already_saved_studio_copy_leaves_no_recovery() {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "studio-copy-retire");
    let path = temp.path("edit.kinewright");
    let recovery = temp.path("recovery");
    std::fs::create_dir(&recovery).unwrap();
    crate::recovery::with_ja_directory(recovery.clone(), || {
        let (mut app, engine) = ordinary_tab(&path);
        let original_journals = journals(&recovery);
        app.enable_ja1();
        settle(&mut app);
        assert_eq!(app.projects.len(), 2, "{}", app.status);
        assert_eq!(journals(&recovery).len(), original_journals.len() + 1);

        discard(&mut app, 1);
        assert_eq!(journals(&recovery), original_journals);
        assert!(app.focused().recovery.writer().is_some());

        // Once the original's file holds the edit, a copy adds no journal.
        assert!(app.save_project(false), "{}", app.status);
        let saved_journals = journals(&recovery);
        app.enable_ja1();
        settle(&mut app);
        assert_eq!(app.projects.len(), 2, "{}", app.status);
        assert_eq!(journals(&recovery), saved_journals);

        assert!(app.projects[1].ja1.as_mut().unwrap().close());
        in2b_tests::in2b_quiesce_engine(&engine);
        in1_tests::in2_cleanup(&mut app);
    });
}
