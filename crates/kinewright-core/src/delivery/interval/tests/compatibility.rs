use super::*;
use crate::{
    ColorFailureKind, Effect, EffectId, Operation, ParamValue, QaSeverity, SolidColor,
    delivery_conformance_for_settings,
};

fn legacy(name: &str, parameter: &str, value: i64) -> Effect {
    Effect {
        id: EffectId(7),
        name: name.into(),
        parameters: [(parameter.into(), ParamValue::Integer(value))].into(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn solid(id: u64, start: i64, end: i64) -> Clip {
    Clip::showing(
        ClipId(id),
        ClipContent::Solid(SolidColor::default()),
        TimeCode::ZERO..TimeCode(end - start),
        TimeCode(start),
    )
}

fn report(doc: &Document, settings: &ExportSettings) -> crate::DeliveryConformanceReport {
    delivery_conformance_for_settings(doc, DeliveryProfile::SourceMaster, settings)
}

#[test]
fn switching_an_existing_edit_to_hdr_blocks_brightness_on_the_last_picture() {
    let mut first = solid(1, 0, 95);
    first.effects.push(legacy("brightness", "percent", 0));
    first.effects.push(Effect {
        id: EffectId(8),
        enabled: false,
        ..legacy("contrast", "percent", -10)
    });
    let mut last = solid(2, 95, 96);
    last.effects.push(legacy("brightness", "percent", 10));
    let mut doc = Document {
        fps: Rational::new(24, 1).unwrap(),
        duration: TimeCode(96),
        tracks: vec![track(first)],
        ..Document::default()
    };
    doc.tracks[0].clips.push(last);
    doc.validate().unwrap();
    let sdr = report(&doc, &job(&doc));
    assert!(sdr.export_ready(), "{:?}", sdr.issues);
    assert!(
        sdr.issues
            .iter()
            .any(|issue| issue.code == "legacy_colour_semantics"
                && issue.severity == QaSeverity::Warning
                && issue.clip == Some(ClipId(2)))
    );

    Operation::SetColorContext {
        color_context: ColorContext::hdr_rec2020(),
    }
    .apply(&mut doc)
    .unwrap();
    let mut settings = job(&doc);
    for color in [
        settings.delivery_color.clone(),
        ColorDescription::youtube_hlg(),
    ] {
        settings.delivery_color = color;
        settings.fps = Rational::new(12, 1).unwrap();
        let skipped = report(&doc, &settings);
        assert!(skipped.export_ready(), "{:?}", skipped.issues);
        assert!(
            !skipped
                .issues
                .iter()
                .any(|issue| issue.code == "legacy_colour_semantics")
        );
        settings.fps = doc.fps;
        let full = report(&doc, &settings);
        assert!(!full.export_ready(), "{:?}", full.issues);
        assert!(
            full.issues
                .iter()
                .any(|issue| issue.severity == QaSeverity::Error
                    && issue.code == "color_context_invalid"
                    && issue.clip == Some(ClipId(2))
                    && issue.message.contains("brightness")),
            "{:?}",
            full.issues
        );
    }
}

#[test]
fn direct_preflight_checks_the_excerpt_grid_and_local_automation() {
    let mut last = solid(2, 92, 96);
    let mut effect = legacy("saturation", "percent", 10);
    effect.enabled = false;
    effect.enabled_curve = Some(hold(&[(0, 0), (1, 1), (3, 0)]));
    effect.keyframes.insert(
        "percent".into(),
        AutomationCurve {
            keyframes: vec![key(0, -2), key(2, 0), key(3, 1)],
            motion: None,
        },
    );
    last.effects.push(effect);
    let mut doc = Document {
        color_context: ColorContext::hdr_rec2020(),
        fps: Rational::new(24, 1).unwrap(),
        duration: TimeCode(96),
        tracks: vec![track(solid(1, 0, 92))],
        ..Document::default()
    };
    doc.tracks[0].clips.push(last);
    doc.validate().unwrap();
    let mut settings = job(&doc);
    settings.fps = Rational::new(12, 1).unwrap();
    for start in [0, 92, 94, 95] {
        settings
            .delivery_visual_assets(&doc, TimeCode(start)..doc.duration)
            .unwrap();
    }
    let result = settings.delivery_visual_assets(&doc, TimeCode(91)..doc.duration);
    assert!(
        matches!(&result, Err(MediaError::ColorContextInvalid {
        field: "compatibility_effect",
        reason: ColorFailureKind::Unavailable,
        observed,
        ..
    }) if observed.contains("saturation") && observed.contains("clip 2")),
        "{result:?}"
    );
}

fn generated(effect: Effect, duration: i64) -> Document {
    let mut picture = solid(1, 0, duration);
    picture.effects.push(effect);
    let doc = Document {
        color_context: ColorContext::hdr_rec2020(),
        fps: Rational::new(24, 1).unwrap(),
        duration: TimeCode(duration),
        tracks: vec![track(picture)],
        ..Document::default()
    };
    doc.validate().unwrap();
    doc
}

fn hold(points: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        keyframes: points
            .iter()
            .map(|&(at, value)| Keyframe {
                interpolation: KeyframeInterpolation::Hold,
                ..key(at, value)
            })
            .collect(),
        motion: None,
    }
}

#[test]
fn lut_controls_must_coincide_on_an_enabled_adjustment_frame() {
    let mut doc = generated(legacy("brightness", "percent", 0), 6);
    let mut adjustment = solid(2, 0, 6);
    adjustment.content = ClipContent::Adjustment;
    let mut look = legacy("look_lut", "preset_token", 0);
    look.keyframes
        .insert("preset_token".into(), hold(&[(0, 1), (3, 0)]));
    look.keyframes
        .insert("intensity_percent".into(), hold(&[(0, 0), (2, 100)]));
    adjustment.effects.push(look);
    set_enabled(&mut adjustment, &[(0, 1), (2, 0), (3, 1)]);
    doc.tracks.push(track(adjustment));
    doc.validate().unwrap();
    assert!(report(&doc, &job(&doc)).export_ready());
    doc.tracks[1].clips[0].enabled_curve = None;
    assert!(!report(&doc, &job(&doc)).export_ready());

    let mut cube = legacy("cube_lut", "intensity_percent", 0);
    cube.parameters
        .insert("path".into(), ParamValue::Text("test.cube".into()));
    doc.tracks[1].clips[0].effects = vec![cube];
    doc.validate().unwrap();
    assert!(report(&doc, &job(&doc)).export_ready());
    doc.tracks[1].clips[0].effects[0]
        .parameters
        .remove("intensity_percent");
    assert!(!report(&doc, &job(&doc)).export_ready());
}

#[test]
fn a_matte_source_is_checked_only_when_rendered() {
    let mut doc = generated(legacy("brightness", "percent", 0), 6);
    let mut source = solid(2, 0, 6);
    source.effects.push(legacy("contrast", "percent", -1));
    doc.tracks.push(track(source));
    doc.tracks[0].clips[0].track_matte = Some(crate::TrackMatte {
        track: TrackId(2),
        channel: crate::MatteChannel::Alpha,
        invert: false,
    });
    doc.validate().unwrap();
    assert!(!report(&doc, &job(&doc)).export_ready());
    doc.tracks[1].clips[0].content = ClipContent::Adjustment;
    doc.validate().unwrap();
    assert!(report(&doc, &job(&doc)).export_ready());
    doc.tracks[1].clips[0].content = ClipContent::Solid(SolidColor::default());
    doc.tracks[1].clips[0].enabled = false;
    doc.tracks[0].clips[0].effects[0] = legacy("contrast", "percent", -1);
    assert!(report(&doc, &job(&doc)).export_ready());
    doc.tracks[0].clips[0].track_matte.as_mut().unwrap().invert = true;
    assert!(!report(&doc, &job(&doc)).export_ready());
}

#[test]
fn sparse_shot_clocks_limit_effect_queries_and_honor_cancellation() {
    let mut doc = bounced(1024);
    doc.composites[0].tracks[0].clips[0]
        .effects
        .push(legacy("look_lut", "preset_token", 2));
    doc.validate().unwrap();
    for (frame, visible) in [(0, false), (1, true), (1023, true), (1024, false)] {
        PROBES.set(0);
        CANCEL_AT.set(64);
        let result = job(&doc).delivery_visual_assets(&doc, TimeCode(frame)..TimeCode(frame + 1));
        if visible {
            assert!(matches!(
                result,
                Err(MediaError::ColorContextInvalid {
                    field: "compatibility_effect",
                    ..
                })
            ));
        } else {
            assert!(result.unwrap().is_empty());
        }
    }
    PROBES.set(0);
    CANCEL_AT.set(2);
    assert!(matches!(
        job(&doc).delivery_visual_assets(&doc, TimeCode(1)..TimeCode(2)),
        Err(MediaError::Cancelled)
    ));
}

#[test]
fn signed_percent_crossings_follow_the_rendered_integer() {
    for kind in [
        KeyframeInterpolation::Hold,
        KeyframeInterpolation::Linear,
        KeyframeInterpolation::EaseIn,
        KeyframeInterpolation::EaseOut,
        KeyframeInterpolation::EaseInOut,
        KeyframeInterpolation::Bezier {
            x1: 180,
            y1: 0,
            x2: 15,
            y2: 255,
        },
    ] {
        let mut effect = legacy("brightness", "percent", 0);
        let curve = AutomationCurve {
            keyframes: [(-5, -3), (13, 2), (39, -1)]
                .map(|(at, value)| Keyframe {
                    interpolation: kind,
                    ..key(at, value)
                })
                .into(),
            motion: None,
        };
        effect.keyframes.insert("percent".into(), curve.clone());
        let mut doc = generated(effect, 32);
        for frame in 0..32 {
            let at = TimeCode(frame);
            doc.tracks[0].clips[0].effects[0].enabled_curve =
                Some(hold(&[(-1, 0), (frame, 1), (frame + 1, 0)]));
            let result = job(&doc).delivery_visual_assets(&doc, TimeCode::ZERO..doc.duration);
            assert_eq!(
                result.is_ok(),
                curve.value_at(at) == Some(0),
                "{kind:?} at {frame}"
            );
        }
    }
}

#[test]
fn eased_brightness_can_return_to_zero_for_one_tick() {
    let mut effect = legacy("brightness", "percent", 0);
    let curve = AutomationCurve {
        keyframes: vec![
            Keyframe {
                interpolation: KeyframeInterpolation::EaseInOut,
                ..key(0, 0)
            },
            key(crate::CURVE_SCALE, 29),
        ],
        motion: None,
    };
    effect.keyframes.insert("percent".into(), curve.clone());
    for (tick, active) in [(77_862, true), (77_863, false)] {
        assert_eq!(curve.value_at(TimeCode(tick)), Some(i64::from(active)));
        effect.enabled_curve = Some(hold(&[(0, 0), (tick, 1), (tick + 1, 0)]));
        let doc = generated(effect.clone(), crate::CURVE_SCALE + 1);
        let result = job(&doc).delivery_visual_assets(&doc, TimeCode::ZERO..doc.duration);
        assert_eq!(result.is_err(), active, "tick {tick} gave {result:?}");
    }
}

#[test]
fn nested_placement_effect_obeys_the_parent_grid_on_each_reversal() {
    let mut doc = bounced(8);
    let mut effect = legacy("brightness", "percent", 0);
    effect
        .keyframes
        .insert("percent".into(), hold(&[(0, 0), (3, 5), (4, 0)]));
    doc.composites[1].tracks[0].clips[0].effects.push(effect);
    doc.validate().unwrap();
    let mut settings = job(&doc);
    settings.fps = Rational::new(12, 1).unwrap();
    for start in [0, 8, 12] {
        settings
            .delivery_visual_assets(&doc, TimeCode(start)..doc.duration)
            .unwrap();
    }
    for start in [1, 9] {
        let result = settings.delivery_visual_assets(&doc, TimeCode(start)..TimeCode(start + 3));
        assert!(matches!(result, Err(MediaError::ColorContextInvalid {
            field: "compatibility_effect", observed, ..
        }) if observed.contains("clip 2")));
    }
}
