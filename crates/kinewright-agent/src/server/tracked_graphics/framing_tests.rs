use std::collections::BTreeMap;

use kinewright_core::{
    Clip, ClipContent, Effect, EffectId, ParamValue, ParentLink, SolidColor, Track, TrackId,
};

use super::*;

/// The subject, an adjustment, the graphic and a plate, each on its own track.
/// The plate sits 10 percent to the right.
fn document(adjustment_follows: Option<ClipId>) -> Document {
    let mut document = Document::default();
    for id in 1..=4 {
        let content = if id == 2 {
            ClipContent::Adjustment
        } else {
            ClipContent::Solid(SolidColor { r: 0, g: 0, b: 0 })
        };
        let mut clip = Clip::showing(ClipId(id), content, TimeCode(0)..TimeCode(30), TimeCode(0));
        if id == 2 {
            clip.parent = adjustment_follows.map(|parent| {
                Box::new(ParentLink {
                    clip: Some(parent),
                    ..ParentLink::default()
                })
            });
        }
        if id == 4 {
            clip.effects.push(Effect {
                id: EffectId(1),
                name: "transform".to_owned(),
                parameters: BTreeMap::from([("x_percent".to_owned(), ParamValue::Integer(10))]),
                keyframes: BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            });
        }
        document.tracks.push(Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        });
    }
    document.duration = TimeCode(30);
    document.validate().unwrap();
    document
}

#[test]
fn an_adjustment_carried_between_the_subject_and_the_graphic_is_refused() {
    let framing =
        |document| check_framing(&document, ClipId(1), ClipId(3), TimeCode(0), TimeCode(9));
    assert_eq!(framing(document(None)), Ok(()));
    let error = framing(document(Some(ClipId(4)))).unwrap_err();
    assert!(error.starts_with("Clip 2 changes the framing"), "{error}");
}
