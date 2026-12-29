use kinewright_core::{SolidColor, Title, Track, apply_batch};

use super::*;
use crate::graphic_copy_ui::tests::Bench as Project;

const ARM: ClipId = ClipId(1);
const HAND: ClipId = ClipId(2);

fn lane(id: u64, name: Option<&str>) -> Operation {
    Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: name.map(str::to_owned),
            sync_lock: true,
            clips: Vec::new(),
        },
    }
}

fn solid(track: u64, start: i64, duration: i64) -> Operation {
    Operation::AddSolidClip {
        track: TrackId(track),
        timeline_start: TimeCode(start),
        duration: TimeCode(duration),
        color: SolidColor { r: 9, g: 9, b: 9 },
    }
}

fn transform(clip: ClipId, values: &[(&str, i64)]) -> Operation {
    Operation::AddEffect {
        clip,
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: (values.iter())
                .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: BTreeMap::new(),
        },
    }
}

fn follow(clip: ClipId, parent: Option<ClipId>, keep_at: Option<i64>) -> Operation {
    Operation::SetClipParent {
        clip,
        parent,
        keep_at: keep_at.map(TimeCode),
        offset: None,
    }
}

/// An arm turned a quarter, a hand and a title, each on its own track.
fn document() -> Document {
    let mut document = Document {
        resolution: (1600, 900),
        ..Document::default()
    };
    let words = Operation::AddTitle {
        track: TrackId(3),
        at: TimeCode(0),
        duration: TimeCode(100),
        title: Title {
            text: "\nName\nRole".into(),
            ..Title::default()
        },
    };
    let edits = [
        lane(1, Some("Arm")),
        lane(2, None),
        lane(3, None),
        solid(1, 0, 100),
        solid(2, 0, 100),
        words,
        transform(ARM, &[("rotation_centidegrees", 9_000)]),
        transform(HAND, &[("scale_percent", 50)]),
    ];
    apply_batch(&mut document, &edits).unwrap();
    document
}

fn parent(document: &Document, clip: ClipId) -> Option<ClipId> {
    document.clip(clip).unwrap().parent_clip()
}

/// Where a layer's top left corner and middle are seen.
fn seen(document: &Document, clip: ClipId, at: i64) -> [egui::Pos2; 2] {
    let image = image();
    let clip = document.clip(clip).unwrap();
    let local = TimeCode(at - clip.timeline_start.0);
    let (corners, middle) = crate::preview_ui::transform_geometry(clip, local, image);
    let carrying = Carrying::of(document, clip, TimeCode(at), image);
    [corners[0], middle].map(|point| carrying.seen(point))
}

fn assert_near(got: egui::Pos2, want: egui::Pos2, within: f32) {
    assert!(got.distance(want) < within, "{got:?}, not {want:?}");
}

fn image() -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(400.0, 225.0))
}

/// The Inspector's row on its own, pressed where it was laid out.
struct Bench {
    ctx: egui::Context,
    document: Document,
    clip: ClipId,
}

type Rects = Vec<(String, egui::Rect)>;

