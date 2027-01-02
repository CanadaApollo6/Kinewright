use std::{collections::BTreeMap, sync::Arc};

use kinewright_core::{
    AutomationCurve, Clip, Document, Effect, EffectParameterDescriptor, Keyframe,
    KeyframeInterpolation, MASK_PATH_COUNT_PARAMETER as PATH_COUNT, MASK_PATH_SHAPE_TOKEN as PATH,
    Operation, ParamValue, TimeCode, mask_path_parameter_names,
};

use super::{
    super::{NextSelection, Timeline},
    CONTROLS, Matte, OUT_OF_RANGE, Target, UNAVAILABLE,
};

const POINT_WIDTH: usize = 6;
const CENTER: std::ops::Range<usize> = 1..3;
const POSE: std::ops::Range<usize> = 1..6;

type Channel = &'static EffectParameterDescriptor;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MaskState {
    pub values: [i64; CONTROLS],
    pub points: Vec<i64>,
    pub nearby: Vec<TimeCode>,
    pub position_only: bool,
}

struct Mask<'a> {
    matte: Matte,
    clip: &'a Clip,
    target: Target<'a>,
    length: TimeCode,
    at: TimeCode,
}

impl Matte {
    fn path(&self, count: i64) -> Result<Vec<Channel>, String> {
        let mut channels = Vec::new();
        for knot in 0..count {
            for &name in mask_path_parameter_names(knot as usize).ok_or(UNAVAILABLE)? {
                channels.push(self.descriptor.parameter(name).ok_or(UNAVAILABLE)?);
            }
        }
        Ok(channels)
    }

    fn path_count(&self, effect: &Effect) -> i64 {
        effect
            .static_integer_parameter(PATH_COUNT)
            .or_else(|| Some(self.descriptor.parameter(PATH_COUNT)?.neutral))
            .unwrap_or(0)
    }

    fn shape(&self, effect: &Effect) -> i64 {
        let shape = &self.controls[0];
        effect
            .static_integer_parameter(shape.name)
            .unwrap_or(shape.neutral)
    }

    fn active_path(&self, effect: &Effect) -> Result<Vec<Channel>, String> {
        if self.shape(effect) == PATH {
            self.path(self.path_count(effect))
        } else {
            Ok(Vec::new())
        }
    }

    fn is_animatable(&self, effect: &Effect) -> bool {
        let Ok(path) = self.active_path(effect) else {
            return false;
        };
        effect.enabled
            && effect.enabled_curve.is_none()
            && effect.parameters.iter().all(|(name, value)| {
                let (Some(param), ParamValue::Integer(actual)) =
                    (self.descriptor.parameter(name), value)
                else {
                    return false;
                };
                let editable = name.starts_with("path")
                    || self.controls.iter().any(|control| control.name == name);
                if editable {
                    (param.min..=param.max).contains(actual)
                } else {
                    *actual == param.neutral
                }
            })
            && effect.keyframes.iter().all(|(name, curve)| {
                curve.motion.is_none()
                    && self.controls[POSE]
                        .iter()
                        .chain(path.iter().copied())
                        .any(|channel| channel.name == name)
            })
    }
}

impl<'a> Mask<'a> {
    fn find(
        doc: &'a Document,
        clip: kinewright_core::ClipId,
        at: TimeCode,
    ) -> Result<Self, String> {
        let matte = Matte::new(false).ok_or(UNAVAILABLE)?;
        let (clip, target) = matte.resolve_if(doc, clip, |effect| matte.is_animatable(effect))?;
        let length = doc.clip_duration(clip).map_err(|e| e.to_string())?;
        let mut mask = Self {
            matte,
            clip,
            target,
            length,
            at,
        };
        mask.at = mask.local(at).ok_or("Move the playhead over the clip")?;
        Ok(mask)
    }

    fn local(&self, at: TimeCode) -> Option<TimeCode> {
        at.checked_sub(self.clip.timeline_start)
            .filter(|at| (TimeCode::ZERO..self.length).contains(at))
    }

    fn effect(&self) -> Result<Active<'a, '_>, String> {
        let Target::Existing(effect) = self.target else {
            return Err("Add a mask first".into());
        };
        Ok(Active {
            mask: self,
            effect,
            path: self.matte.active_path(effect)?,
        })
    }

