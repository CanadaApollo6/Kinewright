use kinewright_core::{
    Clip, ClipId, Effect, EffectId, Marker, MarkerId, ParamValue, Rational, SolidColor,
    TemplateField, Title, TitleAlignment, Track, TrackId, TrackKind,
};

use super::*;
use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};

pub(crate) const TEMPLATE: CompositeId = CompositeId(1);
const PLAIN: CompositeId = CompositeId(2);
const OTHER_RATE: CompositeId = CompositeId(3);
pub(crate) const BAR: ClipId = ClipId(10);
pub(crate) const PERSON: ClipId = ClipId(11);
pub(crate) const ROLE: ClipId = ClipId(12);
pub(crate) const BLUE: SolidColor = SolidColor {
    r: 10,
    g: 20,
    b: 200,
};

pub(crate) fn title(text: &str) -> ClipContent {
    ClipContent::Title(Title {
        text: text.into(),
        ..Title::default()
    })
}

pub(crate) fn clip(id: ClipId, content: ClipContent, at: i64, length: i64) -> Clip {
    Clip::showing(id, content, TimeCode::ZERO..TimeCode(length), TimeCode(at))
}

pub(crate) fn track(id: u64, clips: Vec<Clip>) -> Track {
    Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips,
    }
}

fn shot(id: CompositeId, name: &str, fps: u32, layers: Vec<Clip>) -> CompositeShot {
    CompositeShot {
        id,
        name: name.to_owned(),
        tracks: layers
            .into_iter()
            .map(|layer| track(layer.id.0 + 100, vec![layer]))
            .collect(),
        markers: Vec::new(),
        audio_mix: kinewright_core::AudioMix::default(),
        fps: Rational::new(fps, 1).unwrap(),
        resolution: (1_920, 1_080),
        duration: TimeCode(60),
        template_fields: TemplateFields::All,
    }
}

pub(crate) fn project() -> Document {
    let shown = |id, at| clip(ClipId(id), ClipContent::Composite(TEMPLATE), at, 60);
    let solid = ClipContent::Solid(BLUE);
    let document = Document {
        tracks: vec![
            track(1, vec![clip(ClipId(1), solid.clone(), 0, 300)]),
            track(2, vec![shown(2, 0), shown(3, 200)]),
        ],
        composites: vec![
            shot(
                TEMPLATE,
                "Lower third",
                30,
                vec![
                    clip(BAR, solid.clone(), 0, 60),
                    clip(PERSON, title("Jane Doe"), 0, 60),
                    clip(ROLE, title("Director"), 0, 60),
                ],
            ),
            shot(PLAIN, "Plain", 30, vec![clip(ClipId(20), solid, 0, 60)]),
            shot(
                OTHER_RATE,
                "Other rate",
                24,
                vec![clip(ClipId(30), title("Hello"), 0, 60)],
            ),
        ],
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1_920, 1_080),
        duration: TimeCode(300),
        ..Document::default()
    };
    document.validate().expect("the fixture is a legal project");
    document
}

/// Titles that fade, so the lower third has an opening and an ending to keep.
fn faded() -> Document {
    let mut document = project();
    for track in &mut document.composites[0].tracks {
        if let ClipContent::Title(title) = &mut track.clips[0].content {
            title.fade_in_frames = TimeCode(8);
            title.fade_out_frames = TimeCode(12);
        }
    }
    document.validate().expect("the fixture is a legal project");
    document
}

const WINNER: &str = "graphic_copy_text:103";
const OPPONENT: &str = "graphic_copy_text:108";
/// A surname that stops short of the score, and one that runs into it.
const FITS: &str = "Vandenberg-Castellanos";
const TOO_WIDE: &str = "Featherstonehaugh-Adeyemi";

/// A match result with twelve fields, where each surname has a score beside it.
fn card() -> Document {
    use TitleAlignment::{Center, Left};

    let layers = [
        ("Round", "Final", 1, Left, -55, -2_972),
        ("Winner given name", "Ana", 0, Left, 219, -1_700),
        ("Winner surname", "Silva", 2, Left, 219, -764),
        ("Winner sets", "0", 2, Center, 1_625, -764),
        ("Winner aces", "0", 1, Center, 2_625, -764),
        ("Winner winners", "0", 1, Center, 3_625, -764),
        ("Opponent given name", "Eva", 0, Left, 219, 944),
        ("Opponent surname", "Novak", 2, Left, 219, 1_800),
        ("Opponent sets", "0", 2, Center, 1_625, 1_800),
        ("Opponent aces", "0", 1, Center, 2_625, 1_800),
        ("Opponent winners", "0", 1, Center, 3_625, 1_800),
        ("Set scores", "0–0", 0, Left, -39, 3_111),
    ];
    let mut fields = Vec::new();
    let mut clips = Vec::new();
    for (id, (name, text, font_size_token, alignment, x, y)) in (101..).zip(layers) {
        fields.push(TemplateField {
            clip: ClipId(id),
            name: name.to_owned(),
            outline: false,
        });
        let words = ClipContent::Title(Title {
            text: text.into(),
            font_size_token,
            alignment,
            background_scrim: false,
            fade_in_frames: TimeCode(8),
            fade_out_frames: TimeCode(12),
            ..Title::default()
        });
        let place = Effect {
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: [("x_basis_points", x), ("y_basis_points", y)]
                .map(|(name, value)| (name.to_owned(), ParamValue::Integer(value)))
                .into(),
            keyframes: std::collections::BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        };
        clips.push(Clip {
            effects: vec![place],
            ..clip(ClipId(id), words, 0, 60)
        });
    }
    let mut document = project();
    document.composites[0] = CompositeShot {
        template_fields: TemplateFields::Selected(fields),
        ..shot(TEMPLATE, "Match result", 30, clips)
    };
    document.validate().expect("the fixture is a legal project");
    document
}

pub(crate) struct Bench {
    pub(crate) app: KinewrightApp,
    ctx: egui::Context,
    time: f64,
    pub(crate) screen: egui::Vec2,
    rects: Vec<(String, egui::Rect)>,
    texts: Vec<String>,
    _engine: Arc<kinewright_media::FfmpegMediaEngine>,
}

pub(crate) type Draw = fn(&mut KinewrightApp, &mut egui::Ui);

pub(crate) const DIALOG: Draw = |app, ui| app.show_graphic_copy_dialog(ui.ctx());
pub(crate) const CARDS: Draw = KinewrightApp::shot_list;

impl Bench {
    pub(crate) fn new() -> Self {
        Self::on(project())
    }

    pub(crate) fn on(document: Document) -> Self {
        let (mut app, engine) = in1_harness(document);
        in1_silence_media_events(&mut app);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        app.focused_mut().position = TimeCode(100);
        Self {
            app,
            ctx,
            time: 0.0,
            screen: egui::vec2(900.0, 700.0),
            rects: Vec::new(),
            texts: Vec::new(),
            _engine: engine,
        }
    }

    fn open() -> Self {
        Self::open_on(project())
    }

    fn open_on(document: Document) -> Self {
        let mut bench = Self::on(document);
        bench.app.open_graphic_copy_dialog(TEMPLATE);
        assert!(bench.app.graphic_copy_dialog.is_some());
        bench
    }

