use kinewright_core::{
    ClipContent, MatteChannel, SolidColor, Track, TrackId, TrackKind, TrackMatte,
};

use super::*;
use crate::shots::tests::Bench;

const KEYS: fn(&mut KinewrightApp, &mut egui::Ui) = |app, ui| {
    app.keyboard_shortcuts(ui.ctx());
    app.timeline(ui);
};
const MENU: fn(&mut KinewrightApp, &mut egui::Ui) = |app, ui| app.clipboard_menu(ui);

fn paste() -> egui::Event {
    egui::Event::Paste("1 clip from Kinewright".to_owned())
}

fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

impl Bench {
    fn press(&mut self, event: egui::Event) {
        self.frame(vec![event], KEYS);
        self.settle();
    }

    fn choose(&mut self, clips: &[u64]) {
        let clips = clips.iter().copied().map(ClipId);
        self.app.focused_mut().set_selection(Selection::of(clips));
    }

    /// `(kind, id, start)` of every clip on screen.
    fn layout(&self) -> Vec<(TrackKind, u64, i64)> {
        let view = self.view();
        (view.tracks.iter())
            .flat_map(|track| track.clips.iter().map(move |clip| (track.kind, clip)))
            .map(|(kind, clip)| (kind, clip.id.0, clip.timeline_start.0))
            .collect()
    }

    fn at(&mut self, frame: i64) {
        self.app.focused_mut().position = TimeCode(frame);
    }

    /// Put a solid on the first track from `at`, as clip 5.
    fn with_solid(at: i64) -> Self {
        let mut bench = Self::new();
        bench.app.send_operation(Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(at),
            duration: TimeCode(10),
            color: SolidColor { r: 9, g: 9, b: 9 },
        });
        bench.settle();
        bench
    }
}

#[test]
fn keys_copy_and_paste_linked_clips_at_the_playhead_as_one_undo() {
    use TrackKind::{Audio, Video};
    let mut bench = Bench::new();
    let before = bench.real().clone();
    bench.choose(&[1]);
    // Read at once: a later notice about the missing media takes its place.
    bench.frame(vec![egui::Event::Copy], KEYS);
    assert_eq!(bench.app.status, "Copied 2 clips");
    assert_eq!(bench.real(), &before);

    // The last frame stands for the end, so nothing there is replaced.
    bench.at(239);
    bench.press(paste());
    let first = [
        (Video, 1, 60),
        (Video, 3, 180),
        (Video, 5, 240),
        (Audio, 2, 60),
        (Audio, 4, 180),
        (Audio, 6, 240),
    ];
    assert_eq!(bench.layout(), first);
    let session = bench.app.focused();
    assert_eq!(
        session.selected_clips(),
        [ClipId(5), ClipId(6)].into(),
        "the copies are selected"
    );
    assert_eq!(session.position, TimeCode(299), "after the paste");

    bench.press(paste());
    assert_eq!(bench.view().duration, TimeCode(360), "the next one follows");
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.layout(), first);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.real(), &before);
}

#[test]
fn cut_is_one_undo_and_what_was_cut_can_still_be_pasted() {
    let mut bench = Bench::new();
    let before = bench.real().clone();
    bench.choose(&[1, 3]);
    bench.press(egui::Event::Cut);
    assert_eq!(bench.layout(), []);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.real(), &before);

    bench.app.redo();
    bench.settle();
    bench.press(paste());
    let starts: Vec<_> = bench.layout().into_iter().map(|clip| clip.2).collect();
    assert_eq!(starts, [0, 120, 0, 120], "the spacing is kept from frame 0");
}

#[test]
fn pasting_over_clips_replaces_them_and_pasting_with_room_moves_them() {
    use TrackKind::{Audio, Video};
    let mut bench = Bench::with_solid(0);
    bench.choose(&[5]);
    bench.press(egui::Event::Copy);
    bench.at(185);
    bench.press(paste());
    assert_eq!(
        bench.layout(),
        [
            (Video, 5, 0),
            (Video, 1, 60),
            (Video, 3, 180),
            (Video, 6, 185),
            (Video, 7, 195),
            (Audio, 2, 60),
            (Audio, 4, 180),
        ]
    );
    bench.app.undo();
    bench.settle();
    bench.at(180);
    let both = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
    bench.press(key(egui::Key::V, both));
    assert_eq!(
        bench.layout(),
        [
            (Video, 5, 0),
            (Video, 1, 60),
            (Video, 6, 180),
            (Video, 3, 190),
            (Audio, 2, 60),
            (Audio, 4, 190),
        ]
    );
}