    fn state(&self) -> Result<MaskState, String> {
        if matches!(self.target, Target::Add(_)) {
            return Ok(MaskState {
                values: self.matte.absent,
                points: Vec::new(),
                nearby: Vec::new(),
                position_only: false,
            });
        }
        let active = self.effect()?;
        let mut values = [0; CONTROLS];
        for (value, control) in values.iter_mut().zip(self.matte.controls) {
            *value = active.value(control);
        }
        let mut previous = None;
        let mut here = false;
        let mut next = None;
        let mut shape_key = false;
        for (index, channel) in active.channels().enumerate() {
            let Some(keys) = active.live(channel) else {
                continue;
            };
            let i = keys.partition_point(|key| key.at < self.at);
            let exact = keys.get(i).is_some_and(|key| key.at == self.at);
            here |= exact;
            shape_key |= exact && index >= CENTER.len();
            if i > 0 && self.visible(keys[i - 1].at) {
                previous = previous.max(Some(keys[i - 1].at));
            }
            if let Some(key) = keys.get(i + usize::from(exact))
                && self.visible(key.at)
            {
                next = Some(next.map_or(key.at, |n: TimeCode| n.min(key.at)));
            }
        }
        Ok(MaskState {
            values,
            points: active
                .path
                .iter()
                .map(|channel| active.value(channel))
                .collect(),
            position_only: here && !shape_key,
            nearby: [previous, here.then_some(self.at), next]
                .into_iter()
                .flatten()
                .filter_map(|at| self.clip.timeline_start.checked_add(at))
                .collect(),
        })
    }

    fn visible(&self, at: TimeCode) -> bool {
        (TimeCode::ZERO..self.length).contains(&at)
    }

    fn set(&self, values: [i64; CONTROLS], points: &[i64]) -> Result<Vec<Operation>, String> {
        if values[0] == 0 {
            return Ok(match self.target {
                Target::Existing(effect) => vec![Operation::RemoveEffect {
                    clip: self.clip.id,
                    effect: effect.id,
                }],
                Target::Add(_) => Vec::new(),
            });
        }
        let controls = self.matte.controls;
        if !controls.iter().zip(&values).all(within) {
            return Err(OUT_OF_RANGE.into());
        }
        let path = self.points(values[0], points)?;
        match self.target {
            Target::Existing(_) => self.effect()?.set(values, path),
            Target::Add(id) => Ok(vec![Operation::AddEffect {
                clip: self.clip.id,
                effect: Effect {
                    id,
                    name: self.matte.descriptor.name.into(),
                    parameters: controls
                        .iter()
                        .zip(values)
                        .chain(path.into_iter().flatten())
                        .map(|(param, value)| (param.name.to_owned(), ParamValue::Integer(value)))
                        .collect(),
                    keyframes: BTreeMap::new(),
                    enabled: true,
                    enabled_curve: None,
                },
            }]),
        }
    }

    fn points(&self, shape: i64, points: &[i64]) -> Result<Option<Vec<(Channel, i64)>>, String> {
        if points.is_empty() {
            return Ok(None);
        }
        if shape != PATH {
            return Err("Only a path has points".into());
        }
        let count = self
            .matte
            .descriptor
            .parameter(PATH_COUNT)
            .ok_or(UNAVAILABLE)?;
        let total = (points.len() / POINT_WIDTH) as i64;
        if !points.len().is_multiple_of(POINT_WIDTH) || !within((count, &total)) {
            return Err("Wrong number of path points".into());
        }
        let path = self.matte.path(total)?;
        if !path.iter().copied().zip(points).all(within) {
            return Err(OUT_OF_RANGE.into());
        }
        Ok(Some(
            std::iter::once((count, total))
                .chain(path.into_iter().zip(points.iter().copied()))
                .collect(),
        ))
    }
}

fn within((channel, value): (Channel, &i64)) -> bool {
    (channel.min..=channel.max).contains(value)
}

fn timing(keys: &[Keyframe], at: TimeCode) -> KeyframeInterpolation {
    keys.iter()
        .rev()
        .find(|key| key.at <= at)
        .map_or(KeyframeInterpolation::Linear, |key| key.interpolation)
}

fn key(at: TimeCode, value: i64, interpolation: KeyframeInterpolation) -> Keyframe {
    Keyframe {
        at,
        value,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    }
}

struct Active<'a, 'm> {
    mask: &'m Mask<'a>,
    effect: &'a Effect,
    path: Vec<Channel>,
}