    pub(crate) fn settle(&mut self) {
        self.app
            .focused()
            .core
            .request(Command::Query(kinewright_core::Query::Document))
            .unwrap();
        self.app.poll_background(&self.ctx);
        self.app.take_timeline_step(&self.ctx);
    }

    pub(crate) fn frame(&mut self, events: Vec<egui::Event>, draw: Draw) {
        self.frame_with_focus(events, true, draw);
    }

    pub(crate) fn frame_with_focus(&mut self, events: Vec<egui::Event>, focused: bool, draw: Draw) {
        self.time += 0.05;
        let _ = crate::mixer_ui::take_strip_rects();
        let app = &mut self.app;
        let output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.screen)),
                time: Some(self.time),
                focused,
                events,
                ..Default::default()
            },
            |ui| draw(app, ui),
        );
        self.rects = crate::mixer_ui::take_strip_rects();
        self.texts = crate::theme::painted_text(&output);
    }

    pub(crate) fn shows(&self, text: &str) -> bool {
        self.texts.iter().any(|shown| shown.contains(text))
    }

    pub(crate) fn rect(&self, name: &str) -> Option<egui::Rect> {
        self.rects
            .iter()
            .find(|(held, _)| held == name)
            .map(|(_, rect)| *rect)
    }

    /// Everything drawn under this name, in order.
    pub(crate) fn rects(&self, name: &str) -> Vec<egui::Rect> {
        (self.rects.iter().filter(|(held, _)| held == name))
            .map(|(_, rect)| *rect)
            .collect()
    }

    /// Give the Program viewer a picture this many pixels big.
    pub(crate) fn show_picture(&mut self, size: [usize; 2]) {
        let picture = egui::ColorImage::filled(size, egui::Color32::GRAY);
        let options = egui::TextureOptions::LINEAR;
        self.app.texture = Some(self.ctx.load_texture("picture", picture, options));
    }

    pub(crate) fn press(&mut self, name: &str, draw: Draw) {
        // A window's first frames only measure and place it.
        for _ in 0..3 {
            self.frame(Vec::new(), draw);
        }
        let at = self
            .rect(name)
            .unwrap_or_else(|| panic!("{name} is drawn: {:?}", self.rects))
            .center();
        self.press_at(at, draw);
    }

    fn press_at(&mut self, at: egui::Pos2, draw: Draw) {
        self.drag(at, at, draw);
    }

    pub(crate) fn drag(&mut self, from: egui::Pos2, to: egui::Pos2, draw: Draw) {
        self.frame(vec![egui::Event::PointerMoved(from)], draw);
        self.frame(vec![button(from, true)], draw);
        if from != to {
            self.frame(vec![egui::Event::PointerMoved(to)], draw);
        }
        self.frame(vec![button(to, false)], draw);
    }

    fn write(&mut self, name: &str, text: &str) {
        self.write_in(name, text, DIALOG);
    }

    pub(crate) fn write_in(&mut self, name: &str, text: &str, draw: Draw) {
        self.press(name, draw);
        self.frame(Vec::new(), draw);
        let select_all = egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        self.frame(vec![select_all, egui::Event::Paste(text.to_owned())], draw);
        self.frame(Vec::new(), draw);
    }

    pub(crate) fn place(&mut self) {
        self.press("graphic_copy_place", DIALOG);
        self.settle();
        self.frame(Vec::new(), DIALOG);
    }

    pub(crate) fn document(&self) -> Arc<Document> {
        Arc::clone(&self.app.focused().document)
    }

    fn dialog(&self) -> &GraphicCopyDialog {
        self.app
            .graphic_copy_dialog
            .as_ref()
            .expect("the dialog is open")
    }

    /// The overlap warning as painted, if there is one.
    fn notice(&self) -> Option<&str> {
        let text = self.texts.iter().find(|text| text.contains("may overlap"));
        assert_eq!(text.is_some(), self.rect("graphic_copy_overlap").is_some());
        text.map(String::as_str)
    }

    /// Whether a field is wholly inside the part of the list on screen.
    fn in_view(&self, name: &str) -> bool {
        let view = self.rect("graphic_copy_fields").unwrap().expand(0.5);
        let field = self.rect(name).unwrap();
        view.top() <= field.top() && field.bottom() <= view.bottom()
    }

    fn scroll_to(&mut self, name: &str) {
        for _ in 0..4 {
            self.frame(Vec::new(), DIALOG);
        }
        let view = self.rect("graphic_copy_fields").unwrap().center();
        let field = self.rect(name).unwrap().center();
        self.frame(vec![egui::Event::PointerMoved(view)], DIALOG);
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, view.y - field.y),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![wheel], DIALOG);
        for _ in 0..30 {
            self.frame(Vec::new(), DIALOG);
        }
        assert!(self.in_view(name), "{name}: {:?}", self.rects);
    }

    /// Scroll to a field, type in it, and let the window settle.
    fn fill(&mut self, name: &str, text: &str) {
        self.scroll_to(name);
        self.write(name, text);
        for _ in 0..12 {
            self.frame(Vec::new(), DIALOG);
        }
    }

    /// Open the paste box and paste at once, without clicking in the box.
    fn paste(&mut self, rows: &str) {
        self.scroll_to("graphic_copy_paste");
        self.press("graphic_copy_paste", DIALOG);
        self.frame(Vec::new(), DIALOG);
        self.frame(vec![egui::Event::Paste(rows.to_owned())], DIALOG);
        self.frame(Vec::new(), DIALOG);
        assert_eq!(self.dialog().paste.rows.as_ref().unwrap().text, rows);
        assert!(
            self.rect("graphic_copy_place").is_none(),
            "the old values cannot be placed while the rows are open"
        );
    }

    fn paste_and_fill(&mut self, rows: &str) {
        self.paste(rows);
        self.press("graphic_copy_rows_fill", DIALOG);
        for _ in 0..4 {
            self.frame(Vec::new(), DIALOG);
        }
    }

    /// The error in the paste box, which stays open with the rows in it.
    fn rows_error(&self) -> &str {
        let pasted = self
            .dialog()
            .paste
            .rows
            .as_ref()
            .expect("the rows stay open");
        let error = pasted.error.as_deref().expect("the rows are rejected");
        assert!(self.shows(error), "{:?}", self.texts);
        error
    }

    fn refusal(&mut self) -> String {
        self.frame(Vec::new(), DIALOG);
        let planned = self.dialog().planned.as_ref().expect("a plan was made");
        planned.plan.as_ref().expect_err("it is refused").clone()
    }

    pub(crate) fn add_marker(&mut self) {
        self.app.send_operation(Operation::AddMarker {
            marker: Marker {
                id: MarkerId(1),
                position: TimeCode(1),
                label: "Marker 1".to_owned(),
                color_token: 0,
            },
        });
    }
}

/// The first mouse button going down or up here.
pub(crate) fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        in1_shutdown(&mut self.app);
    }
}

pub(crate) fn contents(shot: &CompositeShot) -> Vec<ClipContent> {
    shot.tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| clip.content.clone())
        .collect()
}

