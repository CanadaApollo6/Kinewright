use kinewright_core::{
    CLIP_GAIN_MAX, CLIP_GAIN_MIN, Clip, ClipContent, ClipId, Document, Effect, EffectId, MediaKind,
    Operation, ParamValue, TimeCode, TrackKind, effect_descriptor, scale_to_frame_fit,
};

const UNAVAILABLE: &str = "Not available for this clip";
const OUT_OF_RANGE: &str = "Value out of range";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Field {
    X,
    Y,
    Scale,
    Rotation,
    Opacity,
    Left,
    Right,
    Top,
    Bottom,
    Gain,
    FadeIn,
    FadeOut,
}

impl Field {
    fn parameter(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::X => ("transform", "x_basis_points"),
            Self::Y => ("transform", "y_basis_points"),
            Self::Scale => ("transform", "scale_fine_hundredths"),
            Self::Rotation => ("transform", "rotation_centidegrees"),
            Self::Opacity => ("opacity", "percent"),
            Self::Left => ("crop", "left_percent"),
            Self::Right => ("crop", "right_percent"),
            Self::Top => ("crop", "top_percent"),
            Self::Bottom => ("crop", "bottom_percent"),
            Self::Gain | Self::FadeIn | Self::FadeOut => return None,
        })
    }
}

struct Look<'a> {
    name: &'static str,
    effect: Option<&'a Effect>,
}

impl Look<'_> {
    fn limits(&self, parameter: &str) -> Option<(i64, i64, i64)> {
        let found = effect_descriptor(self.name)?.parameter(parameter)?;
        Some((found.min, found.max, found.neutral))
    }

    fn stored(&self, parameter: &str) -> Option<i64> {
        let (.., neutral) = self.limits(parameter)?;
        Some(
            self.effect
                .and_then(|effect| effect.static_integer_parameter(parameter))
                .unwrap_or(neutral),
        )
    }

    fn allows(&self, parameter: &str, value: i64) -> bool {
        self.limits(parameter)
            .is_some_and(|(min, max, _)| (min..=max).contains(&value))
    }

    fn value(&self, field: Field) -> Option<i64> {
        let (_, parameter) = field.parameter()?;
        let own = self.stored(parameter)?;
        let value = match field {
            Field::X => self.stored("x_percent")? * 100 + own,
            Field::Y => self.stored("y_percent")? * 100 + own,
            Field::Scale => (self.stored("scale_percent")? * own + 50) / 100,
            _ => own,
        };
        self.allows(parameter, value).then_some(value)
    }

    fn writes(&self, field: Field, value: i64) -> Option<Vec<(&'static str, i64)>> {
        let (_, parameter) = field.parameter()?;
        let (coarse, neutral, fine) = match field {
            Field::X => ("x_percent", 0, value - self.stored("x_percent")? * 100),
            Field::Y => ("y_percent", 0, value - self.stored("y_percent")? * 100),
            Field::Scale => {
                let whole = self.stored("scale_percent")?;
                let fine = value * 100 / whole;
                let exact = fine * whole == value * 100;
                ("scale_percent", 100, if exact { fine } else { 0 })
            }
            _ => return Some(vec![(parameter, value)]),
        };
        Some(if self.allows(parameter, fine) {
            vec![(parameter, fine)]
        } else {
            vec![(coarse, neutral), (parameter, value)]
        })
    }
}

fn look<'a>(doc: &'a Document, clip: &'a Clip, field: Field) -> Option<Look<'a>> {
    let (name, _) = field.parameter()?;
    let on_video = doc
        .tracks
        .iter()
        .any(|t| t.kind == TrackKind::Video && t.clips.iter().any(|c| c.id == clip.id));
    let shown = matches!(
        clip.content,
        ClipContent::Media | ClipContent::Freeze(_) | ClipContent::Solid(_)
    );
    let mut effects = clip.effects.iter().filter(|e| e.name == name);
    let effect = effects.next();
    if !on_video
        || !shown
        || effects.next().is_some()
        || effect
            .is_some_and(|e| !e.enabled || e.enabled_curve.is_some() || !e.keyframes.is_empty())
    {
        return None;
    }
    let look = Look { name, effect };
    if name == "transform" {
        let tracked = effect.is_some_and(|effect| {
            doc.motion_tracks
                .values()
                .filter(|track| track.timeline == doc.timeline_id())
                .flat_map(|track| &track.followers)
                .any(|f| f.clip == clip.id && f.effect == effect.id)
        });
        if clip.parent.is_some() || tracked {
            return None;
        }
        for anchor in ["anchor_x_basis_points", "anchor_y_basis_points"] {
            if look.stored(anchor)? != look.limits(anchor)?.2 {
                return None;
            }
        }
        for field in [Field::X, Field::Y, Field::Scale] {
            look.value(field)?;
        }
    }
    Some(look)
}

