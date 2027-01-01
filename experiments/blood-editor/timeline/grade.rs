use std::{collections::BTreeMap, sync::Arc};

use kinewright_core::{
    COLOR_NODE_LIMIT_PER_LAYER, Clip, ClipContent, ClipId, ColorNodeKind, ColorStage, Document,
    Effect, EffectDescriptor, EffectId, EffectParameterDescriptor, MatteParams, Operation,
    ParamValue, color_stage_order_violation, effect_descriptor, is_matte_parameter,
    managed_color_node_count,
};

use super::{NextSelection, Timeline};

const EFFECT: &str = "primary_correction";
const CONTROLS: usize = 10;
const UNAVAILABLE: &str = "Not available for this clip";
const OUT_OF_RANGE: &str = "Value out of range";

#[derive(Clone, Copy)]
enum Target<'a> {
    Existing(&'a Effect),
    Add { index: usize, id: EffectId },
}

fn controls() -> Option<&'static [EffectParameterDescriptor]> {
    let parameters = effect_descriptor(EFFECT)?.parameters;
    let end = parameters
        .iter()
        .position(|p| is_matte_parameter(p.name))
        .unwrap_or(parameters.len());
    let controls = &parameters[..end];
    (controls.len() == CONTROLS && parameters[end..].iter().all(|p| is_matte_parameter(p.name)))
        .then_some(controls)
}

fn insert_index(effects: &[Effect]) -> usize {
    effects
        .iter()
        .position(|effect| {
            ColorNodeKind::from_effect_name(&effect.name)
                .is_some_and(|kind| kind.stage().rank() > ColorStage::Correction.rank())
        })
        .unwrap_or(effects.len())
}

fn is_simple_primary(
    doc: &Document,
    clip: ClipId,
    effect: &Effect,
    descriptor: EffectDescriptor,
) -> bool {
    if !effect.enabled || effect.enabled_curve.is_some() || !effect.keyframes.is_empty() {
        return false;
    }
    if MatteParams::from_effect(effect).has_matte() {
        return false;
    }
    let tracked = doc.motion_tracks.values().any(|track| {
        track.timeline == doc.timeline_id()
            && track
                .followers
                .iter()
                .any(|f| f.clip == clip && f.effect == effect.id)
    });
    if tracked {
        return false;
    }
    effect.parameters.iter().all(|(name, value)| {
        let Some(param) = descriptor.parameter(name) else {
            return false;
        };
        match *value {
            ParamValue::Integer(actual) => {
                (param.min..=param.max).contains(&actual)
                    && (!is_matte_parameter(name) || actual == param.neutral)
            }
            ParamValue::Boolean(_) | ParamValue::Text(_) => false,
        }
    })
}

fn resolve<'a>(doc: &'a Document, clip_id: ClipId) -> Result<(&'a Clip, Target<'a>), String> {
    let clip = super::video_clip(doc, clip_id).ok_or(UNAVAILABLE)?;
    let shown = matches!(
        clip.content,
        ClipContent::Media | ClipContent::Freeze(_) | ClipContent::Solid(_)
    );
    if !shown {
        return Err(UNAVAILABLE.into());
    }
    let descriptor = effect_descriptor(EFFECT).ok_or(UNAVAILABLE)?;
    if color_stage_order_violation(&clip.effects).is_some() {
        return Err(UNAVAILABLE.into());
    }
    let mut primaries = clip.effects.iter().filter(|e| e.name == EFFECT);
    let existing = primaries.next();
    if primaries.next().is_some() {
        return Err(UNAVAILABLE.into());
    }
    let color_nodes = managed_color_node_count(&clip.effects);
    let target = match existing {
        Some(effect) => {
            if color_nodes > COLOR_NODE_LIMIT_PER_LAYER
                || !is_simple_primary(doc, clip.id, effect, descriptor)
            {
                return Err(UNAVAILABLE.into());
            }
            Target::Existing(effect)
        }
        None => {
            if color_nodes >= COLOR_NODE_LIMIT_PER_LAYER {
                return Err(UNAVAILABLE.into());
            }
            let id = crate::inspector::next_effect_id(doc)?;
            Target::Add {
                index: insert_index(&clip.effects),
                id,
            }
        }
    };
    Ok((clip, target))
}