#[test]
fn a_card_offers_a_copy_for_a_shot_with_a_title_beside_the_linked_add() {
    let mut bench = Bench::new();
    bench.frame(Vec::new(), CARDS);
    assert!(bench.rect("shot_template:1").is_some());
    assert!(bench.rect("shot_template:2").is_none(), "it has no title");
    bench.press("shot_template:1", CARDS);
    assert_eq!(bench.dialog().template.id, TEMPLATE);
    assert_eq!(bench.dialog().name, "Lower third copy");

    bench.press("shot_add:1", CARDS);
    bench.settle();
    let document = bench.document();
    assert_eq!(document.composites, project().composites);
    let uses = document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.content.composite() == Some(TEMPLATE))
        .count();
    assert_eq!(uses, 3);
}

#[test]
fn an_edited_copy_lands_at_the_playhead_and_one_undo_takes_it_back() {
    let mut bench = Bench::open();
    let before = bench.document();
    let revision = bench.app.focused().revision;
    bench.write("graphic_copy_name", "Sam's lower third");
    bench.write("graphic_copy_text:11", "Sam Lee\nthe second");
    bench.write("graphic_copy_red:10", "250");
    bench.settle();
    assert_eq!(
        bench.app.focused().revision,
        revision,
        "typing edits nothing"
    );
    assert_eq!(before, bench.document());

    bench.place();
    assert!(
        bench.app.graphic_copy_dialog.is_none(),
        "{}",
        bench.app.status
    );
    let after = bench.document();
    assert_eq!(after.composites[..3], before.composites[..]);
    assert_eq!(after.composites.len(), 4);
    let copy = &after.composites[3];
    assert_eq!(copy.name, "Sam's lower third");
    assert_eq!(
        contents(copy),
        [
            ClipContent::Solid(SolidColor { r: 250, ..BLUE }),
            title("Sam Lee\nthe second"),
            title("Director"),
        ]
    );
    let upper = &after.tracks[1].clips;
    assert_eq!(upper.len(), 3);
    for held in &before.tracks[1].clips {
        assert!(upper.contains(held), "the other uses are as they were");
    }
    let placed = upper
        .iter()
        .find(|clip| clip.content.composite() == Some(copy.id))
        .expect("the copy is on the free upper track");
    assert_eq!(placed.timeline_start, TimeCode(100));

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().tracks, before.tracks);
    assert_eq!(bench.document().composites, before.composites);
}

#[test]
fn a_typed_length_is_placed_and_one_undo_takes_it_back() {
    let mut bench = Bench::open_on(faded());
    let before = bench.document();
    let hold = graphic_copy::hold(&before.composites[0]).expect("it holds still");
    bench.write("graphic_copy_name", "Guest intro");
    bench.write("graphic_copy_text:11", "Sam Lee");
    let draft = bench.dialog().fields.clone();
    assert_eq!(bench.dialog().length, "60", "it starts at the original");
    assert!(bench.shows(&hold_note(hold)), "{:?}", bench.texts);

    // Another use starts at 200, so only the longer copy needs a new track.
    for (length, creates_track) in [(120, true), (45, false)] {
        bench.write("graphic_copy_length", &length.to_string());
        let planned = bench.dialog().planned.as_ref().unwrap();
        let plan = planned.plan.as_ref().expect("the length fits");
        assert_eq!(plan.duration, TimeCode(length));
        assert_eq!(plan.creates_track, creates_track);
        assert!(
            bench.shows(&format!("· {length} frames ·")),
            "{:?}",
            bench.texts
        );
        assert_eq!(bench.dialog().name, "Guest intro");
        assert_eq!(bench.dialog().fields, draft);
    }
    assert_eq!(bench.document(), before, "typing edits nothing");

    bench.place();
    assert!(
        bench.app.graphic_copy_dialog.is_none(),
        "{}",
        bench.app.status
    );
    let after = bench.document();
    assert_eq!(after.composites[..3], before.composites[..]);
    let copy = &after.composites[3];
    assert_eq!(copy.name, "Guest intro");
    assert_eq!(copy.duration, TimeCode(45));
    let placed = after.tracks[1]
        .clips
        .iter()
        .find(|clip| clip.content.composite() == Some(copy.id))
        .expect("the copy is on the free upper track");
    assert_eq!(placed.timeline_start, TimeCode(100));
    assert_eq!(placed.source_range, TimeCode::ZERO..TimeCode(45));

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().tracks, before.tracks);
    assert_eq!(bench.document().composites, before.composites);
}

#[test]
fn an_unusable_length_places_nothing_and_reset_brings_the_original_back() {
    let mut bench = Bench::open_on(faded());
    bench.write("graphic_copy_name", "Guest intro");
    bench.write("graphic_copy_text:11", "Sam Lee");
    let draft = bench.dialog().fields.clone();
    let revision = bench.app.focused().revision;
    let shortest = bench.dialog().hold.clone().unwrap().minimum_duration;
    let too_short = (shortest.0 - 1).to_string();
    for (typed, number) in [
        (" ", false),
        ("2 s", false),
        ("45.5", false),
        ("99999999999999999999", false),
        ("0", true),
        ("-45", true),
        (too_short.as_str(), true),
    ] {
        bench.write("graphic_copy_length", typed);
        let reason = bench.refusal();
        assert!(bench.shows(&reason), "{typed}: {:?}", bench.texts);
        assert!(
            number || reason.contains("whole number of frames or choose Reset to 60"),
            "{typed}: {reason}"
        );
        bench.place();
        assert_eq!(bench.app.focused().revision, revision, "{typed}");
        assert_eq!(bench.dialog().length, typed);
    }

    bench.press("graphic_copy_length_reset", DIALOG);
    assert_eq!(bench.dialog().length, "60");
    assert_eq!(bench.dialog().name, "Guest intro");
    assert_eq!(bench.dialog().fields, draft);
    bench.place();
    let document = bench.document();
    assert_eq!(document.composites.len(), 4, "{}", bench.app.status);
    assert_eq!(document.composites[3].duration, TimeCode(60));
}

#[test]
fn an_overlong_title_leaves_the_length_control_available() {
    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", &"A".repeat(513));
    let reason = bench.refusal();
    assert!(bench.rect("graphic_copy_length").is_some());
    assert_eq!(
        bench.texts.iter().filter(|t| t.contains(&reason)).count(),
        1
    );
    bench.write("graphic_copy_text:11", "Sam Lee");
    assert!(bench.dialog().planned.as_ref().unwrap().plan.is_ok());
}

#[test]
fn a_longer_name_can_remove_the_hold_without_trapping_the_draft() {
    let mut document = project();
    let ClipContent::Title(name) = &mut document.composites[0].tracks[1].clips[0].content else {
        unreachable!()
    };
    name.words_revealed = 2;
    let mut bench = Bench::open_on(document);
    bench.write("graphic_copy_length", "100");
    bench.write("graphic_copy_text:11", "Sam Lee Jr");
    assert!(bench.dialog().hold.is_err());
    let reason = bench.refusal();
    assert_eq!(
        bench.texts.iter().filter(|t| t.contains(&reason)).count(),
        1
    );
    assert_eq!(bench.dialog().length, "100");
    bench.place();
    assert_eq!(bench.document().composites.len(), 3);
    bench.press("graphic_copy_length_reset", DIALOG);
    assert_eq!(bench.dialog().length, "60");
    assert!(bench.dialog().planned.as_ref().unwrap().plan.is_ok());
    bench.write("graphic_copy_text:11", "Sam Lee");
    assert!(bench.dialog().hold.is_ok());
    bench.write("graphic_copy_length", "100");
    bench.place();
    assert_eq!(bench.document().composites[3].duration, TimeCode(100));
}

