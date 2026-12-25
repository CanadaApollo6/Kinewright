//! MO4: the speed line, driven by the pointer on the real timeline.

use super::super::super::speed_ramps::{Scale, SpeedEdit, speed_edit, speed_span};
use super::*;
use kinewright_core::{CompositeId, FrameSampling, REAL_TIME, SpeedLine, clip_time_map};

/// The source frame clip `id` shows at each of its own frames.
fn shown(document: &Document, id: u64) -> Vec<i64> {
    let clip = document.clip(ClipId(id)).unwrap();
    let map = clip_time_map(document.fps, clip).unwrap();
    (0..document.clip_duration(clip).unwrap().0)
        .map(|local| {
            let moment = map.moment(&clip.source_range, TimeCode(local), document.fps);
            moment.unwrap().frame.0
        })
        .collect()
}

fn speeds(document: &Document, id: u64) -> Vec<(i64, i64, i64)> {
    let line = SpeedLine::of(document, document.clip(ClipId(id)).unwrap()).unwrap();
    line.points()
        .map(|point| (point.at.0, point.before, point.after))
        .collect()
}

impl Bench {
    fn with_speed(document: Document) -> Self {
        let mut bench = Self::new(document);
        let button = bench.rect("timeline_speed").center();
        bench.click(button);
        assert!(bench.app.focused().show_speed);
        bench
    }

    fn open(&self) -> Document {
        Document::clone(self.app.focused().view())
    }

    /// A place on clip `id`'s line at frame `at`, and the height `speed` has.
    #[allow(clippy::cast_precision_loss)]
    fn on_line(&self, id: u64, at: i64) -> (egui::Pos2, Scale) {
        let rect = self.clip_rect(id);
        let document = self.open();
        let line = SpeedLine::of(&document, document.clip(ClipId(id)).unwrap()).unwrap();
        let scale = Scale::new(rect, &line);
        let x = rect.left() + (at as f32 + 0.5) * self.app.focused().pixels_per_frame;
        (egui::pos2(x, scale.y(line.speed_at(TimeCode(at)))), scale)
    }

    fn right_click(&mut self, at: egui::Pos2) {
        self.frame(vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            self.frame(vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: self.modifiers,
            }]);
        }
        self.settle();
    }

    fn apply(&mut self, id: u64, edit: SpeedEdit) {
        let operations = speed_edit(&self.open(), ClipId(id), edit).unwrap();
        self.app.send_operations(operations);
        self.settle();
    }
}

#[test]
fn pulling_the_line_down_slows_the_clip_and_its_sound_as_one_undo_step() {
    let mut bench = Bench::with_speed(shot());
    let before = bench.open();
    let (at, scale) = bench.on_line(1, 30);
    let by = scale.y(REAL_TIME / 2) - at.y;
    bench.drag(at, egui::vec2(0.0, by));
    let after = bench.open();
    for id in [1, 2] {
        let clip = after.clip(ClipId(id)).unwrap();
        assert_eq!((clip.speed_percent, &clip.time_remap), (50, &None));
        assert_eq!(after.clip_duration(clip).unwrap(), TimeCode(120));
        assert_eq!(clip.source_range, TimeCode(100)..TimeCode(160));
    }
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.open(), before);
}

#[test]
fn a_click_adds_a_point_and_a_right_click_takes_it_away() {
    let mut bench = Bench::with_speed(shot());
    let before = bench.open();
    let (at, _) = bench.on_line(1, 30);
    bench.click(at);
    let after = bench.open();
    assert_eq!(speeds(&after, 1), [(30, REAL_TIME, REAL_TIME)]);
    assert_eq!(shown(&after, 1), shown(&before, 1), "nothing moved");
    assert_eq!(shown(&after, 2), shown(&after, 1), "the sound follows");

    // The dot sits on the frame's left edge.
    let dot = at - egui::vec2(bench.frames(1) / 2.0, 0.0);
    bench.right_click(dot);
    assert_eq!(bench.open(), before, "and the clip has its sound back");
}