fn current(target: Target<'_>, param: &EffectParameterDescriptor) -> i64 {
    match target {
        Target::Existing(effect) => effect
            .static_integer_parameter(param.name)
            .unwrap_or(param.neutral),
        Target::Add { .. } => param.neutral,
    }
}

fn plan_set(
    doc: &Document,
    clip_id: ClipId,
    index: u64,
    value: i64,
) -> Result<Vec<Operation>, String> {
    let controls = controls().ok_or(UNAVAILABLE)?;
    let param = usize::try_from(index)
        .ok()
        .and_then(|i| controls.get(i))
        .ok_or(UNAVAILABLE)?;
    let (clip, target) = resolve(doc, clip_id)?;
    if !(param.min..=param.max).contains(&value) {
        return Err(OUT_OF_RANGE.into());
    }
    if current(target, param) == value {
        return Ok(Vec::new());
    }
    let operation = match target {
        Target::Existing(effect) => Operation::SetEffectParam {
            clip: clip.id,
            effect: effect.id,
            name: param.name.to_owned(),
            value: ParamValue::Integer(value),
        },
        Target::Add { index, id } => {
            let parameters = controls
                .iter()
                .map(|p| {
                    let stored = if p.name == param.name {
                        value
                    } else {
                        p.neutral
                    };
                    (p.name.to_owned(), ParamValue::Integer(stored))
                })
                .collect();
            Operation::InsertEffect {
                clip: clip.id,
                index,
                effect: Effect {
                    id,
                    name: EFFECT.into(),
                    parameters,
                    keyframes: BTreeMap::new(),
                    enabled: true,
                    enabled_curve: None,
                },
            }
        }
    };
    Ok(vec![operation])
}

fn plan_reset(doc: &Document, clip_id: ClipId) -> Result<Vec<Operation>, String> {
    let controls = controls().ok_or(UNAVAILABLE)?;
    let (clip, target) = resolve(doc, clip_id)?;
    let Target::Existing(effect) = target else {
        return Ok(Vec::new());
    };
    Ok(controls
        .iter()
        .filter(|param| current(target, param) != param.neutral)
        .map(|param| Operation::SetEffectParam {
            clip: clip.id,
            effect: effect.id,
            name: param.name.to_owned(),
            value: ParamValue::Integer(param.neutral),
        })
        .collect())
}

impl Timeline {
    pub fn grade_values(&self) -> Option<[i64; CONTROLS]> {
        let parameters = controls()?;
        let (_, target) = resolve(self.editable().ok()?, self.selected?).ok()?;
        Some(std::array::from_fn(|i| current(target, &parameters[i])))
    }