#[test]
fn a_shot_that_never_holds_still_says_why_and_copies_at_its_own_length() {
    let mut document = project();
    // The titles take turns, so they are never on screen together.
    let tracks = &mut document.composites[0].tracks;
    tracks[1].clips = vec![clip(PERSON, title("Jane Doe"), 0, 30)];
    tracks[2].clips = vec![clip(ROLE, title("Director"), 30, 30)];
    let mut bench = Bench::open_on(document);
    let reason = bench
        .dialog()
        .hold
        .clone()
        .expect_err("nothing holds")
        .to_string();
    bench.write("graphic_copy_name", " ");
    let name_error = bench.refusal();
    assert!(bench.shows(&name_error));
    assert!(bench.rect("graphic_copy_length").is_none());
    bench.write("graphic_copy_name", "Guest intro");
    bench.write("graphic_copy_text:11", "Sam Lee");
    assert!(bench.rect("graphic_copy_length").is_none());
    assert!(
        bench.shows("Fixed length of 60 frames"),
        "{:?}",
        bench.texts
    );
    assert!(bench.shows(&reason), "{:?}", bench.texts);

    bench.place();
    let document = bench.document();
    assert_eq!(document.composites.len(), 4, "{}", bench.app.status);
    assert_eq!(document.composites[3].duration, TimeCode(60));
    assert_eq!(contents(&document.composites[3])[1], title("Sam Lee"));
}

#[test]
fn the_length_note_names_the_last_frame_that_changes() {
    let note = |start, end, shortest| {
        hold_note(Hold {
            start: TimeCode(start),
            end: TimeCode(end),
            minimum_duration: TimeCode(shortest),
        })
    };
    assert!(note(14, 58, 27).contains("frames 14–57"));
    assert!(note(0, 1, 1).contains("frame 0 ·"));
}

#[test]
fn a_name_in_use_or_blank_is_refused_and_place_stays_off() {
    let mut bench = Bench::open();
    let before = bench.app.focused().revision;
    for name in ["Lower third", "  "] {
        bench.write("graphic_copy_name", name);
        assert!(!bench.refusal().is_empty());
        bench.place();
        assert_eq!(bench.app.focused().revision, before);
        assert_eq!(bench.dialog().name, name);
    }
}

#[test]
fn a_shot_that_cannot_be_copied_says_why() {
    let mut bench = Bench::new();
    bench.press("shot_template:3", CARDS);
    let reason = bench.refusal();
    assert!(reason.contains("frame rate"), "{reason}");
    assert!(bench.rect("graphic_copy_name").is_none());
    let before = bench.app.focused().revision;
    bench.place();
    assert_eq!(bench.app.focused().revision, before);
}

#[test]
fn an_open_shot_or_playback_turns_the_actions_off_and_keeps_the_draft() {
    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", "Sam Lee");
    let draft = bench.dialog().fields.clone();
    let before = bench.app.focused().revision;
    let refused = |bench: &mut Bench| {
        assert!(bench.app.graphic_copy_block().is_some());
        bench.press("graphic_copy_place", DIALOG);
        assert_eq!(bench.dialog().fields, draft);
        assert!(bench.dialog().sent.is_none());
        let dialog = bench.app.graphic_copy_dialog.take();
        bench.press("shot_template:1", CARDS);
        assert!(bench.app.graphic_copy_dialog.is_none());
        bench.app.graphic_copy_dialog = dialog;
    };

    bench.app.playing = true;
    refused(&mut bench);
    bench.app.playing = false;

    bench.app.open_shot(TEMPLATE);
    bench.app.take_timeline_step(&bench.ctx);
    refused(&mut bench);
    bench.app.leave_shots();

    assert_eq!(bench.app.focused().revision, before);
    bench.place();
    assert_eq!(bench.document().composites.len(), 4);
}

#[test]
fn a_copy_dropped_during_recovery_keeps_the_draft_without_locking_it() {
    use kinewright_media::test_support::{TempDirectory, workspace_target_dir};
    use kinewright_project::{editing_session::Ja1EditingSession, storage_budget::StorageLimits};

    let temp = TempDirectory::new_in(&workspace_target_dir(), "graphic-copy-recovery");
    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", "Robin Wu");
    let draft = bench.dialog().fields.clone();
    let before = bench.document();
    let revision = bench.app.focused().revision;
    let dialog = bench.app.graphic_copy_dialog.as_mut().unwrap();
    dialog.sent = Some(Sent {
        revision,
        composite: CompositeId(4),
        name: dialog.name.clone(),
    });
    let owner = Ja1EditingSession::new(
        temp.root(),
        &bench.app.focused().core,
        StorageLimits::default(),
    )
    .unwrap();
    let mut attachment = crate::ja1_attachment::Ja1Attachment::new(owner).unwrap();
    attachment.operation_panicked();
    bench.app.focused_mut().ja1 = Some(attachment);

    assert!(bench.app.graphic_copy_block().is_some());
    bench.press("graphic_copy_place", DIALOG);
    assert_eq!(bench.dialog().fields, draft);
    assert!(bench.dialog().sent.is_none());
    bench.write("graphic_copy_text:11", "Another name");
    assert_ne!(bench.dialog().fields, draft);
    assert_eq!(bench.document(), before);
}

#[test]
fn a_template_edited_since_the_dialog_opened_is_refused() {
    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", "Sam Lee");
    bench.add_marker();
    bench.settle();
    bench.frame(Vec::new(), DIALOG);
    let planned = bench.dialog().planned.as_ref().unwrap();
    assert!(planned.plan.is_ok(), "an edit elsewhere does not matter");

    bench.app.send_operation(
        Operation::SetSolidColor {
            clip: BAR,
            color: SolidColor::default(),
        }
        .inside(TEMPLATE),
    );
    bench.settle();
    let reason = bench.refusal();
    assert!(reason.contains("changed after you opened this"), "{reason}");
    bench.place();
    assert_eq!(bench.document().composites.len(), 3);
}

#[test]
fn an_edit_that_lands_first_refuses_the_copy_and_keeps_the_draft() {
    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", "Sam Lee");
    bench.write("graphic_copy_length", "45");
    let draft = bench.dialog().fields.clone();
    // The app has not heard of the marker yet, so it sends the plan it shows.
    bench.add_marker();
    bench.press("graphic_copy_place", DIALOG);
    assert!(bench.dialog().sent.is_some());
    bench.settle();
    bench.frame(Vec::new(), DIALOG);
    assert_eq!(bench.document().markers.len(), 1);
    assert_eq!(bench.document().composites.len(), 3);
    assert_eq!(bench.dialog().fields, draft);
    assert_eq!(bench.dialog().length, "45");
    assert!(bench.dialog().sent.is_none());

    bench.place();
    assert_eq!(bench.document().composites.len(), 4);
    assert_eq!(bench.document().composites[3].duration, TimeCode(45));
    assert!(bench.app.graphic_copy_dialog.is_none());
}