#[test]
fn duplicates_go_after_the_selection_and_never_replace_anything() {
    let mut bench = Bench::with_solid(0);
    let duplicate = |bench: &mut Bench| {
        bench.press(key(egui::Key::D, egui::Modifiers::CTRL));
        let clips = bench.layout().into_iter();
        clips.map(|clip| (clip.1, clip.2)).collect::<Vec<_>>()
    };
    bench.at(33);
    bench.choose(&[5]);
    assert_eq!(
        duplicate(&mut bench),
        [(5, 0), (6, 10), (1, 60), (3, 180), (2, 60), (4, 180)]
    );
    assert_eq!(bench.app.focused().position, TimeCode(33));
    // The copy is selected, so pressing again makes a row.
    assert_eq!(
        duplicate(&mut bench),
        [
            (5, 0),
            (6, 10),
            (7, 20),
            (1, 60),
            (3, 180),
            (2, 60),
            (4, 180)
        ]
    );
    // Clip 1 is 60 long and followed by clip 3 after 60 free frames, so its
    // copy fits. A copy of both does not, and makes room.
    bench.choose(&[1, 3]);
    let after = duplicate(&mut bench);
    assert_eq!(after.len(), 11, "{after:?}");
    bench.app.undo();
    bench.settle();
    bench.choose(&[6]);
    let after = duplicate(&mut bench);
    assert_eq!(
        after,
        [
            (5, 0),
            (6, 10),
            (8, 20),
            (7, 30),
            (1, 70),
            (3, 190),
            (2, 70),
            (4, 190)
        ]
    );
}

/// The clip after the solid runs at half speed, so it cannot be cut after an
/// odd number of frames.
#[test]
fn a_duplicate_makes_room_before_a_clip_that_cannot_be_cut_there() {
    let mut bench = Bench::new();
    bench.app.send_operations(vec![
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(3),
            color: SolidColor { r: 9, g: 9, b: 9 },
        },
        Operation::AddClip {
            track: TrackId(1),
            asset: kinewright_core::AssetId(1),
            at: TimeCode(3),
            source: TimeCode::ZERO..TimeCode(10),
        },
        Operation::SetClipSpeed {
            clip: ClipId(6),
            speed_percent: 50,
        },
    ]);
    bench.settle();
    let slow = bench.view().clip(ClipId(6)).unwrap();
    assert_eq!(slow.timeline_start, TimeCode(3));
    assert_eq!(bench.view().clip_duration(slow), Ok(TimeCode(20)));
    bench.choose(&[5]);
    bench.press(key(egui::Key::D, egui::Modifiers::CTRL));
    let clips = bench.layout().into_iter();
    assert_eq!(
        clips.map(|clip| (clip.1, clip.2)).collect::<Vec<_>>(),
        [(5, 0), (7, 3), (6, 6), (1, 63), (3, 183), (2, 63), (4, 183)],
        "{}",
        bench.app.status
    );
}

#[test]
fn text_fields_keep_their_own_copy_cut_and_paste() {
    let mut bench = Bench::new();
    bench.choose(&[1]);
    bench.press(egui::Event::Copy);
    let before = (bench.real().clone(), bench.app.focused().revision);
    let text = std::cell::RefCell::new("words".to_owned());
    let field = |app: &mut KinewrightApp, ui: &mut egui::Ui| {
        ui.text_edit_singleline(&mut *text.borrow_mut())
            .request_focus();
        KEYS(app, ui);
    };
    bench.frame(Vec::new(), field);
    bench.frame(Vec::new(), field);
    bench.app.status.clear();
    bench.frame(vec![key(egui::Key::A, egui::Modifiers::COMMAND)], field);
    bench.frame(vec![egui::Event::Copy], field);
    bench.frame(vec![egui::Event::Cut], field);
    assert_eq!(*text.borrow(), "");
    bench.frame(vec![egui::Event::Paste("typed".to_owned())], field);
    bench.frame(vec![key(egui::Key::D, egui::Modifiers::CTRL)], field);
    bench.settle();
    assert_eq!(*text.borrow(), "typed");
    assert_eq!(bench.app.status, "");
    assert_eq!(
        (bench.real().clone(), bench.app.focused().revision),
        before,
        "nothing reached the timeline"
    );
}

