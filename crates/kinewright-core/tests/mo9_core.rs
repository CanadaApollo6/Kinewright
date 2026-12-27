use kinewright_core::{
    AutomationCurve, BlendMode, ClipContent, ClipId, ColorContext, Document, Effect, EffectId,
    Keyframe, KeyframeInterpolation, OpError, Operation, PARTICLE_EFFECT, ParamValue, ParticleLook,
    ParticlePreset, TimeCode, Track, TrackId, TrackKind, particle_effect,
};

fn project() -> Document {
    let mut document = Document::default();
    for (id, kind) in [(1, TrackKind::Video), (2, TrackKind::Audio)] {
        Operation::AddTrack {
            track: Track {
                id: TrackId(id),
                kind,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        }
        .apply(&mut document)
        .unwrap();
    }
    document
}

#[test]
fn sparks_without_effects_start_with_an_additive_emitter() {
    let wire = serde_json::json!({
        "AddParticleClip": {"track":1, "timeline_start":0, "duration":40, "preset":"sparks"}
    });
    let add: Operation = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&add).unwrap(), wire);
    let mut document = project();
    add.apply(&mut document).unwrap();
    let clip = &document.tracks[0].clips[0];
    assert_eq!(clip.blend_mode, BlendMode::Add);
    assert_eq!(clip.effects.len(), 1);
    let emitter = &clip.effects[0];
    assert_eq!(emitter.name, "particles");
    assert_eq!(emitter.parameters.len(), 15);
    assert_eq!(
        emitter.static_integer_parameter("shutter_degrees"),
        Some(180)
    );
}

const CLIP: ClipId = ClipId(1);
const EMITTER: EffectId = EffectId(1);

fn add(preset: ParticlePreset, at: i64, effects: Vec<Effect>) -> Operation {
    Operation::AddParticleClip {
        track: TrackId(1),
        timeline_start: TimeCode(at),
        duration: TimeCode(40),
        preset,
        effects,
    }
}

