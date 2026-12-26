use std::time::{Duration, Instant};

use kinewright_core::{BlendMode, ClipContent, SolidColor, TimeCode, TrackMatte};
use kinewright_media::test_support::TempDirectory;

use super::*;
use crate::graphic_copy_ui::tests::{Bench, Draw, clip, title, track};

const MENU: Draw = |app, ui| {
    let clip = app.focused().selected_clip;
    app.transparent_export_menu_item(ui, clip);
};
const DIALOG: Draw = |app, ui| app.show_transparent_export(ui.ctx());

fn solid() -> ClipContent {
    ClipContent::Solid(SolidColor { r: 9, g: 90, b: 9 })
}

/// A solid under a title under an adjustment, `length` frames of 64 x 36.
fn project(length: i64) -> Document {
    let mut name = clip(ClipId(2), title("Ada"), 0, length);
    name.blend_mode = BlendMode::Screen;
    let document = Document {
        resolution: (64, 36),
        duration: TimeCode(length),
        tracks: vec![
            track(1, vec![clip(ClipId(1), solid(), 0, length)]),
            track(2, vec![name]),
            track(3, vec![clip(ClipId(3), ClipContent::Adjustment, 0, length)]),
        ],
        ..Document::default()
    };
    document.validate().expect("the fixture is a legal project");
    document
}

fn open(document: Document, clip: u64) -> Bench {
    let mut bench = Bench::on(document);
    bench.app.focused_mut().selected_clip = Some(ClipId(clip));
    bench.press("menu_transparent_export", MENU);
    assert!(bench.app.focused().transparent_export.is_some());
    bench
}

fn type_folder(bench: &mut Bench, folder: &Path) {
    bench.write_in(
        "transparent_export_folder",
        &folder.display().to_string(),
        DIALOG,
    );
}

fn wait(bench: &mut Bench) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while bench.app.export_job.is_some() {
        assert!(Instant::now() < deadline, "{}", bench.app.status);
        std::thread::sleep(Duration::from_millis(5));
        bench.app.poll_export(&egui::Context::default());
        bench.frame(Vec::new(), DIALOG);
    }
    bench.frame(Vec::new(), DIALOG);
}

#[test]
fn a_selected_title_is_exported_from_the_menu() {
    let directory = TempDirectory::new("app-transparent");
    let mut bench = open(project(5), 2);
    let before = bench.document();
    let folder = directory.path("Name card");
    type_folder(&mut bench, &folder);
    for said in [
        "5 PNG files, 64 \u{d7} 36, 16-bit",
        "Blend mode not applied: screen",
        "Not applied: Adjustment 3",
    ] {
        assert!(bench.shows(said), "{said}");
    }
    bench.press("transparent_export_start", DIALOG);
    assert!(bench.app.export_job.is_some(), "{}", bench.app.status);
    wait(&mut bench);
    assert!(bench.shows("Exported 5 PNG files"), "{}", bench.app.status);
    assert!(bench.app.status.starts_with("Exported 5 PNG files to"));
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 5);
    assert!(folder.join("Name card_00005.png").exists());
    assert_eq!(bench.document(), before, "an export changes nothing");

    // A second export into the same folder is refused, and leaves it alone.
    type_folder(&mut bench, &folder.join("..").join("Name card"));
    bench.press("transparent_export_start", DIALOG);
    assert!(bench.app.export_job.is_none());
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.shows("already has files in it"));
    bench.press("transparent_export_close", DIALOG);
    assert!(bench.app.focused().transparent_export.is_none());
}

#[test]
fn cancel_stops_the_export_and_leaves_no_folder() {
    let directory = TempDirectory::new("app-transparent-cancel");
    let mut bench = open(project(3_000), 1);
    type_folder(&mut bench, &directory.path("card"));
    bench.press("transparent_export_start", DIALOG);
    // The menu cannot start another one, and the window stays while it runs.
    bench.press("menu_transparent_export", MENU);
    assert!(bench.app.export_job.as_ref().unwrap().transparent);
    assert!(bench.app.focused().transparent_export.is_some());
    bench.press("transparent_export_cancel", DIALOG);
    wait(&mut bench);
    assert_eq!(bench.app.status, "Export cancelled");
    assert_eq!(std::fs::read_dir(directory.root()).unwrap().count(), 0);
    assert!(bench.rect("transparent_export_start").is_some());
}