/// Two points, the middle pulled down, then one side of the jump pulled away.
#[test]
fn a_ramp_is_drawn_with_the_pointer_and_keeps_every_picture() {
    let mut bench = Bench::with_speed(shot());
    for at in [20, 40] {
        let (at, _) = bench.on_line(1, at);
        bench.click(at);
    }
    let (middle, scale) = bench.on_line(1, 30);
    let by = scale.y(REAL_TIME / 4) - middle.y;
    bench.drag(middle, egui::vec2(0.0, by));
    let slowed = bench.open();
    assert_eq!(
        speeds(&slowed, 1),
        [(20, REAL_TIME, 2_500), (100, 2_500, REAL_TIME)]
    );
    let pictures = shown(&slowed, 1);
    assert_eq!(pictures.len(), 120);
    assert_eq!(pictures[20..24], [120; 4]);
    assert_eq!((pictures[0], pictures[119]), (100, 159));

    // The slow side of the first jump, eight frames later.
    let rect = bench.clip_rect(1);
    let from = egui::pos2(rect.left() + bench.frames(20), scale.y(2_500));
    bench.drag(from, egui::vec2(bench.frames(8), 0.0));
    let ramped = bench.open();
    let points = speeds(&ramped, 1);
    assert_eq!(
        points[..2],
        [(20, REAL_TIME, REAL_TIME), (28, 2_500, 2_500)]
    );
    let pictures = shown(&ramped, 1);
    assert_eq!(
        (pictures[0], pictures[20], pictures.last()),
        (100, 120, Some(&159))
    );
    assert!(pictures.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(shown(&ramped, 2), pictures, "the sound follows");
    assert_eq!(
        speed_span(&ramped, ramped.clip(ClipId(1)).unwrap()).unwrap(),
        "25% to 100%"
    );
}

#[test]
fn growing_into_the_next_clip_makes_room_for_it() {
    let mut bench = Bench::with_speed(shot());
    let (at, scale) = bench.on_line(1, 30);
    bench.drag(at, egui::vec2(0.0, scale.y(REAL_TIME / 4) - at.y));
    let after = bench.open();
    assert_eq!(shown(&after, 1).len(), 240);
    assert_eq!(after.clip(ClipId(3)).unwrap().timeline_start, TimeCode(300));
}

#[test]
fn trimming_a_ramped_clip_keeps_the_picture_at_every_frame() {
    let mut bench = Bench::with_speed(shot());
    bench.apply(1, SpeedEdit::Freeze(TimeCode(20)));
    let before = shown(&bench.open(), 1);
    assert_eq!(before.len(), 90);
    assert_eq!(before[20..50], [120; 30]);

    let left = bench.clip_rect(1).left_center() + egui::vec2(2.0, 0.0);
    bench.drag(left, egui::vec2(bench.frames(10), 0.0));
    let right = bench.clip_rect(1).right_center() - egui::vec2(2.0, 0.0);
    bench.drag(right, egui::vec2(-bench.frames(15), 0.0));
    let after = bench.open();
    let clip = after.clip(ClipId(1)).unwrap();
    assert_eq!(clip.timeline_start, TimeCode(70));
    assert_eq!(shown(&after, 1), before[10..75]);
    assert_eq!(shown(&after, 2), before[10..75], "the sound follows");

    // And pulled out again, past where it was.
    let right = bench.clip_rect(1).right_center() - egui::vec2(2.0, 0.0);
    bench.drag(right, egui::vec2(bench.frames(20), 0.0));
    let longer = shown(&bench.open(), 1);
    assert_eq!(longer[..80], before[10..90]);
    assert_eq!(longer[80..], [160, 161, 162, 163, 164]);
}

#[test]
fn reverse_blend_and_reset_are_one_edit_each() {
    let mut bench = Bench::with_speed(shot());
    let before = bench.open();
    let played = shown(&before, 1);
    bench.apply(1, SpeedEdit::Reverse);
    let backwards = bench.open();
    let mut turned = shown(&backwards, 1);
    turned.reverse();
    assert_eq!(turned, played);
    bench.apply(1, SpeedEdit::Blend(true));
    let blended = bench.open();
    let clip = blended.clip(ClipId(1)).unwrap();
    assert_eq!(
        clip.time_remap.as_ref().unwrap().sampling,
        FrameSampling::Blend
    );
    let operations = super::super::super::clip_speed_operations(&blended, ClipId(1), 100);
    bench.app.send_operations(operations.unwrap());
    bench.settle();
    assert_eq!(bench.open(), before);
}

/// An open shot has its own timeline, and the main one stays as it was.
#[test]
fn the_line_edits_a_clip_inside_an_open_shot() {
    let mut document = shot();
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".to_owned(),
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut document)
    .unwrap();
    let mut bench = Bench::with_speed(document.clone());
    bench.app.open_shot(CompositeId(1));
    bench.settle();
    let (at, scale) = bench.on_line(1, 30);
    bench.drag(at, egui::vec2(0.0, scale.y(2 * REAL_TIME) - at.y));
    assert_eq!(shown(&bench.open(), 1).len(), 30);
    let main = &bench.app.focused().document;
    assert_eq!(main.tracks[0].clips, document.tracks[0].clips);
}
