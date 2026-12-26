use std::time::{Duration, Instant};

use kinewright_core::{Rational, SoundOffset, Track, TrackId, apply_batch};

use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};

const WIDE: AssetId = AssetId(1);
const CLOSE: AssetId = AssetId(2);
const RECORDER: AssetId = AssetId(3);
const GROUP: SyncGroupId = SyncGroupId(1);

fn asset(id: AssetId, name: &str, kind: MediaKind, frames: i64) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id,
        path: name.into(),
        name: name.to_owned(),
        duration: TimeCode(frames),
        fps: Rational::new(30, 1).unwrap(),
        kind,
        resolution: Some((1_280, 720)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// Two cameras and a recorder in the bin, not synced yet.
fn recorded() -> Document {
    let track = |id, kind| Track {
        id: TrackId(id),
        kind,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    };
    Document {
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1_280, 720),
        tracks: vec![track(1, TrackKind::Video), track(2, TrackKind::Audio)],
        media_pool: vec![
            asset(WIDE, "wide.mp4", MediaKind::AudioVideo, 600),
            asset(CLOSE, "close.mp4", MediaKind::AudioVideo, 300),
            asset(RECORDER, "recorder.wav", MediaKind::Audio, 900),
        ],
        ..Document::default()
    }
}

/// The same, synced and on the timeline: Wide shows from frame 0 to 600 and
/// Close recorded from 200 to 500.
fn placed() -> Document {
    let mut document = recorded();
    let member = |asset, offset, name: &str| SyncGroupMember {
        asset,
        offset: TimeCode(offset),
        angle_name: name.into(),
    };
    document.catalog.sync_groups = vec![SyncGroup {
        id: GROUP,
        name: "Interview".into(),
        members: vec![
            member(WIDE, 0, "Wide"),
            member(CLOSE, 200, "Close"),
            member(RECORDER, 0, "Recorder"),
        ],
    }];
    let operations = place_synced_set(&document, GROUP, WIDE, RECORDER, TimeCode::ZERO).unwrap();
    apply_batch(&mut document, &operations).unwrap();
    document
}

struct Bench {
    app: KinewrightApp,
    ctx: egui::Context,
    time: f64,
    rects: Vec<(String, egui::Rect)>,
    _engine: Arc<kinewright_media::FfmpegMediaEngine>,
}

impl Bench {
    fn new(document: Document) -> Self {
        let (mut app, engine) = in1_harness(document);
        in1_silence_media_events(&mut app);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        Self {
            app,
            ctx,
            time: 0.0,
            rects: Vec::new(),
            _engine: engine,
        }
    }

    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut quiet = 0;
        while quiet < 6 {
            let before = self.app.focused().revision;
            std::thread::sleep(Duration::from_millis(10));
            self.app.poll_background(&self.ctx);
            quiet = if self.app.focused().revision == before {
                quiet + 1
            } else {
                0
            };
            assert!(Instant::now() < deadline, "the core never settled");
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>, modifiers: egui::Modifiers) {
        self.time += 0.05;
        let _ = crate::mixer_ui::take_strip_rects();
        let app = &mut self.app;
        let _ = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1_300.0, 900.0),
                )),
                time: Some(self.time),
                modifiers,
                events,
                ..Default::default()
            },
            |ui| {
                app.keyboard_shortcuts(ui.ctx());
                app.angle_strip(ui);
                app.synced_cameras_list(ui);
                app.show_sync_dialog(ui.ctx());
                app.show_help(ui.ctx());
                app.show_export_dialog(ui.ctx());
            },
        );
        self.rects = crate::mixer_ui::take_strip_rects();
    }

    fn click(&mut self, name: &str, modifiers: egui::Modifiers) {
        // A window settles its size over its first frames.
        for _ in 0..3 {
            self.frame(Vec::new(), modifiers);
        }
        let at = self.rect(name).center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        };
        self.frame(vec![egui::Event::PointerMoved(at)], modifiers);
        self.frame(vec![button(true)], modifiers);
        self.frame(vec![button(false)], modifiers);
        self.frame(Vec::new(), modifiers);
        self.settle();
    }

    fn rect(&self, name: &str) -> egui::Rect {
        self.rects
            .iter()
            .find(|(held, _)| held == name)
            .unwrap_or_else(|| panic!("{name} is drawn: {:?}", self.rects))
            .1
    }

    /// Press a digit as a keyboard sends it, where Shift turns it into a sign.
    fn press(&mut self, digit: egui::Key, typed: egui::Key, modifiers: egui::Modifiers) {
        let key = |pressed| egui::Event::Key {
            key: typed,
            physical_key: Some(digit),
            pressed,
            repeat: false,
            modifiers,
        };
        self.frame(vec![key(true)], modifiers);
        // A key that is never let go counts as repeating.
        self.frame(vec![key(false)], modifiers);
        self.settle();
    }

    fn go_to(&mut self, at: i64) {
        self.app.focused_mut().position = TimeCode(at);
    }

    fn document(&self) -> Document {
        Document::clone(&self.app.focused().document)
    }

    fn shots(&self) -> Vec<(AssetId, i64, i64)> {
        self.document().tracks[0]
            .clips
            .iter()
            .map(|clip| (clip.asset, clip.timeline_start.0, clip.source_range.start.0))
            .collect()
    }

    /// What the strip says about the last switch.
    fn said(&self) -> String {
        self.app.angle_words()
    }

    fn undo(&mut self) {
        self.app.undo();
        self.settle();
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        in1_shutdown(&mut self.app);
    }
}