impl<'a> Active<'a, '_> {
    fn channels(&self) -> impl Iterator<Item = Channel> {
        self.mask.matte.controls[POSE]
            .iter()
            .chain(self.path.iter().copied())
    }

    fn value(&self, channel: Channel) -> i64 {
        self.effect
            .integer_parameter_at(channel.name, self.mask.at)
            .unwrap_or(channel.neutral)
    }

    fn live(&self, channel: Channel) -> Option<&'a [Keyframe]> {
        let keys = &self.effect.keyframes.get(channel.name)?.keyframes;
        let reaches = keys.first()?.at < self.mask.length && keys.last()?.at >= TimeCode::ZERO;
        reaches.then_some(keys)
    }

    fn keys(&self, channel: Channel) -> Vec<Keyframe> {
        if let Some(keys) = self.live(channel) {
            return keys.to_vec();
        }
        let mut poses = BTreeMap::new();
        for pose in self
            .channels()
            .skip(CENTER.len())
            .filter_map(|pose| self.live(pose))
            .flatten()
        {
            poses.entry(pose.at).or_insert(pose.interpolation);
        }
        let value = self.value(channel);
        poses
            .into_iter()
            .map(|(at, interpolation)| key(at, value, interpolation))
            .collect()
    }

    fn animate(&self, channel: Channel, keyframes: Vec<Keyframe>) -> Operation {
        Operation::SetEffectKeyframes {
            clip: self.mask.clip.id,
            effect: self.effect.id,
            name: channel.name.into(),
            curve: AutomationCurve {
                keyframes,
                motion: None,
            },
        }
    }

    fn keyed(&self, channel: Channel, mut keys: Vec<Keyframe>, value: i64) -> Operation {
        let at = self.mask.at;
        match keys.binary_search_by_key(&at, |key| key.at) {
            Ok(index) => keys[index].value = value,
            Err(index) => keys.insert(index, key(at, value, timing(&keys, at))),
        }
        self.animate(channel, keys)
    }

    fn store(&self, channel: Channel, value: i64) -> Operation {
        Operation::SetEffectParam {
            clip: self.mask.clip.id,
            effect: self.effect.id,
            name: channel.name.into(),
            value: ParamValue::Integer(value),
        }
    }

    fn still(&self, channel: Channel, value: i64) -> Vec<Operation> {
        let clear = self.effect.keyframes.contains_key(channel.name).then(|| {
            Operation::ClearEffectKeyframes {
                clip: self.mask.clip.id,
                effect: self.effect.id,
                name: channel.name.into(),
            }
        });
        clear
            .into_iter()
            .chain([self.store(channel, value)])
            .collect()
    }

    fn write(&self, channel: Channel, value: i64) -> Vec<Operation> {
        if self.value(channel) == value {
            return Vec::new();
        }
        let keys = self.keys(channel);
        if keys.is_empty() {
            self.still(channel, value)
        } else {
            vec![self.keyed(channel, keys, value)]
        }
    }

    fn set(
        &self,
        values: [i64; CONTROLS],
        path: Option<Vec<(Channel, i64)>>,
    ) -> Result<Vec<Operation>, String> {
        let controls = self.mask.matte.controls;
        let old_shape = self.value(&controls[0]);
        let reshaped = (old_shape == PATH) != (values[0] == PATH)
            || path
                .as_ref()
                .is_some_and(|path| path[0].1 != self.mask.matte.path_count(self.effect));
        if reshaped
            && self
                .path
                .iter()
                .filter_map(|channel| self.live(channel))
                .any(|keys| {
                    let first = keys.partition_point(|key| key.at < TimeCode::ZERO);
                    keys.get(first).is_some_and(|key| self.mask.visible(key.at))
                })
        {
            return Err("Remove the path keyframes first".into());
        }
        let mut operations = Vec::new();
        for index in [0, 6] {
            if self.value(&controls[index]) != values[index] {
                operations.push(self.store(&controls[index], values[index]));
            }
        }
        if reshaped {
            for channel in &self.path {
                if self.effect.keyframes.contains_key(channel.name) {
                    operations.extend(self.still(channel, self.value(channel)));
                }
            }
        }
        for (channel, value) in path.into_iter().flatten() {
            if !reshaped {
                operations.extend(self.write(channel, value));
            } else if self.value(channel) != value {
                operations.push(self.store(channel, value));
            }
        }
        for (channel, value) in controls[POSE].iter().zip(&values[POSE]) {
            operations.extend(self.write(channel, *value));
        }
        Ok(operations)
    }

    fn add_keys(&self, shape_only: bool) -> Vec<Operation> {
        self.channels()
            .skip(if shape_only { CENTER.len() } else { 0 })
            .map(|channel| self.keyed(channel, self.keys(channel), self.value(channel)))
            .collect()
    }

    fn toggle(&self) -> Vec<Operation> {
        let at = self.mask.at;
        let here = |keys: &[Keyframe]| keys.binary_search_by_key(&at, |key| key.at).ok();
        let marked: Vec<_> = self
            .channels()
            .filter_map(|channel| {
                let keys = self.live(channel)?;
                Some((channel, keys, here(keys)?))
            })
            .collect();
        if marked.is_empty() {
            return self.add_keys(false);
        }
        marked
            .into_iter()
            .flat_map(|(channel, keys, index)| {
                let mut rest = keys.to_vec();
                let removed = rest.remove(index);
                if rest.iter().any(|key| self.mask.visible(key.at)) {
                    vec![self.animate(channel, rest)]
                } else {
                    self.still(channel, removed.value)
                }
            })
            .collect()
    }

    fn track(&self, samples: &[(TimeCode, [i64; 2])]) -> Result<Vec<Operation>, String> {
        if !samples.is_sorted_by(|a, b| a.0 < b.0) {
            return Err("Tracked frames are out of order".into());
        }
        let samples = samples
            .iter()
            .map(|(at, center)| Some((self.mask.local(*at)?, center)))
            .collect::<Option<Vec<_>>>()
            .ok_or("Tracking must stay inside the clip")?;
        let (Some(&(first, _)), Some(&(last, _))) = (samples.first(), samples.last()) else {
            return Ok(Vec::new());
        };
        let mut operations = Vec::new();
        for (axis, channel) in self.mask.matte.controls[CENTER].iter().enumerate() {
            if !samples
                .iter()
                .all(|(_, center)| within((channel, &center[axis])))
            {
                return Err(OUT_OF_RANGE.into());
            }
            let stored = self.effect.keyframes.get(channel.name);
            let old = stored.map_or_else(|| self.keys(channel), |curve| curve.keyframes.clone());
            let before = old.iter().filter(|key| key.at < first).copied();
            let after = old.iter().filter(|key| key.at > last).copied();
            let tracked = samples
                .chunk_by(|a, b| a.1 == b.1)
                .flat_map(|run| run.iter().take(1).chain(run.iter().skip(1).next_back()))
                .map(|(at, center)| {
                    let interpolation = if *at == last {
                        timing(&old, last)
                    } else {
                        KeyframeInterpolation::Linear
                    };
                    key(*at, center[axis], interpolation)
                });
            let keys: Vec<_> = before.chain(tracked).chain(after).collect();
            if stored.is_none_or(|curve| curve.keyframes != keys) {
                operations.push(self.animate(channel, keys));
            }
        }
        Ok(operations)
    }
}