    pub fn preview_grade(&self, index: u64, value: i64) -> Result<Arc<Document>, String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let operations = plan_set(self.editable()?, clip, index, value)?;
        self.preview_ops(operations)
    }

    pub fn set_grade(&mut self, index: u64, value: i64) -> Result<(), String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let operations = plan_set(self.editable()?, clip, index, value)?;
        if !operations.is_empty() {
            self.apply(operations, NextSelection::Keep)?;
        }
        Ok(())
    }

    pub fn reset_grade(&mut self) -> Result<(), String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let operations = plan_reset(self.editable()?, clip)?;
        if !operations.is_empty() {
            self.apply(operations, NextSelection::Keep)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::tests::linked;
    use kinewright_core::{
        AssetId, AutomationCurve, Command, CompositeId, CompositeShot, FreezeFrame, Keyframe,
        KeyframeInterpolation, LutAsset, LutAssetId, LutAssetKind, LutAssetSource, MediaAsset,
        MediaKind, MotionFollower, MotionSample, MotionTarget, MotionTrack, ParticlePreset,
        ShapeKind, SolidColor, TimeCode, Title, TrackMotion, WorkingSpace,
    };
    use kinewright_project::{bundle::BundleWriteAdmission, load_document};

    const EXPECTED_CONTROLS: [(&str, i64, i64, i64); 10] = [
        ("exposure_milli_stops", -5_000, 5_000, 0),
        ("temperature_percent", -100, 100, 0),
        ("tint_percent", -100, 100, 0),
        ("contrast_percent", -100, 100, 0),
        ("contrast_pivot_basis_points", 0, 10_000, 5_000),
        ("blacks_percent", -100, 100, 0),
        ("shadows_percent", -100, 100, 0),
        ("highlights_percent", -100, 100, 0),
        ("whites_percent", -100, 100, 0),
        ("saturation_percent", -100, 100, 0),
    ];

    fn effect(id: u64, name: &str, values: &[(&str, i64)]) -> Effect {
        Effect {
            id: EffectId(id),
            name: name.into(),
            parameters: values
                .iter()
                .map(|(name, value)| ((*name).into(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        }
    }

    fn timeline_for(doc: Document) -> Timeline {
        doc.validate().unwrap();
        Timeline::new(BundleWriteAdmission::new_document(), Arc::new(doc))
    }

    fn with_effects(effects: Vec<Effect>) -> Timeline {
        let mut doc = linked();
        doc.tracks[0].clips[0].effects = effects;
        let mut timeline = timeline_for(doc);
        timeline.select(1);
        timeline
    }

    fn curve(value: i64) -> AutomationCurve {
        AutomationCurve {
            keyframes: vec![Keyframe {
                at: TimeCode(0),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            }],
            motion: None,
        }
    }

    fn dummy_lut_asset(id: u64) -> LutAsset {
        LutAsset {
            id: LutAssetId(id),
            title: "Look".into(),
            sha256: "0".repeat(64),
            size: 17,
            kind: LutAssetKind::Cube3d,
            byte_len: 1024,
            domain_min_millionths: [0, 0, 0],
            domain_max_millionths: [1_000_000, 1_000_000, 1_000_000],
            source: LutAssetSource::Builtin {
                name: "look".into(),
            },
            authored_space: WorkingSpace::Sdr709,
        }
    }

    #[test]
    fn all_ten_controls_follow_descriptor_order_bounds_and_edit_real_documents() {
        let mut doc = linked();
        doc.tracks[0].clips[0].link = None;
        doc.tracks[0].clips[0].picture_only = false;
        doc.tracks[1].clips[0].link = None;
        let mut second = doc.tracks[0].clips[0].clone();
        second.id = ClipId(9);
        second.timeline_start = TimeCode(70);
        second.effects = vec![effect(40, "opacity", &[("percent", 50)])];
        doc.tracks[0].clips.push(second);
        doc.duration = TimeCode(130);
        doc.validate().unwrap();

        for (index, &(name, min, max, neutral)) in EXPECTED_CONTROLS.iter().enumerate() {
            let index = index as u64;
            let mut timeline = timeline_for(doc.clone());
            timeline.select(1);
            assert_eq!(
                timeline.grade_values().unwrap()[index as usize],
                neutral,
                "{name}"
            );
            timeline.set_grade(index, neutral).unwrap();
            assert!(!timeline.dirty() && !timeline.can_undo());
            assert!(
                timeline
                    .document()
                    .clip(ClipId(1))
                    .unwrap()
                    .effects
                    .is_empty()
            );

            for bad in [i64::MIN, min - 1, max + 1, i64::MAX] {
                assert!(timeline.preview_grade(index, bad).is_err(), "{name} {bad}");
                assert!(timeline.set_grade(index, bad).is_err(), "{name} {bad}");
            }
            assert!(!timeline.dirty());

            for (step, target) in [min, max].into_iter().enumerate() {
                if target == neutral {
                    continue;
                }
                let before = timeline.document().clone();
                let preview = timeline.preview_grade(index, target).unwrap();
                preview.validate().unwrap();
                assert_eq!(timeline.document(), &before);
                if step == 0 {
                    assert!(!timeline.dirty() && !timeline.can_undo());
                }
                timeline.set_grade(index, target).unwrap();
                assert_eq!(*timeline.document(), preview);
                assert_eq!(
                    timeline.grade_values().unwrap()[index as usize],
                    target,
                    "{name}"
                );
                let [added] = timeline
                    .document()
                    .clip(ClipId(1))
                    .unwrap()
                    .effects
                    .as_slice()
                else {
                    panic!("expected single primary_correction");
                };
                assert_eq!(
                    (added.id, added.name.as_str()),
                    (EffectId(41), "primary_correction")
                );
                assert!(added.parameters.keys().all(|k| !is_matte_parameter(k)));
                assert_eq!(added.static_integer_parameter(name), Some(target));
                assert_eq!(timeline.document().clip(ClipId(9)), doc.clip(ClipId(9)));
                assert_eq!(timeline.document().tracks[1], doc.tracks[1]);
            }
        }

        let mut timeline = timeline_for(doc);
        timeline.select(1);
        for bad in [10, 11, u64::MAX] {
            assert!(timeline.preview_grade(bad, 0).is_err());
            assert!(timeline.set_grade(bad, 0).is_err());
        }
    }

    #[test]
    fn freeze_and_solid_picture_clips_support_primary_grading() {
        let mut freeze_doc = linked();
        freeze_doc.media_pool.push(MediaAsset {
            id: AssetId(2),
            kind: MediaKind::Image,
            duration: TimeCode(1),
            resolution: Some((1920, 1080)),
            ..freeze_doc.media_pool[0].clone()
        });
        freeze_doc.tracks[0].clips[0].asset = AssetId(2);
        freeze_doc.tracks[0].clips[0].link = None;
        freeze_doc.tracks[0].clips[0].picture_only = false;
        freeze_doc.tracks[0].clips[0].content = ClipContent::Freeze(FreezeFrame {
            source_frame: TimeCode(0),
        });
        freeze_doc.tracks[0].clips[0].source_range = TimeCode(0)..TimeCode(60);
        freeze_doc.tracks[1].clips[0].link = None;

        let mut freeze = timeline_for(freeze_doc);
        freeze.select(1);
        assert_eq!(freeze.grade_values().unwrap()[0], 0);
        freeze.set_grade(0, 450).unwrap();
        assert_eq!(freeze.grade_values().unwrap()[0], 450);
        freeze.document().validate().unwrap();

        let mut solid_doc = linked();
        solid_doc.tracks[1].clips[0].link = None;
        solid_doc.tracks[0].clips[0] = Clip::showing(
            ClipId(1),
            ClipContent::Solid(SolidColor {
                r: 120,
                g: 80,
                b: 40,
            }),
            TimeCode(0)..TimeCode(60),
            TimeCode(10),
        );
        let mut solid = timeline_for(solid_doc);
        solid.select(1);
        assert_eq!(solid.grade_values().unwrap()[4], 5_000);
        solid.set_grade(4, 3_500).unwrap();
        assert_eq!(solid.grade_values().unwrap()[4], 3_500);
        solid.document().validate().unwrap();
    }

    #[test]
    fn preview_commit_reset_noop_and_undo_redo_preserve_selection_and_disk_roundtrip() {
        let doc = linked();
        let (_dir, mut timeline) = super::super::tests::open(&doc);
        timeline.select(1);

        timeline.reset_grade().unwrap();
        assert!(!timeline.dirty() && !timeline.can_undo());

        let preview = timeline.preview_grade(0, 750).unwrap();
        assert_ne!(preview.as_ref(), &doc);
        assert!(!timeline.dirty() && !timeline.can_undo());

        timeline.set_grade(0, 750).unwrap();
        assert_eq!(timeline.document(), &preview);
        assert_eq!(timeline.selected(), 1);
        assert!(timeline.is_selected(1) && timeline.is_selected(2));

        timeline.set_grade(4, 6_250).unwrap();
        timeline.set_grade(9, -35).unwrap();
        let graded = timeline.document().clone();
        assert_eq!(timeline.grade_values().unwrap()[0], 750);
        assert_eq!(timeline.grade_values().unwrap()[4], 6_250);
        assert_eq!(timeline.grade_values().unwrap()[9], -35);

        timeline.execute(Command::Undo).unwrap();
        assert!(timeline.can_redo());
        timeline.set_grade(4, 6_250).unwrap();
        assert!(timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &graded);

        timeline.reset_grade().unwrap();
        let reset = timeline.document().clone();
        for (index, &(_, _, _, neutral)) in EXPECTED_CONTROLS.iter().enumerate() {
            assert_eq!(timeline.grade_values().unwrap()[index], neutral);
        }
        assert_eq!(timeline.selected(), 1);

        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &graded);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &reset);

        timeline.execute(Command::Undo).unwrap();
        assert!(timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        timeline.reset_grade().unwrap();
        assert_eq!(timeline.document(), &reset);

        timeline.save().unwrap();
        let saved = load_document(timeline.path().unwrap()).unwrap().0;
        assert_eq!(saved, *reset);
        assert_eq!(saved.tracks[1], doc.tracks[1]);

        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &graded);
        timeline.execute(Command::Undo).unwrap();
        timeline.execute(Command::Undo).unwrap();
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.can_undo());
    }

    #[test]
    fn neighboring_effects_neutral_matte_defaults_and_color_limits_are_preserved() {
        let transform = effect(3, "transform", &[("x_basis_points", 250)]);
        let wheels = effect(4, "color_wheels", &[("gain_master_thousandths", 1_100)]);
        let brightness = effect(5, "brightness", &[("percent", 12)]);
        let opacity = effect(6, "opacity", &[("percent", 80)]);
        let mut timeline = with_effects(vec![
            transform.clone(),
            wheels.clone(),
            brightness.clone(),
            opacity.clone(),
        ]);

        timeline.set_grade(1, 25).unwrap();
        let effects = &timeline.document().clip(ClipId(1)).unwrap().effects;
        assert_eq!(effects.len(), 5);
        assert_eq!(effects[0], transform);
        assert_eq!(effects[1], wheels);
        assert_eq!(effects[2], brightness);
        assert_eq!(effects[3], opacity);
        assert_eq!(effects[4].name, "primary_correction");
        assert_eq!(effects[4].id, EffectId(7));
        assert!(color_stage_order_violation(effects).is_none());

        timeline.reset_grade().unwrap();
        let effects = &timeline.document().clip(ClipId(1)).unwrap().effects;
        assert_eq!(effects[0], transform);
        assert_eq!(effects[1], wheels);
        assert_eq!(effects[2], brightness);
        assert_eq!(effects[3], opacity);
        assert_eq!(effects[4].id, EffectId(7));
        assert_eq!(timeline.grade_values().unwrap()[1], 0);

        let primary_first = effect(2, "primary_correction", &[("exposure_milli_stops", 300)]);
        let mut ordered = with_effects(vec![transform.clone(), primary_first, wheels.clone()]);
        assert_eq!(ordered.grade_values().unwrap()[0], 300);
        assert_eq!(ordered.grade_values().unwrap()[4], 5_000);
        ordered.set_grade(4, 5_000).unwrap();
        assert!(!ordered.dirty());
        ordered.set_grade(2, -15).unwrap();
        ordered.reset_grade().unwrap();
        let effects = &ordered.document().clip(ClipId(1)).unwrap().effects;
        assert_eq!(effects[0], transform);
        assert_eq!(
            (effects[1].id, effects[1].name.as_str()),
            (EffectId(2), "primary_correction")
        );
        assert_eq!(effects[2], wheels);
        assert_eq!(ordered.grade_values().unwrap()[0], 0);
        assert_eq!(ordered.grade_values().unwrap()[2], 0);

        let descriptor = effect_descriptor("primary_correction").unwrap();
        let full_neutral = Effect {
            id: EffectId(7),
            name: "primary_correction".into(),
            parameters: descriptor
                .parameters
                .iter()
                .map(|p| (p.name.to_owned(), ParamValue::Integer(p.neutral)))
                .collect(),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        };
        let mut with_neutral_matte = with_effects(vec![full_neutral]);
        assert_eq!(with_neutral_matte.grade_values().unwrap()[0], 0);
        with_neutral_matte.reset_grade().unwrap();
        assert!(!with_neutral_matte.dirty());
        with_neutral_matte.set_grade(0, 125).unwrap();
        assert_eq!(with_neutral_matte.grade_values().unwrap()[0], 125);

        let sixteen: Vec<_> = (1..=16).map(|id| effect(id, "color_wheels", &[])).collect();
        let mut full = with_effects(sixteen);
        assert_eq!(full.grade_values(), None);
        assert!(full.preview_grade(0, 100).is_err());
        assert!(full.set_grade(0, 100).is_err());
        assert!(full.reset_grade().is_err());

        let mut fifteen_plus_primary: Vec<_> =
            (1..=15).map(|id| effect(id, "color_wheels", &[])).collect();
        fifteen_plus_primary.push(effect(
            16,
            "primary_correction",
            &[("exposure_milli_stops", 200)],
        ));
        let mut existing_at_limit = with_effects(fifteen_plus_primary);
        assert_eq!(existing_at_limit.grade_values().unwrap()[0], 200);
        existing_at_limit.set_grade(0, 350).unwrap();
        assert_eq!(existing_at_limit.grade_values().unwrap()[0], 350);
        existing_at_limit.reset_grade().unwrap();
        assert_eq!(existing_at_limit.grade_values().unwrap()[0], 0);
    }

    #[test]
    fn stage_order_inserts_before_creative_look_and_refuses_corrupt_order() {
        let mut doc = linked();
        doc.lut_assets.push(dummy_lut_asset(1));
        doc.tracks[0].clips[0].effects = vec![
            effect(1, "transform", &[]),
            effect(2, "creative_look", &[("lut_asset_id", 1)]),
            effect(3, "opacity", &[]),
        ];
        doc.validate().unwrap();

        let mut timeline = timeline_for(doc.clone());
        timeline.select(1);
        assert_eq!(timeline.grade_values(), None);
        assert!(timeline.set_grade(0, 200).is_err());

        let ops = plan_set(&doc, ClipId(1), 0, 200).unwrap();
        assert_eq!(ops.len(), 1);
        let mut applied = doc.clone();
        kinewright_core::apply_batch(&mut applied, &ops).unwrap();
        applied.validate().unwrap();
        let names: Vec<_> = applied
            .clip(ClipId(1))
            .unwrap()
            .effects
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "transform",
                "primary_correction",
                "creative_look",
                "opacity"
            ]
        );

        let mut corrupt = doc;
        corrupt.tracks[0].clips[0].effects = vec![
            effect(2, "creative_look", &[("lut_asset_id", 1)]),
            effect(3, "color_wheels", &[]),
        ];
        assert!(plan_set(&corrupt, ClipId(1), 0, 200).is_err());
        assert!(plan_reset(&corrupt, ClipId(1)).is_err());
    }

    #[test]
    fn complicated_primaries_and_non_picture_clips_are_refused_without_mutation() {
        let assert_refused = |mut timeline: Timeline| {
            let before = timeline.document().clone();
            assert!(timeline.grade_values().is_none());
            for index in 0..10 {
                assert!(timeline.preview_grade(index, 0).is_err(), "index {index}");
                assert!(timeline.set_grade(index, 0).is_err(), "index {index}");
            }
            assert!(timeline.reset_grade().is_err());
            assert_eq!(timeline.document(), &before);
            assert!(!timeline.dirty() && !timeline.can_undo());
        };

        let unselected = timeline_for(linked());
        assert_refused(unselected);

        let mut audio = timeline_for(linked());
        audio.select(2);
        assert_refused(audio);

        let particles_effect = Effect {
            id: EffectId(1),
            name: "particles".into(),
            parameters: effect_descriptor("particles")
                .unwrap()
                .parameters
                .iter()
                .map(|p| (p.name.to_owned(), ParamValue::Integer(p.neutral)))
                .collect(),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        };
        for (content, effects) in [
            (ClipContent::Title(Title::default()), vec![]),
            (ClipContent::Adjustment, vec![]),
            (
                ClipContent::Shape(ShapeKind::Ellipse),
                vec![effect(1, "shape", &[])],
            ),
            (
                ClipContent::Particles(ParticlePreset::Sparks),
                vec![particles_effect],
            ),
        ] {
            let mut doc = linked();
            doc.tracks[1].clips[0].link = None;
            let mut clip =
                Clip::showing(ClipId(1), content, TimeCode(0)..TimeCode(60), TimeCode(10));
            clip.effects = effects;
            doc.tracks[0].clips[0] = clip;
            let mut timeline = timeline_for(doc);
            timeline.select(1);
            assert_refused(timeline);
        }

        let mut composite_doc = linked();
        let composite_id = CompositeId(1);
        let fps = composite_doc.fps;
        let resolution = composite_doc.resolution;
        composite_doc.composites.push(CompositeShot {
            id: composite_id,
            name: "Comp".into(),
            duration: TimeCode::ZERO,
            tracks: Vec::new(),
            markers: Vec::new(),
            audio_mix: Default::default(),
            fps,
            resolution,
            template_fields: Default::default(),
        });
        composite_doc.tracks[1].clips[0].link = None;
        composite_doc.tracks[0].clips[0] = Clip::showing(
            ClipId(1),
            ClipContent::Composite(composite_id),
            TimeCode(0)..TimeCode(60),
            TimeCode(10),
        );
        let mut composite = timeline_for(composite_doc);
        composite.select(1);
        assert_refused(composite);

        assert_refused(with_effects(vec![
            effect(1, "primary_correction", &[("exposure_milli_stops", 100)]),
            effect(2, "primary_correction", &[("saturation_percent", 20)]),
        ]));

        let mut disabled = effect(1, "primary_correction", &[("exposure_milli_stops", 100)]);
        disabled.enabled = false;
        assert_refused(with_effects(vec![disabled]));

        let mut animated_enable = effect(1, "primary_correction", &[]);
        animated_enable.enabled_curve = Some(curve(1));
        assert_refused(with_effects(vec![animated_enable]));

        let mut keyframed_primary = effect(1, "primary_correction", &[]);
        keyframed_primary
            .keyframes
            .insert("exposure_milli_stops".into(), curve(250));
        assert_refused(with_effects(vec![keyframed_primary]));

        let mut keyframed_matte = effect(1, "primary_correction", &[]);
        keyframed_matte
            .keyframes
            .insert("matte_mix_basis_points".into(), curve(5_000));
        assert_refused(with_effects(vec![keyframed_matte]));

        for masked_params in [
            &[("matte_enabled", 1), ("matte_window_count", 1)][..],
            &[("matte_enabled", 1), ("matte_qualifier_enabled", 1)][..],
            &[("matte_enabled", 1), ("matte_mix_basis_points", 0)][..],
            &[("matte_enabled", 1)][..],
            &[("matte_enabled", 0), ("matte_window_count", 1)][..],
            &[
                ("matte_enabled", 0),
                ("matte_window0_center_x_basis_points", 2_500),
            ][..],
        ] {
            assert_refused(with_effects(vec![effect(
                1,
                "primary_correction",
                masked_params,
            )]));
        }

        let mut tracked_doc = linked();
        tracked_doc.tracks[0].clips[0].effects = vec![effect(
            7,
            "primary_correction",
            &[("exposure_milli_stops", 100), ("matte_window_count", 1)],
        )];
        let sample = |frame| MotionSample {
            frame: TimeCode(frame),
            center: [5_000, 5_000],
            scale_basis_points: 10_000,
            rotation_centidegrees: 0,
            confidence: 10_000,
            held: false,
            pose_carried: false,
            recovered: false,
        };
        tracked_doc.motion_tracks.insert(
            "Window".into(),
            MotionTrack {
                timeline: tracked_doc.timeline_id(),
                source_clip: None,
                source_signature: "0".repeat(64),
                center: [5_000, 5_000],
                box_size: [1_000, 1_000],
                step_frames: 1,
                corrections: vec![],
                motion: TrackMotion::Position,
                samples: vec![sample(10), sample(11)],
                followers: vec![MotionFollower {
                    clip: ClipId(1),
                    effect: EffectId(7),
                    target: MotionTarget::MatteWindow { window: 0 },
                    signature: "0".repeat(64),
                }],
            },
        );
        let mut tracked = timeline_for(tracked_doc);
        tracked.select(1);
        assert_refused(tracked);

        let mut max_id_doc = linked();
        max_id_doc.tracks[0].clips[0].link = None;
        max_id_doc.tracks[0].clips[0].picture_only = false;
        max_id_doc.tracks[1].clips[0].link = None;
        let mut second = max_id_doc.tracks[0].clips[0].clone();
        second.id = ClipId(9);
        second.timeline_start = TimeCode(70);
        second.effects = vec![effect(u64::MAX, "opacity", &[("percent", 50)])];
        max_id_doc.tracks[0].clips.push(second);
        max_id_doc.duration = TimeCode(130);
        let mut max_id = timeline_for(max_id_doc);
        max_id.select(1);
        assert_refused(max_id);
    }

    #[test]
    fn locks_block_preview_commit_and_reset_while_unrelated_track_locks_allow_grading() {
        let mut timeline = timeline_for(linked());
        timeline.select(1);
        timeline.set_grade(0, 400).unwrap();
        let graded = timeline.document().clone();
        timeline.execute(Command::Undo).unwrap();
        let initial = timeline.document().clone();
        assert!(timeline.can_redo());

        timeline.toggle_lock(0).unwrap();
        assert_eq!(timeline.grade_values().unwrap()[0], 0);
        assert!(
            timeline
                .preview_grade(0, 400)
                .unwrap_err()
                .contains("locked")
        );
        assert!(timeline.set_grade(0, 400).unwrap_err().contains("locked"));
        assert_eq!(timeline.document(), &initial);
        assert!(!timeline.dirty() && timeline.can_redo());
        assert_eq!(timeline.selected(), 1);

        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &graded);
        assert_eq!(timeline.grade_values().unwrap()[0], 400);
        assert!(timeline.preview_grade(0, 0).unwrap_err().contains("locked"));
        assert!(timeline.set_grade(0, 0).unwrap_err().contains("locked"));
        assert!(timeline.reset_grade().unwrap_err().contains("locked"));
        assert_eq!(timeline.document(), &graded);

        timeline.toggle_lock(0).unwrap();
        timeline.toggle_lock(1).unwrap();
        let preview = timeline.preview_grade(9, 25).unwrap();
        assert_ne!(preview, graded);
        timeline.set_grade(9, 25).unwrap();
        assert_eq!(timeline.grade_values().unwrap()[9], 25);
        timeline.reset_grade().unwrap();
        assert_eq!(timeline.grade_values().unwrap()[0], 0);
        assert_eq!(timeline.grade_values().unwrap()[9], 0);
        assert_eq!(timeline.document().tracks[1], initial.tracks[1]);
    }
}