#[test]
fn a_click_cuts_and_a_shift_click_changes_the_shot_each_as_one_undo() {
    let mut bench = Bench::new(placed());
    let start = bench.document();
    bench.go_to(250);
    bench.click("angle:2", egui::Modifiers::NONE);
    // Close stops at 500, so Wide comes back there.
    let cut = [(WIDE, 0, 0), (CLOSE, 250, 50), (WIDE, 500, 500)];
    assert_eq!(bench.shots(), cut);
    assert_eq!(bench.document().tracks[1], start.tracks[1], "the sound");
    assert_eq!(bench.said(), "Close ends before the next cut.");

    let after_cut = bench.document();
    bench.go_to(300);
    bench.click("angle:1", egui::Modifiers::SHIFT);
    let whole = [(WIDE, 0, 0), (WIDE, 250, 250), (WIDE, 500, 500)];
    assert_eq!(bench.shots(), whole);
    bench.undo();
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert_eq!(bench.document().tracks, after_cut.tracks);
    bench.undo();
    assert_eq!(bench.document().tracks, start.tracks);

    bench.go_to(250);
    bench.click("angle:2", egui::Modifiers::NONE);
    assert_ne!(bench.said(), "");
    bench.undo();
    assert_eq!(bench.said(), "", "the words went with the switch");
}

#[test]
fn the_number_keys_do_the_same_and_shift_is_read_from_the_physical_key() {
    let mut bench = Bench::new(placed());
    bench.go_to(250);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    bench.press(egui::Key::Num2, egui::Key::Num2, egui::Modifiers::NONE);
    assert_eq!(bench.shots().len(), 3);
    bench.press(
        egui::Key::Num1,
        egui::Key::Exclamationmark,
        egui::Modifiers::SHIFT,
    );
    assert_eq!(bench.shots()[1], (WIDE, 250, 250));
    assert_eq!(bench.shots().len(), 3, "no cut was added");
    bench.press(egui::Key::Num7, egui::Key::Num7, egui::Modifiers::NONE);
    assert_eq!(bench.said(), "There is no camera 7 here.");
    bench.press(egui::Key::Num2, egui::Key::Num2, egui::Modifiers::CTRL);
    assert_eq!(bench.shots()[1], (WIDE, 250, 250), "Ctrl+2 is not a cut");
}