#[test]
fn a_queued_copy_stays_locked_until_the_project_accepts_it() {
    use kinewright_core::{CoreMutationRefusal, Event};
    use kinewright_project::{
        operation_actor::{Error, Refusal},
        operation_protocol::Conflict,
    };

    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", "Robin Wu");
    let submitted = bench.dialog().fields.clone();
    bench.press("graphic_copy_place", DIALOG);
    let (sender, receiver) = crossbeam_channel::unbounded();
    let accepted = std::mem::replace(&mut bench.app.focused_mut().core_events, receiver);
    for waiting in [
        Err(Refusal {
            error: Error::Protocol(Conflict::Backpressure),
            token: None,
        }),
        Ok(Event::MutationRefused {
            reason: CoreMutationRefusal::ManualBackpressure,
            token: None,
        }),
    ] {
        sender.send(waiting).unwrap();
        bench.app.poll_background(&bench.ctx);
        bench.frame(Vec::new(), DIALOG);
        assert!(bench.dialog().sent.is_some());
        bench.write("graphic_copy_text:11", "Someone else");
        assert_eq!(bench.dialog().fields, submitted);
        bench.write("graphic_copy_length", "45");
        assert_eq!(bench.dialog().length, "60");
    }
    bench.app.focused_mut().core_events = accepted;
    bench.settle();
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.app.graphic_copy_dialog.is_none());
    assert_eq!(bench.document().composites.len(), 4);
}

#[test]
fn a_rejected_batch_keeps_the_draft_and_allows_another_attempt() {
    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", "Robin Wu");
    let draft = bench.dialog().fields.clone();
    let before = bench.document();
    let dialog = bench.app.graphic_copy_dialog.as_mut().unwrap();
    let planned = dialog.planned.as_mut().unwrap().plan.as_mut().unwrap();
    planned.operations.push(Operation::AddComposite {
        composite: TEMPLATE,
        name: "Duplicate".into(),
    });
    bench.place();
    assert_eq!(bench.document(), before);
    assert_eq!(bench.dialog().fields, draft);
    bench.place();
    assert_eq!(bench.document().composites.len(), 4);
    assert!(bench.app.graphic_copy_dialog.is_none());
}

#[test]
fn opening_the_same_template_again_keeps_the_draft_and_cancel_drops_it() {
    let mut bench = Bench::open();
    bench.write("graphic_copy_text:11", "Sam Lee");
    let draft = bench.dialog().fields.clone();
    bench.app.open_graphic_copy_dialog(TEMPLATE);
    assert_eq!(bench.dialog().fields, draft);
    let before = bench.app.focused().revision;
    bench.press("graphic_copy_cancel", DIALOG);
    bench.settle();
    assert!(bench.app.graphic_copy_dialog.is_none());
    assert_eq!(bench.app.focused().revision, before);
}

#[test]
fn another_project_or_studio_closes_the_dialog() {
    let mut bench = Bench::open();
    bench.app.graphic_copy_dialog.as_mut().unwrap().session = u64::MAX;
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.app.graphic_copy_dialog.is_none());

    bench.app.open_graphic_copy_dialog(TEMPLATE);
    bench.app.focused_mut().studio.mode = Mode::Studio;
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.app.graphic_copy_dialog.is_none());
}

#[test]
fn on_a_small_screen_the_fields_scroll_and_the_buttons_stay() {
    let mut bench = Bench::open();
    bench.screen = egui::vec2(640.0, 360.0);
    for _ in 0..4 {
        bench.frame(Vec::new(), DIALOG);
    }
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, bench.screen);
    let place = bench.rect("graphic_copy_place").unwrap();
    assert!(screen.contains_rect(place), "{place:?}");
    let hidden = bench.rect("graphic_copy_text:12").unwrap();
    assert!(
        hidden.bottom() > place.top(),
        "the last field needs a scroll"
    );

    let over = bench.rect("graphic_copy_name").unwrap().center();
    bench.frame(vec![egui::Event::PointerMoved(over)], DIALOG);
    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -2_000.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    };
    bench.frame(vec![wheel], DIALOG);
    for _ in 0..30 {
        bench.frame(Vec::new(), DIALOG);
    }
    let shown = bench.rect("graphic_copy_text:12").unwrap();
    let place = bench.rect("graphic_copy_place").unwrap();
    assert!(shown.bottom() < place.top(), "{shown:?} {place:?}");
    assert!(screen.contains_rect(place));
}

#[test]
fn on_a_narrow_screen_the_length_controls_wrap_inside_the_window() {
    let mut bench = Bench::open();
    bench.screen = egui::vec2(240.0, 700.0);
    for _ in 0..4 {
        bench.frame(Vec::new(), DIALOG);
    }
    let length = bench.rect("graphic_copy_length").unwrap();
    let reset = bench.rect("graphic_copy_length_reset").unwrap();
    assert!(!length.intersects(reset), "{length:?} {reset:?}");
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, bench.screen);
    for rect in [length, reset] {
        assert!(screen.contains_rect(rect), "{rect:?}");
    }
}

#[test]
fn a_name_over_a_score_warns_until_it_is_shortened() {
    let mut bench = Bench::open_on(card());
    let before = bench.document();
    let revision = bench.app.focused().revision;
    bench.fill(WINNER, FITS);
    assert_eq!(bench.notice(), None, "it stops short of the score");

    bench.fill(WINNER, TOO_WIDE);
    let hold = bench.dialog().hold.clone().expect("it holds still");
    let expected = format!(
        "“Winner surname” and “Winner sets” may overlap at frame {} of the copy.",
        hold.start
    );
    let notice = bench.notice().expect("it reaches the score").to_owned();
    assert!(notice.starts_with(&expected), "{notice}");
    assert!(!notice.contains("other pair"), "{notice}");

    bench.fill(OPPONENT, TOO_WIDE);
    let both = bench.notice().expect("both reach a score");
    assert!(both.starts_with(&expected), "{both}");
    assert!(both.contains("One other pair may overlap too."), "{both}");
    bench.fill(OPPONENT, FITS);
    assert_eq!(bench.notice(), Some(notice.as_str()));

    // A plan that cannot be placed says only why.
    bench.fill("graphic_copy_length", "x");
    let reason = bench.refusal();
    assert!(bench.shows(&reason), "{:?}", bench.texts);
    assert_eq!(bench.notice(), None);
    bench.fill("graphic_copy_length", "60");
    assert_eq!(bench.notice(), Some(notice.as_str()));
    bench.app.playing = true;
    bench.frame(Vec::new(), DIALOG);
    assert_eq!(bench.notice(), None);
    bench.app.playing = false;
    bench.frame(Vec::new(), DIALOG);
    assert_eq!(bench.notice(), Some(notice.as_str()));

    bench.fill(WINNER, FITS);
    assert_eq!(bench.notice(), None);
    assert!(bench.dialog().planned.as_ref().unwrap().plan.is_ok());
    assert_eq!(bench.app.focused().revision, revision);
    assert_eq!(bench.document(), before, "typing edits nothing");
}

