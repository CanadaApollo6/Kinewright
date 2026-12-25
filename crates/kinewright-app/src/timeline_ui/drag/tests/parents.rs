//! A drop on a clip that other layers follow.

use kinewright_core::{ParentLink, ParentOffset};

use super::*;

const LAYER: ClipId = ClipId(5);

/// `shot()` with a layer on the upper track that follows clip 3.
fn followed() -> Document {
    let mut document = shot();
    let mut layer = clip(LAYER.0, 0..60, 180, None);
    layer.parent = Some(Box::new(ParentLink {
        clip: Some(ClipId(3)),
        offset: ParentOffset::NONE,
    }));
    document.tracks[2].clips.push(layer);
    document.validate().expect("the fixture is a legal project");
    document
}

fn parent(document: &Document) -> Option<ClipId> {
    document.clip(LAYER).expect("the layer stays").parent_clip()
}

#[test]
fn a_drop_that_covers_a_followed_clip_lets_its_layer_go_in_one_step() {
    let mut bench = Bench::new(followed());
    let from = bench.clip_rect(1).center();
    let to = from + egui::vec2(bench.frames(120), 0.0);
    bench.press(from);
    bench.glide(from, to);
    let revision = bench.revision();
    bench.release(to);
    assert_eq!(
        bench.layout(),
        [
            (1, 1, 180, 100, 160),
            (2, 2, 180, 100, 160),
            (3, 5, 180, 0, 60)
        ],
        "{}",
        bench.app.status
    );
    assert_eq!(revision, 0, "nothing is edited before the release");
    assert_eq!(parent(&bench.app.focused().document), None);
    bench.app.undo();
    bench.settle();
    assert_eq!(bench.layout(), layout(&followed()), "one undo step");
    assert_eq!(parent(&bench.app.focused().document), Some(ClipId(3)));
}

#[test]
fn a_drop_on_part_of_a_followed_clip_keeps_its_layer_following() {
    let mut bench = Bench::new(followed());
    let from = bench.clip_rect(1).center();
    bench.drag(from, egui::vec2(bench.frames(100), 0.0));
    let document = Arc::clone(&bench.app.focused().document);
    let left = parent(&document).expect("still follows");
    let left = document.clip(left).unwrap();
    assert_eq!(left.timeline_start, TimeCode(220));
    assert_eq!(left.source_range, TimeCode(40)..TimeCode(60));
}
