//! Blur, glow and drop shadow in a project: what is accepted, and what edits
//! around a clip leave of them.

use std::collections::BTreeMap;

use kinewright_core::*;

#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle as _;

const EFFECTS: [&str; 3] = [
    GAUSSIAN_BLUR_EFFECT_NAME,
    GLOW_EFFECT_NAME,
    DROP_SHADOW_EFFECT_NAME,
];

/// Every edit is also undone and redone on a copy.
fn edit(document: &mut Document, operation: &Operation) -> Result<(), OpError> {
    let before = document.clone();
    let result = operation.apply_with_history_oracle(document);
    match result {
        Ok(()) => document.validate().expect("the project stays valid"),
        Err(_) => assert_eq!(*document, before, "a refused edit changes nothing"),
    }
    result
}

/// A solid of 40 frames on each of two video tracks.
fn project() -> Document {
    let mut document = Document::default();
    for id in 1..=2 {
        let track = Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        edit(&mut document, &Operation::AddTrack { track }).unwrap();
        let solid = Operation::AddSolidClip {
            track: TrackId(id),
            timeline_start: TimeCode(0),
            duration: TimeCode(40),
            color: SolidColor { r: 9, g: 9, b: 9 },
        };
        edit(&mut document, &solid).unwrap();
    }
    document
}