#[test]
fn a_name_that_meets_a_score_only_as_it_arrives_warns_with_that_frame() {
    let mut moving = card();
    let sets = &mut moving.composites[0].tracks[3].clips[0];
    let mut rise = sets.effects[0].clone();
    rise.id = EffectId(2);
    rise.parameters.clear();
    let keys = [(0, 0), (20, -40)].map(|(at, value)| kinewright_core::Keyframe {
        at: TimeCode(at),
        value,
        interpolation: kinewright_core::KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    });
    let curve = kinewright_core::AutomationCurve {
        motion: None,
        keyframes: keys.into(),
    };
    rise.keyframes.insert("y_percent".to_owned(), curve);
    sets.effects.push(rise);
    moving.validate().expect("the fixture is a legal project");

    let mut bench = Bench::open_on(moving);
    bench.fill(WINNER, FITS);
    assert_eq!(bench.notice(), None);
    bench.fill(WINNER, TOO_WIDE);
    let hold = bench.dialog().hold.clone().expect("it holds still");
    let plan = bench.dialog().planned.as_ref().unwrap().plan.as_ref();
    let at = plan.unwrap().text_overlaps[0].at;
    assert!(TimeCode::ZERO < at && at < hold.start, "{at} {hold:?}");
    let expected =
        format!("“Winner surname” and “Winner sets” may overlap at frame {at} of the copy.");
    let notice = bench.notice().expect("it reaches the score");
    assert!(notice.starts_with(&expected), "{notice}");
    bench.fill(WINNER, FITS);
    assert_eq!(bench.notice(), None);
}

#[test]
fn a_copy_with_a_warning_is_placed_as_typed_and_one_undo_takes_it_back() {
    let mut bench = Bench::open_on(card());
    let before = bench.document();
    bench.fill(WINNER, TOO_WIDE);
    let notice = bench.notice().expect("it reaches the score").to_owned();
    let draft = bench.dialog().fields.clone();

    // An edit that lands first refuses the copy. The draft and warning stay.
    bench.add_marker();
    bench.press("graphic_copy_place", DIALOG);
    assert!(bench.dialog().sent.is_some());
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.shows("Placing the copy…"), "{:?}", bench.texts);
    assert_eq!(bench.notice(), None);
    bench.settle();
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.dialog().sent.is_none());
    assert_eq!(bench.dialog().fields, draft);
    assert_eq!(bench.notice(), Some(notice.as_str()));

    bench.place();
    assert!(
        bench.app.graphic_copy_dialog.is_none(),
        "{}",
        bench.app.status
    );
    let after = bench.document();
    assert_eq!(after.composites[..3], before.composites[..]);
    let mut expected = contents(&before.composites[0]);
    let ClipContent::Title(surname) = &mut expected[2] else {
        unreachable!()
    };
    surname.text = TOO_WIDE.into();
    assert_eq!(contents(&after.composites[3]), expected);

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().tracks, before.tracks);
    assert_eq!(bench.document().composites, before.composites);
}

#[test]
fn a_warning_stays_above_the_buttons_and_leaves_the_edited_field_in_view() {
    let mut long = card();
    let TemplateFields::Selected(fields) = &mut long.composites[0].template_fields else {
        unreachable!()
    };
    let mut names = Vec::new();
    for field in fields {
        let mut name = format!("{} {}", field.name, "as shown on the card ".repeat(6));
        name.truncate(kinewright_core::TEMPLATE_FIELD_NAME_MAX_BYTES);
        name.trim_end().clone_into(&mut field.name);
        names.push(field.name.clone());
    }
    long.validate().expect("the fixture is a legal project");

    let short = ["Opponent surname", "Opponent sets"];
    let full = [names[7].as_str(), names[8].as_str()];
    for (document, labels, screen) in [
        (card(), short, egui::vec2(900.0, 700.0)),
        (card(), short, egui::vec2(640.0, 360.0)),
        (card(), short, egui::vec2(240.0, 700.0)),
        (long.clone(), full, egui::vec2(360.0, 700.0)),
        (long, full, egui::vec2(240.0, 700.0)),
    ] {
        let mut bench = Bench::open_on(document);
        bench.screen = screen;
        bench.fill(OPPONENT, TOO_WIDE);
        let text = bench.notice().expect("it reaches the score");
        for label in labels {
            assert!(text.contains(&format!("“{label}”")), "{screen}: {text}");
        }
        assert!(bench.in_view(OPPONENT), "{screen}: {:?}", bench.rects);

        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, screen);
        let fields = bench.rect("graphic_copy_fields").unwrap();
        let notice = bench.rect("graphic_copy_overlap").unwrap();
        let place = bench.rect("graphic_copy_place").unwrap();
        assert!(fields.bottom() <= notice.top(), "{screen}: {notice:?}");
        assert!(notice.bottom() <= place.top(), "{screen}: {notice:?}");
        for rect in [notice, place] {
            assert!(area.contains_rect(rect), "{screen}: {rect:?}");
        }
    }
}

/// New statistics as a spreadsheet copies them, for eight of the twelve fields.
const STATISTICS: &str = "\
Winner surname\tFeatherstonehaugh-Adeyemi
winner SETS\t2
Winner aces\t11
Winner winners\t34
Opponent surname\tLindqvist
Opponent sets\t1
Opponent aces\t6
Opponent winners\t27
";

#[test]
fn pasted_statistics_fill_one_copy_and_one_undo_takes_it_back() {
    let mut bench = Bench::open_on(card());
    let before = bench.document();
    let revision = bench.app.focused().revision;
    // End seeks to the last visible frame. Appending must start one frame later.
    bench.app.focused_mut().position = TimeCode(before.duration.0 - 1);
    bench.press("graphic_copy_append", DIALOG);
    bench.fill("graphic_copy_text:101", "Semi-final");
    bench.fill("graphic_copy_length", "90");
    bench.paste(STATISTICS);

    // A double click must not go through to Place when the fields come back.
    let fill = bench.rect("graphic_copy_rows_fill").unwrap().center();
    bench.press_at(fill, DIALOG);
    bench.press_at(fill, DIALOG);
    bench.settle();
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.dialog().paste.rows.is_none());
    assert!(bench.dialog().sent.is_none());
    assert_eq!(bench.app.focused().revision, revision);
    assert_eq!(bench.document(), before, "filling the draft edits nothing");
    assert!(
        bench.shows("Filled 8 of 12 fields"),
        "the editor can see that some fields had no row: {:?}",
        bench.texts
    );
    assert_eq!(bench.dialog().length, "90");
    assert!(bench.notice().is_some(), "the surname reaches the score");

    bench.place();
    assert!(
        bench.app.graphic_copy_dialog.is_none(),
        "{}",
        bench.app.status
    );
    let after = bench.document();
    assert_eq!(after.composites[..3], before.composites[..]);
    let copy = &after.composites[3];
    assert_eq!(copy.duration, TimeCode(90));
    let placed = after.tracks.last().unwrap().clips.last().unwrap();
    assert_eq!(placed.content.composite(), Some(copy.id));
    assert_eq!(placed.timeline_start, before.duration);
    assert_eq!(after.tracks.len(), before.tracks.len());
    assert_eq!(after.duration.0, before.duration.0 + 90);
    let words: Vec<_> = contents(copy)
        .iter()
        .map(|content| content.title().unwrap().text.to_string())
        .collect();
    assert_eq!(
        words,
        [
            "Semi-final",
            "Ana",
            TOO_WIDE,
            "2",
            "11",
            "34",
            "Eva",
            "Lindqvist",
            "1",
            "6",
            "27",
            "0–0"
        ]
    );

    bench.app.undo();
    bench.settle();
    assert_eq!(bench.document().tracks, before.tracks);
    assert_eq!(bench.document().composites, before.composites);
}