pub(super) fn framing(doc: &Document, selected: ClipId) -> Option<[i64; 3]> {
    let clip = doc.clip(selected)?;
    let transform = look(doc, clip, Field::Scale)?;
    let x = transform.stored("scale_x_percent")?;
    let y = transform.stored("scale_y_percent")?;
    let mut reset = 10_000;
    if let Some(asset) = doc.asset(clip.asset)
        && asset.kind == MediaKind::Image
        && let Some(size) = asset.resolution
    {
        let (fit_x, fit_y, fit) = scale_to_frame_fit(size, doc.resolution);
        if (x, y) == (fit_x, fit_y) {
            reset = fit;
        }
    }
    Some([x, y, reset])
}

fn sound(doc: &Document, clip: &Clip, field: Field) -> Option<i64> {
    if clip.sample_audio().is_some() || !doc.clip_plays_media(clip) || !clip.plays_in_real_time() {
        return None;
    }
    match field {
        Field::Gain if clip.audio_gain_curve.is_none() => Some(clip.audio_gain_tenth_db.into()),
        Field::FadeIn => Some(clip.audio_fade_in_frames.0),
        Field::FadeOut => Some(clip.audio_fade_out_frames.0),
        _ => None,
    }
}

pub(super) fn read(doc: &Document, selected: ClipId, field: Field) -> Option<i64> {
    let clip = doc.clip(selected)?;
    match field.parameter() {
        Some(_) => look(doc, clip, field)?.value(field),
        None => sound(doc, clip, field),
    }
}

pub(super) fn plan(
    doc: &Document,
    selected: ClipId,
    field: Field,
    value: i64,
    other: i64,
) -> Result<Vec<Operation>, String> {
    let clip = doc.clip(selected).ok_or("Missing clip")?;
    if field.parameter().is_none() {
        return shape(doc, clip, field, value);
    }
    let look = look(doc, clip, field).ok_or(UNAVAILABLE)?;
    let pair = [(field, value), (Field::Y, other)];
    let edits = if field == Field::X {
        &pair[..]
    } else {
        &pair[..1]
    };
    let mut writes = Vec::new();
    for &(field, value) in edits {
        let (_, parameter) = field.parameter().ok_or(UNAVAILABLE)?;
        if !look.allows(parameter, value) {
            return Err(OUT_OF_RANGE.into());
        }
        if look.value(field) != Some(value) {
            writes.extend(look.writes(field, value).ok_or(UNAVAILABLE)?);
        }
    }
    if writes.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(effect) = look.effect {
        return Ok(writes
            .into_iter()
            .map(|(name, value)| Operation::SetEffectParam {
                clip: selected,
                effect: effect.id,
                name: name.into(),
                value: ParamValue::Integer(value),
            })
            .collect());
    }
    let last = doc
        .every_clip()
        .flat_map(|clip| &clip.effects)
        .map(|effect| effect.id.0)
        .max()
        .unwrap_or(0);
    let descriptor = effect_descriptor(look.name).ok_or(UNAVAILABLE)?;
    let parameters = descriptor
        .parameters
        .iter()
        .map(|p| (p.name, p.neutral))
        .chain(writes)
        .map(|(name, value)| (name.to_owned(), ParamValue::Integer(value)))
        .collect();
    Ok(vec![Operation::AddEffect {
        clip: selected,
        effect: Effect {
            id: EffectId(last.checked_add(1).ok_or("No effect IDs left")?),
            name: look.name.into(),
            parameters,
            keyframes: Default::default(),
            enabled: true,
            enabled_curve: None,
        },
    }])
}

