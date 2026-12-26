//! A key that takes a lit screen out: its stored parameters, and the picture
//! its colour is picked from.

use std::collections::BTreeMap;

use kinewright_core::{
    AutomationCurve, BlendMode, ClipId, Document, Effect, EffectId, Keyframe,
    KeyframeInterpolation, OpError, Operation, ParamValue, SolidColor, TimeCode, Track, TrackId,
    TrackKind, effect_descriptor, is_hold_only_parameter, over_white, unkeyed_picture,
};

const CLIP: ClipId = ClipId(1);

fn effect(id: u64, name: &str, parameters: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.into(),
        parameters: (parameters.iter())
            .map(|&(name, value)| (name.into(), ParamValue::Integer(value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

/// Two solids, one on each of two tracks. The lower is clip 1.
fn document(effects: Vec<Effect>) -> Document {
    let mut document = Document::default();
    for id in [1, 2] {
        let track = Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        Operation::AddTrack { track }.apply(&mut document).unwrap();
        Operation::AddSolidClip {
            track: TrackId(id),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            color: SolidColor { r: 9, g: 9, b: 9 },
        }
        .apply(&mut document)
        .unwrap();
    }
    for effect in effects {
        Operation::AddEffect { clip: CLIP, effect }
            .apply(&mut document)
            .unwrap();
    }
    document
}

fn set(name: &str, value: i64) -> Operation {
    Operation::SetEffectParam {
        clip: CLIP,
        effect: EffectId(1),
        name: name.into(),
        value: ParamValue::Integer(value),
    }
}

/// A key that says nothing about its method is the original one, and the
/// original parameters keep their bounds and neutrals.
#[test]
fn a_key_is_the_original_one_until_it_says_otherwise() {
    let parameters = effect_descriptor("chroma_key").unwrap().parameters;
    let read: Vec<_> = (parameters.iter())
        .map(|p| (p.name, p.min, p.max, p.neutral))
        .collect();
    assert_eq!(
        read,
        [
            ("key_red", 0, 255, 0),
            ("key_green", 0, 255, 255),
            ("key_blue", 0, 255, 0),
            ("threshold_percent", 0, 100, 15),
            ("softness_percent", 0, 100, 10),
            ("spill_percent", 0, 100, 50),
            ("method_token", 0, 1, 0),
            ("screen_removal_percent", 0, 95, 25),
            ("screen_softness_percent", 0, 100, 90),
            ("screen_spill_percent", 0, 100, 100),
            ("screen_balance_percent", 0, 100, 45),
        ]
    );
}

#[test]
fn bad_values_and_a_moving_method_are_refused() {
    let mut document = document(vec![effect(1, "chroma_key", &[("method_token", 1)])]);
    for (name, value) in [
        ("method_token", 2),
        ("screen_removal_percent", 96),
        ("screen_softness_percent", -1),
        ("screen_spill_percent", 101),
        ("screen_balance_percent", 101),
    ] {
        assert!(set(name, value).apply(&mut document).is_err(), "{name}");
    }
    let keys = |name: &str, interpolation| Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: EffectId(1),
        name: name.into(),
        curve: AutomationCurve {
            keyframes: [(0, 0), (9, 1)]
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .into(),
            motion: None,
        },
    };
    let (linear, hold) = (KeyframeInterpolation::Linear, KeyframeInterpolation::Hold);
    assert!(is_hold_only_parameter("chroma_key", "method_token"));
    assert!(matches!(
        keys("method_token", linear).apply(&mut document),
        Err(OpError::NonHoldKeyframeParameter { .. })
    ));
    keys("method_token", hold).apply(&mut document).unwrap();
    keys("screen_removal_percent", linear)
        .apply(&mut document)
        .unwrap();
    document.validate().unwrap();
}

/// A colour is picked from the clip itself: its corrections stay, and whatever
/// hides part of it or lies over it goes.
#[test]
fn a_colour_is_picked_from_the_clip_with_nothing_hiding_it() {
    let mut document = document(vec![
        effect(1, "chroma_key", &[]),
        effect(2, "opacity", &[("percent", 20)]),
        effect(3, "mask", &[("window_count", 1)]),
        effect(4, "primary_correction", &[("saturation_percent", 30)]),
        effect(5, "transform", &[("scale_percent", 50)]),
    ]);
    Operation::SetClipBlendMode {
        clip: CLIP,
        blend_mode: BlendMode::Multiply,
    }
    .apply(&mut document)
    .unwrap();
    let off = AutomationCurve {
        keyframes: vec![Keyframe {
            at: TimeCode(0),
            value: 0,
            interpolation: KeyframeInterpolation::Hold,
            tangent_in: 0,
            tangent_out: 0,
        }],
        motion: None,
    };
    let clip = document.clip(CLIP).unwrap().id;
    for operation in [
        Operation::SetClipEnabled {
            clip,
            enabled: false,
        },
        Operation::SetClipEnabledCurve {
            clip,
            curve: Some(off),
        },
    ] {
        operation.apply(&mut document).unwrap();
    }
    let before = document.clone();
    let shown = unkeyed_picture(&document, CLIP).unwrap();
    assert_eq!(document, before);
    shown.validate().unwrap();
    let clip = shown.clip(CLIP).unwrap();
    assert!(clip.enabled && clip.blend_mode == BlendMode::Normal);
    // A clip that is switched off is shown to pick from all the same.
    assert_eq!(clip.enabled_curve, None);
    let on: Vec<_> = clip.effects.iter().map(|effect| effect.enabled).collect();
    assert_eq!(on, [false, false, false, true, true]);
    assert!(!shown.clip(ClipId(2)).unwrap().enabled);
    assert_eq!(shown.duration, document.duration);
    assert!(unkeyed_picture(&document, ClipId(9)).is_none());
}

/// White goes under everything for as long as the project lasts, and what was
/// there keeps its place.
#[test]
fn white_goes_under_the_whole_project() {
    let document = document(Vec::new());
    let lit = over_white(&document).unwrap();
    lit.validate().unwrap();
    assert_eq!(lit.tracks[1..], document.tracks[..]);
    assert_eq!(lit.duration, document.duration);
    let [white] = &lit.tracks[0].clips[..] else {
        panic!("one clip: {:?}", lit.tracks[0]);
    };
    let colour = SolidColor {
        r: 255,
        g: 255,
        b: 255,
    };
    assert_eq!(white.content, kinewright_core::ClipContent::Solid(colour));
    assert_eq!(white.timeline_start, TimeCode(0));
    assert_eq!(lit.clip_duration(white).unwrap(), document.duration);
    // Nothing on the timeline is nothing to put white under.
    let empty = Document::default();
    assert_eq!(over_white(&empty).unwrap(), empty);
}