impl Bench {
    fn new(document: Document, clip: ClipId) -> Self {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        Self {
            ctx,
            document,
            clip,
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> (Rects, Vec<Operation>, Vec<String>) {
        let mut pending = InspectorEdits::default();
        let clip = self.document.clip(self.clip).unwrap().clone();
        let _ = crate::mixer_ui::take_strip_rects();
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let output = self.ctx.run_ui(input, |ui| {
            section(ui, &self.document, &clip, TimeCode(40), &mut pending);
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
        let at = (rects.iter().find(|(name, _)| name == control))
            .unwrap_or_else(|| panic!("no `{control}` in {rects:?}"))
            .1
            .center();
        self.frame(vec![egui::Event::PointerMoved(at), button(at, true)]);
        self.frame(vec![button(at, false)]).1
    }
}

fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn a_person_picks_a_parent_and_the_layer_stays_put() {
    let mut bench = Bench::new(document(), HAND);
    let before = seen(&bench.document, HAND, 40);
    assert!(bench.press("clip_parent").is_empty());
    let (rects, _, text) = bench.frame(Vec::new());
    let offered: Vec<&str> = (rects.iter())
        .filter_map(|(name, _)| name.strip_prefix("clip_parent_choice:"))
        .collect();
    assert_eq!(offered, ["1", "3"], "never the clip itself");
    for name in ["Arm \u{b7} Solid", "V3 \u{b7} Name"] {
        assert!(text.iter().any(|text| text == name), "{name}: {text:?}");
    }
    let sent = bench.press("clip_parent_choice:1");
    assert_eq!(sent, [follow(HAND, Some(ARM), Some(40))]);
    for (now, then) in seen(&bench.document, HAND, 40).into_iter().zip(before) {
        assert_near(now, then, 0.01);
    }
    let (.., text) = bench.frame(Vec::new());
    assert_eq!(text, ["Parent", "Arm \u{b7} Solid", "Reset offset"]);

    // What the clip follows cannot follow the clip in turn.
    let mut arm = Bench::new(bench.document.clone(), ARM);
    arm.press("clip_parent");
    let (rects, ..) = arm.frame(Vec::new());
    assert!(rects.iter().all(|(name, _)| name != "clip_parent_choice:2"));

    // Without the offset the hand sits on the arm by its own values alone.
    assert_eq!(
        bench.press("clip_parent_reset"),
        [follow(HAND, Some(ARM), None)]
    );
    assert_eq!(bench.frame(Vec::new()).2, ["Parent", "Arm \u{b7} Solid"]);
    let turned = seen(&bench.document, HAND, 40);
    assert!(turned[0].distance(before[0]) > 50.0, "{turned:?}");
    bench.press("clip_parent");
    assert_eq!(
        bench.press("clip_parent_none"),
        [follow(HAND, None, Some(40))]
    );
    for (now, then) in seen(&bench.document, HAND, 40).into_iter().zip(turned) {
        assert_near(now, then, 0.01);
    }
}

#[test]
fn clips_of_one_name_on_a_track_are_told_apart() {
    let mut document = document();
    solid(1, 100, 50).apply(&mut document).unwrap();
    let mut bench = Bench::new(document, HAND);
    bench.press("clip_parent");
    let (.., text) = bench.frame(Vec::new());
    let arms: Vec<_> = text.iter().filter(|text| text.contains("Arm")).collect();
    assert_eq!(arms.len(), 2, "{text:?}");
    assert_ne!(arms[0], arms[1]);
}

#[test]
fn a_layer_shows_the_name_of_what_it_follows_beside_its_matte() {
    let mut document = document();
    let visible = egui::Rect::from_min_size(egui::pos2(8.0, 24.0), egui::vec2(400.0, 36.0));
    let paint = |document: &Document, visible: egui::Rect| {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect =
                egui::Rect::from_min_size(egui::pos2(-400.0, 24.0), egui::vec2(1000.0, 36.0));
            let painter = ui.painter_at(visible);
            let placed = PlacedClips::on(document.timeline());
            for clip in document.tracks.iter().flat_map(|track| &track.clips) {
                crate::track_matte_ui::paint_clip_badge(&painter, document, clip, rect);
                paint_clip_badge(&painter, &placed, clip, rect);
            }
        });
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                egui::Shape::Text(t) => Some(t.galley.rows[0].text()),
                _ => None,
            })
            .collect();
        (labels, crate::mixer_ui::take_strip_rects())
    };
    let _ = crate::mixer_ui::take_strip_rects();
    assert_eq!(paint(&document, visible), (Vec::new(), Vec::new()));
    follow(HAND, Some(ClipId(3)), Some(0))
        .apply(&mut document)
        .unwrap();
    assert_eq!(paint(&document, visible).0, ["Parent: V3 \u{b7} Name"]);
    let matte = Operation::SetClipTrackMatte {
        clip: HAND,
        matte: Some(kinewright_core::TrackMatte {
            track: TrackId(1),
            channel: kinewright_core::MatteChannel::Alpha,
            invert: false,
        }),
    };
    matte.apply(&mut document).unwrap();
    let (text, rects) = paint(&document, visible);
    assert_eq!(text, ["Matte: Arm", "Parent: V3 \u{b7} Name"]);
    assert!(
        rects.iter().all(|(_, rect)| visible.contains_rect(*rect)),
        "{rects:?}"
    );
    assert!(rects[1].1.right() < rects[0].1.left(), "{rects:?}");
    assert!(
        rects[1].1.left() > visible.left() + 90.0,
        "the clip's own name keeps its room"
    );