#[test]
fn a_pasted_name_and_colour_check_the_length_again() {
    let mut document = project();
    let shot = &mut document.composites[0];
    let ClipContent::Title(guest) = &mut shot.tracks[1].clips[0].content else {
        unreachable!()
    };
    guest.words_revealed = 2;
    let named = |clip, name: &str| TemplateField {
        clip,
        name: name.to_owned(),
        outline: false,
    };
    shot.template_fields =
        TemplateFields::Selected(vec![named(PERSON, "Guest"), named(BAR, "Bar")]);
    let mut bench = Bench::open_on(document);
    bench.write("graphic_copy_length", "100");

    // A third word would still be waiting to appear, so nothing holds still.
    bench.paste_and_fill("Guest\tSam Lee Jr\nBar\t#FA14C8");
    assert!(bench.dialog().hold.is_err());
    let reason = bench.refusal();
    assert!(bench.shows(&reason), "{:?}", bench.texts);

    bench.paste_and_fill("Guest\tSam Lee");
    assert!(bench.dialog().hold.is_ok());
    bench.place();
    let document = bench.document();
    assert_eq!(document.composites.len(), 4, "{}", bench.app.status);
    let copy = contents(&document.composites[3]);
    assert_eq!(document.composites[3].duration, TimeCode(100));
    assert_eq!(copy[0], ClipContent::Solid(SolidColor { r: 250, ..BLUE }));
    assert_eq!(copy[1].title().unwrap().text.as_ref(), "Sam Lee");
}

#[test]
fn rejected_rows_change_nothing_and_stay_open_to_be_corrected() {
    let mut bench = Bench::open_on(card());
    bench.fill(WINNER, FITS);
    bench.fill("graphic_copy_length", "90");
    let draft = bench.dialog().fields.clone();
    let revision = bench.app.focused().revision;
    let rows = "Winner sets\t2\nNo such field\t1";
    bench.paste_and_fill(rows);
    assert!(!bench.rows_error().is_empty());
    assert_eq!(bench.dialog().paste.rows.as_ref().unwrap().text, rows);
    assert_eq!(bench.dialog().fields, draft, "the good row waits too");
    assert_eq!(bench.dialog().length, "90");
    assert!(bench.rect("graphic_copy_place").is_none());

    bench.write("graphic_copy_rows", "Winner sets\t2");
    assert!(bench.rect("graphic_copy_rows_error").is_none());
    bench.press("graphic_copy_rows_fill", DIALOG);
    let mut expected = draft.unwrap();
    expected[3] = Field::Text {
        clip: ClipId(104),
        value: "2".to_owned(),
    };
    assert_eq!(bench.dialog().fields, Ok(expected));
    assert_eq!(bench.app.focused().revision, revision);
}

#[test]
fn rows_can_be_cancelled_pasted_and_filled_from_the_keyboard() {
    let tap = |key| {
        [true, false]
            .map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .to_vec()
    };
    let mut bench = Bench::open_on(card());
    bench.fill(WINNER, FITS);
    bench.fill("graphic_copy_length", "90");
    let draft = bench.dialog().fields.clone();
    bench.paste("Winner sets\t2");
    bench.press("graphic_copy_rows_cancel", DIALOG);
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.dialog().paste.rows.is_none());
    assert_eq!(bench.dialog().fields, draft);
    assert_eq!(bench.dialog().length, "90");
    assert!(bench.rect("graphic_copy_place").is_some());

    // The keyboard is back on the button that opened the rows.
    bench.frame(tap(egui::Key::Enter), DIALOG);
    bench.frame(Vec::new(), DIALOG);
    let pasted = bench.dialog().paste.rows.as_ref().expect("the rows open");
    assert_eq!(pasted.text, "", "cancelled rows do not come back");
    bench.frame(
        vec![egui::Event::Paste("Winner sets\t2".to_owned())],
        DIALOG,
    );
    bench.frame(Vec::new(), DIALOG);
    bench.frame(tap(egui::Key::Tab), DIALOG);
    bench.frame(tap(egui::Key::Enter), DIALOG);
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.dialog().paste.rows.is_none());
    assert_eq!(bench.dialog().paste.filled, Some(1));
    assert!(bench.dialog().planned.as_ref().unwrap().plan.is_ok());
}

#[test]
fn rows_filled_after_the_template_changed_cannot_be_placed() {
    let mut bench = Bench::open_on(card());
    bench.paste("Winner sets\t2");
    bench.app.send_operation(
        Operation::SetTitleParam {
            clip: ClipId(101),
            name: "text".to_owned(),
            value: ParamValue::Text("Semi-final".to_owned()),
        }
        .inside(TEMPLATE),
    );
    bench.settle();
    bench.press("graphic_copy_rows_fill", DIALOG);
    let reason = bench.refusal();
    assert!(reason.contains("changed after you opened this"), "{reason}");
    bench.place();
    assert_eq!(bench.document().composites.len(), 3);
}

#[test]
fn only_named_fields_offer_the_paste_and_a_queued_copy_locks_it() {
    let mut fixed = card();
    fixed.composites[0].template_fields = TemplateFields::Selected(Vec::new());
    for document in [project(), fixed] {
        let mut bench = Bench::open_on(document);
        bench.frame(Vec::new(), DIALOG);
        assert!(bench.rect("graphic_copy_name").is_some());
        assert!(bench.rect("graphic_copy_paste").is_none());
    }

    let mut bench = Bench::open_on(card());
    bench.press("graphic_copy_paste", DIALOG);
    bench.press("graphic_copy_rows_fill", DIALOG);
    let pasted = bench
        .dialog()
        .paste
        .rows
        .as_ref()
        .expect("the rows stay open");
    assert_eq!(pasted.error, None, "an empty box has nothing to fill");
    bench.press("graphic_copy_rows_cancel", DIALOG);
    bench.press("graphic_copy_place", DIALOG);
    assert!(bench.dialog().sent.is_some());
    bench.press("graphic_copy_paste", DIALOG);
    assert!(bench.dialog().paste.rows.is_none());
}

#[test]
fn on_a_small_screen_rejected_rows_keep_their_error_and_buttons_in_view() {
    for screen in [egui::vec2(640.0, 360.0), egui::vec2(240.0, 700.0)] {
        let mut bench = Bench::open_on(card());
        bench.screen = screen;
        bench.paste_and_fill(&format!("{STATISTICS}No such field\t1"));
        assert!(!bench.rows_error().is_empty());
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, screen);
        let error = bench.rect("graphic_copy_rows_error").unwrap();
        let fill = bench.rect("graphic_copy_rows_fill").unwrap();
        let cancel = bench.rect("graphic_copy_rows_cancel").unwrap();
        let rows = bench.rect("graphic_copy_rows").unwrap();
        assert!(rows.top() < error.top(), "{screen}: {rows:?} {error:?}");
        assert!(error.bottom() <= fill.top(), "{screen}: {error:?} {fill:?}");
        for rect in [error, fill, cancel] {
            assert!(area.contains_rect(rect), "{screen}: {rect:?}");
        }
    }
}