#[test]
fn a_camera_that_was_not_recording_refuses_and_changes_nothing() {
    let mut bench = Bench::new(placed());
    let start = bench.document();
    for at in [100, 550] {
        bench.go_to(at);
        bench.click("angle:2", egui::Modifiers::NONE);
        assert_eq!(bench.document().tracks, start.tracks, "at {at}");
        assert_eq!(
            bench.said(),
            "Close was not recording here. Its picture runs from 00:00:06:20 to 00:00:16:20."
        );
    }
    bench.go_to(590);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert!(bench.rects.iter().any(|(name, _)| name == "angle:1"));
}

fn offset(milliseconds: i64) -> SoundOffset {
    SoundOffset {
        offset_microseconds: milliseconds * 1_000,
        confidence_basis_points: 8_700,
        overlap_milliseconds: 20_000,
        drift_microseconds: 0,
    }
}

/// Open the dialog on three recordings and answer for the listening worker.
fn measured(bench: &mut Bench, close: SoundMatch) {
    bench.app.multicam.session = bench.app.focused().id;
    bench.app.multicam.listens = 40;
    bench.app.multicam.dialog = Some(SyncDialog {
        group: None,
        name: "Interview".into(),
        chosen: BTreeSet::from([WIDE, CLOSE, RECORDER]),
        stage: Stage::Listening(Listening {
            run: 40,
            cancellation: ExportCancellation::default(),
        }),
        error: None,
    });
    let found = BTreeMap::from([(WIDE, SoundMatch::Matched(offset(1_000))), (CLOSE, close)]);
    bench.app.take_offsets(39, RECORDER, Ok(BTreeMap::new()));
    assert!(matches!(
        bench.app.multicam.dialog.as_ref().unwrap().stage,
        Stage::Listening(_)
    ));
    bench.app.take_offsets(40, RECORDER, Ok(found));
}

#[test]
fn offsets_are_shown_nudged_and_saved_as_one_undo() {
    let mut bench = Bench::new(recorded());
    measured(&mut bench, SoundMatch::Matched(offset(-2_500)));
    bench.click("sync_later:2", egui::Modifiers::NONE);
    bench.click("sync_later:2", egui::Modifiers::NONE);
    bench.click("sync_earlier:1", egui::Modifiers::NONE);
    assert!(bench.document().catalog.sync_groups.is_empty());
    bench.click("sync_save", egui::Modifiers::NONE);
    let document = bench.document();
    let members: Vec<_> = document.catalog.sync_groups[0]
        .members
        .iter()
        .map(|member| (member.asset, member.offset.0, member.angle_name.as_str()))
        .collect();
    assert_eq!(
        members,
        [
            (WIDE, 29, "wide"),
            (CLOSE, -73, "close"),
            (RECORDER, 0, "recorder")
        ]
    );
    assert!(bench.app.multicam.dialog.is_none());

    bench.click("sync_add:1", egui::Modifiers::NONE);
    let document = bench.document();
    assert_eq!(document.tracks[0].clips[0].asset, WIDE);
    assert_eq!(document.tracks[0].clips[0].timeline_start, TimeCode(29));
    assert_eq!(document.tracks[1].clips[0].asset, RECORDER);
    assert_eq!(document.tracks[1].clips.len(), 1);
    bench.undo();
    bench.undo();
    assert!(bench.document().catalog.sync_groups.is_empty());
}

#[test]
fn an_unclear_match_is_left_out_until_the_person_takes_it() {
    let mut bench = Bench::new(recorded());
    measured(&mut bench, SoundMatch::Unclear);
    let rows = |bench: &Bench| {
        let Stage::Check(rows) = &bench.app.multicam.dialog.as_ref().unwrap().stage else {
            panic!("the rows are shown");
        };
        rows.iter()
            .map(|row| (row.asset, row.include))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows(&bench),
        [(WIDE, true), (CLOSE, false), (RECORDER, true)]
    );
    bench.click("sync_save", egui::Modifiers::NONE);
    let document = bench.document();
    let saved = &document.catalog.sync_groups[0].members;
    assert!(saved.iter().all(|member| member.asset != CLOSE));

    let mut bench = Bench::new(recorded());
    measured(&mut bench, SoundMatch::Unclear);
    bench.click("sync_include:2", egui::Modifiers::NONE);
    bench.click("sync_later:2", egui::Modifiers::NONE);
    bench.click("sync_save", egui::Modifiers::NONE);
    let document = bench.document();
    let saved = &document.catalog.sync_groups[0].members;
    assert_eq!((saved[1].asset, saved[1].offset), (CLOSE, TimeCode(1)));
}

