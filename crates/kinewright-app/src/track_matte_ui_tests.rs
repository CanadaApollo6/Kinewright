use kinewright_core::{ClipContent, ClipId, SolidColor, TimeCode, TrackKind};

use super::*;

const PICTURE: ClipId = ClipId(1);

/// A picture under two named video tracks, one of them with a clip.
fn document() -> Document {
    let mut document = Document::default();
    for (id, name, kind) in [
        (1, "Picture", TrackKind::Video),
        (2, "Letters", TrackKind::Video),
        (3, "Wipe", TrackKind::Video),
        (4, "Voice", TrackKind::Audio),
    ] {
        let track = Track {
            id: TrackId(id),
            kind,
            name: Some(name.to_owned()),
            sync_lock: true,
            clips: Vec::new(),
        };
        Operation::AddTrack { track }.apply(&mut document).unwrap();
    }
    for track in [1, 2] {
        let solid = Operation::AddSolidClip {
            track: TrackId(track),
            timeline_start: TimeCode(0),
            duration: TimeCode(200),
            color: SolidColor { r: 9, g: 9, b: 9 },
        };
        solid.apply(&mut document).unwrap();
    }
    document
}

fn clip(document: &Document) -> Clip {
    document.clip(PICTURE).unwrap().clone()
}

/// The section on its own, pressed where it was laid out.
struct Bench {
    ctx: egui::Context,
    document: Document,
}

type Rects = Vec<(String, egui::Rect)>;

impl Bench {
    fn new(document: Document) -> Self {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        Self { ctx, document }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> (Rects, Vec<Operation>, Vec<String>) {
        let mut pending = InspectorEdits::default();
        let clip = clip(&self.document);
        let _ = crate::mixer_ui::take_strip_rects();
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let output = self.ctx.run_ui(input, |ui| {
            section(ui, &self.document, &clip, &mut pending);
        });
        let sent = pending.operations().to_vec();
        for operation in &sent {
            operation.apply(&mut self.document).unwrap();
        }
        let text = crate::theme::painted_text(&output);
        (crate::mixer_ui::take_strip_rects(), sent, text)
    }

    fn press(&mut self, control: &str) -> Vec<Operation> {
        self.frame(Vec::new());
        let (rects, ..) = self.frame(Vec::new());
        let pos = (rects.iter().find(|(name, _)| name == control))
            .unwrap_or_else(|| panic!("no `{control}` in {rects:?}"))
            .1
            .center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        self.frame(vec![button(false)]).1
    }
}

fn set(matte: Option<TrackMatte>) -> Vec<Operation> {
    vec![Operation::SetClipTrackMatte {
        clip: PICTURE,
        matte,
    }]
}

#[test]
fn a_person_sets_changes_and_clears_a_matte() {
    let mut bench = Bench::new(document());
    let mut matte = TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    };
    assert!(bench.press("track_matte_source").is_empty());
    let (rects, _, text) = bench.frame(Vec::new());
    let offered = |id: u64| {
        rects
            .iter()
            .any(|(name, _)| *name == format!("track_matte_track:{id}"))
    };
    assert_eq!([1, 2, 3, 4].map(offered), [false, true, true, false]);
    assert!(text.iter().any(|text| text == "Letters"), "{text:?}");
    assert_eq!(bench.press("track_matte_track:2"), set(Some(matte)));

    matte.channel = MatteChannel::Luma;
    assert_eq!(bench.press("Brightness"), set(Some(matte)));
    matte.invert = true;
    assert_eq!(bench.press("track_matte_invert"), set(Some(matte)));
    // Another track keeps how the matte is read.
    bench.press("track_matte_source");
    matte.track = TrackId(3);
    assert_eq!(bench.press("track_matte_track:3"), set(Some(matte)));
    bench.press("track_matte_source");
    assert_eq!(bench.press("track_matte_none"), set(None));
    let (rects, sent, _) = bench.frame(Vec::new());
    assert!(sent.is_empty());
    assert!(rects.iter().all(|(name, _)| name != "track_matte_invert"));
}

#[test]
fn the_timeline_names_the_matte_on_the_clip_and_marks_its_track() {
    let mut document = document();
    let paint = |document: &Document| {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 60.0));
            for track in &document.tracks {
                for clip in &track.clips {
                    paint_clip_badge(ui.painter(), document, clip, rect);
                }
                paint_track_mark(ui, document, track, rect);
            }
        });
        crate::theme::painted_text(&output)
    };
    assert_eq!(paint(&document), Vec::<String>::new());
    let matte = TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    };
    set(Some(matte))[0].apply(&mut document).unwrap();
    assert!(matches!(
        document.clip(ClipId(2)).unwrap().content,
        ClipContent::Solid(_)
    ));
    let mut painted = paint(&document);
    painted.sort();
    assert_eq!(painted, ["MATTE", "Matte: Letters"]);
}
