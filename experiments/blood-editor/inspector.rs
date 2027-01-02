use kinewright_core::{
    AutomationCurve, CLIP_GAIN_MAX, CLIP_GAIN_MIN, Clip, ClipContent, ClipId, Document, Effect,
    EffectId, Keyframe, KeyframeInterpolation, MediaKind, Operation, ParamValue, TimeCode,
    TrackKind, effect_descriptor, scale_to_frame_fit,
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

const KEYABLE: [Field; 10] = [
    Field::X,
    Field::Y,
    Field::Scale,
    Field::Rotation,
    Field::Opacity,
    Field::Left,
    Field::Right,
    Field::Top,
    Field::Bottom,
    Field::Gain,
];

pub(super) struct Keys<'a> {
    pub at: TimeCode,
    pub keys: &'a [Keyframe],
}

pub(super) struct CopiedKeys {
    field: Field,
    coarse: i64,
    keys: Vec<Keyframe>,
}

impl CopiedKeys {
    pub fn offset(&self, index: usize) -> Option<TimeCode> {
        self.keys.get(index).map(|key| key.at)
    }
}

impl Field {
    fn effect(self) -> Option<&'static str> {
        match self {
            Self::X | Self::Y | Self::Scale | Self::Rotation => Some("transform"),
            Self::Opacity => Some("opacity"),
            Self::Left | Self::Right | Self::Top | Self::Bottom => Some("crop"),
            Self::Gain | Self::FadeIn | Self::FadeOut => None,
        }
    }

    fn parameter(self) -> Option<&'static str> {
        Some(match self {
            Self::X => "x_basis_points",
            Self::Y => "y_basis_points",
            Self::Scale => "scale_fine_hundredths",
            Self::Rotation => "rotation_centidegrees",
            Self::Opacity => "percent",
            Self::Left => "left_percent",
            Self::Right => "right_percent",
            Self::Top => "top_percent",
            Self::Bottom => "bottom_percent",
            Self::Gain => "gain_tenth_db",
            Self::FadeIn | Self::FadeOut => return None,
        })
    }

    fn coarse(self) -> Option<&'static str> {
        match self {
            Self::X => Some("x_percent"),
            Self::Y => Some("y_percent"),
            Self::Scale => Some("scale_percent"),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Storage<'a> {
    Effect(&'static str, Option<&'a Effect>),
    Gain(&'a Clip),
}

#[derive(Clone, Copy)]
enum Target {
    Effect(EffectId),
    Gain,
}

impl Target {
    fn curve(self, clip: ClipId, parameter: &str, keyframes: Vec<Keyframe>) -> Operation {
        let curve = AutomationCurve {
            keyframes,
            motion: None,
        };
        match self {
            Self::Effect(effect) => Operation::SetEffectKeyframes {
                clip,
                effect,
                name: parameter.into(),
                curve,
            },
            Self::Gain => Operation::SetClipGainEnvelope {
                clip,
                curve: Some(curve),
            },
        }
    }
}

struct Look<'a> {
    storage: Storage<'a>,
    at: Option<TimeCode>,
    length: TimeCode,
}

impl<'a> Look<'a> {
    fn limits(&self, parameter: &str) -> Option<(i64, i64, i64)> {
        let Storage::Effect(name, _) = self.storage else {
            return Some((CLIP_GAIN_MIN.into(), CLIP_GAIN_MAX.into(), 0));
        };
        let found = effect_descriptor(name)?.parameter(parameter)?;
        Some((found.min, found.max, found.neutral))
    }

    fn stored(&self, parameter: &str) -> Option<i64> {
        let (.., neutral) = self.limits(parameter)?;
        Some(match self.storage {
            Storage::Effect(_, effect) => effect
                .and_then(|effect| effect.static_integer_parameter(parameter))
                .unwrap_or(neutral),
            Storage::Gain(clip) => clip.audio_gain_tenth_db.into(),
        })
    }

    fn allows(&self, parameter: &str, value: i64) -> bool {
        self.limits(parameter)
            .is_some_and(|(min, max, _)| (min..=max).contains(&value))
    }

    fn curve(&self, parameter: &str) -> Option<&'a AutomationCurve> {
        match self.storage {
            Storage::Effect(_, effect) => effect?.keyframes.get(parameter),
            Storage::Gain(clip) => clip.audio_gain_curve.as_deref(),
        }
    }

    fn held_outside_clip(&self, parameter: &str) -> Option<i64> {
        let keys = &self.curve(parameter)?.keyframes;
        let first = keys.first()?;
        if first.at >= self.length {
            return Some(first.value);
        }
        let last = keys.last()?;
        (last.at < TimeCode::ZERO).then_some(last.value)
    }

    fn keys(&self, parameter: &str) -> &'a [Keyframe] {
        self.curve(parameter)
            .filter(|_| self.held_outside_clip(parameter).is_none())
            .map_or(&[], |curve| &curve.keyframes)
    }

    fn own(&self, parameter: &str) -> Option<i64> {
        match self.curve(parameter) {
            Some(_) if self.at.is_none() => self.held_outside_clip(parameter),
            Some(curve) => curve.value_at(self.at?),
            None => self.stored(parameter),
        }
    }

    fn combined(&self, field: Field, own: i64) -> Option<i64> {
        let parameter = field.parameter()?;
        let value = match field {
            Field::X => self.stored("x_percent")? * 100 + own,
            Field::Y => self.stored("y_percent")? * 100 + own,
            Field::Scale => (self.stored("scale_percent")? * own + 50) / 100,
            _ => own,
        };
        self.allows(parameter, value).then_some(value)
    }

    fn value(&self, field: Field) -> Option<i64> {
        let parameter = field.parameter()?;
        self.combined(field, self.own(parameter)?)
    }

    fn writes(&self, field: Field, value: i64) -> Option<Vec<(&'static str, i64)>> {
        let parameter = field.parameter()?;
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

    fn keyed(&self, field: Field, value: i64) -> Option<i64> {
        Some(match field {
            Field::X => value - self.stored("x_percent")? * 100,
            Field::Y => value - self.stored("y_percent")? * 100,
            Field::Scale => {
                let whole = self.stored("scale_percent")?;
                (value * 100 + whole / 2) / whole
            }
            _ => value,
        })
    }

    fn key(&self, parameter: &str, value: i64) -> Option<Keyframe> {
        let at = self.at?;
        let before = self.keys(parameter).iter().rev().find(|key| key.at <= at);
        Some(match before {
            Some(key) if key.at == at => Keyframe { value, ..*key },
            _ => Keyframe {
                at,
                value,
                interpolation: before.map_or(KeyframeInterpolation::Linear, |k| k.interpolation),
                tangent_in: 0,
                tangent_out: 0,
            },
        })
    }
}

fn visible_keys(keys: &[Keyframe], length: TimeCode) -> &[Keyframe] {
    let first = keys.partition_point(|key| key.at < TimeCode::ZERO);
    let end = keys.partition_point(|key| key.at < length);
    &keys[first..end]
}

fn supported(name: &str, parameter: &str, curve: &AutomationCurve) -> bool {
    curve.motion.is_none()
        && KEYABLE
            .iter()
            .any(|field| (field.effect(), field.parameter()) == (Some(name), Some(parameter)))
}

fn look<'a>(
    doc: &'a Document,
    clip: &'a Clip,
    field: Field,
    playhead: Option<TimeCode>,
) -> Option<Look<'a>> {
    field.parameter()?;
    let length = doc.clip_duration(clip).ok()?;
    let at = playhead
        .and_then(|frame| frame.checked_sub(clip.timeline_start))
        .filter(|frame| (TimeCode::ZERO..length).contains(frame));
    let Some(name) = field.effect() else {
        return audible(doc, clip).then_some(Look {
            storage: Storage::Gain(clip),
            at,
            length,
        });
    };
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
        || effect.is_some_and(|e| {
            !e.enabled
                || e.enabled_curve.is_some()
                || e.keyframes
                    .iter()
                    .any(|(p, curve)| !supported(name, p, curve))
        })
    {
        return None;
    }
    let look = Look {
        storage: Storage::Effect(name, effect),
        at,
        length,
    };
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
            let coarse = field.coarse()?;
            let parameter = field.parameter()?;
            let keys = look.keys(parameter);
            if keys.is_empty() {
                look.value(field)?;
            } else if look.stored(coarse)? != look.limits(coarse)?.2 {
                for key in keys {
                    look.combined(field, key.value)?;
                }
            }
        }
    }
    Some(look)
}

