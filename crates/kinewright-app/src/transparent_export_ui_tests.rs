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
    assert!(bench.app.transparent_export.is_some());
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
    assert!(bench.app.transparent_export.is_none());
}

#[test]
fn cancel_stops_the_export_and_leaves_no_folder() {
    let directory = TempDirectory::new("app-transparent-cancel");
    let mut bench = open(project(3_000), 1);
    type_folder(&mut bench, &directory.path("card"));
    bench.press("transparent_export_start", DIALOG);
    // The menu cannot start another one, and the window stays while it runs.
    bench.press("menu_transparent_export", MENU);
    assert!(bench.app.transparent_export.as_ref().unwrap().running);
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