fn shape(doc: &Document, clip: &Clip, field: Field, value: i64) -> Result<Vec<Operation>, String> {
    let current = sound(doc, clip, field).ok_or(UNAVAILABLE)?;
    let mut gain = clip.audio_gain_tenth_db;
    let mut fades = [clip.audio_fade_in_frames, clip.audio_fade_out_frames];
    match field {
        Field::FadeIn => fades[0] = TimeCode(value),
        Field::FadeOut => fades[1] = TimeCode(value),
        _ => {
            gain = i32::try_from(value)
                .ok()
                .filter(|gain| (CLIP_GAIN_MIN..=CLIP_GAIN_MAX).contains(gain))
                .ok_or(OUT_OF_RANGE)?;
        }
    }
    if fades.iter().any(|fade| *fade < TimeCode::ZERO) {
        return Err(OUT_OF_RANGE.into());
    }
    let length = doc.clip_duration(clip).map_err(|e| e.to_string())?;
    if fades[0]
        .checked_add(fades[1])
        .is_none_or(|sum| sum > length)
    {
        return Err("Fades are longer than the clip".into());
    }
    if value == current {
        return Ok(Vec::new());
    }
    Ok(vec![Operation::SetClipAudio {
        clip: clip.id,
        gain_tenth_db: gain,
        fade_in_frames: fades[0],
        fade_out_frames: fades[1],
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::tests::linked;
    use Field::*;
    use kinewright_core::{
        AssetId, AudioEdit, AutomationCurve, Command, FreezeFrame, Keyframe, KeyframeInterpolation,
        MediaAsset, MotionFollower, MotionSample, MotionTarget, MotionTrack, ParentLink,
        ParentOffset, Placement, SampleGain, SolidColor, TrackMotion,
        undo::{History, RetentionPolicy, RoleBounds},
    };

    const VIDEO: ClipId = ClipId(1);
    const AUDIO: ClipId = ClipId(2);
    const PICTURE: [Field; 9] = [X, Y, Scale, Rotation, Opacity, Left, Right, Top, Bottom];
    const TRANSFORM: [Field; 4] = [X, Y, Scale, Rotation];
    const SOUND: [Field; 3] = [Gain, FadeIn, FadeOut];

    fn effect(id: u64, name: &str, values: &[(&str, i64)]) -> Effect {
        Effect {
            id: EffectId(id),
            name: name.into(),
            parameters: values
                .iter()
                .map(|(name, value)| ((*name).into(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: Default::default(),
            enabled: true,
            enabled_curve: None,
        }
    }

    fn with(effects: Vec<Effect>) -> Document {
        let mut doc = linked();
        doc.tracks[0].clips[0].effects = effects;
        doc.validate().unwrap();
        doc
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

    fn edit(doc: &Document, clip: ClipId, field: Field, value: i64, other: i64) -> Document {
        let operations = plan(doc, clip, field, value, other).unwrap();
        assert!(!operations.is_empty(), "{field:?} {value}");
        let mut history =
            History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        history.execute(Command::DoBatch(operations)).unwrap();
        let edited = history.document().as_ref().clone();
        edited.validate().unwrap();
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), doc);
        assert_eq!(read(&edited, clip, field), Some(value), "{field:?}");
        if field == X {
            assert_eq!(read(&edited, clip, Y), Some(other));
        }
        assert_eq!(plan(&edited, clip, field, value, other), Ok(vec![]));
        edited
    }

    fn unavailable(doc: &Document, clip: ClipId, fields: &[Field]) {
        doc.validate().unwrap();
        for &field in fields {
            assert_eq!(read(doc, clip, field), None, "{field:?}");
            assert!(plan(doc, clip, field, 0, 0).is_err(), "{field:?}");
        }
    }

    #[test]
    fn first_real_edit_adds_one_neutral_effect_with_a_fresh_id() {
        let mut doc = linked();
        doc.tracks[1].clips[0].link = None;
        doc.tracks[1].clips[0].picture_only = false;
        doc.tracks[0].clips[0].link = None;
        let mut other = doc.tracks[0].clips[0].clone();
        other.id = ClipId(9);
        other.timeline_start = TimeCode(70);
        other.effects = vec![effect(40, "opacity", &[("percent", 30)])];
        doc.tracks[0].clips.push(other);
        doc.duration = TimeCode(130);
        doc.validate().unwrap();
        for (field, neutral, value, name, parameter) in [
            (X, 0, -10_000, "transform", "x_basis_points"),
            (Y, 0, 10_000, "transform", "y_basis_points"),
            (Scale, 10_000, 40_000, "transform", "scale_fine_hundredths"),
            (Rotation, 0, -36_000, "transform", "rotation_centidegrees"),
            (Opacity, 100, 0, "opacity", "percent"),
            (Left, 0, 45, "crop", "left_percent"),
            (Right, 0, 45, "crop", "right_percent"),
            (Top, 0, 45, "crop", "top_percent"),
            (Bottom, 0, 45, "crop", "bottom_percent"),
        ] {
            assert_eq!(read(&doc, VIDEO, field), Some(neutral), "{field:?}");
            assert_eq!(plan(&doc, VIDEO, field, neutral, 0), Ok(vec![]));
            let edited = edit(&doc, VIDEO, field, value, 0);
            let [added] = edited.clip(VIDEO).unwrap().effects.as_slice() else {
                panic!()
            };
            assert_eq!((added.id, added.name.as_str()), (EffectId(41), name));
            for p in effect_descriptor(name).unwrap().parameters {
                let expected = if p.name == parameter {
                    value
                } else {
                    p.neutral
                };
                assert_eq!(added.static_integer_parameter(p.name), Some(expected));
            }
            assert_eq!(edited.clip(ClipId(9)), doc.clip(ClipId(9)));
            assert_eq!(edited.tracks[1], doc.tracks[1]);
        }
    }

    #[test]
    fn position_edits_both_axes_at_once_and_y_edits_only_y() {
        let doc = linked();
        let moved = edit(&doc, VIDEO, X, 1_234, -567);
        assert_eq!(moved.clip(VIDEO).unwrap().effects.len(), 1);
        let raised = edit(&moved, VIDEO, Y, 89, i64::MAX);
        assert_eq!(read(&raised, VIDEO, X), Some(1_234));
        assert_eq!(plan(&raised, VIDEO, X, 1_234, 90).unwrap().len(), 1);
        assert_eq!(plan(&raised, VIDEO, X, 1_235, 89).unwrap().len(), 1);
        assert!(plan(&raised, VIDEO, X, 0, 10_001).is_err());
        assert!(plan(&raised, VIDEO, X, -10_001, 0).is_err());
    }

    #[test]
    fn coarse_and_fine_values_combine_and_every_edit_lands_exactly() {
        for (whole, fine) in [(0, 0), (25, -50), (-100, 300), (100, -9_999)] {
            let doc = with(vec![effect(
                7,
                "transform",
                &[("x_percent", whole), ("x_basis_points", fine)],
            )]);
            let now = whole * 100 + fine;
            assert_eq!(read(&doc, VIDEO, X), Some(now));
            for value in [-10_000, -9_999, -1, 0, 1, 2_550, 9_999, 10_000] {
                if value != now {
                    let edited = edit(&doc, VIDEO, X, value, 0);
                    assert_eq!(edited.clip(VIDEO).unwrap().effects[0].id, EffectId(7));
                }
            }
        }
        for (whole, fine, now) in [
            (50, 10_000, 5_000),
            (115, 9_000, 10_350),
            (33, 3_333, 1_100),
            (400, 2_500, 10_000),
            (1, 40_000, 400),
        ] {
            let doc = with(vec![effect(
                7,
                "transform",
                &[("scale_percent", whole), ("scale_fine_hundredths", fine)],
            )]);
            assert_eq!(read(&doc, VIDEO, Scale), Some(now));
            assert_eq!(plan(&doc, VIDEO, Scale, now, 0), Ok(vec![]));
            for value in [100, 101, 3_333, 9_999, 10_001, 39_999, 40_000] {
                edit(&doc, VIDEO, Scale, value, 0);
            }
        }
    }

    #[test]
    fn edits_keep_the_fit_of_a_still_and_all_other_effect_values() {
        let mut doc = linked();
        let (x, y, fine) = scale_to_frame_fit((3_000, 2_000), doc.resolution);
        assert_eq!((x, y, fine), (108, 128, 7_812));
        doc.media_pool.push(MediaAsset {
            id: AssetId(2),
            kind: MediaKind::Image,
            duration: TimeCode(1),
            resolution: Some((3_000, 2_000)),
            ..doc.media_pool[0].clone()
        });
        let clip = &mut doc.tracks[0].clips[0];
        clip.asset = AssetId(2);
        clip.link = None;
        clip.content = ClipContent::Freeze(FreezeFrame {
            source_frame: TimeCode(0),
        });
        clip.source_range = TimeCode(0)..TimeCode(60);
        clip.picture_only = false;
        clip.effects = vec![
            effect(3, "brightness", &[("percent", 10)]),
            effect(
                4,
                "transform",
                &[
                    ("scale_x_percent", x),
                    ("scale_y_percent", y),
                    ("scale_fine_hundredths", fine),
                    ("rotation_centidegrees", 900),
                ],
            ),
        ];
        doc.tracks[1].clips[0].link = None;
        doc.validate().unwrap();
        assert_eq!(read(&doc, VIDEO, Scale), Some(fine));
        let edited = edit(&doc, VIDEO, Scale, fine / 2, 0);
        let [sx, sy, reset] = framing(&edited, VIDEO).unwrap();
        assert_eq!((sx, sy, reset), (x, y, fine));
        assert_eq!(edit(&edited, VIDEO, Scale, reset, 0), doc);
        let mut expected = doc.clone();
        expected.tracks[0].clips[0].effects[1].parameters.insert(
            "scale_fine_hundredths".into(),
            ParamValue::Integer(fine / 2),
        );
        assert_eq!(edited, expected);
        unavailable(&doc, VIDEO, &SOUND);
    }

    #[test]
    fn shown_position_and_scale_match_the_requested_numbers() {
        let doc = edit(&linked(), VIDEO, X, 2_500, -1_000);
        let doc = edit(&doc, VIDEO, Scale, 5_000, 0);
        let effects = &doc.clip(VIDEO).unwrap().effects;
        let [a, b, x, c, d, y] =
            Placement::of(effects, TimeCode(0), doc.resolution).shares(doc.resolution);
        for (shown, wanted) in [(a, 0.5), (b, 0.0), (x, 0.25), (c, 0.0), (d, 0.5), (y, -0.1)] {
            assert!((shown - wanted).abs() < 1e-6, "{shown} {wanted}");
        }
    }

    #[test]
    fn nonstandard_transforms_are_refused_without_locking_opacity_or_crop() {
        let plain = || effect(7, "transform", &[]);
        let mut cases = vec![
            with(vec![plain(), effect(8, "transform", &[])]),
            with(vec![effect(
                7,
                "transform",
                &[("anchor_x_basis_points", 4_999)],
            )]),
            with(vec![effect(
                7,
                "transform",
                &[("anchor_y_basis_points", 0)],
            )]),
            with(vec![effect(
                7,
                "transform",
                &[("x_percent", 100), ("x_basis_points", 1)],
            )]),
            with(vec![effect(
                7,
                "transform",
                &[("scale_percent", 400), ("scale_fine_hundredths", 10_001)],
            )]),
        ];
        let mut animated = plain();
        animated
            .keyframes
            .insert("rotation_centidegrees".into(), curve(0));
        cases.push(with(vec![animated]));
        let mut disabled = plain();
        disabled.enabled = false;
        cases.push(with(vec![disabled]));
        let mut toggled = plain();
        toggled.enabled_curve = Some(curve(1));
        cases.push(with(vec![toggled]));
        let mut parented = with(vec![]);
        parented.tracks[0].clips[0].parent = Some(Box::new(ParentLink {
            clip: None,
            offset: ParentOffset {
                shift: [1_000_000, 0],
                ..Default::default()
            },
        }));
        cases.push(parented);
        let mut tracked = with(vec![plain()]);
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
        tracked.motion_tracks.insert(
            "Face".into(),
            MotionTrack {
                timeline: tracked.timeline_id(),
                source_clip: None,
                source_signature: "0".repeat(64),
                center: [5_000, 5_000],
                box_size: [1_000, 1_000],
                step_frames: 1,
                corrections: vec![],
                motion: TrackMotion::Position,
                samples: vec![sample(10), sample(11)],
                followers: vec![MotionFollower {
                    clip: VIDEO,
                    effect: EffectId(7),
                    target: MotionTarget::Graphic {
                        motion: TrackMotion::Position,
                    },
                    signature: "0".repeat(64),
                }],
            },
        );
        cases.push(tracked);
        for doc in cases {
            unavailable(&doc, VIDEO, &TRANSFORM);
            edit(&doc, VIDEO, Opacity, 40, 0);
            edit(&doc, VIDEO, Left, 12, 0);
        }
        let mut faded = effect(7, "opacity", &[]);
        faded.keyframes.insert("percent".into(), curve(50));
        let doc = with(vec![faded, effect(8, "crop", &[]), effect(9, "crop", &[])]);
        unavailable(&doc, VIDEO, &[Opacity, Left, Right, Top, Bottom]);
        edit(&doc, VIDEO, Rotation, 9_000, 0);
    }

    #[test]
    fn sound_edits_keep_the_other_values_and_the_linked_picture() {
        let mut doc = linked();
        let clip = &mut doc.tracks[1].clips[0];
        clip.audio_gain_tenth_db = -35;
        clip.audio_fade_in_frames = TimeCode(6);
        clip.audio_fade_out_frames = TimeCode(9);
        doc.validate().unwrap();
        unavailable(&doc, VIDEO, &SOUND);
        unavailable(&doc, AUDIO, &PICTURE);
        for (field, now, value) in [(Gain, -35, 120), (FadeIn, 6, 51), (FadeOut, 9, 0)] {
            assert_eq!(read(&doc, AUDIO, field), Some(now));
            assert_eq!(plan(&doc, AUDIO, field, now, 0), Ok(vec![]));
            let edited = edit(&doc, AUDIO, field, value, 0);
            for other in SOUND.into_iter().filter(|other| *other != field) {
                assert_eq!(read(&edited, AUDIO, other), read(&doc, AUDIO, other));
            }
            assert_eq!(edited.tracks[0], doc.tracks[0]);
            assert_eq!(
                edited.clip(AUDIO).unwrap().link,
                doc.clip(AUDIO).unwrap().link
            );
        }
        for (field, value) in [
            (Gain, -601),
            (Gain, 121),
            (Gain, i64::MIN),
            (FadeIn, -1),
            (FadeIn, 52),
            (FadeOut, i64::MAX),
        ] {
            assert!(plan(&doc, AUDIO, field, value, 0).is_err(), "{field:?}");
        }
        doc.tracks[1].clips[0].audio_gain_curve = Some(Box::new(curve(-100)));
        unavailable(&doc, AUDIO, &[Gain]);
        let edited = edit(&doc, AUDIO, FadeIn, 12, 0);
        let clip = edited.clip(AUDIO).unwrap();
        assert_eq!(clip.audio_gain_tenth_db, -35);
        assert_eq!(
            clip.audio_gain_curve,
            doc.clip(AUDIO).unwrap().audio_gain_curve
        );
    }

    #[test]
    fn clips_offer_only_what_they_can_show_or_play() {
        let mut doc = linked();
        doc.tracks[0].clips[0].link = None;
        doc.tracks[0].clips[0].picture_only = false;
        doc.tracks[1].clips[0].link = None;
        doc.validate().unwrap();
        edit(&doc, VIDEO, Gain, -60, 0);
        edit(&doc, VIDEO, Opacity, 50, 0);

        let mut silent = doc.clone();
        silent.media_pool.push(MediaAsset {
            id: AssetId(2),
            kind: MediaKind::Video,
            ..silent.media_pool[0].clone()
        });
        silent.tracks[0].clips[0].asset = AssetId(2);
        unavailable(&silent, VIDEO, &SOUND);

        let mut slow = doc.clone();
        slow.tracks[1].clips[0].speed_percent = 50;
        slow.duration = TimeCode(130);
        unavailable(&slow, AUDIO, &SOUND);

        let mut samples = doc.clone();
        for edit in [
            AudioEdit::Convert {
                decoded_frames: 320_000,
            },
            AudioEdit::Shape {
                fade_in: 120,
                fade_out: 0,
                gain: vec![SampleGain {
                    at: 0,
                    tenth_db: -40,
                }],
            },
        ] {
            Operation::EditSampleAudio { clip: AUDIO, edit }
                .apply_to_unpublished(&mut samples)
                .unwrap();
        }
        unavailable(&samples, AUDIO, &SOUND);

        let generated = |content| {
            let mut doc = doc.clone();
            doc.tracks[0].clips[0] =
                Clip::showing(VIDEO, content, TimeCode(0)..TimeCode(60), TimeCode(10));
            doc
        };
        let solid = generated(ClipContent::Solid(SolidColor::default()));
        unavailable(&solid, VIDEO, &SOUND);
        edit(&solid, VIDEO, Scale, 2_500, 0);
        unavailable(&generated(ClipContent::Adjustment), VIDEO, &PICTURE);
        unavailable(&doc, ClipId(99), &[X, Opacity, Gain]);
    }

    #[test]
    fn values_past_the_descriptor_limits_are_refused() {
        let doc = linked();
        for (field, low, high) in [
            (Y, -10_001, 10_001),
            (Scale, 99, 40_001),
            (Rotation, -36_001, 36_001),
            (Opacity, -1, 101),
            (Left, -1, 46),
            (Right, -1, 46),
            (Top, -1, 46),
            (Bottom, -1, 46),
        ] {
            for value in [i64::MIN, low, high, i64::MAX] {
                assert!(plan(&doc, VIDEO, field, value, 0).is_err(), "{field:?}");
            }
        }
    }
}