pub(super) fn framing(doc: &Document, selected: ClipId) -> Option<[i64; 3]> {
    let clip = doc.clip(selected)?;
    let transform = look(doc, clip, Field::Scale, None)?;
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

fn audible(doc: &Document, clip: &Clip) -> bool {
    clip.sample_audio().is_none() && doc.clip_plays_media(clip)
}

fn fade(doc: &Document, clip: &Clip, field: Field) -> Option<i64> {
    match field {
        _ if !audible(doc, clip) => None,
        Field::FadeIn => Some(clip.audio_fade_in_frames.0),
        Field::FadeOut => Some(clip.audio_fade_out_frames.0),
        _ => None,
    }
}

pub(super) fn read(doc: &Document, selected: ClipId, field: Field, at: TimeCode) -> Option<i64> {
    let clip = doc.clip(selected)?;
    match field.parameter() {
        Some(_) => look(doc, clip, field, Some(at))?.value(field),
        None => fade(doc, clip, field),
    }
}

pub(super) fn keys(
    doc: &Document,
    selected: ClipId,
    field: Field,
    at: TimeCode,
) -> Option<Keys<'_>> {
    let (_, look, parameter) = keyable(doc, selected, field, Some(at)).ok()?;
    Some(Keys {
        at: look.at?,
        keys: look.keys(parameter),
    })
}

pub(super) fn key_frame(
    doc: &Document,
    selected: ClipId,
    field: Field,
    ordinal: usize,
) -> Option<TimeCode> {
    let clip = doc.clip(selected)?;
    let parameter = field.parameter()?;
    let curve = if let Some(name) = field.effect() {
        let effect = clip.effects.iter().find(|e| e.name == name)?;
        effect.keyframes.get(parameter)?
    } else {
        clip.audio_gain_curve
            .as_deref()
            .filter(|_| audible(doc, clip))?
    };
    let key = visible_keys(&curve.keyframes, doc.clip_duration(clip).ok()?).get(ordinal)?;
    clip.timeline_start.checked_add(key.at)
}

pub(super) fn segment(
    doc: &Document,
    selected: ClipId,
    field: Field,
    at: TimeCode,
) -> Option<(TimeCode, TimeCode, KeyframeInterpolation)> {
    let clip = doc.clip(selected)?;
    let found = keys(doc, selected, field, at)?;
    let visible = visible_keys(found.keys, doc.clip_duration(clip).ok()?);
    let last = visible.len().checked_sub(1).filter(|last| *last > 0)?;
    let end = visible
        .partition_point(|key| key.at <= found.at)
        .clamp(1, last);
    let (from, to) = (visible[end - 1], visible[end]);
    Some((
        clip.timeline_start.checked_add(from.at)?,
        clip.timeline_start.checked_add(to.at)?,
        from.interpolation,
    ))
}

pub(super) fn plan(
    doc: &Document,
    selected: ClipId,
    field: Field,
    value: i64,
    other: i64,
    at: TimeCode,
) -> Result<Vec<Operation>, String> {
    let clip = doc.clip(selected).ok_or("Missing clip")?;
    if field.parameter().is_none() {
        return shape(doc, clip, field, value);
    }
    let look = look(doc, clip, field, Some(at)).ok_or(UNAVAILABLE)?;
    let pair = [(field, value), (Field::Y, other)];
    let edits = if field == Field::X && (other != i64::MIN || look.value(Field::Y).is_some()) {
        &pair[..]
    } else {
        &pair[..1]
    };
    let mut writes = Vec::new();
    let mut keyed = Vec::new();
    for &(field, value) in edits {
        let parameter = field.parameter().ok_or(UNAVAILABLE)?;
        if !look.allows(parameter, value) {
            return Err(OUT_OF_RANGE.into());
        }
        if look.value(field).ok_or(UNAVAILABLE)? == value {
            continue;
        }
        if look.keys(parameter).is_empty() {
            writes.extend(look.writes(field, value).ok_or(UNAVAILABLE)?);
            continue;
        }
        let own = look.keyed(field, value).ok_or(UNAVAILABLE)?;
        if !look.allows(parameter, own) {
            return Err(OUT_OF_RANGE.into());
        }
        if look.own(parameter) != Some(own) {
            keyed.push((parameter, look.key(parameter, own).ok_or(UNAVAILABLE)?));
        }
    }
    store(doc, selected, &look, writes, keyed)
}

pub(super) fn key_edit(
    doc: &Document,
    selected: ClipId,
    field: Field,
    at: TimeCode,
    interpolation: Option<KeyframeInterpolation>,
) -> Result<Vec<Operation>, String> {
    let (_, look, parameter) = keyable(doc, selected, field, Some(at))?;
    let at = look.at.ok_or("Move the playhead over the clip")?;
    let keys = look.keys(parameter);
    let existing = keys.iter().find(|key| key.at == at);
    if let Some(interpolation) = interpolation {
        let key = *existing.ok_or("No keyframe here")?;
        if key.interpolation == interpolation {
            return Ok(Vec::new());
        }
        let key = Keyframe {
            interpolation,
            ..key
        };
        return store(doc, selected, &look, Vec::new(), vec![(parameter, key)]);
    }
    if let Some(key) = existing {
        if visible_keys(keys, look.length).len() == 1 {
            return store(
                doc,
                selected,
                &look,
                vec![(parameter, key.value)],
                Vec::new(),
            );
        }
        let rest = keys.iter().filter(|key| key.at != at).copied().collect();
        return animate(doc, selected, &look, Vec::new(), parameter, rest);
    }
    let mut writes = Vec::new();
    let value = if keys.is_empty() {
        if let Some(coarse) = field.coarse() {
            let (.., neutral) = look.limits(coarse).ok_or(UNAVAILABLE)?;
            if look.stored(coarse) != Some(neutral) {
                writes.push((coarse, neutral));
            }
        }
        look.value(field)
    } else {
        look.own(parameter)
    };
    let key = value
        .and_then(|value| look.key(parameter, value))
        .ok_or(UNAVAILABLE)?;
    store(doc, selected, &look, writes, vec![(parameter, key)])
}

fn keyable(
    doc: &Document,
    selected: ClipId,
    field: Field,
    at: Option<TimeCode>,
) -> Result<(&Clip, Look<'_>, &'static str), String> {
    let parameter = field.parameter().ok_or(UNAVAILABLE)?;
    let clip = doc.clip(selected).ok_or("Missing clip")?;
    let look = look(doc, clip, field, at).ok_or(UNAVAILABLE)?;
    Ok((clip, look, parameter))
}

fn picked(
    clip: &Clip,
    look: &Look<'_>,
    keys: &[Keyframe],
    frames: &[TimeCode],
) -> Result<Vec<usize>, String> {
    if frames.is_empty() || !frames.is_sorted_by(|a, b| a < b) {
        return Err("Select keyframes in time order".into());
    }
    frames
        .iter()
        .map(|frame| {
            frame
                .checked_sub(clip.timeline_start)
                .filter(|at| (TimeCode::ZERO..look.length).contains(at))
                .and_then(|at| keys.binary_search_by_key(&at, |key| key.at).ok())
                .ok_or_else(|| "No keyframe here".into())
        })
        .collect()
}