    document.tracks[0].name = Some("Foreground".into());
    document.tracks[2].name = Some("Background".into());
    let narrow = egui::Rect::from_min_size(visible.min, egui::vec2(220.0, visible.height()));
    let (text, rects) = paint(&document, narrow);
    assert!(text[0].starts_with("Matte: F"), "{text:?}");
    assert!(text[1].starts_with("Parent: B"), "{text:?}");
    assert!(rects[1].1.right() < rects[0].1.left());
    assert!(rects.iter().all(|(_, rect)| narrow.contains_rect(*rect)));
}

#[test]
fn deleting_a_parent_lets_its_layers_go_where_they_are_in_one_step() {
    let mut document = document();
    let turn = Operation::SetEffectKeyframes {
        clip: ARM,
        effect: EffectId(1),
        name: "rotation_centidegrees".to_owned(),
        curve: serde_json::from_value(serde_json::json!({"keyframes": [
            {"at": 0, "value": 0, "interpolation": "linear"},
            {"at": 90, "value": 9_000, "interpolation": "linear"}
        ]}))
        .unwrap(),
    };
    apply_batch(
        &mut document,
        &[
            turn,
            follow(HAND, Some(ARM), None),
            follow(ClipId(3), Some(HAND), None),
        ],
    )
    .unwrap();
    let before = [HAND, ClipId(3)].map(|clip| seen(&document, clip, 60));

    for ripple in [false, true] {
        let mut project = Project::on(document.clone());
        project.app.focused_mut().selected_clip = Some(ARM);
        project.app.focused_mut().position = TimeCode(60);
        project.app.delete_selected_clips(ripple);
        project.settle();
        let after = project.document();
        assert!(after.clip(ARM).is_none());
        assert_eq!(parent(&after, HAND), None);
        assert_eq!(parent(&after, ClipId(3)), Some(HAND), "the rest is kept");
        assert_eq!(
            project.app.status,
            "1 layer no longer follows Arm \u{b7} Solid"
        );
        if !ripple {
            for (clip, before) in [HAND, ClipId(3)].into_iter().zip(before) {
                for (now, then) in seen(&after, clip, 60).into_iter().zip(before) {
                    assert_near(now, then, 0.01);
                }
            }
        }
        project.app.undo();
        project.settle();
        assert_eq!(project.document().tracks, document.tracks);
        assert_eq!(project.app.status, "Undo");
    }
}

#[test]
fn an_edit_lets_go_only_of_what_it_takes_away() {
    let mut document = document();
    follow(HAND, Some(ARM), None).apply(&mut document).unwrap();
    let delete = |clip| Operation::DeleteClip { clip };
    // Both go, so nothing is left to let go of once the child is off first.
    let both = vec![delete(HAND), delete(ARM)];
    assert_eq!(letting_go(&document, TimeCode(0), both.clone()), both);
    let other = vec![delete(ClipId(3))];
    assert_eq!(letting_go(&document, TimeCode(0), other.clone()), other);
    // One part of a cut parent goes: the other one carries on.
    let split = Operation::SplitClip {
        clip: ARM,
        at: TimeCode(50),
    };
    split.apply(&mut document).unwrap();
    let right = document.tracks[0].clips[1].id;
    let part = vec![delete(right)];
    assert_eq!(letting_go(&document, TimeCode(0), part.clone()), part);
    let whole = vec![delete(right), delete(ARM)];
    let planned = letting_go(&document, TimeCode(7), whole);
    assert_eq!(
        planned,
        [delete(right), follow(HAND, None, Some(7)), delete(ARM)]
    );
    apply_batch(&mut document, &planned).unwrap();
}