const TEMPLATE_SHORTCUTS: Draw = |app, ui| {
    app.keyboard_shortcuts(ui.ctx());
    app.show_template_dialogs(ui.ctx());
};

fn marker_key() -> egui::Event {
    egui::Event::Key {
        key: egui::Key::M,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn clicking_the_warning_then_typing_does_not_edit_the_timeline() {
    let mut bench = Bench::open_on(card());
    bench.fill(WINNER, TOO_WIDE);
    let before = bench.document().markers.len();
    bench.press("graphic_copy_overlap", TEMPLATE_SHORTCUTS);
    bench.frame(Vec::new(), TEMPLATE_SHORTCUTS);
    bench.frame(vec![marker_key()], TEMPLATE_SHORTCUTS);
    bench.settle();
    assert_eq!(bench.document().markers.len(), before);

    bench.drag(
        egui::pos2(25.0, 30.0),
        egui::pos2(120.0, 30.0),
        TEMPLATE_SHORTCUTS,
    );
    bench.frame(vec![marker_key()], TEMPLATE_SHORTCUTS);
    bench.settle();
    assert_eq!(bench.document().markers.len(), before + 1);
}

#[test]
fn a_hidden_copy_does_not_take_shortcuts_away_from_the_timeline() {
    let mut bench = Bench::open();
    bench.write("graphic_copy_name", "Guest intro");
    let before = bench.document().markers.len();
    bench.app.open_template_fields_dialog(TEMPLATE);
    bench.frame(Vec::new(), TEMPLATE_SHORTCUTS);
    bench.press_at(egui::pos2(25.0, 30.0), TEMPLATE_SHORTCUTS);
    assert!(bench.app.template_fields_dialog.is_some());
    assert_eq!(bench.dialog().name, "Guest intro");
    bench.frame(vec![marker_key()], TEMPLATE_SHORTCUTS);
    bench.settle();
    assert_eq!(bench.document().markers.len(), before + 1);
}

#[test]
fn a_warning_that_comes_and_goes_does_not_scroll_the_fields() {
    let mut bench = Bench::open_on(card());
    bench.scroll_to(OPPONENT);
    let offset = |bench: &Bench| bench.rect(OPPONENT).unwrap().top();
    let before = offset(&bench);
    for (text, warns) in [(TOO_WIDE, true), (FITS, false)] {
        bench.write(OPPONENT, text);
        for _ in 0..12 {
            bench.frame(Vec::new(), DIALOG);
        }
        assert_eq!(bench.notice().is_some(), warns);
        assert!((offset(&bench) - before).abs() < 1.0, "{text}");
    }
}

#[test]
fn layers_are_named_by_track_clip_and_words() {
    let document = project();
    let template = document.composite(TEMPLATE).unwrap();
    let own = |clip| Part {
        clip,
        outline: false,
    };
    let person = layer_label(template, own(PERSON));
    assert!(person.contains("layer 11"), "{person}");
    assert!(person.contains("“Jane Doe”"), "{person}");
    let bar = layer_label(template, own(BAR));
    assert!(bar.contains("layer 10 · solid colour"), "{bar}");
}

#[test]
fn a_copy_gets_the_first_free_name_that_fits() {
    let mut document = project();
    assert_eq!(copy_name(&document, "Lower third"), "Lower third copy");
    document.composites[1].name = "Lower third copy".to_owned();
    assert_eq!(copy_name(&document, "Lower third"), "Lower third copy 2");
    assert_eq!(
        copy_name(&document, "Lower third copy"),
        "Lower third copy 2"
    );
    assert_eq!(
        copy_name(&document, "Hard copy text"),
        "Hard copy text copy"
    );
    let long = "é".repeat(COMPOSITE_NAME_MAX_BYTES / 2);
    let name = copy_name(&document, &long);
    assert!(name.len() <= COMPOSITE_NAME_MAX_BYTES);
    assert!(name.ends_with("é copy"), "{name}");
}

#[test]
fn a_built_in_graphic_laid_out_for_another_frame_size_is_refused() {
    let mut bench = Bench::new();
    bench
        .app
        .open_built_in_dialog(kinewright_core::BuiltInGraphic::Callout);
    let mut document = (*bench.document()).clone();
    assert!(bench.dialog().make_plan(&document, TimeCode(0)).is_ok());
    document.resolution = (1_080, 1_920);
    let reason = bench.dialog().make_plan(&document, TimeCode(0));
    assert!(reason.unwrap_err().contains("frame size or rate changed"));
}

#[test]
fn clearing_the_last_row_to_arrive_shortens_the_least_length() {
    let mut bench = Bench::new();
    bench
        .app
        .open_built_in_dialog(kinewright_core::BuiltInGraphic::PlayerComparison);
    let least = |bench: &Bench| bench.dialog().hold.as_ref().unwrap().minimum_duration;
    let whole = least(&bench);
    // The label and both values of row 5.
    for field in 21..=23 {
        let name = format!("graphic_copy_text:{field}");
        bench.fill(&name, "x");
        let backspace = egui::Event::Key {
            key: egui::Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        bench.frame(vec![backspace], DIALOG);
        bench.frame(Vec::new(), DIALOG);
    }
    let fields = bench.dialog().fields.as_ref().unwrap();
    let is_blank = |field: &&Field| matches!(field, Field::Text { value, .. } if value.is_empty());
    assert_eq!(fields.iter().filter(is_blank).count(), 3);
    let shorter = least(&bench);
    assert!(shorter < whole, "{shorter} of {whole}");
    bench.fill("graphic_copy_length", &shorter.to_string());
    assert!(bench.dialog().planned.as_ref().unwrap().plan.is_ok());
}

#[test]
fn replacing_an_animated_fill_unlocks_the_length_control() {
    use kinewright_core::{ShapeKind, ShapeLook};

    let mut document = project();
    let bar = &mut document.composites[0].tracks[0].clips[0];
    bar.content = ClipContent::Shape(ShapeKind::Rectangle);
    bar.effects.push(
        serde_json::from_value(serde_json::json!({
            "id": 1, "name": "shape", "parameters": {"fill_red": 10},
            "keyframes": {"fill_red": {"keyframes": [
                {"at": 0, "value": 10, "interpolation": "linear"},
                {"at": 59, "value": 200, "interpolation": "linear"}
            ]}}
        }))
        .unwrap(),
    );
    document.validate().unwrap();
    let mut bench = Bench::open_on(document);
    let before = bench.document();
    bench.frame(Vec::new(), DIALOG);
    assert!(bench.rect("graphic_copy_length").is_none());
    bench.write("graphic_copy_red:10", "250");
    assert!(bench.rect("graphic_copy_length").is_some());
    bench.write("graphic_copy_red:10", "10");
    assert!(bench.rect("graphic_copy_length").is_none());
    bench.write("graphic_copy_red:10", "250");
    bench.write("graphic_copy_length", "80");
    bench.place();
    let after = bench.document();
    assert_eq!(after.composites[0], before.composites[0]);
    let copy = &after.composites[3];
    assert_eq!(copy.duration, TimeCode(80));
    assert_eq!(
        ShapeLook::at(&copy.tracks[0].clips[0], TimeCode(79)).fill.r,
        250
    );
}