fn effect(id: u64, name: &str, values: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.to_owned(),
        parameters: (values.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn add(clip: u64, effect: Effect) -> Operation {
    Operation::AddEffect {
        clip: ClipId(clip),
        effect,
    }
}

/// A key at every end of the clip: from nothing to a tenth of the height.
fn keyed(document: &mut Document, clip: u64) {
    edit(document, &add(clip, effect(1, EFFECTS[0], &[]))).unwrap();
    for (at, value) in [(0, 0), (40, 1_000)] {
        let key = Operation::UpsertEffectKeyframe {
            clip: ClipId(clip),
            effect: EffectId(1),
            name: "radius_basis_points".to_owned(),
            key: Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        };
        edit(document, &key).unwrap();
    }
}

fn radius(clip: &Clip, at: i64) -> i64 {
    (clip.effects[0].integer_parameter_at("radius_basis_points", TimeCode(at))).unwrap()
}

/// Every value is checked by the edit and again when a project is opened.
#[test]
fn values_out_of_range_are_refused() {
    let mut document = project();
    for name in EFFECTS {
        for row in effect_descriptor(name).unwrap().parameters {
            for (value, fits) in [
                (row.min, true),
                (row.max, true),
                (row.min - 1, false),
                (row.max + 1, false),
            ] {
                let own = effect(1, name, &[(row.name, value)]);
                let mut edited = document.clone();
                let result = add(1, own.clone()).apply(&mut edited);
                assert_eq!(result.is_ok(), fits, "{name} {} = {value}", row.name);
                document.tracks[0].clips[0].effects = vec![own];
                assert_eq!(
                    document.validate().is_ok(),
                    fits,
                    "opening {name} {} = {value}",
                    row.name
                );
                document.tracks[0].clips[0].effects.clear();
            }
        }
        let unknown = add(1, effect(1, name, &[("sigma", 3)]));
        assert!(edit(&mut document, &unknown).is_err(), "{name}");
    }
}

/// Each half of a split clip goes on as the whole did.
#[test]
fn keys_play_on_through_a_split_and_a_trim() {
    let mut document = project();
    keyed(&mut document, 1);
    let whole = document.clip(ClipId(1)).unwrap().clone();
    let split = Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(15),
    };
    edit(&mut document, &split).unwrap();
    let [left, right] = &document.tracks[0].clips[..] else {
        panic!("two halves");
    };
    for at in [0, 7, 14] {
        assert_eq!(radius(left, at), radius(&whole, at));
    }
    for at in [0, 9, 24] {
        let (half, whole) = (radius(right, at), radius(&whole, at + 15));
        assert!(
            (half - whole).abs() <= 1,
            "{half} instead of {whole} at {at}"
        );
    }
}

/// Copying attributes takes the effects and, when asked, their keys.
#[test]
fn attributes_carry_the_effects_to_another_clip() {
    let mut document = project();
    keyed(&mut document, 1);
    edit(
        &mut document,
        &add(1, effect(2, EFFECTS[1], &[("tint_red", 9)])),
    )
    .unwrap();
    edit(&mut document, &add(1, effect(3, EFFECTS[2], &[]))).unwrap();
    let copy = |names: Option<Vec<String>>| Operation::CopyClipAttributes {
        from_clip: ClipId(1),
        to_clip: ClipId(2),
        names,
        include_keyframes: true,
    };
    let mut one = document.clone();
    edit(&mut one, &copy(Some(vec![EFFECTS[1].to_owned()]))).unwrap();
    let copied = &one.clip(ClipId(2)).unwrap().effects;
    assert_eq!(copied.len(), 1);
    assert_eq!(
        copied[0].parameters,
        document.clip(ClipId(1)).unwrap().effects[1].parameters
    );

    edit(&mut document, &copy(None)).unwrap();
    let [from, to] = [1, 2].map(|id| &document.clip(ClipId(id)).unwrap().effects);
    let look = |effects: &[Effect]| -> Vec<_> {
        (effects.iter())
            .map(|it| (it.name.clone(), it.parameters.clone(), it.keyframes.clone()))
            .collect()
    };
    assert_eq!(look(from), look(to));
}

/// The effects go into a shot with their clip and come out again. A shot whose
/// own clip has one is not broken up, because nothing would be left to carry it.
#[test]
fn a_shot_keeps_the_effects_of_its_layers() {
    let mut document = project();
    keyed(&mut document, 1);
    let layer = document.clip(ClipId(1)).unwrap().effects.clone();
    let make = Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".to_owned(),
        clips: vec![ClipId(1), ClipId(2)],
    };
    edit(&mut document, &make).unwrap();
    let inside: Vec<_> = (document.composites[0].tracks.iter())
        .flat_map(|track| &track.clips)
        .flat_map(|clip| clip.effects.clone())
        .collect();
    assert_eq!(inside, layer);

    let shown = document.tracks.iter().flat_map(|track| &track.clips);
    let shown = shown
        .filter(|clip| matches!(clip.content, ClipContent::Composite(_)))
        .map(|clip| clip.id)
        .next()
        .unwrap();
    let mut lit = document.clone();
    edit(&mut lit, &add(shown.0, effect(1, EFFECTS[1], &[]))).unwrap();
    let break_up = Operation::BreakComposite { clips: vec![shown] };
    assert!(edit(&mut lit, &break_up).is_err());
    edit(&mut document, &break_up).unwrap();
    let outside = document.tracks.iter().flat_map(|track| &track.clips);
    let outside: Vec<_> = outside.flat_map(|clip| clip.effects.clone()).collect();
    assert_eq!(outside, layer);
}

/// Lengths are shares of the picture's height, so a new size leaves nothing to
/// put right.
#[test]
fn a_new_picture_size_has_nothing_to_check() {
    let mut document = project();
    for (id, name) in (1..).zip(EFFECTS) {
        edit(&mut document, &add(1, effect(id, name, &[]))).unwrap();
    }
    let (width, height) = document.resolution;
    let change = size_change(&document, (height, width), true);
    assert!(change.checks.is_empty(), "{change:?}");
    assert!(change.placed.is_empty(), "{change:?}");
}

#[test]
fn every_effect_can_sit_on_an_adjustment_and_not_on_a_sound() {
    let mut document = project();
    let adjustment = Operation::AddAdjustmentClip {
        track: TrackId(2),
        timeline_start: TimeCode(40),
        duration: TimeCode(10),
        effects: Vec::new(),
    };
    edit(&mut document, &adjustment).unwrap();
    let id = document.tracks[1].clips[1].id;
    for (effect_id, name) in (1..).zip(EFFECTS) {
        edit(&mut document, &add(id.0, effect(effect_id, name, &[]))).unwrap();
        assert!(!is_audio_effect(name), "{name}");
    }
}