#[test]
fn thousands_of_layers_are_let_go_quickly() {
    let mut document = document();
    let many = 3_000;
    for index in 0..many {
        solid(2, 100 + index, 1).apply(&mut document).unwrap();
    }
    for clip in &mut document.tracks[1].clips {
        clip.parent = Some(Box::new(ParentLink {
            clip: Some(ARM),
            ..ParentLink::default()
        }));
    }
    document.validate().unwrap();
    let started = std::time::Instant::now();
    let planned = letting_go(
        &document,
        TimeCode(0),
        vec![Operation::DeleteClip { clip: ARM }],
    );
    assert_eq!(planned.len(), usize::try_from(many).unwrap() + 2);
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(2), "{took:?}");
}

#[test]
fn a_layer_out_of_step_with_its_parent_is_named() {
    let mut before = document();
    follow(HAND, Some(ARM), None).apply(&mut before).unwrap();
    let keyed = Operation::SetEffectKeyframes {
        clip: ARM,
        effect: EffectId(1),
        name: "x_percent".to_owned(),
        curve: serde_json::from_value(serde_json::json!({"keyframes": [
            {"at": 0, "value": 0, "interpolation": "linear"},
            {"at": 50, "value": 50, "interpolation": "linear"}
        ]}))
        .unwrap(),
    };
    keyed.apply(&mut before).unwrap();
    let mut after = before.clone();
    let to = |clip, track, to| Operation::MoveClip {
        clip,
        to_track: TrackId(track),
        to: TimeCode(to),
    };
    to(HAND, 2, 30).apply(&mut after).unwrap();
    assert_eq!(
        notice(&before, &after).as_deref(),
        Some("1 layer is out of step with its parent")
    );
    to(ARM, 1, 30).apply(&mut after).unwrap();
    assert_eq!(notice(&before, &after), None, "moved together");
}

#[test]
fn a_controller_has_no_picture_and_goes_on_a_new_track_when_none_has_room() {
    let document = document();
    let operations = controller_operations(&document, TimeCode(10), None).unwrap();
    assert!(matches!(operations[0], Operation::AddTrack { .. }));
    let mut placed = document.clone();
    apply_batch(&mut placed, &operations).unwrap();
    let track = placed.tracks.last().unwrap();
    let controller = &track.clips[0];
    assert!(is_controller(controller));
    assert_eq!(controller.timeline_start, TimeCode(10));
    assert_eq!(clip_name(&placed, controller), "Controller");
    assert_eq!(
        placed.timeline().carrier(controller, TimeCode(10)),
        None,
        "it follows nothing"
    );
    let drawn = kinewright_media::visual_layers_at(&placed, TimeCode(12)).unwrap();
    let kinewright_media::TimelineVisualLayer::Solid(layer) = drawn.last().unwrap() else {
        panic!("{drawn:?}");
    };
    assert_eq!(layer.clip, controller.id);

    // With room on a track no other one is made.
    let roomy = controller_operations(&document, TimeCode(300), None).unwrap();
    assert!(matches!(roomy[0], Operation::AddSolidClip { .. }));

    // Seen again, it is an ordinary solid.
    let mut shown = controller.clone();
    shown.effects[1]
        .parameters
        .insert("percent".to_owned(), ParamValue::Integer(1));
    assert!(!is_controller(&shown));
    assert!(!is_controller(document.clip(ARM).unwrap()));
}

/// The viewer with the app's own drag handling: press, move, let go.
fn drag(project: &mut Project, from: egui::Pos2, to: egui::Pos2) -> Vec<Rects> {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let middle = from + (to - from) / 2.0;
    let frames = [
        // What is under the pointer is known from the frame before.
        vec![egui::Event::PointerMoved(from)],
        vec![button(from, true)],
        vec![egui::Event::PointerMoved(middle)],
        vec![egui::Event::PointerMoved(to)],
        vec![button(to, false)],
        vec![],
    ];
    let mut drawn = Vec::new();
    for (index, events) in frames.into_iter().enumerate() {
        let _ = crate::mixer_ui::take_strip_rects();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 500.0),
            )),
            time: Some(0.05 * f64::from(u32::try_from(index).unwrap())),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            let response = ui.allocate_rect(ui.max_rect(), egui::Sense::click_and_drag());
            if let Some(target) = project.app.transform_drag_target() {
                (project.app).handle_transform_drag(ui, &response, image(), &target);
            }
        });
        drawn.push(crate::mixer_ui::take_strip_rects());
        project.settle();
    }
    drawn
}