#[test]
fn a_clip_that_cannot_be_exported_says_why() {
    let mut bench = open(project(5), 3);
    type_folder(&mut bench, Path::new("/nonexistent/card"));
    assert!(bench.shows("An adjustment has no picture of its own."));
    bench.press("transparent_export_start", DIALOG);
    assert!(bench.app.export_job.is_none());

    let mut document = project(5);
    document.tracks[0].clips[0].track_matte = Some(TrackMatte {
        track: kinewright_core::TrackId(2),
        channel: kinewright_core::MatteChannel::Alpha,
        invert: false,
    });
    let mut bench = open(document, 2);
    for _ in 0..3 {
        bench.frame(Vec::new(), DIALOG);
    }
    assert!(bench.shows("Track matte for Colour 1"));
    type_folder(&mut bench, Path::new("/nonexistent/card"));
    bench.press("transparent_export_start", DIALOG);
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.shows("/nonexistent does not exist"));
}

#[test]
fn a_free_folder_name_is_proposed() {
    let directory = TempDirectory::new("app-transparent-name");
    let first = directory.path("Title");
    assert_eq!(free_folder(&first), first);
    std::fs::create_dir(&first).unwrap();
    assert_eq!(free_folder(&first), directory.path("Title 2"));
}

/// A running export of the first project that ends when the test says so.
fn hold(bench: &mut Bench, transparent: bool) -> mpsc::Sender<ExportOutcome> {
    let (result_tx, result_rx) = mpsc::channel();
    bench.app.export_job = Some(ExportJob {
        destination: PathBuf::from("/exports/card"),
        project: bench.app.projects[0].id,
        cancellation: ExportCancellation::default(),
        progress_rx: crossbeam_channel::never(),
        result_rx,
        progress: ExportProgress {
            completed_frames: 3,
            total_frames: 9,
        },
        worker: crate::joined_thread::JoinedThread::new(std::thread::spawn(|| ())),
        transparent,
    });
    bench.app.status = "Exporting card\u{2026}".to_owned();
    result_tx
}

fn finish(
    bench: &mut Bench,
    job: &mpsc::Sender<ExportOutcome>,
    result: Result<TransparentExportReport, MediaError>,
) {
    let (result, transparent) = match result {
        Ok(report) => (Ok(ExportReport::default()), Some(report)),
        Err(error) => (Err(error), None),
    };
    let sent = job.send(ExportOutcome {
        path: PathBuf::from("/exports/card"),
        result,
        verification: None,
        audio_verification: None,
        transparent,
    });
    sent.expect("the editor waits for the export");
    bench.app.poll_export(&egui::Context::default());
    assert!(bench.app.export_job.is_none());
}

fn settle(bench: &mut Bench, draw: Draw) {
    for _ in 0..3 {
        bench.frame(Vec::new(), draw);
    }
}

#[test]
fn an_export_that_ends_behind_another_project_is_told_in_its_own() {
    let mut bench = open(project(5), 2);
    settle(&mut bench, DIALOG);
    let report = TransparentExportReport {
        frames: 5,
        width: 64,
        height: 36,
        fps: kinewright_core::Rational::default(),
        bit_depth: 16,
        color: "srgb".to_owned(),
        alpha: "straight".to_owned(),
        first_file: "card_00001.png".to_owned(),
        last_file: "card_00005.png".to_owned(),
        bytes: 5_000,
        empty_frames: 2,
        clipped_frames: 0,
    };
    let job = hold(&mut bench, true);
    settle(&mut bench, DIALOG);
    assert!(bench.shows("3 / 9"));
    bench.app.new_project();
    assert_eq!(bench.app.focused_project, 1);
    settle(&mut bench, DIALOG);
    assert!(
        !bench.shows("PNG files"),
        "the window is the other project's"
    );
    finish(&mut bench, &job, Ok(report));
    assert_eq!(bench.app.status, "Exported 5 PNG files to /exports/card");
    settle(&mut bench, DIALOG);
    assert!(!bench.shows("PNG files"));
    bench.app.focus_project(0);
    settle(&mut bench, DIALOG);
    assert!(bench.shows("Exported 5 PNG files"));
    assert!(bench.shows("Empty frames: 2"));

    // A failure is said at once, and kept with the project it belongs to.
    let job = hold(&mut bench, true);
    bench.app.focus_project(1);
    settle(&mut bench, DIALOG);
    let full = MediaError::Backend("the disk is almost full".to_owned());
    finish(&mut bench, &job, Err(full));
    assert!(bench.app.status.contains("/exports/card"));
    assert!(bench.app.status.contains("the disk is almost full"));
    assert!(bench.app.pending_observations.is_empty());
    assert!(bench.app.focused().transparent_export.is_none());
    bench.app.focus_project(0);
    settle(&mut bench, DIALOG);
    assert!(bench.shows("the disk is almost full"));
}