#[test]
fn clips_move_between_the_main_timeline_and_a_shot_but_not_a_shot_into_itself() {
    let (mut bench, shot) = Bench::with_shot();
    bench.choose(&[3]);
    bench.press(egui::Event::Copy);
    let main = bench.real().tracks.clone();
    bench.open(shot);
    let inside = bench.layout().len();
    bench.at(59);
    bench.press(paste());
    assert_eq!(bench.layout().len(), inside + 2);
    assert_eq!(bench.real().tracks, main, "only the shot changed");
    assert_eq!(
        bench.app.focused().selected_clips().len(),
        2,
        "the copies are selected in the shot"
    );
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.layout().len(), inside);

    bench.app.step_out_of_shot();
    bench.app.take_timeline_step(&bench.ctx);
    let shown = bench
        .view()
        .every_clip()
        .find(|clip| clip.content == ClipContent::Composite(shot))
        .unwrap()
        .id;
    bench.choose(&[shown.0]);
    bench.press(egui::Event::Copy);
    bench.at(239);
    bench.press(paste());
    let uses = |bench: &Bench| {
        (bench.view().every_clip())
            .filter(|clip| clip.content == ClipContent::Composite(shot))
            .count()
    };
    assert_eq!(uses(&bench), 4, "picture and sound, twice, of one shot");
    assert_eq!(bench.real().composites.len(), 1);

    bench.open(shot);
    let before = bench.real().clone();
    bench.press(paste());
    assert_eq!(bench.real(), &before);
    assert_eq!(
        bench.app.status,
        "“Composite shot 1” cannot be placed inside itself."
    );
}

#[test]
fn a_second_paste_waits_for_the_first_and_a_refused_one_lets_go() {
    let mut bench = Bench::new();
    bench.choose(&[1]);
    bench.press(egui::Event::Copy);
    bench.at(239);
    bench.frame(vec![paste()], KEYS);
    bench.frame(vec![paste()], KEYS);
    assert_eq!(bench.app.status, "Still pasting.");
    bench.settle();
    assert_eq!(bench.layout().len(), 6);

    // Another edit takes the id the paste chose.
    let taken = Operation::AddSolidClip {
        track: TrackId(1),
        timeline_start: TimeCode::ZERO,
        duration: TimeCode(10),
        color: SolidColor { r: 9, g: 9, b: 9 },
    };
    bench
        .app
        .focused_mut()
        .send_manual_command(Command::Do(taken))
        .unwrap();
    bench.frame(vec![paste()], KEYS);
    bench.settle();
    assert_eq!(bench.layout().len(), 7, "the paste was refused");
    let session = bench.app.focused();
    assert_eq!(
        session.selected_clips(),
        [ClipId(5), ClipId(6)].into(),
        "the other edit's clip is not taken for the copy"
    );
    bench.press(paste());
    assert_eq!(bench.layout().len(), 9, "and the next one lands");
}

#[test]
fn a_paste_planned_before_another_edit_is_refused_and_can_be_made_again() {
    let mut bench = Bench::new();
    bench.choose(&[1]);
    bench.press(egui::Event::Copy);
    bench.at(239);
    // Another edit lands first. It takes no id the paste chose.
    let other = Operation::AddMarker {
        marker: kinewright_core::Marker {
            id: kinewright_core::MarkerId(1),
            position: TimeCode::ZERO,
            label: "Agent".to_owned(),
            color_token: 0,
        },
    };
    let session = bench.app.focused_mut();
    session.send_manual_command(Command::Do(other)).unwrap();
    bench.frame(vec![paste()], KEYS);
    bench.settle();
    assert_eq!(bench.layout().len(), 4, "the paste was refused");
    assert_eq!(
        bench.app.status,
        "The timeline moved between planning this edit and sending it, so nothing was applied."
    );
    assert!(bench.app.clip_clipboard.pasting.is_none());
    bench.press(paste());
    assert_eq!(bench.layout().len(), 6, "and the next one lands");
}

#[test]
fn clips_of_another_project_paste_only_when_they_need_nothing_from_it() {
    let mut bench = Bench::with_solid(0);
    bench.choose(&[1]);
    bench.press(egui::Event::Copy);
    bench.app.clip_clipboard.held.as_mut().unwrap().session = 99;
    let before = bench.real().clone();
    bench.press(paste());
    assert_eq!(bench.real(), &before);
    assert!(
        bench.app.status.contains("another project"),
        "{}",
        bench.app.status
    );

    bench.choose(&[5]);
    bench.press(egui::Event::Copy);
    bench.app.clip_clipboard.held.as_mut().unwrap().session = 99;
    bench.at(30);
    bench.press(paste());
    assert_eq!(bench.layout().len(), 6);
}

/// Undoing an import frees its id, and the next import takes it.
#[test]
fn copied_clips_are_let_go_when_their_media_leaves_the_project() {
    let mut bench = Bench::new();
    let mut asset = bench.real().media_pool[0].clone();
    asset.id = kinewright_core::AssetId(2);
    bench.app.send_operation(Operation::AddAsset { asset });
    bench.settle();
    bench.app.send_operation(Operation::AddClip {
        track: TrackId(1),
        asset: kinewright_core::AssetId(2),
        at: TimeCode::ZERO,
        source: TimeCode::ZERO..TimeCode(20),
    });
    bench.settle();
    bench.choose(&[5]);
    bench.press(egui::Event::Copy);
    assert!(bench.app.clip_clipboard.held.is_some());
    bench.app.undo();
    bench.settle();
    assert!(
        bench.app.clip_clipboard.held.is_some(),
        "the media is there"
    );
    bench.app.undo();
    bench.settle();
    assert!(bench.app.clip_clipboard.held.is_none());
}