#[test]
fn a_layer_under_a_turned_parent_goes_where_the_pointer_goes() {
    let mut document = document();
    follow(HAND, Some(ARM), None).apply(&mut document).unwrap();
    let before = seen(&document, HAND, 20);
    let mut project = Project::on(document.clone());
    project.app.focused_mut().selected_clip = Some(HAND);
    project.app.focused_mut().position = TimeCode(20);
    let start = image().center();
    let by = egui::vec2(45.0, -36.0);
    drag(&mut project, start, start + by);
    let after = project.document();
    assert_ne!(after.tracks, document.tracks, "the drag wrote something");
    // Whole percents of a 400 by 225 picture, on their side: within 2 points.
    for (now, then) in seen(&after, HAND, 20).into_iter().zip(before) {
        assert_near(now, then + by, 2.1);
    }
    // A corner follows the pointer as well.
    let [corner, middle] = seen(&after, HAND, 20);
    drag(&mut project, corner, middle + (corner - middle) * 1.5);
    let grown = project.document();
    let [now, still] = seen(&grown, HAND, 20);
    assert_near(still, middle, 0.01);
    assert_near(now, middle + (corner - middle) * 1.5, 2.1);
}

#[test]
fn a_cross_marks_a_controller_only_while_it_is_selected() {
    let mut document = document();
    let operations = controller_operations(&document, TimeCode(0), None).unwrap();
    apply_batch(&mut document, &operations).unwrap();
    let controller = document.tracks.last().unwrap().clips[0].id;
    let mut project = Project::on(document);
    project.app.focused_mut().position = TimeCode(5);
    let crosses = |drawn: Vec<Rects>| {
        (drawn.into_iter().flatten())
            .filter(|(name, _)| name == "viewer_controller")
            .map(|(_, rect)| rect.center())
            .collect::<Vec<_>>()
    };
    let start = image().center();
    assert!(crosses(drag(&mut project, start, start)).is_empty());
    project.app.focused_mut().selected_clip = Some(HAND);
    assert!(crosses(drag(&mut project, start, start)).is_empty());
    project.app.focused_mut().selected_clip = Some(controller);
    let to = start + egui::vec2(40.0, 0.0);
    let drawn = crosses(drag(&mut project, start, to));
    assert_near(drawn[0], start, 0.01);
    assert_near(*drawn.last().unwrap(), to, 0.5);
}

/// The jump stops of a review also mark a layer that only its parent moved.
#[test]
fn a_change_to_a_parent_marks_the_layers_it_carries() {
    let late = ClipId(4);
    let mut old = document();
    let edits = [
        lane(4, None),
        solid(4, 200, 50),
        follow(late, Some(HAND), None),
        follow(HAND, Some(ARM), None),
    ];
    apply_batch(&mut old, &edits).unwrap();
    let marks = |operation: Operation| {
        let mut new = old.clone();
        operation.apply(&mut new).unwrap();
        crate::edit_diff::changed_project_spans(&old, &new)
            .iter()
            .map(|span| (span.start.0, span.end.0))
            .collect::<Vec<_>>()
    };
    let set = |name: &str, value| Operation::SetEffectParam {
        clip: ARM,
        effect: EffectId(1),
        name: name.to_owned(),
        value: ParamValue::Integer(value),
    };
    assert_eq!(
        marks(set("rotation_centidegrees", 4_500)),
        [(0, 100), (200, 250)]
    );
    // What is not inherited leaves the others alone.
    let faded = Operation::SetClipEnabled {
        clip: ARM,
        enabled: false,
    };
    assert_eq!(marks(faded), [(0, 100)]);
}

#[path = "parent_ui_tests/taking_away.rs"]
mod taking_away;