fn effect(id: u64, name: &str, control: &str, value: i64) -> Effect {
    Effect {
        id: EffectId(id),
        name: name.into(),
        parameters: [(control.into(), ParamValue::Integer(value))].into(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn key(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn curve(start: i64, end: i64) -> AutomationCurve {
    AutomationCurve {
        keyframes: vec![key(0, start), key(40, end)],
        motion: None,
    }
}

fn set(name: &str, value: i64) -> Operation {
    Operation::SetEffectParam {
        clip: CLIP,
        effect: EMITTER,
        name: name.into(),
        value: ParamValue::Integer(value),
    }
}

fn upsert(name: &str, value: i64) -> Operation {
    let mut key = key(20, value);
    if name == "seed" {
        key.interpolation = KeyframeInterpolation::Hold;
    }
    Operation::UpsertEffectKeyframe {
        clip: CLIP,
        effect: EMITTER,
        name: name.into(),
        key,
    }
}

#[test]
fn presets_fill_only_missing_values_and_preserve_keys_and_ids() {
    use ParticlePreset::{Confetti, Dust, Embers, Snow, Sparks};
    assert_eq!(ParticlePreset::ALL, [Dust, Sparks, Snow, Confetti, Embers]);
    for preset in ParticlePreset::ALL {
        let mut document = project();
        let mut emitter = effect(7, PARTICLE_EFFECT, "seed", 42);
        emitter.keyframes.insert("amount".into(), curve(0, 400));
        add(preset, 0, vec![emitter]).apply(&mut document).unwrap();
        let clip = &document.tracks[0].clips[0];
        assert_eq!(clip.content, ClipContent::Particles(preset));
        assert_eq!(
            serde_json::to_value(preset).unwrap(),
            preset.label().to_lowercase()
        );
        let expected = ParticleLook {
            seed: 42,
            ..preset.look()
        };
        let emitter = particle_effect(clip).unwrap();
        assert_eq!(emitter.id, EffectId(7));
        assert_eq!(emitter.parameters, expected.parameters());
        assert_eq!(ParticleLook::of(&clip.effects), expected);
        assert_eq!(
            ParticleLook::at(clip, TimeCode(20)),
            ParticleLook {
                amount: 200,
                ..expected
            }
        );
        assert_eq!(
            ParticleLook::of(&[emitter.evaluated_at(TimeCode(20))]),
            ParticleLook::at(clip, TimeCode(20))
        );
        let blend = match preset {
            Sparks | Embers => BlendMode::Add,
            Dust | Snow | Confetti => BlendMode::Normal,
        };
        assert_eq!(clip.blend_mode, blend);
        let opacity = effect(8, "opacity", "percent", 75);
        add(preset, 40, vec![opacity.clone()])
            .apply(&mut document)
            .unwrap();
        let clip = &document.tracks[0].clips[1];
        assert_eq!(clip.effects[1], opacity);
        assert_eq!(particle_effect(clip).unwrap().id, EffectId(9));
        assert_eq!(ParticleLook::of(&clip.effects), preset.look());
    }
}

#[test]
fn hdr_accepts_every_control_and_rejects_values_and_keys_beyond_the_limits() {
    let mut document = project();
    document.color_context = ColorContext::hdr_rec2020();
    add(ParticlePreset::Snow, 0, vec![])
        .apply(&mut document)
        .unwrap();
    let before = document.clone();
    let interpolate_seed = Operation::SetEffectKeyframes {
        clip: CLIP,
        effect: EMITTER,
        name: "seed".into(),
        curve: curve(0, 2_147_483_647),
    };
    assert!(matches!(
        interpolate_seed.apply(&mut document),
        Err(OpError::NonHoldKeyframeParameter { .. })
    ));
    assert_eq!(document, before);
    for (name, min, max) in [
        ("x_basis_points", -20_000, 30_000),
        ("y_basis_points", -20_000, 30_000),
        ("amount", 0, 4_096),
        ("size_basis_points", 1, 2_000),
        ("speed_basis_points", 0, 40_000),
        ("direction_tenths", -3_600, 3_600),
        ("spread_tenths", 0, 3_600),
        ("gravity_basis_points", -40_000, 40_000),
        ("lifetime_ms", 50, 30_000),
        ("seed", 0, 2_147_483_647),
        ("red", 0, 255),
        ("green", 0, 255),
        ("blue", 0, 255),
        ("line_basis_points", 0, 40_000),
        ("shutter_degrees", 0, 360),
    ] {
        for value in [min, max] {
            set(name, value).apply(&mut document).unwrap();
            upsert(name, value).apply(&mut document).unwrap();
            let clip = &document.tracks[0].clips[0];
            assert_eq!(
                ParticleLook::at(clip, TimeCode(20)).parameters()[name],
                ParamValue::Integer(value)
            );
        }
        let before = document.clone();
        for value in [min - 1, max + 1] {
            for operation in [set(name, value), upsert(name, value)] {
                assert!(
                    matches!(
                        operation.apply(&mut document),
                        Err(OpError::EffectParamOutOfRange { .. })
                    ),
                    "{name} {value}"
                );
                assert_eq!(document, before);
            }
        }
    }
}

#[test]
fn a_particle_clip_requires_one_enabled_emitter_on_video() {
    let mut document = project();
    add(ParticlePreset::Embers, 0, vec![])
        .apply(&mut document)
        .unwrap();
    let before = document.clone();
    for change in [
        Operation::AddEffect {
            clip: CLIP,
            effect: effect(2, PARTICLE_EFFECT, "amount", 10),
        },
        Operation::SetEffectEnabled {
            clip: CLIP,
            effect: EMITTER,
            enabled: false,
        },
        upsert("enabled", 1),
        Operation::RemoveEffect {
            clip: CLIP,
            effect: EMITTER,
        },
        add(
            ParticlePreset::Snow,
            40,
            vec![
                effect(2, PARTICLE_EFFECT, "seed", 5),
                effect(3, PARTICLE_EFFECT, "seed", 6),
            ],
        ),
    ] {
        assert!(matches!(
            change.apply(&mut document),
            Err(OpError::InvalidParticle { .. })
        ));
        assert_eq!(document, before);
    }
    for change in [
        Operation::AddParticleClip {
            track: TrackId(2),
            timeline_start: TimeCode(40),
            duration: TimeCode(1),
            preset: ParticlePreset::Dust,
            effects: vec![],
        },
        Operation::MoveClip {
            clip: CLIP,
            to_track: TrackId(2),
            to: TimeCode(0),
        },
    ] {
        assert_eq!(
            change.apply(&mut document),
            Err(OpError::ParticleOnAudioTrack(TrackId(2)))
        );
    }
    for change in [
        Operation::SetClipAudio {
            clip: CLIP,
            gain_tenth_db: 1,
            fade_in_frames: TimeCode(0),
            fade_out_frames: TimeCode(0),
        },
        Operation::SetClipGainEnvelope {
            clip: CLIP,
            curve: None,
        },
    ] {
        assert_eq!(
            change.apply(&mut document),
            Err(OpError::ParticleClipHasNoAudio(CLIP))
        );
    }
    assert!(matches!(
        set("unknown", 1).apply(&mut document),
        Err(OpError::UnknownEffectParam { .. })
    ));
    let mut wrong_type = effect(2, PARTICLE_EFFECT, "amount", 400);
    wrong_type
        .parameters
        .insert("amount".into(), ParamValue::Boolean(true));
    assert!(matches!(
        add(ParticlePreset::Dust, 40, vec![wrong_type]).apply(&mut document),
        Err(OpError::InvalidEffectParamType { .. })
    ));
    assert_eq!(document, before);
    Operation::SetClipEnabled {
        clip: CLIP,
        enabled: false,
    }
    .apply(&mut document)
    .unwrap();
    assert!(!document.tracks[0].clips[0].is_enabled_at(TimeCode(0)));
}

#[test]
fn cutting_trimming_and_pasting_keep_the_particle_clock_and_keyed_look() {
    let mut document = project();
    add(ParticlePreset::Confetti, 10, vec![])
        .apply(&mut document)
        .unwrap();
    for (name, start, end) in [
        ("x_basis_points", 0, 10_000),
        ("y_basis_points", 9_000, 1_000),
        ("size_basis_points", 10, 210),
        ("amount", 0, 2_000),
    ] {
        Operation::SetEffectKeyframes {
            clip: CLIP,
            effect: EMITTER,
            name: name.into(),
            curve: curve(start, end),
        }
        .apply(&mut document)
        .unwrap();
    }
    let original = document.tracks[0].clips[0].clone();
    let verify = |clip: &kinewright_core::Clip, start: i64, end: i64| {
        assert_eq!(clip.source_range, TimeCode(start)..TimeCode(end));
        for frame in start..end {
            assert_eq!(
                ParticleLook::at(clip, TimeCode(frame - start)),
                ParticleLook::at(&original, TimeCode(frame))
            );
        }
    };
    Operation::SplitClip {
        clip: CLIP,
        at: TimeCode(23),
    }
    .apply(&mut document)
    .unwrap();
    verify(&document.tracks[0].clips[0], 0, 13);
    verify(&document.tracks[0].clips[1], 13, 40);
    let second = document.tracks[0].clips[1].id;
    Operation::TrimClip {
        clip: second,
        new_source: TimeCode(20)..TimeCode(38),
    }
    .apply(&mut document)
    .unwrap();
    verify(&document.tracks[0].clips[1], 20, 38);
    let copied = kinewright_core::CopiedClips::copy(&document, &[second].into()).unwrap();
    assert!(copied.stands_alone());
    let mut other = project();
    let plan = copied
        .paste(
            &other,
            TimeCode(200),
            kinewright_core::ThreePointMode::Overwrite,
        )
        .unwrap();
    kinewright_core::apply_batch(&mut other, &plan.operations).unwrap();
    let pasted = other.clip(plan.clips[0]).unwrap();
    assert_eq!(pasted.timeline_start, TimeCode(200));
    verify(pasted, 20, 38);
}

#[test]
fn copying_attributes_preserves_the_destination_preset_and_intrinsic_effect_id() {
    let mut document = project();
    add(
        ParticlePreset::Snow,
        0,
        vec![effect(4, "opacity", "percent", 60)],
    )
    .apply(&mut document)
    .unwrap();
    add(ParticlePreset::Dust, 40, vec![])
        .apply(&mut document)
        .unwrap();
    Operation::AddShapeClip {
        track: TrackId(1),
        timeline_start: TimeCode(80),
        duration: TimeCode(40),
        shape: kinewright_core::ShapeKind::Ellipse,
        effects: vec![],
    }
    .apply(&mut document)
    .unwrap();
    Operation::UpsertEffectKeyframe {
        clip: CLIP,
        effect: EffectId(5),
        name: "amount".into(),
        key: key(10, 900),
    }
    .apply(&mut document)
    .unwrap();
    let copy = |from, to, names| Operation::CopyClipAttributes {
        from_clip: ClipId(from),
        to_clip: ClipId(to),
        names,
        include_keyframes: true,
    };
    copy(1, 2, None).apply(&mut document).unwrap();
    let dust = document.clip(ClipId(2)).unwrap();
    assert_eq!(dust.content, ClipContent::Particles(ParticlePreset::Dust));
    assert_eq!(particle_effect(dust).unwrap().id, EMITTER);
    assert_eq!(ParticleLook::at(dust, TimeCode(10)).amount, 900);
    assert_eq!(ParticleLook::of(&dust.effects), ParticlePreset::Snow.look());
    copy(1, 3, None).apply(&mut document).unwrap();
    let shape = document.clip(ClipId(3)).unwrap();
    assert!(particle_effect(shape).is_none());
    assert_eq!(shape.effects[1].name, "opacity");
    assert!(matches!(
        copy(1, 3, Some(vec![PARTICLE_EFFECT.into()])).apply(&mut document),
        Err(OpError::InvalidParticle { .. })
    ));
    copy(3, 1, None).apply(&mut document).unwrap();
    assert!(kinewright_core::shape_effect(document.clip(CLIP).unwrap()).is_none());
}

#[test]
fn resizing_an_hdr_particle_layer_keeps_its_effects_and_flags_matte_alignment() {
    let mut document = project();
    document.color_context = ColorContext::hdr_rec2020();
    let effects = vec![
        effect(2, "opacity", "percent", 60),
        effect(3, "transform", "scale_percent", 100),
        effect(4, "primary_correction", "exposure_milli_stops", 200),
    ];
    add(ParticlePreset::Sparks, 0, effects)
        .apply(&mut document)
        .unwrap();
    let track = TrackId(3);
    Operation::AddTrack {
        track: Track {
            id: track,
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        },
    }
    .apply(&mut document)
    .unwrap();
    Operation::AddSolidClip {
        track,
        timeline_start: TimeCode(0),
        duration: TimeCode(40),
        color: kinewright_core::SolidColor::default(),
    }
    .apply(&mut document)
    .unwrap();
    let matte = kinewright_core::TrackMatte {
        track,
        channel: kinewright_core::MatteChannel::Alpha,
        invert: false,
    };
    Operation::SetClipTrackMatte {
        clip: CLIP,
        matte: Some(matte),
    }
    .apply(&mut document)
    .unwrap();
    for blend_mode in BlendMode::ALL {
        Operation::SetClipBlendMode {
            clip: CLIP,
            blend_mode,
        }
        .apply(&mut document)
        .unwrap();
        assert_eq!(document.clip(CLIP).unwrap().blend_mode, blend_mode);
    }
    let before = document.clip(CLIP).unwrap().clone();
    let resolution = (1080, 1920);
    let change = kinewright_core::size_change(&document, resolution, true);
    assert!(change.checks.contains(&(
        document.timeline_id(),
        CLIP,
        kinewright_core::FormatCheck::TrackMatte
    )));
    Operation::SetProjectFormat {
        resolution,
        fps: document.fps,
        keep_shapes: true,
    }
    .apply(&mut document)
    .unwrap();
    assert_eq!(document.clip(CLIP).unwrap(), &before);
}

#[test]
fn editing_particles_in_an_hdr_shot_and_breaking_it_keeps_the_last_key() {
    let mut document = project();
    document.color_context = ColorContext::hdr_rec2020();
    let shot = kinewright_core::CompositeId(1);
    add(ParticlePreset::Dust, 0, vec![])
        .apply(&mut document)
        .unwrap();
    Operation::MakeComposite {
        composite: shot,
        name: "Dust".into(),
        clips: vec![CLIP],
    }
    .apply(&mut document)
    .unwrap();
    for change in [
        upsert("amount", 42),
        Operation::RemoveEffectKeyframe {
            clip: CLIP,
            effect: EMITTER,
            name: "amount".into(),
            at: TimeCode(20),
        },
        Operation::SetEffectKeyframes {
            clip: CLIP,
            effect: EMITTER,
            name: "amount".into(),
            curve: curve(0, 200),
        },
    ] {
        change.inside(shot).apply(&mut document).unwrap();
    }
    let clip = &document.composites[0].tracks[0].clips[0];
    assert_eq!(ParticleLook::at(clip, TimeCode(20)).amount, 100);
    Operation::ClearEffectKeyframes {
        clip: CLIP,
        effect: EMITTER,
        name: "amount".into(),
    }
    .inside(shot)
    .apply(&mut document)
    .unwrap();
    Operation::BreakComposite {
        clips: vec![document.tracks[0].clips[0].id],
    }
    .apply(&mut document)
    .unwrap();
    let clip = &document.tracks[0].clips[0];
    assert_eq!(clip.content, ClipContent::Particles(ParticlePreset::Dust));
    assert_eq!(ParticleLook::at(clip, TimeCode(20)).amount, 42);
    assert!(particle_effect(clip).unwrap().keyframes.is_empty());
}
