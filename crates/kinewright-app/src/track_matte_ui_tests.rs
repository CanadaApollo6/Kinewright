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
            // The shortest lane, and the icon where its header puts it.
            let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 36.0));
            let icon = egui::Rect::from_min_size(egui::pos2(8.0, 20.0), egui::vec2(14.0, 14.0));
            for track in &document.tracks {
                for clip in &track.clips {
                    paint_clip_badge(ui.painter(), document, clip, rect);
                }
                paint_track_mark(ui, document, track, icon);
            }
        });
        (
            crate::theme::painted_text(&output),
            crate::mixer_ui::take_strip_rects(),
        )
    };
    let _ = crate::mixer_ui::take_strip_rects();
    assert_eq!(paint(&document), (Vec::new(), Vec::new()));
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
    let (painted, rects) = paint(&document);
    assert_eq!(painted, ["Matte: Letters"]);
    let names: Vec<&str> = rects.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["clip_matte_badge:1", "track_matte_mark:2"]);
    // The clip's own name is on the left, and the header's buttons from 40.
    let [badge, mark] = [rects[0].1, rects[1].1];
    assert!(badge.left() > 80.0 && badge.right() <= 200.0, "{badge:?}");
    assert!(mark.right() < 40.0 && mark.bottom() < 36.0, "{mark:?}");
}

/// Everything painted once the pointer has rested at `at`.
fn hovered(ctx: &egui::Context, at: egui::Pos2, add: &dyn Fn(&mut egui::Ui)) -> Vec<String> {
    ctx.all_styles_mut(|style| {
        style.interaction.tooltip_delay = 0.0;
        style.interaction.show_tooltips_only_when_still = false;
    });
    let now = ctx.input(|input| input.time);
    let mut painted = Vec::new();
    for later in 1..5 {
        let input = egui::RawInput {
            time: Some(now + f64::from(later)),
            events: vec![egui::Event::PointerMoved(at)],
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| add(ui));
        painted = crate::theme::painted_text(&output);
    }
    painted
}

#[test]
fn the_section_shows_labels_and_values_only() {
    let mut alone = document();
    alone.tracks.truncate(1);
    let mut bench = Bench::new(alone);
    bench.press("track_matte_source");
    let (.., text) = bench.frame(Vec::new());
    assert_eq!(text, ["Track matte", "None", "None"]);

    let mut document = document();
    let matte = TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    };
    set(Some(matte))[0].apply(&mut document).unwrap();
    let mut bench = Bench::new(document);
    bench.frame(Vec::new());
    let (rects, _, text) = bench.frame(Vec::new());
    let shown = clip(&bench.document);
    let mut spots: Vec<egui::Pos2> = rects.iter().map(|(_, rect)| rect.center()).collect();
    // The section's own label, at the start of the first row.
    spots.push(egui::pos2(rects[0].1.left() - 20.0, rects[0].1.center().y));
    for at in spots {
        let painted = hovered(&bench.ctx, at, &|ui| {
            section(ui, &bench.document, &shown, &mut InspectorEdits::default());
        });
        assert_eq!(painted, text, "hovering {at:?}");
    }
}

#[test]
fn the_mark_names_the_tracks_it_shapes() {
    let mut document = document();
    let matte = TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    };
    set(Some(matte))[0].apply(&mut document).unwrap();
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let icon = egui::Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(16.0, 16.0));
    let at = icon.right_center() + egui::vec2(space::ONE + 6.0, 0.0);
    let painted = hovered(&ctx, at, &|ui| {
        paint_track_mark(ui, &document, &document.tracks[1], icon);
    });
    assert_eq!(painted, ["Shapes: Picture"]);
}