const SHAPE: TrackId = TrackId(3);

fn shape_track() -> Operation {
    Operation::AddTrack {
        track: Track {
            id: SHAPE,
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
}

fn shape(frames: i64) -> Operation {
    Operation::AddSolidClip {
        track: SHAPE,
        timeline_start: TimeCode(60),
        duration: TimeCode(frames),
        color: SolidColor { r: 9, g: 9, b: 9 },
    }
}

fn shaped(by: Option<TrackId>) -> Operation {
    Operation::SetClipTrackMatte {
        clip: ClipId(1),
        matte: by.map(|track| TrackMatte {
            track,
            channel: MatteChannel::Alpha,
            invert: false,
        }),
    }
}

impl Bench {
    fn apply(&mut self, operations: Vec<Operation>) {
        self.app.send_operations(operations);
        self.settle();
    }

    /// Clip 1 is shaped by clip 5, on a track of its own.
    fn with_matte() -> Self {
        let mut bench = Self::new();
        bench.apply(vec![shape_track(), shape(60), shaped(Some(SHAPE))]);
        bench
    }

    fn copy_clip_1(&mut self) {
        self.choose(&[1]);
        self.press(egui::Event::Copy);
        assert!(self.holds());
    }

    fn holds(&self) -> bool {
        self.app.clip_clipboard.held.is_some()
    }
}

/// Another shape on a track with the id of the first one.
fn other_shape() -> Vec<Operation> {
    vec![
        shaped(None),
        Operation::RemoveTrack { track: SHAPE },
        shape_track(),
        shape(7),
        shaped(Some(SHAPE)),
    ]
}

#[test]
fn copied_clips_are_let_go_when_another_track_takes_the_id_of_their_matte() {
    let mut bench = Bench::with_matte();
    bench.copy_clip_1();
    bench.apply(other_shape());
    assert!(!bench.holds(), "done");
    let before = bench.real().clone();
    bench.press(paste());
    assert_eq!(bench.real(), &before);
    assert_eq!(bench.app.status, "No clips copied.");

    bench.copy_clip_1();
    bench.app.undo();
    bench.settle();
    assert!(!bench.holds(), "undone");
    bench.copy_clip_1();
    bench.app.redo();
    bench.settle();
    assert!(!bench.holds(), "redone");
}

#[test]
fn editing_and_undoing_elsewhere_keeps_the_copied_clips() {
    let mut bench = Bench::with_matte();
    bench.copy_clip_1();
    bench.apply(vec![Operation::SetSolidColor {
        clip: ClipId(5),
        color: SolidColor { r: 1, g: 2, b: 3 },
    }]);
    assert!(bench.holds(), "the matte can be edited");
    bench.at(239);
    bench.press(paste());
    bench.apply(vec![Operation::DeleteClip { clip: ClipId(3) }]);
    for _ in 0..2 {
        bench.app.undo();
        bench.settle();
        assert!(bench.holds(), "undoing a paste or a delete");
    }
    bench.app.redo();
    bench.settle();
    assert!(bench.holds(), "or redoing it");

    bench.app.ripple_mode = true;
    bench.choose(&[1]);
    bench.press(egui::Event::Cut);
    bench.app.undo();
    bench.settle();
    assert!(bench.holds(), "a cut that closed the gap, undone");
}

#[test]
fn the_menu_offers_what_can_be_done_and_does_it() {
    let mut bench = Bench::new();
    bench.app.focused_mut().selected_clip = None;
    bench.click("menu_paste", MENU);
    bench.click("menu_copy", MENU);
    assert!(
        bench.app.clip_clipboard.held.is_none(),
        "both are greyed out"
    );
    bench.choose(&[3]);
    bench.click("menu_copy", MENU);
    bench.at(80);
    bench.click("menu_paste", MENU);
    let starts: Vec<_> = bench.layout().into_iter().map(|clip| clip.2).collect();
    assert_eq!(
        starts,
        [60, 80, 180, 60, 80, 180],
        "it covers clips 1 and 2"
    );
    bench.click("menu_cut", MENU);
    assert_eq!(bench.layout().len(), 4);
    bench.click("menu_paste_insert", MENU);
    assert_eq!(bench.layout().len(), 6);
    bench.click("menu_duplicate", MENU);
    assert_eq!(bench.layout().len(), 8);
}
