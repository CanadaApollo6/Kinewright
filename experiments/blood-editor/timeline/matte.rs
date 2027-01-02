mod mask;

use std::{collections::BTreeMap, sync::Arc};

use kinewright_core::{
    Clip, ClipContent, ClipId, Document, Effect, EffectDescriptor, EffectId,
    EffectParameterDescriptor, Operation, ParamValue, effect_descriptor,
};

use super::{NextSelection, Timeline};

const CONTROLS: usize = 7;
const NO_MASK: [i64; CONTROLS] = [0, 50, 50, 60, 60, 0, 0];
const NO_KEY: [i64; CONTROLS] = [0, 0, 255, 0, 15, 10, 50];
const UNAVAILABLE: &str = "Not available for this clip";
const OUT_OF_RANGE: &str = "Value out of range";

#[derive(Clone, Copy)]
enum Target<'a> {
    Existing(&'a Effect),
    Add(EffectId),
}

#[derive(Clone, Copy)]
struct Matte {
    descriptor: EffectDescriptor,
    controls: &'static [EffectParameterDescriptor],
    first: usize,
    absent: [i64; CONTROLS],
}

impl Matte {
    fn new(key: bool) -> Option<Self> {
        let (name, first, absent) = if key {
            ("chroma_key", 1, NO_KEY)
        } else {
            ("mask", 0, NO_MASK)
        };
        let descriptor = effect_descriptor(name)?;
        Some(Self {
            descriptor,
            controls: descriptor.parameters.get(..CONTROLS - first)?,
            first,
            absent,
        })
    }

    fn is_simple(&self, effect: &Effect) -> bool {
        effect.enabled
            && effect.enabled_curve.is_none()
            && effect.keyframes.is_empty()
            && effect.parameters.iter().all(|(name, value)| {
                let (Some(param), ParamValue::Integer(actual)) =
                    (self.descriptor.parameter(name), value)
                else {
                    return false;
                };
                if self.controls.iter().any(|control| control.name == name) {
                    (param.min..=param.max).contains(actual)
                } else {
                    *actual == param.neutral
                }
            })
    }

    fn resolve<'a>(
        &self,
        doc: &'a Document,
        clip_id: ClipId,
    ) -> Result<(&'a Clip, Target<'a>), String> {
        self.resolve_if(doc, clip_id, |effect| self.is_simple(effect))
    }

    fn resolve_if<'a>(
        &self,
        doc: &'a Document,
        clip_id: ClipId,
        supported: impl Fn(&Effect) -> bool,
    ) -> Result<(&'a Clip, Target<'a>), String> {
        let clip = super::video_clip(doc, clip_id).ok_or(UNAVAILABLE)?;
        if !matches!(
            clip.content,
            ClipContent::Media
                | ClipContent::Freeze(_)
                | ClipContent::Solid(_)
                | ClipContent::Composite(_)
        ) {
            return Err(UNAVAILABLE.into());
        }
        let mut found = clip
            .effects
            .iter()
            .filter(|effect| effect.name == self.descriptor.name);
        let target = match (found.next(), found.next()) {
            (None, _) => Target::Add(crate::inspector::next_effect_id(doc)?),
            (Some(effect), None)
                if supported(effect) && !doc.has_linked_windows(clip.id, effect.id) =>
            {
                Target::Existing(effect)
            }
            _ => return Err(UNAVAILABLE.into()),
        };
        Ok((clip, target))
    }

    fn current(&self, target: Target<'_>) -> [i64; CONTROLS] {
        let Target::Existing(effect) = target else {
            return self.absent;
        };
        let mut values = [1; CONTROLS];
        for (value, param) in values[self.first..].iter_mut().zip(self.controls) {
            *value = effect
                .static_integer_parameter(param.name)
                .unwrap_or(param.neutral);
        }
        values
    }

    fn plan(
        &self,
        doc: &Document,
        clip_id: ClipId,
        values: [i64; CONTROLS],
    ) -> Result<Vec<Operation>, String> {
        let (clip, target) = self.resolve(doc, clip_id)?;
        let clip = clip.id;
        if values[0] == 0 {
            return Ok(match target {
                Target::Existing(effect) => vec![Operation::RemoveEffect {
                    clip,
                    effect: effect.id,
                }],
                Target::Add(_) => Vec::new(),
            });
        }
        let writes = || self.controls.iter().zip(&values[self.first..]);
        if (self.first == 1 && values[0] != 1)
            || writes().any(|(param, value)| !(param.min..=param.max).contains(value))
        {
            return Err(OUT_OF_RANGE.into());
        }
        Ok(match target {
            Target::Existing(effect) => writes()
                .zip(&self.current(target)[self.first..])
                .filter(|((_, value), current)| value != current)
                .map(|((param, value), _)| Operation::SetEffectParam {
                    clip,
                    effect: effect.id,
                    name: param.name.to_owned(),
                    value: ParamValue::Integer(*value),
                })
                .collect(),
            Target::Add(id) => vec![Operation::AddEffect {
                clip,
                effect: Effect {
                    id,
                    name: self.descriptor.name.into(),
                    parameters: writes()
                        .map(|(param, value)| (param.name.to_owned(), ParamValue::Integer(*value)))
                        .collect(),
                    keyframes: BTreeMap::new(),
                    enabled: true,
                    enabled_curve: None,
                },
            }],
        })
    }
}