impl Timeline {
    fn mask(&self, at: TimeCode) -> Result<Mask<'_>, String> {
        let clip = self.selected.ok_or("Select a clip")?;
        Mask::find(self.editable()?, clip, at)
    }

    fn change_mask(&mut self, operations: Vec<Operation>) -> Result<(), String> {
        if !operations.is_empty() {
            self.apply(operations, NextSelection::Keep)?;
        }
        Ok(())
    }

    pub fn mask_at(&self, at: TimeCode) -> Option<MaskState> {
        self.mask(at).ok()?.state().ok()
    }

    pub fn preview_mask(
        &self,
        at: TimeCode,
        values: [i64; CONTROLS],
        points: &[i64],
    ) -> Result<Arc<Document>, String> {
        self.preview_ops(self.mask(at)?.set(values, points)?)
    }

    pub fn set_mask(
        &mut self,
        at: TimeCode,
        values: [i64; CONTROLS],
        points: &[i64],
    ) -> Result<(), String> {
        let operations = self.mask(at)?.set(values, points)?;
        self.change_mask(operations)
    }

    pub fn toggle_mask_key(&mut self, at: TimeCode) -> Result<(), String> {
        let operations = self.mask(at)?.effect()?.toggle();
        self.change_mask(operations)
    }

    pub fn key_mask_shape(&mut self, at: TimeCode) -> Result<(), String> {
        let operations = self.mask(at)?.effect()?.add_keys(true);
        self.change_mask(operations)
    }

    pub fn track_mask(&mut self, samples: &[(TimeCode, [i64; 2])]) -> Result<(), String> {
        let (first, _) = samples.first().ok_or("No tracked frames")?;
        let operations = self.mask(*first)?.effect()?.track(samples)?;
        self.change_mask(operations)
    }
}

#[cfg(test)]
mod tests;