fn shifted(key: Keyframe, by: TimeCode, length: TimeCode) -> Result<Keyframe, String> {
    let at = key
        .at
        .checked_add(by)
        .filter(|at| (TimeCode::ZERO..length).contains(at))
        .ok_or("Keyframes must stay inside the clip")?;
    Ok(Keyframe { at, ..key })
}

fn animate(
    doc: &Document,
    clip: ClipId,
    look: &Look<'_>,
    writes: Vec<(&'static str, i64)>,
    parameter: &str,
    keyframes: Vec<Keyframe>,
) -> Result<Vec<Operation>, String> {
    if !keyframes.is_sorted_by(|a, b| a.at < b.at) {
        return Err("Another keyframe is in the way".into());
    }
    let (mut operations, target) = prepare(doc, clip, look, writes)?;
    operations.push(target.curve(clip, parameter, keyframes));
    Ok(operations)
}

pub(super) fn gain_point(
    doc: &Document,
    selected: ClipId,
    from: TimeCode,
    to: TimeCode,
    value: i64,
) -> Result<AutomationCurve, String> {
    let (clip, look, parameter) = keyable(doc, selected, Field::Gain, Some(from))?;
    let mut keys = look.keys(parameter).to_vec();
    let mut key = look
        .key(parameter, value)
        .ok_or("Keep the keyframe inside the clip")?;
    if !look.allows(parameter, value) {
        return Err(OUT_OF_RANGE.into());
    }
    let position = keys.binary_search_by_key(&key.at, |k| k.at);
    key.at = to
        .checked_sub(clip.timeline_start)
        .filter(|at| (TimeCode::ZERO..look.length).contains(at))
        .ok_or("Keep the keyframe inside the clip")?;
    match position {
        Ok(i) => keys[i] = key,
        Err(i) => keys.insert(i, key),
    }
    if !keys.is_sorted_by(|a, b| a.at < b.at) {
        return Err("Another keyframe is in the way".into());
    }
    Ok(AutomationCurve {
        keyframes: keys,
        motion: None,
    })
}

pub(super) fn move_keys(
    doc: &Document,
    selected: ClipId,
    field: Field,
    frames: &[TimeCode],
    delta: i64,
) -> Result<Vec<Operation>, String> {
    let (clip, look, parameter) = keyable(doc, selected, field, None)?;
    let mut keys = look.keys(parameter).to_vec();
    let indexes = picked(clip, &look, &keys, frames)?;
    if delta == 0 {
        return Ok(Vec::new());
    }
    for index in indexes {
        keys[index] = shifted(keys[index], TimeCode(delta), look.length)?;
    }
    animate(doc, selected, &look, Vec::new(), parameter, keys)
}

pub(super) fn copy_keys(
    doc: &Document,
    selected: ClipId,
    field: Field,
    frames: &[TimeCode],
) -> Result<CopiedKeys, String> {
    let (clip, look, parameter) = keyable(doc, selected, field, None)?;
    let keys = look.keys(parameter);
    let indexes = picked(clip, &look, keys, frames)?;
    let first = keys[indexes[0]].at;
    Ok(CopiedKeys {
        field,
        coarse: field
            .coarse()
            .and_then(|name| look.stored(name))
            .unwrap_or(0),
        keys: indexes
            .into_iter()
            .map(|index| Keyframe {
                at: TimeCode(keys[index].at.0 - first.0),
                ..keys[index]
            })
            .collect(),
    })
}

pub(super) fn paste_keys(
    doc: &Document,
    selected: ClipId,
    field: Field,
    at: TimeCode,
    copied: &CopiedKeys,
) -> Result<Vec<Operation>, String> {
    if field != copied.field {
        return Err("Copied keyframes belong to another property".into());
    }
    let (_, look, parameter) = keyable(doc, selected, field, Some(at))?;
    let at = look.at.ok_or("Move the playhead over the clip")?;
    let mut keys = look.keys(parameter).to_vec();
    let mut writes = Vec::new();
    let mut coarse = copied.coarse;
    if let Some(name) = field.coarse() {
        let current = look.stored(name).ok_or(UNAVAILABLE)?;
        if !keys.is_empty() {
            coarse = current;
        } else if current != coarse {
            writes.push((name, coarse));
        }
    }
    for key in &copied.keys {
        let mut key = shifted(*key, at, look.length)?;
        if field == Field::Scale {
            let product = key.value * copied.coarse;
            if product % coarse != 0 {
                return Err("Copied scale has no exact match on this clip".into());
            }
            key.value = product / coarse;
        } else {
            key.value += (copied.coarse - coarse) * 100;
        }
        if !look.allows(parameter, key.value) {
            return Err(OUT_OF_RANGE.into());
        }
        keys.push(key);
    }
    keys.sort_by_key(|key| key.at);
    animate(doc, selected, &look, writes, parameter, keys)
}

fn store(
    doc: &Document,
    clip: ClipId,
    look: &Look<'_>,
    writes: Vec<(&'static str, i64)>,
    keyed: Vec<(&'static str, Keyframe)>,
) -> Result<Vec<Operation>, String> {
    if writes.is_empty() && keyed.is_empty() {
        return Ok(Vec::new());
    }
    let (mut operations, target) = prepare(doc, clip, look, writes)?;
    for (name, key) in keyed {
        let mut keys = look.keys(name).to_vec();
        match keys.binary_search_by_key(&key.at, |key| key.at) {
            Ok(index) => keys[index] = key,
            Err(index) => keys.insert(index, key),
        }
        operations.push(target.curve(clip, name, keys));
    }
    Ok(operations)
}

pub(super) fn next_effect_id(doc: &Document) -> Result<EffectId, &'static str> {
    doc.every_clip()
        .flat_map(|clip| &clip.effects)
        .map(|effect| effect.id.0)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .map(EffectId)
        .ok_or("No effect IDs left")
}

fn prepare(
    doc: &Document,
    clip: ClipId,
    look: &Look<'_>,
    writes: Vec<(&'static str, i64)>,
) -> Result<(Vec<Operation>, Target), String> {
    let mut operations = Vec::new();
    let (name, effect) = match look.storage {
        Storage::Effect(name, effect) => (name, effect),
        Storage::Gain(found) => {
            for (_, value) in writes {
                if found.audio_gain_curve.is_some() {
                    operations.push(Operation::SetClipGainEnvelope { clip, curve: None });
                }
                operations.push(Operation::SetClipAudio {
                    clip,
                    gain_tenth_db: i32::try_from(value).map_err(|_| OUT_OF_RANGE)?,
                    fade_in_frames: found.audio_fade_in_frames,
                    fade_out_frames: found.audio_fade_out_frames,
                });
            }
            return Ok((operations, Target::Gain));
        }
    };
    let effect = if let Some(effect) = effect {
        for (name, value) in writes {
            if effect.keyframes.contains_key(name) {
                operations.push(Operation::ClearEffectKeyframes {
                    clip,
                    effect: effect.id,
                    name: name.into(),
                });
            }
            operations.push(Operation::SetEffectParam {
                clip,
                effect: effect.id,
                name: name.into(),
                value: ParamValue::Integer(value),
            });
        }
        effect.id
    } else {
        let id = next_effect_id(doc)?;
        let descriptor = effect_descriptor(name).ok_or(UNAVAILABLE)?;
        let parameters = descriptor
            .parameters
            .iter()
            .map(|p| (p.name, p.neutral))
            .chain(writes)
            .map(|(name, value)| (name.to_owned(), ParamValue::Integer(value)))
            .collect();
        operations.push(Operation::AddEffect {
            clip,
            effect: Effect {
                id,
                name: name.into(),
                parameters,
                keyframes: Default::default(),
                enabled: true,
                enabled_curve: None,
            },
        });
        id
    };
    Ok((operations, Target::Effect(effect)))
}

fn shape(doc: &Document, clip: &Clip, field: Field, value: i64) -> Result<Vec<Operation>, String> {
    let current = fade(doc, clip, field).ok_or(UNAVAILABLE)?;
    let mut fades = [clip.audio_fade_in_frames, clip.audio_fade_out_frames];
    fades[usize::from(field == Field::FadeOut)] = TimeCode(value);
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
        gain_tenth_db: clip.audio_gain_tenth_db,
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
        AssetId, AudioEdit, Command, FreezeFrame, MediaAsset, MotionFollower, MotionSample,
        MotionTarget, MotionTrack, ParentLink, ParentOffset, Placement, SampleGain, SolidColor,
        TrackMotion,
        undo::{History, RetentionPolicy, RoleBounds},
    };

    const NOW: TimeCode = TimeCode(25);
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
        let operations = plan(doc, clip, field, value, other, NOW).unwrap();
        assert!(!operations.is_empty(), "{field:?} {value}");
        let mut history =
            History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        history.execute(Command::DoBatch(operations)).unwrap();
        let edited = history.document().as_ref().clone();
        edited.validate().unwrap();
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), doc);
        assert_eq!(read(&edited, clip, field, NOW), Some(value), "{field:?}");
        if field == X {
            assert_eq!(read(&edited, clip, Y, NOW), Some(other));
        }
        assert_eq!(plan(&edited, clip, field, value, other, NOW), Ok(vec![]));
        edited
    }

    fn retime(
        doc: &Document,
        clip: ClipId,
        field: Field,
        from: TimeCode,
        to: TimeCode,
    ) -> Result<Vec<Operation>, String> {
        let delta = to.checked_sub(from).ok_or(OUT_OF_RANGE)?;
        move_keys(doc, clip, field, &[from], delta.0)
    }

    fn unavailable(doc: &Document, clip: ClipId, fields: &[Field]) {
        doc.validate().unwrap();
        for &field in fields {
            assert_eq!(read(doc, clip, field, NOW), None, "{field:?}");
            assert!(plan(doc, clip, field, 0, 0, NOW).is_err(), "{field:?}");
            assert!(keys(doc, clip, field, NOW).is_none(), "{field:?}");
            assert!(key_edit(doc, clip, field, NOW, None).is_err(), "{field:?}");
            assert!(retime(doc, clip, field, NOW, NOW).is_err(), "{field:?}");
            assert!(copy_keys(doc, clip, field, &[NOW]).is_err(), "{field:?}");
            assert_eq!(segment(doc, clip, field, NOW), None, "{field:?}");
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
            assert_eq!(read(&doc, VIDEO, field, NOW), Some(neutral), "{field:?}");
            assert_eq!(plan(&doc, VIDEO, field, neutral, 0, NOW), Ok(vec![]));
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
        assert_eq!(read(&raised, VIDEO, X, NOW), Some(1_234));
        assert_eq!(plan(&raised, VIDEO, X, 1_234, 90, NOW).unwrap().len(), 1);
        assert_eq!(plan(&raised, VIDEO, X, 1_235, 89, NOW).unwrap().len(), 1);
        assert!(plan(&raised, VIDEO, X, 0, 10_001, NOW).is_err());
        assert!(plan(&raised, VIDEO, X, -10_001, 0, NOW).is_err());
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
            assert_eq!(read(&doc, VIDEO, X, NOW), Some(now));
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
            assert_eq!(read(&doc, VIDEO, Scale, NOW), Some(now));
            assert_eq!(plan(&doc, VIDEO, Scale, now, 0, NOW), Ok(vec![]));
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
        assert_eq!(read(&doc, VIDEO, Scale, NOW), Some(fine));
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
        animated.keyframes.insert("x_percent".into(), curve(0));
        cases.push(with(vec![animated]));
        let mut fitted = plain();
        let mut moving = curve(0);
        moving
            .fit_motion(Default::default(), TimeCode(60), TimeCode(60))
            .unwrap();
        fitted
            .keyframes
            .insert("rotation_centidegrees".into(), moving);
        cases.push(with(vec![fitted]));
        let mut excessive = effect(7, "transform", &[("x_percent", 50)]);
        excessive
            .keyframes
            .insert("x_basis_points".into(), curve(5_001));
        cases.push(with(vec![excessive]));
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
        let mut blinking = effect(7, "opacity", &[]);
        blinking.enabled_curve = Some(curve(1));
        let doc = with(vec![
            blinking,
            effect(8, "crop", &[]),
            effect(9, "crop", &[]),
        ]);
        unavailable(&doc, VIDEO, &[Opacity, Left, Right, Top, Bottom]);
        edit(&doc, VIDEO, Rotation, 9_000, 0);
        let mut closing = effect(8, "crop", &[]);
        let mut moving = curve(5);
        moving
            .fit_motion(Default::default(), TimeCode(60), TimeCode(60))
            .unwrap();
        closing.keyframes.insert("left_percent".into(), moving);
        let doc = with(vec![closing]);
        unavailable(&doc, VIDEO, &[Left, Right, Top, Bottom]);
        edit(&doc, VIDEO, Opacity, 40, 0);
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
            assert_eq!(read(&doc, AUDIO, field, NOW), Some(now));
            assert_eq!(plan(&doc, AUDIO, field, now, 0, NOW), Ok(vec![]));
            let edited = edit(&doc, AUDIO, field, value, 0);
            for other in SOUND.into_iter().filter(|other| *other != field) {
                assert_eq!(
                    read(&edited, AUDIO, other, NOW),
                    read(&doc, AUDIO, other, NOW)
                );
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
            assert!(
                plan(&doc, AUDIO, field, value, 0, NOW).is_err(),
                "{field:?}"
            );
        }
        doc.tracks[1].clips[0].audio_gain_curve = Some(Box::new(curve(-100)));
        assert_eq!(read(&doc, AUDIO, Gain, NOW), Some(-100));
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
        edit(&slow, AUDIO, Gain, -60, 0);
        edit(&slow, AUDIO, FadeOut, 15, 0);
        slow.tracks[1].clips[0].audio_gain_curve = Some(Box::new(curve(-100)));
        assert_eq!(
            key_frame(&slow, AUDIO, Gain, 0),
            Some(slow.tracks[1].clips[0].timeline_start)
        );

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
                assert!(
                    plan(&doc, VIDEO, field, value, 0, NOW).is_err(),
                    "{field:?}"
                );
            }
        }
    }

    fn saved(doc: &Document, operations: Result<Vec<Operation>, String>) -> Document {
        let operations = operations.unwrap();
        assert!(!operations.is_empty());
        let mut history =
            History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
        history.execute(Command::DoBatch(operations)).unwrap();
        let edited = history.document().as_ref().clone();
        edited.validate().unwrap();
        history.execute(Command::Undo).unwrap();
        assert_eq!(history.document().as_ref(), doc);
        edited
    }

    fn home(field: Field) -> ClipId {
        if SOUND.contains(&field) { AUDIO } else { VIDEO }
    }

    fn toggle(doc: &Document, field: Field, at: i64) -> Document {
        saved(doc, key_edit(doc, home(field), field, TimeCode(at), None))
    }

    fn set(doc: &Document, field: Field, value: i64, other: i64, at: i64) -> Document {
        let clip = home(field);
        let edited = saved(doc, plan(doc, clip, field, value, other, TimeCode(at)));
        assert_eq!(read(&edited, clip, field, TimeCode(at)), Some(value));
        edited
    }

    fn values(doc: &Document, field: Field) -> Vec<Option<i64>> {
        (10..70)
            .map(|at| read(doc, home(field), field, TimeCode(at)))
            .collect()
    }

    fn stored(doc: &Document, field: Field) -> Vec<(i64, i64, KeyframeInterpolation)> {
        keys(doc, home(field), field, NOW)
            .unwrap()
            .keys
            .iter()
            .map(|key| (key.at.0, key.value, key.interpolation))
            .collect()
    }

    #[test]
    fn keys_animate_every_field_and_the_last_one_leaves_its_value() {
        use KeyframeInterpolation::{EaseIn, Hold, Linear};
        let doc = linked();
        for (field, neutral, value) in [
            (X, 0, 2_000),
            (Y, 0, -2_000),
            (Scale, 10_000, 20_000),
            (Rotation, 0, 9_000),
            (Opacity, 100, 20),
            (Left, 0, 40),
            (Right, 0, 40),
            (Top, 0, 40),
            (Bottom, 0, 40),
            (Gain, 0, -200),
        ] {
            let clip = home(field);
            let empty = keys(&doc, clip, field, TimeCode(20)).unwrap();
            assert_eq!((empty.at, empty.keys), (TimeCode(10), &[][..]));
            let one = toggle(&doc, field, 20);
            assert_eq!(stored(&one, field), [(10, neutral, Linear)]);
            assert_eq!(values(&one, field), values(&doc, field));
            let other = if field == X { 0 } else { i64::MAX };
            let two = set(&one, field, value, other, 40);
            assert_eq!(
                stored(&two, field),
                [(10, neutral, Linear), (30, value, Linear)]
            );
            let middle = i64::midpoint(neutral, value);
            for (at, shown) in [
                (10, neutral),
                (20, neutral),
                (30, middle),
                (40, value),
                (69, value),
            ] {
                assert_eq!(read(&two, clip, field, TimeCode(at)), Some(shown));
                assert_eq!(
                    plan(&two, clip, field, shown, other, TimeCode(at)),
                    Ok(vec![])
                );
            }
            let three = toggle(&two, field, 30);
            assert_eq!(values(&three, field), values(&two, field));
            assert_eq!(toggle(&three, field, 30), two);

            let held = key_edit(&two, clip, field, TimeCode(20), Some(Hold));
            let held = saved(&two, held);
            assert_eq!(read(&held, clip, field, TimeCode(39)), Some(neutral));
            assert_eq!(
                key_edit(&held, clip, field, TimeCode(20), Some(Hold)),
                Ok(vec![])
            );
            assert!(key_edit(&held, clip, field, TimeCode(21), Some(EaseIn)).is_err());
            let split = toggle(&held, field, 30);
            assert_eq!(values(&split, field), values(&held, field));

            let last = toggle(&two, field, 20);
            let still = toggle(&last, field, 40);
            assert!(stored(&still, field).is_empty());
            assert_eq!(values(&still, field), vec![Some(value); 60]);
            let clip = still.clip(clip).unwrap();
            assert!(
                clip.effects
                    .iter()
                    .all(|effect| effect.keyframes.is_empty())
            );
            assert_eq!(clip.audio_gain_curve, None);
        }
    }

    #[test]
    fn position_keys_only_the_changed_animated_axis() {
        let vertical = toggle(&linked(), Y, 20);
        let offset = set(&vertical, X, 100, i64::MIN, 0);
        assert_eq!(stored(&offset, Y), stored(&vertical, Y));
        assert_eq!(read(&offset, VIDEO, X, TimeCode(0)), Some(100));

        let doc = toggle(&linked(), X, 20);
        let moved = set(&doc, X, 500, 700, 50);
        assert_eq!(stored(&moved, X).len(), 2);
        assert!(stored(&moved, Y).is_empty());
        assert_eq!(values(&moved, Y), vec![Some(700); 60]);

        let both = toggle(&moved, Y, 20);
        let raised = set(&both, X, 500, 900, 60);
        assert_eq!(stored(&raised, X), stored(&both, X));
        assert_eq!(stored(&raised, Y).len(), 2);
        let corner = set(&both, X, -100, -200, 30);
        assert_eq!(read(&corner, VIDEO, Y, TimeCode(30)), Some(-200));
        assert_eq!((stored(&corner, X).len(), stored(&corner, Y).len()), (3, 2));
        let operations = plan(&both, VIDEO, X, -100, 10_001, TimeCode(30));
        assert!(operations.is_err());
    }

    #[test]
    fn changing_a_key_keeps_its_shape_its_neighbours_and_keys_outside_the_clip() {
        let bezier = KeyframeInterpolation::Bezier {
            x1: 20,
            y1: 40,
            x2: 60,
            y2: 80,
        };
        let key = |at, value| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: bezier,
            tangent_in: at + 1,
            tangent_out: at + 2,
        };
        let mut doc = with(vec![effect(7, "transform", &[])]);
        let curves = &mut doc.tracks[0].clips[0].effects[0].keyframes;
        let original = vec![key(-5, -900), key(0, 0), key(30, 900), key(80, 1_800)];
        for name in ["rotation_centidegrees", "x_basis_points"] {
            curves.insert(
                name.into(),
                AutomationCurve {
                    keyframes: original.clone(),
                    motion: None,
                },
            );
        }
        assert_eq!(key_frame(&doc, VIDEO, Rotation, 0), Some(TimeCode(10)));
        assert_eq!(key_frame(&doc, VIDEO, Rotation, 1), Some(TimeCode(40)));
        assert_eq!(key_frame(&doc, VIDEO, Rotation, 2), None);
        let edited = set(&doc, Rotation, 450, 0, 40);
        let mut expected = doc.clone();
        let curves = &mut expected.tracks[0].clips[0].effects[0].keyframes;
        let keys = &mut curves.get_mut("rotation_centidegrees").unwrap().keyframes;
        keys[2].value = 450;
        assert_eq!(edited, expected);

        let eased = key_edit(
            &edited,
            VIDEO,
            Rotation,
            TimeCode(40),
            Some(KeyframeInterpolation::EaseOut),
        );
        let eased = saved(&edited, eased);
        let curves = &mut expected.tracks[0].clips[0].effects[0].keyframes;
        let keys = &mut curves.get_mut("rotation_centidegrees").unwrap().keyframes;
        keys[2].interpolation = KeyframeInterpolation::EaseOut;
        assert_eq!(eased, expected);
    }

    fn shaped() -> Document {
        let curve = AutomationCurve {
            keyframes: [(-5, -900), (0, 0), (30, 900), (45, 300), (80, 1_800)]
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: BEZIER,
                    tangent_in: at + 1,
                    tangent_out: at + 2,
                })
                .into(),
            motion: None,
        };
        let mut turning = effect(7, "transform", &[]);
        for name in ["rotation_centidegrees", "y_basis_points"] {
            turning.keyframes.insert(name.into(), curve.clone());
        }
        with(vec![effect(3, "brightness", &[("percent", 10)]), turning])
    }

    const BEZIER: KeyframeInterpolation = KeyframeInterpolation::Bezier {
        x1: 100,
        y1: 0,
        x2: 155,
        y2: 255,
    };

    #[test]
    fn retiming_a_key_moves_only_its_frame_and_the_motion_follows() {
        let doc = shaped();
        let shown = |doc: &Document, at| read(doc, VIDEO, Rotation, TimeCode(at)).unwrap();
        let operations = retime(&doc, VIDEO, Rotation, TimeCode(40), TimeCode(30));
        assert!(matches!(
            operations.as_deref(),
            Ok([Operation::SetEffectKeyframes {
                clip: VIDEO,
                effect: EffectId(7),
                ..
            }])
        ));
        let moved = saved(&doc, operations);
        let mut expected = doc.clone();
        let curves = &mut expected.tracks[0].clips[0].effects[1].keyframes;
        let keys = &mut curves.get_mut("rotation_centidegrees").unwrap().keyframes;
        keys[2].at = TimeCode(20);
        assert_eq!(moved, expected);
        assert_eq!((shown(&doc, 25), shown(&doc, 40)), (450, 900));
        assert_eq!((shown(&moved, 20), shown(&moved, 30)), (450, 900));
        assert!(shown(&moved, 15) < 225 && shown(&moved, 25) > 675);
        for at in 55..70 {
            assert_eq!(shown(&moved, at), shown(&doc, at));
        }
        assert_eq!(values(&moved, Y), values(&doc, Y));
        for (from, to) in [(40, 11), (40, 54), (10, 39), (55, 69)] {
            let moved = retime(&doc, VIDEO, Rotation, TimeCode(from), TimeCode(to));
            assert_eq!(shown(&saved(&doc, moved), to), shown(&doc, from));
        }
        for field in KEYABLE {
            let other = if field == X { 0 } else { i64::MAX };
            let (value, end) = if field == Scale { (200, 100) } else { (20, 40) };
            let clip = home(field);
            let doc = set(&toggle(&linked(), field, 20), field, value, other, 40);
            let doc = set(&doc, field, end, other, 60);
            let moved = saved(&doc, retime(&doc, clip, field, TimeCode(60), TimeCode(50)));
            assert_eq!(
                read(&moved, clip, field, TimeCode(45)),
                Some(i64::midpoint(value, end))
            );
            assert_eq!(read(&moved, clip, field, TimeCode(50)), Some(end));
        }
    }

    #[test]
    fn retiming_needs_a_visible_key_and_a_free_frame_in_the_clip() {
        let doc = shaped();
        let go = |from, to| retime(&doc, VIDEO, Rotation, TimeCode(from), TimeCode(to));
        for at in [10, 40, 55] {
            assert_eq!(go(at, at), Ok(vec![]));
            for to in [i64::MIN, 5, 9, 70, 90, i64::MAX] {
                assert!(go(at, to).is_err(), "{at} {to}");
            }
        }
        for (from, to) in [(40, 10), (40, 55), (40, 56), (10, 40), (10, 41), (55, 39)] {
            assert!(go(from, to).is_err(), "{from} {to}");
        }
        for from in [i64::MIN, 5, 9, 11, 39, 70, 90, i64::MAX] {
            assert!(go(from, from).is_err(), "{from}");
            assert!(go(from, 30).is_err(), "{from}");
        }
        for field in [X, Opacity, Left, Gain] {
            assert!(retime(&doc, VIDEO, field, TimeCode(40), TimeCode(30)).is_err());
        }
    }

    fn turning(doc: &mut Document) -> &mut Vec<Keyframe> {
        let curves = &mut doc.tracks[0].clips[0].effects[1].keyframes;
        &mut curves.get_mut("rotation_centidegrees").unwrap().keyframes
    }

    #[test]
    fn a_sparse_group_moves_as_a_unit_around_the_keys_left_behind() {
        let doc = shaped();
        for (frames, delta) in [
            (&[10, 55][..], 14),
            (&[10, 55], 1),
            (&[40, 55], -15),
            (&[40, 55], 14),
            (&[10, 40, 55], 14),
        ] {
            let chosen: Vec<_> = frames.iter().copied().map(TimeCode).collect();
            let moved = saved(&doc, move_keys(&doc, VIDEO, Rotation, &chosen, delta));
            let mut expected = doc.clone();
            for key in turning(&mut expected) {
                if frames.contains(&(key.at.0 + 10)) {
                    key.at.0 += delta;
                }
            }
            assert_eq!(moved, expected, "{frames:?} {delta}");
            assert_eq!(move_keys(&doc, VIDEO, Rotation, &chosen, 0), Ok(vec![]));
        }
    }

    #[test]
    fn group_moves_refuse_bad_selections_and_any_blocked_key() {
        let doc = shaped();
        let go = |frames: &[i64], delta| {
            let frames: Vec<_> = frames.iter().copied().map(TimeCode).collect();
            move_keys(&doc, VIDEO, Rotation, &frames, delta)
        };
        for (frames, delta) in [
            (&[10, 55][..], 15),
            (&[10, 55], -1),
            (&[10, 40], 15),
            (&[10, 40], 16),
            (&[40, 55], -30),
            (&[40, 55], -31),
            (&[40, 55], 15),
            (&[40, 55], i64::MIN),
            (&[40, 55], i64::MAX),
        ] {
            assert!(go(frames, delta).is_err(), "{frames:?} {delta}");
        }
        for frames in [
            &[][..],
            &[40, 40],
            &[55, 40],
            &[40, 41],
            &[5, 40],
            &[40, 90],
            &[i64::MIN, 40],
            &[40, i64::MAX],
        ] {
            assert!(go(frames, 0).is_err(), "{frames:?}");
            assert!(go(frames, 1).is_err(), "{frames:?}");
            let frames: Vec<_> = frames.iter().copied().map(TimeCode).collect();
            assert!(copy_keys(&doc, VIDEO, Rotation, &frames).is_err());
        }
    }

    #[test]
    fn pasted_keys_keep_their_shape_and_leave_the_others_alone() {
        let doc = shaped();
        let copied = copy_keys(&doc, VIDEO, Rotation, &[TimeCode(40), TimeCode(55)]).unwrap();
        assert_eq!(
            [0, 1, 2].map(|i| copied.offset(i)),
            [Some(TimeCode(0)), Some(TimeCode(15)), None]
        );
        let go = |at| paste_keys(&doc, VIDEO, Rotation, TimeCode(at), &copied);
        let pasted = saved(&doc, go(30));
        let mut expected = doc.clone();
        let keys = turning(&mut expected);
        let [first, second] = [keys[2], keys[3]];
        keys.insert(
            2,
            Keyframe {
                at: TimeCode(20),
                ..first
            },
        );
        keys.insert(
            4,
            Keyframe {
                at: TimeCode(35),
                ..second
            },
        );
        assert_eq!(pasted, expected);
        for at in [i64::MIN, 9, 10, 25, 40, 55, 69, 70, i64::MAX] {
            assert!(go(at).is_err(), "{at}");
        }
        assert!(paste_keys(&doc, VIDEO, Y, TimeCode(30), &copied).is_err());
        assert!(paste_keys(&doc, AUDIO, Rotation, TimeCode(30), &copied).is_err());
    }

    const LANES: [(Field, &str); 2] = [(Left, "left_percent"), (Gain, "")];

    fn bent(at: i64, value: i64) -> Keyframe {
        Keyframe {
            at: TimeCode(at),
            value,
            interpolation: BEZIER,
            tangent_in: at + 1,
            tangent_out: at + 2,
        }
    }

    fn lane((field, name): (Field, &str), keyframes: Vec<Keyframe>) -> Document {
        let curve = AutomationCurve {
            keyframes,
            motion: None,
        };
        if field != Gain {
            let mut crop = effect(7, "crop", &[]);
            crop.keyframes.insert(name.into(), curve);
            return with(vec![crop]);
        }
        let mut doc = linked();
        doc.tracks[1].clips[0].audio_gain_curve = Some(Box::new(curve));
        doc.validate().unwrap();
        doc
    }

    #[test]
    fn crop_and_gain_keys_move_copy_and_paste_as_groups() {
        let frames = |frames: &[i64]| -> Vec<_> { frames.iter().copied().map(TimeCode).collect() };
        for target in LANES {
            let field = target.0;
            let clip = home(field);
            let [a, b, c] = [bent(0, 0), bent(30, 40), bent(45, 10)];
            let at = |key: Keyframe, at| Keyframe {
                at: TimeCode(at),
                ..key
            };
            let doc = lane(target, vec![a, b, c]);
            let go = |chosen: &[i64], by| move_keys(&doc, clip, field, &frames(chosen), by);
            assert_eq!(
                saved(&doc, go(&[10, 55], 14)),
                lane(target, vec![at(a, 14), b, at(c, 59)])
            );
            assert_eq!(go(&[10, 55], 0), Ok(vec![]));
            for (chosen, by) in [
                (&[40][..], 15),
                (&[40], -30),
                (&[40], 16),
                (&[10, 55], 15),
                (&[10, 55], -1),
                (&[11], 1),
                (&[55, 10], 1),
            ] {
                assert!(go(chosen, by).is_err(), "{field:?} {chosen:?} {by}");
            }

            let copied = copy_keys(&doc, clip, field, &frames(&[40, 55])).unwrap();
            assert_eq!(copied.offset(1), Some(TimeCode(15)));
            let paste = |doc: &Document, to| paste_keys(doc, clip, field, TimeCode(to), &copied);
            assert_eq!(
                saved(&doc, paste(&doc, 15)),
                lane(target, vec![a, at(b, 5), at(c, 20), b, c])
            );
            let fresh = saved(&linked(), paste(&linked(), 54));
            assert_eq!(
                keys(&fresh, clip, field, NOW).unwrap().keys,
                [at(b, 44), at(c, 59)]
            );
            for to in [9, 10, 25, 55, 70] {
                assert!(paste(&doc, to).is_err(), "{field:?} {to}");
            }
            assert!(paste(&linked(), 55).is_err());
            let other = if field == Left { Right } else { Left };
            let wrong = paste_keys(&linked(), home(other), other, TimeCode(20), &copied);
            assert!(wrong.is_err());
        }
    }

    #[test]
    fn crop_and_gain_keys_take_any_timing_and_stay_in_range() {
        use KeyframeInterpolation::{Hold, Linear};
        for target in LANES {
            let field = target.0;
            let clip = home(field);
            let doc = lane(target, vec![bent(0, 0), bent(30, 40)]);
            let first = TimeCode(10);
            assert_eq!(
                segment(&doc, clip, field, NOW),
                Some((first, TimeCode(40), BEZIER))
            );
            assert_eq!(key_frame(&doc, clip, field, 1), Some(TimeCode(40)));
            assert_eq!(key_frame(&doc, clip, field, 2), None);
            let timed = |timing| saved(&doc, key_edit(&doc, clip, field, first, Some(timing)));
            let middle = |doc: &Document| read(doc, clip, field, NOW).unwrap();
            assert_eq!(middle(&timed(Hold)), 0);
            assert_eq!(middle(&timed(Linear)), 20);
            assert!(key_edit(&doc, clip, field, NOW, Some(Hold)).is_err());

            let (low, high) = if field == Gain { (-600, 120) } else { (0, 45) };
            for value in [low, high] {
                let edited = set(&doc, field, value, 0, 40);
                assert_eq!(
                    edited,
                    lane(
                        target,
                        vec![
                            bent(0, 0),
                            Keyframe {
                                value,
                                ..bent(30, 40)
                            }
                        ]
                    )
                );
            }
            for value in [i64::MIN, low - 1, high + 1, i64::MAX] {
                assert!(plan(&doc, clip, field, value, 0, NOW).is_err());
            }
            for at in [i64::MIN, 9, 70, i64::MAX].map(TimeCode) {
                assert_eq!(read(&doc, clip, field, at), None);
                assert!(plan(&doc, clip, field, 30, 0, at).is_err());
                assert!(key_edit(&doc, clip, field, at, None).is_err());
                assert!(key_edit(&linked(), clip, field, at, None).is_err());
            }
        }
    }

    #[test]
    fn gain_keys_leave_the_level_and_fades_alone_until_the_last_is_removed() {
        let mut doc = linked();
        let clip = &mut doc.tracks[1].clips[0];
        clip.audio_gain_tenth_db = -35;
        clip.audio_fade_in_frames = TimeCode(6);
        clip.audio_fade_out_frames = TimeCode(9);
        doc.validate().unwrap();
        for at in [0, 25, 90] {
            assert!(matches!(
                plan(&doc, AUDIO, Gain, 20, 0, TimeCode(at)).as_deref(),
                Ok([Operation::SetClipAudio {
                    gain_tenth_db: 20,
                    fade_in_frames: TimeCode(6),
                    fade_out_frames: TimeCode(9),
                    ..
                }])
            ));
        }
        let keyed = |keys: &[(i64, i64)]| {
            let mut curve = curve(0);
            curve.keyframes = keys
                .iter()
                .map(|&(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    ..curve.keyframes[0]
                })
                .collect();
            let mut doc = doc.clone();
            doc.tracks[1].clips[0].audio_gain_curve = Some(Box::new(curve));
            doc
        };
        let one = toggle(&doc, Gain, 20);
        assert_eq!(one, keyed(&[(10, -35)]));
        assert_eq!(values(&one, Gain), values(&doc, Gain));
        assert_eq!(toggle(&one, Gain, 20), doc);
        let two = set(&one, Gain, -235, 0, 40);
        assert_eq!(two, keyed(&[(10, -35), (30, -235)]));
        assert_eq!(read(&two, AUDIO, Gain, TimeCode(30)), Some(-135));
        let last = toggle(&two, Gain, 20);
        assert_eq!(last, keyed(&[(30, -235)]));
        let mut still = doc.clone();
        still.tracks[1].clips[0].audio_gain_tenth_db = -235;
        assert_eq!(toggle(&last, Gain, 40), still);
    }

    #[test]
    fn crop_keys_outside_the_clip_survive_edits_and_go_with_the_last_visible_key() {
        let left = LANES[0];
        let [before, first, last, after] = [bent(-5, 5), bent(0, 0), bent(30, 40), bent(80, 45)];
        let doc = lane(left, vec![before, first, last, after]);
        assert_eq!(key_frame(&doc, VIDEO, Left, 0), Some(TimeCode(10)));
        let one = toggle(&doc, Left, 10);
        assert_eq!(one, lane(left, vec![before, last, after]));
        let still = toggle(&one, Left, 40);
        assert_eq!(
            still,
            with(vec![effect(7, "crop", &[("left_percent", 40)])])
        );

        let held = lane(left, vec![bent(60, 12), after]);
        assert_eq!(values(&held, Left), vec![Some(12); 60]);
        assert!(stored(&held, Left).is_empty());
        assert_eq!(
            set(&held, Left, 20, 0, 30),
            with(vec![effect(7, "crop", &[("left_percent", 20)])])
        );
        let keyed = toggle(&held, Left, 20);
        assert_eq!(
            stored(&keyed, Left),
            [(10, 12, KeyframeInterpolation::Linear)]
        );
        let other = set(&doc, Right, 9, 0, 0);
        assert_eq!(stored(&other, Left), stored(&doc, Left));
        assert_eq!(values(&other, Right), vec![Some(9); 60]);
    }

    fn zoomed(name: &str, whole: i64, fine: &str, values: [i64; 2]) -> Document {
        let mut zoom = effect(7, "transform", &[(name, whole)]);
        let mut keys = curve(values[0]);
        keys.keyframes.push(Keyframe {
            at: TimeCode(20),
            value: values[1],
            ..keys.keyframes[0]
        });
        zoom.keyframes.insert(fine.into(), keys);
        with(vec![zoom])
    }

    #[test]
    fn pasted_values_match_exactly_across_whole_percentages_or_are_refused() {
        let scale = |whole, values| zoomed("scale_percent", whole, "scale_fine_hundredths", values);
        let shift = |whole, values| zoomed("x_percent", whole, "x_basis_points", values);
        let place = |doc: &Document, at| {
            let effects = &doc.clip(VIDEO).unwrap().effects;
            Placement::of(effects, TimeCode(at), doc.resolution)
        };
        let frames = [TimeCode(10), TimeCode(30)];
        for (field, from, to, fits) in [
            (
                Scale,
                scale(50, [8_000, 6_000]),
                scale(100, [500, 700]),
                true,
            ),
            (
                Scale,
                scale(100, [8_000, 6_000]),
                scale(50, [500, 700]),
                true,
            ),
            (
                Scale,
                scale(33, [3_333, 6_000]),
                scale(100, [500, 700]),
                false,
            ),
            (
                Scale,
                scale(100, [3_333, 6_000]),
                scale(400, [500, 700]),
                false,
            ),
            (
                Scale,
                scale(400, [10_000, 6_000]),
                scale(50, [500, 700]),
                false,
            ),
            (X, shift(50, [-1_000, 1_001]), shift(-20, [0, 1]), true),
            (X, shift(50, [-1_000, 5_000]), shift(-20, [0, 1]), false),
        ] {
            let copied = copy_keys(&from, VIDEO, field, &frames).unwrap();
            let bare = saved(
                &linked(),
                paste_keys(&linked(), VIDEO, field, TimeCode(45), &copied),
            );
            for at in 0..=20 {
                assert_eq!(place(&bare, 35 + at), place(&from, at), "{field:?} {at}");
            }
            let pasted = paste_keys(&to, VIDEO, field, TimeCode(45), &copied);
            assert_eq!(pasted.is_ok(), fits, "{field:?}");
            if fits {
                let pasted = saved(&to, pasted);
                for at in [0, 20] {
                    assert_eq!(place(&pasted, 35 + at), place(&from, at));
                    assert_eq!(place(&pasted, at), place(&to, at));
                }
            }
        }
    }

    #[test]
    fn a_segment_joins_the_two_visible_keys_around_a_frame() {
        let mut doc = shaped();
        let curves = &mut doc.tracks[0].clips[0].effects[1].keyframes;
        let keys = &mut curves.get_mut("rotation_centidegrees").unwrap().keyframes;
        keys[1].at = TimeCode(2);
        keys[2].interpolation = KeyframeInterpolation::Hold;
        doc.validate().unwrap();
        let first = Some((TimeCode(12), TimeCode(40), BEZIER));
        let second = Some((TimeCode(40), TimeCode(55), KeyframeInterpolation::Hold));
        for (at, expected) in [
            (i64::MIN, None),
            (9, None),
            (10, first),
            (12, first),
            (39, first),
            (40, second),
            (54, second),
            (55, second),
            (69, second),
            (70, None),
            (i64::MAX, None),
        ] {
            assert_eq!(segment(&doc, VIDEO, Rotation, TimeCode(at)), expected);
        }
        assert_eq!(segment(&doc, VIDEO, X, NOW), None);
        for visible in [1, 0] {
            let curves = &mut doc.tracks[0].clips[0].effects[1].keyframes;
            let keys = &mut curves.get_mut("rotation_centidegrees").unwrap().keyframes;
            keys.drain(1..keys.len() - 1 - visible);
            doc.validate().unwrap();
            assert_eq!(segment(&doc, VIDEO, Rotation, NOW), None, "{visible}");
        }
    }

    #[test]
    fn keys_belong_to_frames_inside_the_clip() {
        let doc = toggle(&linked(), Scale, 10);
        let doc = set(&doc, Scale, 5_000, 0, 69);
        assert_eq!(
            keys(&doc, VIDEO, Scale, TimeCode(69)).unwrap().keys.len(),
            2
        );
        for at in [i64::MIN, -1, 0, 9, 70, i64::MAX].map(TimeCode) {
            assert!(keys(&doc, VIDEO, Scale, at).is_none());
            assert!(keys(&doc, VIDEO, Opacity, at).is_none());
            assert_eq!(read(&doc, VIDEO, Scale, at), None);
            assert!(plan(&doc, VIDEO, Scale, 7_000, 0, at).is_err());
            for interpolation in [None, Some(KeyframeInterpolation::Hold)] {
                for field in [Scale, Opacity] {
                    assert!(key_edit(&doc, VIDEO, field, at, interpolation).is_err());
                }
            }
            assert_eq!(read(&doc, VIDEO, Rotation, at), Some(0));
            assert_eq!(
                set(&doc, Rotation, 90, 0, at.0),
                set(&doc, Rotation, 90, 0, 30)
            );
        }
        assert_eq!(framing(&doc, VIDEO), Some([100, 100, 10_000]));
    }

    #[test]
    fn keyed_values_combine_with_whole_percentages_without_moving_other_keys() {
        let mut shifted = effect(7, "transform", &[("x_percent", 50), ("scale_percent", 50)]);
        shifted
            .keyframes
            .insert("x_basis_points".into(), curve(-1_000));
        shifted
            .keyframes
            .insert("scale_fine_hundredths".into(), curve(8_000));
        let doc = with(vec![shifted]);
        assert_eq!(read(&doc, VIDEO, X, NOW), Some(4_000));
        assert_eq!(read(&doc, VIDEO, Scale, NOW), Some(4_000));
        let moved = set(&doc, X, 6_000, 0, 30);
        assert_eq!(read(&moved, VIDEO, X, TimeCode(10)), Some(4_000));
        let moved = set(&moved, Scale, 3_333, 0, 30);
        assert_eq!(read(&moved, VIDEO, Scale, TimeCode(10)), Some(4_000));
        for name in ["x_percent", "scale_percent"] {
            let effect = &moved.clip(VIDEO).unwrap().effects[0];
            assert_eq!(effect.static_integer_parameter(name), Some(50));
        }
        for (field, value) in [(X, -5_001), (Scale, 20_001)] {
            assert!(plan(&doc, VIDEO, field, value, 0, TimeCode(30)).is_err());
        }

        let mut large = effect(7, "transform", &[("scale_percent", 400)]);
        large
            .keyframes
            .insert("scale_fine_hundredths".into(), curve(2_500));
        let doc = with(vec![large]);
        assert_eq!(plan(&doc, VIDEO, Scale, 10_001, 0, NOW), Ok(vec![]));
        let nearest = saved(&doc, plan(&doc, VIDEO, Scale, 10_003, 0, NOW));
        assert_eq!(read(&nearest, VIDEO, Scale, NOW), Some(10_004));
    }

    #[test]
    fn the_first_key_keeps_the_picture_and_opens_the_full_range() {
        let doc = with(vec![effect(
            7,
            "transform",
            &[
                ("x_percent", 50),
                ("x_basis_points", -50),
                ("scale_percent", 400),
                ("scale_fine_hundredths", 2_500),
            ],
        )]);
        for (field, low, high) in [(X, -10_000, 10_000), (Scale, 101, 40_000)] {
            let keyed = toggle(&doc, field, 20);
            assert_eq!(values(&keyed, field), values(&doc, field));
            for at in 10..70 {
                let place = |doc: &Document| {
                    let effects = &doc.clip(VIDEO).unwrap().effects;
                    Placement::of(effects, TimeCode(at - 10), doc.resolution)
                };
                assert_eq!(place(&keyed), place(&doc));
            }
            for value in [low, high] {
                set(&keyed, field, value, 0, 40);
            }
        }
    }

    #[test]
    fn a_fitted_still_scales_over_time_on_both_axes() {
        let mut doc = linked();
        let (x, y, fine) = scale_to_frame_fit((3_000, 2_000), doc.resolution);
        doc.media_pool.push(MediaAsset {
            id: AssetId(2),
            kind: MediaKind::Image,
            duration: TimeCode(1),
            resolution: Some((3_000, 2_000)),
            ..doc.media_pool[0].clone()
        });
        let mut still = Clip::showing(
            VIDEO,
            ClipContent::Freeze(FreezeFrame {
                source_frame: TimeCode(0),
            }),
            TimeCode(0)..TimeCode(60),
            TimeCode(10),
        );
        still.asset = AssetId(2);
        still.effects = vec![effect(
            4,
            "transform",
            &[
                ("scale_x_percent", x),
                ("scale_y_percent", y),
                ("scale_fine_hundredths", fine),
            ],
        )];
        doc.tracks[0].clips[0] = still;
        doc.tracks[1].clips[0].link = None;
        doc.validate().unwrap();
        let doc = set(&toggle(&doc, Scale, 20), Scale, fine / 2, 0, 40);
        assert_eq!(framing(&doc, VIDEO), Some([x, y, fine]));
        let shares = |at| {
            let effects = &doc.clip(VIDEO).unwrap().effects;
            Placement::of(effects, TimeCode(at), doc.resolution).shares(doc.resolution)
        };
        let (start, end) = (shares(10), shares(30));
        for axis in [0, 4] {
            assert!((end[axis] * 2.0 - start[axis]).abs() < 1e-6);
        }
    }
}