impl Timeline {
    pub fn matte_values(&self, key: bool) -> Option<[i64; CONTROLS]> {
        let matte = Matte::new(key)?;
        let (_, target) = matte.resolve(self.editable().ok()?, self.selected?).ok()?;
        Some(matte.current(target))
    }

    fn matte_operations(
        &self,
        key: bool,
        values: [i64; CONTROLS],
    ) -> Result<Vec<Operation>, String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let matte = Matte::new(key).ok_or(UNAVAILABLE)?;
        matte.plan(self.editable()?, clip, values)
    }

    pub fn preview_matte(
        &self,
        key: bool,
        values: [i64; CONTROLS],
    ) -> Result<Arc<Document>, String> {
        self.preview_ops(self.matte_operations(key, values)?)
    }

    pub fn set_matte(&mut self, key: bool, values: [i64; CONTROLS]) -> Result<(), String> {
        let operations = self.matte_operations(key, values)?;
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
        AssetId, AutomationCurve, Command, FreezeFrame, Keyframe, KeyframeInterpolation, LutAsset,
        LutAssetId, LutAssetKind, LutAssetSource, MediaAsset, MediaKind, MotionFollower,
        MotionSample, MotionTarget, MotionTrack, ShapeKind, SolidColor, TimeCode, Title,
        TrackMotion, WorkingSpace,
    };
    use kinewright_project::{bundle::BundleWriteAdmission, load_document};

    const NO_MASK: [i64; 7] = [0, 50, 50, 60, 60, 0, 0];
    const NO_KEY: [i64; 7] = [0, 0, 255, 0, 15, 10, 50];
    pub(super) const MASK: [i64; 7] = [2, 30, 70, 120, 45, 25, 1];
    pub(super) const KEY: [i64; 7] = [1, 12, 200, 34, 20, 5, 80];
    const MASK_PARAMETERS: [&str; 7] = [
        "shape_token",
        "center_x_percent",
        "center_y_percent",
        "width_percent",
        "height_percent",
        "feather_percent",
        "invert",
    ];
    const KEY_PARAMETERS: [&str; 6] = [
        "key_red",
        "key_green",
        "key_blue",
        "threshold_percent",
        "softness_percent",
        "spill_percent",
    ];

    pub(super) fn effect(id: u64, name: &str, values: &[(&str, i64)]) -> Effect {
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

    pub(super) fn mask(id: u64, values: [i64; 7]) -> Effect {
        let pairs: Vec<_> = MASK_PARAMETERS.into_iter().zip(values).collect();
        effect(id, "mask", &pairs)
    }

    pub(super) fn chroma(id: u64, values: [i64; 7]) -> Effect {
        let pairs: Vec<_> = KEY_PARAMETERS
            .into_iter()
            .zip(values.into_iter().skip(1))
            .collect();
        effect(id, "chroma_key", &pairs)
    }

    pub(super) fn timeline_for(doc: Document) -> Timeline {
        doc.validate().unwrap();
        let mut timeline = Timeline::new(BundleWriteAdmission::new_document(), Arc::new(doc));
        timeline.select(1);
        timeline
    }

    pub(super) fn with_effects(effects: Vec<Effect>) -> Timeline {
        let mut doc = linked();
        doc.tracks[0].clips[0].effects = effects;
        timeline_for(doc)
    }

    pub(super) fn showing(content: ClipContent, effects: Vec<Effect>) -> Timeline {
        let mut doc = linked();
        doc.tracks[1].clips[0].link = None;
        let mut clip = Clip::showing(ClipId(1), content, TimeCode(0)..TimeCode(60), TimeCode(10));
        clip.effects = effects;
        doc.tracks[0].clips[0] = clip;
        timeline_for(doc)
    }

    pub(super) fn effects(timeline: &Timeline) -> &[Effect] {
        &timeline.document().tracks[0].clips[0].effects
    }

    pub(super) fn curve(value: i64) -> AutomationCurve {
        AutomationCurve {
            keyframes: vec![Keyframe {
                at: TimeCode(0),
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
            motion: None,
        }
    }

    fn assert_refused(timeline: &mut Timeline, key: bool) {
        let before = timeline.document().clone();
        let (dirty, undo) = (timeline.dirty(), timeline.can_undo());
        assert_eq!(timeline.matte_values(key), None);
        for values in [if key { KEY } else { MASK }, [0; 7]] {
            assert!(timeline.preview_matte(key, values).is_err());
            assert!(timeline.set_matte(key, values).is_err());
        }
        assert_eq!(timeline.document(), &before);
        assert_eq!((timeline.dirty(), timeline.can_undo()), (dirty, undo));
    }

    #[test]
    fn whole_tuples_create_change_and_remove_in_one_undo_step_each() {
        for (key, absent, first, second) in [
            (false, NO_MASK, MASK, [1, 0, 100, 1, 200, 100, 0]),
            (true, NO_KEY, KEY, [1, 255, 0, 255, 0, 100, 0]),
        ] {
            let doc = linked();
            let mut t = timeline_for(doc.clone());
            assert_eq!(t.matte_values(key), Some(absent));
            assert_eq!(t.matte_values(!key).map(|v| v[0]), Some(0));
            t.set_matte(key, absent).unwrap();
            t.set_matte(key, [0, -9, 999, -9, 999, -9, 999]).unwrap();
            assert!(!t.dirty() && !t.can_undo());

            let mut steps = vec![t.document().clone()];
            for values in [first, second, absent] {
                let before = t.document().clone();
                let preview = t.preview_matte(key, values).unwrap();
                preview.validate().unwrap();
                assert_eq!(t.document(), &before);
                t.set_matte(key, values).unwrap();
                assert_eq!(t.document(), &preview);
                assert_eq!(t.matte_values(key), Some(values));
                assert_eq!(t.matte_values(!key).map(|v| v[0]), Some(0));
                assert_eq!(t.selected(), 1);
                assert!(t.is_selected(2));
                steps.push(preview);
                let count = usize::from(values[0] != 0);
                assert_eq!(effects(&t).len(), count);
            }
            assert_eq!(t.document().as_ref(), &doc);
            assert_eq!(
                steps[1].tracks[0].clips[0].effects,
                [if key {
                    chroma(1, first)
                } else {
                    mask(1, first)
                }]
            );
            assert_eq!(steps[1].tracks[1], doc.tracks[1]);
            assert_eq!(steps[2].tracks[0].clips[0].effects[0].id, EffectId(1));

            for step in steps.iter().rev().skip(1) {
                t.execute(Command::Undo).unwrap();
                assert_eq!(t.document(), step);
            }
            assert!(!t.can_undo() && !t.dirty());
            t.execute(Command::Redo).unwrap();
            t.set_matte(key, first).unwrap();
            assert!(t.can_redo());
            t.execute(Command::Redo).unwrap();
            assert_eq!(t.document(), &steps[2]);
        }
    }

    #[test]
    fn every_present_field_is_bounded_and_a_bad_one_changes_nothing() {
        let shape = effect_descriptor("mask")
            .unwrap()
            .parameter("shape_token")
            .unwrap();
        let bounds = |key: bool| -> [(i64, i64); 7] {
            if key {
                [
                    (0, 1),
                    (0, 255),
                    (0, 255),
                    (0, 255),
                    (0, 100),
                    (0, 100),
                    (0, 100),
                ]
            } else {
                [
                    (0, shape.max),
                    (0, 100),
                    (0, 100),
                    (1, 200),
                    (1, 200),
                    (0, 100),
                    (0, 1),
                ]
            }
        };
        for (key, good) in [(false, MASK), (true, KEY)] {
            for existing in [false, true] {
                let mut t = timeline_for(linked());
                if existing {
                    t.set_matte(key, good).unwrap();
                }
                let before = t.document().clone();
                for (field, (min, max)) in bounds(key).into_iter().enumerate() {
                    for bad in [i64::MIN, min - 1, max + 1, i64::MAX] {
                        let mut values = good;
                        values[field] = bad;
                        assert_eq!(
                            t.preview_matte(key, values).unwrap_err(),
                            "Value out of range"
                        );
                        assert_eq!(t.set_matte(key, values).unwrap_err(), "Value out of range");
                    }
                    for edge in [min, max] {
                        let mut values = good;
                        values[field] = edge;
                        t.preview_matte(key, values).unwrap().validate().unwrap();
                    }
                }
                assert_eq!(t.document(), &before);
                assert_eq!(t.can_undo(), existing);
            }
        }
    }

    #[test]
    fn neighbours_survive_and_missing_parameters_read_as_the_renderer_does() {
        let transform = effect(3, "transform", &[("x_basis_points", 250)]);
        let grade = effect(4, "primary_correction", &[("exposure_milli_stops", 300)]);
        let opacity = effect(6, "opacity", &[("percent", 80)]);
        let mut hidden = effect(9, "glow", &[]);
        hidden.enabled = false;
        let around = vec![transform, grade, opacity, hidden];
        let mut t = with_effects(around.clone());
        t.set_matte(true, KEY).unwrap();
        t.set_matte(false, MASK).unwrap();
        assert_eq!(effects(&t)[..4], around);
        assert_eq!(effects(&t)[4..], [chroma(10, KEY), mask(11, MASK)]);
        t.set_grade(0, 450).unwrap();
        t.set_matte(true, [0; 7]).unwrap();
        assert_eq!(t.grade_values().unwrap()[0], 450);
        assert_eq!(effects(&t)[4..], [mask(11, MASK)]);
        t.set_matte(false, [0; 7]).unwrap();
        t.set_grade(0, 300).unwrap();
        assert_eq!(effects(&t), around);

        let mut t = with_effects(vec![
            effect(1, "mask", &[("window_count", 0), ("combine_token", 0)]),
            effect(2, "opacity", &[("percent", 40)]),
            effect(3, "chroma_key", &[("method_token", 0)]),
        ]);
        assert_eq!(t.matte_values(false), Some([1, 50, 50, 100, 100, 0, 0]));
        assert_eq!(t.matte_values(true), Some([1, 0, 255, 0, 15, 10, 50]));
        t.set_matte(false, [1, 50, 50, 100, 100, 0, 0]).unwrap();
        t.set_matte(true, [1, 0, 255, 0, 15, 10, 50]).unwrap();
        assert!(!t.dirty() && !t.can_undo());
        t.set_matte(false, [1, 50, 50, 100, 100, 12, 1]).unwrap();
        assert_eq!(
            effects(&t)[0],
            effect(
                1,
                "mask",
                &[
                    ("window_count", 0),
                    ("combine_token", 0),
                    ("feather_percent", 12),
                    ("invert", 1),
                ]
            )
        );
        t.set_matte(false, NO_MASK).unwrap();
        assert_eq!(
            effects(&t).iter().map(|e| e.id.0).collect::<Vec<_>>(),
            [2, 3]
        );
    }

    #[test]
    fn stills_solids_and_placed_shots_take_mattes_inside_and_out() {
        let mut doc = linked();
        doc.media_pool.push(MediaAsset {
            id: AssetId(2),
            kind: MediaKind::Image,
            duration: TimeCode(1),
            ..doc.media_pool[0].clone()
        });
        doc.tracks[1].clips[0].link = None;
        doc.tracks[0].clips[0] = Clip::showing(
            ClipId(1),
            ClipContent::Freeze(FreezeFrame {
                source_frame: TimeCode(0),
            }),
            TimeCode(0)..TimeCode(60),
            TimeCode(10),
        );
        doc.tracks[0].clips[0].asset = AssetId(2);
        let solid = ClipContent::Solid(SolidColor {
            r: 120,
            g: 80,
            b: 40,
        });
        for mut t in [timeline_for(doc), showing(solid, vec![])] {
            t.set_matte(false, MASK).unwrap();
            t.set_matte(true, KEY).unwrap();
            assert_eq!(t.matte_values(false), Some(MASK));
            assert_eq!(t.matte_values(true), Some(KEY));
            t.document().validate().unwrap();
        }

        let (_dir, mut t) = super::super::tests::open(&linked());
        t.select(1);
        t.make_shot().unwrap();
        t.make_shot().unwrap();
        t.set_matte(true, KEY).unwrap();
        t.enter_shot().unwrap();
        assert_eq!(t.matte_values(true), None);
        t.select(1);
        assert_eq!(t.matte_values(true), Some(NO_KEY));
        let preview = t.preview_matte(false, MASK).unwrap();
        t.set_matte(false, MASK).unwrap();
        assert_eq!(t.document(), &preview);
        assert_eq!(t.shot_depth(), 1);
        assert_eq!(effects(&t), [mask(2, MASK)]);
        t.enter_shot().unwrap();
        t.select(1);
        t.set_matte(false, MASK).unwrap();
        assert_eq!(effects(&t), [mask(3, MASK)]);
        t.save().unwrap();
        let saved = load_document(t.path().unwrap()).unwrap().0;
        assert_eq!(&saved, t.root_document().as_ref());
        assert_eq!(saved.tracks[0].clips[0].effects, [chroma(1, KEY)]);
        t.execute(Command::Undo).unwrap();
        assert_eq!((t.shot_depth(), t.selected()), (2, 1));
        assert_eq!(t.matte_values(false), Some(NO_MASK));
        t.execute(Command::Undo).unwrap();
        t.leave_shot().unwrap();
        assert_eq!(t.matte_values(false), Some(NO_MASK));
        t.leave_shot().unwrap();
        assert_eq!(t.matte_values(true), Some(KEY));
    }

    #[test]
    fn setups_this_panel_cannot_show_are_refused_without_blocking_the_other_effect() {
        let refused = |key: bool, effects: Vec<Effect>| {
            let mut t = with_effects(effects);
            assert_refused(&mut t, key);
            t.set_matte(!key, if key { MASK } else { KEY }).unwrap();
            assert_refused(&mut t, key);
        };
        for (key, base) in [(false, mask(1, MASK)), (true, chroma(1, KEY))] {
            let second = Effect {
                id: EffectId(2),
                ..base.clone()
            };
            let mut off = base.clone();
            off.enabled = false;
            refused(key, vec![base.clone(), second]);
            refused(
                key,
                vec![
                    base.clone(),
                    Effect {
                        id: EffectId(2),
                        ..off.clone()
                    },
                ],
            );
            refused(key, vec![off]);
            let mut timed = base.clone();
            timed.enabled_curve = Some(curve(1));
            refused(key, vec![timed]);
            let moving = if key {
                "threshold_percent"
            } else {
                "center_x_percent"
            };
            let mut animated = base.clone();
            animated.keyframes.insert(moving.into(), curve(40));
            refused(key, vec![animated]);
        }
        refused(false, vec![effect(1, "mask", &[("window_count", 2)])]);
        refused(
            false,
            vec![effect(
                1,
                "mask",
                &[("window_count", 1), ("window0_invert", 1)],
            )],
        );
        refused(false, vec![effect(1, "mask", &[("combine_token", 1)])]);
        refused(true, vec![effect(1, "chroma_key", &[("method_token", 1)])]);
        refused(
            true,
            vec![effect(1, "chroma_key", &[("screen_removal_percent", 40)])],
        );
    }

    #[test]
    fn a_tracked_mask_is_refused() {
        let mut doc = linked();
        doc.tracks[0].clips[0].effects = vec![mask(7, MASK)];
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
        doc.motion_tracks.insert(
            "Window".into(),
            MotionTrack {
                timeline: doc.timeline_id(),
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
                    target: MotionTarget::Mask,
                    signature: "0".repeat(64),
                }],
            },
        );
        let mut t = timeline_for(doc);
        assert_refused(&mut t, false);
        t.set_matte(true, KEY).unwrap();
        assert_eq!(t.document().motion_tracks["Window"].followers.len(), 1);
    }

    #[test]
    fn other_clips_and_spent_ids_are_refused() {
        for key in [false, true] {
            let mut t = timeline_for(linked());
            t.select(0);
            assert_refused(&mut t, key);
            t.select(2);
            assert_refused(&mut t, key);
            for (content, effects) in [
                (ClipContent::Title(Title::default()), vec![]),
                (ClipContent::Adjustment, vec![]),
                (
                    ClipContent::Shape(ShapeKind::Ellipse),
                    vec![effect(1, "shape", &[])],
                ),
            ] {
                assert_refused(&mut showing(content, effects), key);
            }
            let last = effect(u64::MAX, "opacity", &[("percent", 50)]);
            assert_refused(&mut with_effects(vec![last]), key);

            let mut doc = linked();
            doc.lut_assets.push(LutAsset {
                id: LutAssetId(1),
                sha256: "a".repeat(64),
                title: "Look".into(),
                kind: LutAssetKind::Cube3d,
                size: 33,
                byte_len: 100,
                domain_min_millionths: [0; 3],
                domain_max_millionths: [1_000_000; 3],
                source: LutAssetSource::Builtin {
                    name: "look".into(),
                },
                authored_space: WorkingSpace::Sdr709,
            });
            assert_refused(&mut timeline_for(doc), key);
        }
        let held = effect(u64::MAX, "mask", &[]);
        let mut t = with_effects(vec![held]);
        t.set_matte(false, MASK).unwrap();
        assert_eq!(t.matte_values(false), Some(MASK));
        assert_refused(&mut t, true);
    }

    #[test]
    fn locks_stop_creation_changes_and_removal_but_not_reading() {
        for (key, absent, values) in [(false, NO_MASK, MASK), (true, NO_KEY, KEY)] {
            let mut t = timeline_for(linked());
            let blocked = |t: &mut Timeline, values| {
                let before = t.document().clone();
                let redo = t.can_redo();
                assert_eq!(t.preview_matte(key, values).unwrap_err(), "Track is locked");
                assert_eq!(t.set_matte(key, values).unwrap_err(), "Track is locked");
                assert_eq!((t.document(), t.can_redo()), (&before, redo));
            };
            t.set_matte(key, values).unwrap();
            t.execute(Command::Undo).unwrap();
            t.toggle_lock(0).unwrap();
            assert_eq!(t.matte_values(key), Some(absent));
            blocked(&mut t, values);
            t.execute(Command::Redo).unwrap();
            assert_eq!(t.matte_values(key), Some(values));
            let mut changed = values;
            changed[4] += 1;
            changed[5] += 1;
            blocked(&mut t, changed);
            blocked(&mut t, absent);
            t.toggle_lock(0).unwrap();
            t.toggle_lock(1).unwrap();
            t.set_matte(key, changed).unwrap();
            t.set_matte(key, absent).unwrap();
            assert!(effects(&t).is_empty());
        }
    }
}