#[test]
fn two_angles_with_one_name_cannot_be_saved() {
    let document = recorded();
    let found = BTreeMap::from([
        (WIDE, SoundMatch::Matched(offset(0))),
        (CLOSE, SoundMatch::Matched(offset(0))),
    ]);
    let mut rows = measured_rows(&document, &[], RECORDER, &found);
    assert_eq!(unready("Interview", &rows, &document), None);
    rows[1].angle = " WIDE ".into();
    assert_eq!(
        unready("Interview", &rows, &document).as_deref(),
        Some("Two angles are called WIDE.")
    );
    rows[1].include = false;
    assert_eq!(unready("Interview", &rows, &document), None);
    rows[0].include = false;
    assert!(unready("Interview", &rows, &document).is_some());
}

#[test]
fn stopping_or_closing_the_dialog_stops_the_listening() {
    let cancellation = ExportCancellation::default();
    let listening = Listening {
        run: 1,
        cancellation: cancellation.clone(),
    };
    drop(listening);
    assert!(cancellation.is_cancelled());
}

#[test]
fn the_number_keys_wait_for_a_strip_that_can_be_seen() {
    let press = |bench: &mut Bench| {
        for _ in 0..3 {
            bench.frame(Vec::new(), egui::Modifiers::NONE);
        }
        bench.press(egui::Key::Num2, egui::Key::Num2, egui::Modifiers::NONE);
    };
    // Nothing synced: the key does nothing, and says nothing.
    let mut bench = Bench::new(recorded());
    press(&mut bench);
    assert_eq!(bench.said(), "");

    let mut bench = Bench::new(placed());
    bench.go_to(250);
    bench.app.help_open = true;
    press(&mut bench);
    assert_eq!(bench.shots().len(), 1, "behind Help");
    bench.app.help_open = false;

    bench.app.export_dialog.open = true;
    press(&mut bench);
    assert_eq!(bench.shots().len(), 1, "behind Export");
    bench.app.export_dialog.open = false;

    let ctx = bench.ctx.clone();
    bench.app.open_sync_dialog(&ctx);
    press(&mut bench);
    assert_eq!(bench.shots().len(), 1, "behind Sync");
    bench.app.multicam.dialog = None;

    bench.app.focused_mut().studio.mode = Mode::Studio;
    press(&mut bench);
    assert_eq!(bench.shots().len(), 1, "in Studio");
    bench.app.focused_mut().studio.mode = Mode::Editor;

    press(&mut bench);
    assert_eq!(bench.shots().len(), 3, "and then it cuts");
}

#[test]
fn a_recording_that_left_the_project_is_not_measured() {
    let mut bench = Bench::new(recorded());
    let ctx = bench.ctx.clone();
    bench.app.open_sync_dialog(&ctx);
    let gone = AssetId(99);
    bench.app.multicam.dialog.as_mut().unwrap().chosen = BTreeSet::from([WIDE, gone]);
    bench.click("sync_listen", egui::Modifiers::NONE);
    let dialog = bench.app.multicam.dialog.as_ref().unwrap();
    assert!(
        matches!(dialog.stage, Stage::Choose),
        "one recording is no pair"
    );
    assert_eq!(dialog.chosen, BTreeSet::from([WIDE]));
}