#[test]
fn a_disconnected_worker_reports_the_folder_of_the_running_export() {
    let mut bench = open(project(5), 2);
    let worker = hold(&mut bench, true);
    bench.app.new_project();
    "/exports/other.mp4".clone_into(&mut bench.app.export_dialog.output);
    drop(worker);
    bench.app.poll_export(&egui::Context::default());
    assert!(
        bench.app.status.contains("/exports/card"),
        "{}",
        bench.app.status
    );
    assert!(bench.app.status.contains("export worker stopped"));
}

#[test]
fn an_export_of_a_closed_project_changes_nothing() {
    for transparent in [true, false] {
        let mut bench = open(project(5), 2);
        let job = hold(&mut bench, transparent);
        bench.app.new_project();
        // It was cancelled, and its last word comes after the project closed.
        bench.app.export_job.as_ref().unwrap().cancellation.cancel();
        let first = &mut bench.app.projects[0];
        first.saved_document = Some(Arc::clone(&first.document));
        bench.app.request_close_project(0);
        assert_eq!(bench.app.projects.len(), 1, "{}", bench.app.status);
        let said = bench.app.status.clone();
        assert!(said.starts_with("Closed "), "{said}");
        finish(&mut bench, &job, Err(MediaError::Cancelled));
        assert_eq!(bench.app.status, said, "transparent: {transparent}");

        let job = hold(&mut bench, transparent);
        bench.app.export_job.as_mut().unwrap().project = u64::MAX;
        said.clone_into(&mut bench.app.status);
        let gone = MediaError::Backend("too late".to_owned());
        finish(&mut bench, &job, Err(gone));
        assert_eq!(bench.app.status, said, "transparent: {transparent}");
        assert!(bench.app.pending_observations.is_empty());
        assert!(bench.app.focused().transparent_export.is_none());
    }
}

/// Rest the pointer on a button, which may have to be scrolled into view, and
/// read why it is off.
fn why_off(bench: &mut Bench, name: &str, draw: Draw) -> bool {
    settle(bench, draw);
    let inside = egui::pos2(bench.screen.x / 2.0, bench.screen.y / 2.0);
    bench.frame(vec![egui::Event::PointerMoved(inside)], draw);
    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -5_000.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    };
    bench.frame(vec![wheel], draw);
    for _ in 0..30 {
        bench.frame(Vec::new(), draw);
    }
    let at = bench.rect(name).expect("the button is drawn").center();
    bench.frame(vec![egui::Event::PointerMoved(at)], draw);
    for _ in 0..30 {
        bench.frame(Vec::new(), draw);
    }
    bench.shows(ANOTHER_EXPORT)
}

#[test]
fn each_window_shows_and_cancels_only_its_own_export() {
    const MOVIE: Draw = |app, ui| app.show_export_dialog(ui.ctx());
    let mut bench = open(project(5), 2);
    type_folder(&mut bench, Path::new("/exports/card"));
    bench.app.open_export_dialog();
    // Where the window opens, the middle of the screen is inside it.
    let _held = hold(&mut bench, true);
    settle(&mut bench, MOVIE);
    assert!(
        !bench.shows("3 / 9"),
        "the movie window shows the PNG export"
    );
    assert!(bench.rect("export_movie_start").is_some());
    assert!(why_off(&mut bench, "export_movie_start", MOVIE));
    settle(&mut bench, DIALOG);
    assert!(bench.shows("3 / 9"));
    assert!(bench.rect("transparent_export_cancel").is_some());

    let _held = hold(&mut bench, false);
    settle(&mut bench, MOVIE);
    assert!(bench.shows("3 / 9 frames"));
    settle(&mut bench, DIALOG);
    assert!(!bench.shows("3 / 9"));
    assert!(bench.rect("transparent_export_cancel").is_none());
    assert!(why_off(&mut bench, "transparent_export_start", DIALOG));
    // With nothing running, both can start.
    bench.app.export_job = None;
    assert!(!why_off(&mut bench, "export_movie_start", MOVIE));
    assert!(!why_off(&mut bench, "transparent_export_start", DIALOG));
}

#[test]
fn a_folder_where_missing_footage_belongs_is_refused() {
    let directory = TempDirectory::new("app-transparent-media");
    let mut document = project(5);
    document.media_pool.push(
        serde_json::from_value(serde_json::json!({
            "id": 1, "path": directory.path("footage.mp4"), "name": "footage.mp4",
            "duration": 100, "fps": document.fps, "kind": "Video", "resolution": [64, 36],
            "color_description": kinewright_core::ColorDescription::default(),
        }))
        .unwrap(),
    );
    let mut bench = open(document, 2);
    type_folder(&mut bench, &directory.path("footage.mp4"));
    bench.press("transparent_export_start", DIALOG);
    assert!(bench.app.export_job.is_none());
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.shows("is where footage.mp4 belongs"));
    assert_eq!(std::fs::read_dir(directory.root()).unwrap().count(), 0);
}