#[test]
fn a_switch_the_project_turned_down_says_nothing() {
    let mut bench = Bench::new(placed());
    bench.go_to(250);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    // Another edit gets there first, and the app has not heard of it yet.
    let marker = Operation::AddMarker {
        marker: kinewright_core::Marker {
            id: kinewright_core::MarkerId(1),
            position: TimeCode(10),
            label: "First".into(),
            color_token: 0,
        },
    };
    bench.app.focused().core.send(Command::Do(marker)).unwrap();
    bench
        .app
        .switch_angle(2, kinewright_core::AngleChange::CutHere);
    bench.settle();
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert_eq!(bench.document().markers.len(), 1);
    assert_eq!(bench.shots().len(), 1);
    assert_eq!(bench.said(), "");
}

#[test]
fn a_relinked_camera_loses_its_old_picture() {
    let mut bench = Bench::new(placed());
    let texture = bench.ctx.load_texture(
        "before",
        egui::ColorImage::filled([1, 1], egui::Color32::WHITE),
        egui::TextureOptions::default(),
    );
    let mut document = bench.document();
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    let strip = &mut bench.app.multicam.strip;
    strip.hold_picture(document.asset(CLOSE).unwrap(), texture);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert!(bench.app.multicam.strip.has_picture(CLOSE));
    document.media_pool[1].path = "another.mp4".into();
    bench.app.focused_mut().adopt_document(Arc::new(document));
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert!(!bench.app.multicam.strip.has_picture(CLOSE));
}

#[test]
fn a_huge_typed_offset_stops_at_a_day() {
    for (matched, typed, kept) in [
        (1_000, "-9999999999999999999", -2_592_000),
        (-1_000, "9999999999999999999", 2_592_000),
    ] {
        let mut bench = Bench::new(recorded());
        measured(&mut bench, SoundMatch::Matched(offset(matched)));
        bench.click("sync_offset:2", egui::Modifiers::NONE);
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        bench.frame(vec![egui::Event::Text(typed.into())], egui::Modifiers::NONE);
        bench.frame(vec![key(egui::Key::Enter)], egui::Modifiers::NONE);
        bench.frame(Vec::new(), egui::Modifiers::NONE);
        let Stage::Check(rows) = &bench.app.multicam.dialog.as_ref().unwrap().stage else {
            panic!("the rows are shown");
        };
        assert_eq!(rows[1].offset, kept);
        bench.click(
            if kept < 0 {
                "sync_earlier:2"
            } else {
                "sync_later:2"
            },
            egui::Modifiers::NONE,
        );
        bench.frame(Vec::new(), egui::Modifiers::NONE);
        let Stage::Check(rows) = &bench.app.multicam.dialog.as_ref().unwrap().stage else {
            panic!("the rows are shown");
        };
        assert_eq!(rows[1].offset, kept);
        bench.click("sync_save", egui::Modifiers::NONE);
        let saved = &bench.document().catalog.sync_groups[0].members[1];
        assert_eq!((saved.asset, saved.offset), (CLOSE, TimeCode(kept)));
    }
}

#[test]
fn a_refusal_is_forgotten_once_the_playhead_leaves() {
    let refused = || {
        let mut bench = Bench::new(placed());
        bench.go_to(100);
        bench.click("angle:2", egui::Modifiers::NONE);
        bench.frame(Vec::new(), egui::Modifiers::NONE);
        assert_ne!(bench.said(), "", "it stays while nothing changes");
        bench
    };
    let mut bench = refused();
    bench.go_to(120);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    bench.go_to(100);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert_eq!(bench.said(), "");

    // The playhead can also move while the strip is off screen.
    let mut bench = refused();
    let _ = bench.ctx.run_ui(egui::RawInput::default(), |_| {});
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert_eq!(bench.said(), "");
}

#[test]
fn what_a_switch_said_is_forgotten_once_the_playhead_leaves() {
    let mut bench = Bench::new(placed());
    bench.go_to(250);
    bench.click("angle:2", egui::Modifiers::NONE);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert_eq!(bench.said(), "Close ends before the next cut.");
    bench.go_to(260);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    bench.go_to(250);
    bench.frame(Vec::new(), egui::Modifiers::NONE);
    assert_eq!(bench.said(), "");
}
