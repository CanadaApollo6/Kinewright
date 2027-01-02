use std::{collections::BTreeMap, ops::Range, sync::Arc};

use kinewright_core::{
    AutomationCurve, Clip, ClipContent, Document, Effect, Keyframe, KeyframeInterpolation,
    MASK_MOTION_IDENTITY, MASK_MOTION_NAMES, MASK_MOTION_SCALE, Operation, PIN_IDENTITY, PIN_NAMES,
    PIN_UNIT, ParamValue, Parents, Placement, TimeCode, TrackKind, TransitionShading,
    has_mask_motion, mask_window_reach, pin_matrix, transition_descriptor, value_at_keys,
};
use kinewright_media::{review_layer_can_reshape_below, review_layer_reshapes_below_at};

use super::{NextSelection, Timeline};

const UNAVAILABLE: &str = "Not available for this clip";
const BROKEN: &str = "Corners would cross, collapse or leave the allowed area";
const TOO_LONG: &str = "Too much motion to pin at once. Split the clip first";
const MAX_FRAMES: i64 = 1 << 18;
const MAX_KEYS: usize = 18_000;

type Points = [i64; 8];

struct Pin<'a> {
    doc: &'a Document,
    clip: &'a Clip,
    effect: Option<&'a Effect>,
    span: Range<TimeCode>,
    at: TimeCode,
}

fn span(doc: &Document, clip: &Clip) -> Result<Range<TimeCode>, String> {
    let length = doc.clip_duration(clip).map_err(|e| e.to_string())?;
    let end = clip
        .timeline_start
        .checked_add(length)
        .ok_or("Clip range overflows")?;
    Ok(clip.timeline_start..end)
}

fn plays_during(clip: &Clip, end: TimeCode, range: &Range<TimeCode>) -> bool {
    let start = clip.timeline_start.max(range.start);
    let stop = end.min(range.end);
    start < stop
        && !clip
            .enabled_runs(
                TimeCode(start.0 - clip.timeline_start.0),
                TimeCode(stop.0 - clip.timeline_start.0),
            )
            .is_empty()
}

fn moving_transition(clip: &Clip, range: &Range<TimeCode>) -> bool {
    let Some(transition) = &clip.transition_in else {
        return false;
    };
    let Some(descriptor) = transition_descriptor(&transition.name) else {
        return false;
    };
    let moves = matches!(
        descriptor.shading,
        TransitionShading::Push { .. } | TransitionShading::Slide { .. }
    );
    let end = TimeCode(clip.timeline_start.0 + (transition.duration.0 - 1));
    moves && plays_during(clip, end, range)
}

fn corner_pins(clip: &Clip) -> impl Iterator<Item = &Effect> {
    clip.effects
        .iter()
        .filter(|effect| effect.name == "corner_pin")
}

fn value(effect: &Effect, name: &str, neutral: i64, at: TimeCode) -> i64 {
    effect
        .keyframes
        .get(name)
        .and_then(|curve| {
            let keys = &curve.keyframes;
            let next = keys.partition_point(|key| key.at <= at);
            value_at_keys(
                &keys[next.saturating_sub(1)..keys.len().min(next + 1)],
                at.0,
            )
        })
        .or_else(|| effect.static_integer_parameter(name))
        .unwrap_or(neutral)
}

fn corners(effect: &Effect, at: TimeCode) -> Points {
    std::array::from_fn(|i| value(effect, PIN_NAMES[i], PIN_IDENTITY[i], at))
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

fn rectangle(mask: &Effect, at: TimeCode) -> Option<[[f64; 2]; 4]> {
    let percent = |name, neutral| value(mask, name, neutral, at) as f64 / 100.;
    let [tx, ty, a, b, c, d, p, q] = std::array::from_fn(|i| {
        let motion = value(mask, MASK_MOTION_NAMES[i], MASK_MOTION_IDENTITY[i], at);
        motion as f64 / MASK_MOTION_SCALE[i] as f64
    });
    let x = percent("center_x_percent", 50) - 0.5 + tx;
    let y = percent("center_y_percent", 50) - 0.5 + ty;
    let w = percent("width_percent", 100) / 2.;
    let h = percent("height_percent", 100) / 2.;
    let corners = [[-w, -h], [w, -h], [w, h], [-w, h]];
    corners
        .iter()
        .all(|[u, v]| 1. + p * u + q * v > 0.)
        .then(|| {
            corners.map(|[u, v]| {
                let z = 1. + p * u + q * v;
                [x + (a * u + b * v) / z, y + (c * u + d * v) / z]
            })
        })
}

impl<'a> Pin<'a> {
    fn live<'e>(&self, effect: &'e Effect, name: &str) -> Option<&'e [Keyframe]> {
        let keys = &effect.keyframes.get(name)?.keyframes;
        let length = TimeCode(self.span.end.0 - self.span.start.0);
        (keys.first()?.at < length && keys.last()?.at >= TimeCode::ZERO).then_some(keys)
    }

    fn add(
        &self,
        points: Points,
        keyframes: BTreeMap<String, AutomationCurve>,
    ) -> Result<Operation, String> {
        Ok(Operation::AddEffect {
            clip: self.clip.id,
            effect: Effect {
                id: crate::inspector::next_effect_id(self.doc)?,
                name: "corner_pin".into(),
                parameters: PIN_NAMES
                    .into_iter()
                    .zip(points)
                    .map(|(name, value)| (name.into(), ParamValue::Integer(value)))
                    .collect(),
                keyframes,
                enabled: true,
                enabled_curve: None,
            },
        })
    }

    fn set(&self, points: Points) -> Result<Vec<Operation>, String> {
        if pin_matrix(points).is_none() {
            return Err(BROKEN.into());
        }
        let Some(effect) = self.effect else {
            return if points == PIN_IDENTITY {
                Ok(Vec::new())
            } else {
                Ok(vec![self.add(points, BTreeMap::new())?])
            };
        };
        let clip = self.clip.id;
        let mut poses = BTreeMap::new();
        for pose in PIN_NAMES
            .iter()
            .filter_map(|name| self.live(effect, name))
            .flatten()
        {
            poses.entry(pose.at).or_insert(pose.interpolation);
        }
        let old = corners(effect, self.at);
        let mut next = effect.clone();
        let mut operations = Vec::new();
        let (mut first, mut last) = (self.at, self.at);
        for (i, name) in PIN_NAMES.into_iter().enumerate() {
            if old[i] == points[i] {
                continue;
            }
            if poses.is_empty() {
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
                    value: ParamValue::Integer(points[i]),
                });
                continue;
            }
            let live = self.live(effect, name);
            let mut keyframes: Vec<Keyframe> = live.map_or_else(
                || {
                    poses
                        .iter()
                        .map(|(at, ease)| key(*at, old[i], *ease))
                        .collect()
                },
                <[_]>::to_vec,
            );
            let index = keyframes.partition_point(|key| key.at < self.at);
            if keyframes.get(index).is_some_and(|key| key.at == self.at) {
                keyframes[index].value = points[i];
            } else {
                let ease = keyframes[..index]
                    .last()
                    .map_or(KeyframeInterpolation::Linear, |key| key.interpolation);
                keyframes.insert(index, key(self.at, points[i], ease));
            }
            let before = index.checked_sub(1).map(|i| keyframes[i].at);
            let after = keyframes.get(index + 1).map(|key| key.at);
            first = first.min(before.unwrap_or(TimeCode::ZERO).max(TimeCode::ZERO));
            let end = TimeCode(self.span.end.0 - self.span.start.0 - 1);
            last = last.max(after.unwrap_or(end).min(end));
            let changed = keyframes[index];
            let curve = AutomationCurve {
                keyframes,
                motion: None,
            };
            next.keyframes.insert(name.into(), curve.clone());
            operations.push(if live.is_some() {
                Operation::UpsertEffectKeyframe {
                    clip,
                    effect: effect.id,
                    name: name.into(),
                    key: changed,
                }
            } else {
                Operation::SetEffectKeyframes {
                    clip,
                    effect: effect.id,
                    name: name.into(),
                    curve,
                }
            });
        }
        if last.0 - first.0 > MAX_FRAMES {
            return Err(TOO_LONG.into());
        }
        let broken = |effect, at| pin_matrix(corners(effect, TimeCode(at))).is_none();
        if !poses.is_empty()
            && (first.0..=last.0).any(|at| broken(&next, at) && !broken(effect, at))
        {
            return Err(BROKEN.into());
        }
        Ok(operations)
    }

    fn source(&self, parents: &Parents<'_>) -> Result<(&'a Clip, &'a Effect), String> {
        let at = TimeCode(self.span.start.0 + self.at.0);
        let plays = |clip: &Clip| {
            span(self.doc, clip).is_ok_and(|span| span.contains(&at))
                && clip.is_enabled_at(TimeCode(at.0 - clip.timeline_start.0))
        };
        let own = self
            .doc
            .tracks
            .iter()
            .position(|track| track.clips.iter().any(|clip| clip.id == self.clip.id))
            .ok_or("Missing clip")?;
        let (below, donor) = self.doc.tracks[..own]
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, track)| {
                track.kind == TrackKind::Video
                    && !self.doc.timeline().matte_users(track.id).any(plays)
            })
            .find_map(|(index, track)| {
                track
                    .clips
                    .iter()
                    .find(|clip| {
                        clip.content != ClipContent::Adjustment
                            && plays(clip)
                            && clip
                                .effects
                                .iter()
                                .any(|effect| effect.name == "mask" && has_mask_motion(effect))
                    })
                    .map(|clip| (index, clip))
            })
            .ok_or("Track a rectangle mask on a clip below first")?;
        let mut masks = donor.effects.iter().filter(|effect| effect.name == "mask");
        let (Some(mask), None) = (masks.next(), masks.next()) else {
            return Err("The clip below has more than one mask".into());
        };
        if value(mask, "shape_token", 1, TimeCode::ZERO) != 1
            || mask.keyframes.contains_key("shape_token")
            || mask_window_reach(mask) > 0
        {
            return Err("The tracked mask below must be a rectangle".into());
        }
        if mask.enabled_curve.is_some()
            || self.doc.has_linked_windows(donor.id, mask.id)
            || corner_pins(donor).next().is_some()
        {
            return Err("The tracked clip below has an unsupported setup".into());
        }
        let covered = span(self.doc, donor)?;
        let keys = MASK_MOTION_NAMES
            .iter()
            .filter_map(|name| mask.keyframes.get(*name))
            .flat_map(|curve| &curve.keyframes)
            .map(|key| covered.start.0 + key.at.0);
        if covered.start > self.span.start
            || covered.end < self.span.end
            || keys
                .clone()
                .min()
                .is_some_and(|first| first > self.span.start.0)
            || keys.max().is_some_and(|last| last < self.span.end.0 - 1)
        {
            return Err("The tracked mask must cover the whole selected clip".into());
        }
        let first = TimeCode(self.span.start.0 - covered.start.0);
        let end = TimeCode(self.span.end.0 - covered.start.0);
        if donor.enabled_runs(first, end) != [(first, end)] {
            return Err("The tracked clip must play throughout the insert".into());
        }
        let matte_span = if mask.enabled { &covered } else { &self.span };
        for user in self.doc.timeline().matte_users(self.doc.tracks[below].id) {
            if plays_during(user, span(self.doc, user)?.end, matte_span) {
                return Err("The tracked clip is used as a matte".into());
            }
        }
        if moving_transition(donor, &self.span) {
            return Err("The tracked clip is still sliding in".into());
        }
        if moving_transition(self.clip, &self.span) {
            return Err("The insert is still sliding in".into());
        }
        for clip in self.doc.tracks[below + 1..own]
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| &track.clips)
            .filter(|clip| review_layer_can_reshape_below(clip))
        {
            let start = self.span.start.max(clip.timeline_start);
            let end = self.span.end.min(span(self.doc, clip)?.end);
            if (start.0..end.0)
                .any(|at| review_layer_reshapes_below_at(parents, clip, TimeCode(at)))
            {
                return Err("A layer between the clips changes the framing".into());
            }
        }
        Ok((donor, mask))
    }

    fn follow(&self) -> Result<Vec<Operation>, String> {
        if self.effect.is_some() {
            return Err("Clear the current pins first".into());
        }
        let length = self.span.end.0 - self.span.start.0;
        if length > MAX_FRAMES {
            return Err(TOO_LONG.into());
        }
        let timeline = self.doc.timeline();
        let parents = Parents::of(timeline, timeline.video_clips());
        let (donor, mask) = self.source(&parents)?;
        let frame = self.doc.resolution;
        let place = |clip: &Clip, at: TimeCode| {
            let local = TimeCode(at.0 - clip.timeline_start.0);
            let own = Placement::of(&clip.effects, local, frame);
            let full = parents
                .carrier(clip, at)
                .map_or(own, |parent| parent.after(&own));
            Some((full, full.inverse()?))
        };
        let mut start = PIN_IDENTITY;
        let mut curves: [Vec<Keyframe>; 8] = Default::default();
        for local in 0..length {
            let at = TimeCode(self.span.start.0 + local);
            let ((from, _), (_, onto)) = place(donor, at)
                .zip(place(self.clip, at))
                .ok_or("A clip is too small or flipped to pin")?;
            let [xx, xy, x, yx, yy, y] = onto.after(&from).shares(frame);
            let corners = rectangle(mask, TimeCode(at.0 - donor.timeline_start.0))
                .ok_or("The tracked plane crosses the horizon")?;
            let mut points = PIN_IDENTITY;
            for (point, [u, v]) in points.as_chunks_mut::<2>().0.iter_mut().zip(corners) {
                let mapped = [xx * u + xy * v + x, yx * u + yy * v + y];
                for (value, share) in point.iter_mut().zip(mapped) {
                    *value = ((share + 0.5) * PIN_UNIT as f64).round() as i64;
                }
            }
            if pin_matrix(points).is_none() {
                return Err(BROKEN.into());
            }
            if local == 0 {
                start = points;
            }
            for (keys, value) in curves.iter_mut().zip(points) {
                match keys.as_mut_slice() {
                    [.., a, b] if a.value == value && b.value == value => b.at = TimeCode(local),
                    _ => keys.push(key(TimeCode(local), value, KeyframeInterpolation::Linear)),
                }
            }
            if curves.iter().map(Vec::len).sum::<usize>() > MAX_KEYS {
                return Err(TOO_LONG.into());
            }
        }
        let keyframes = PIN_NAMES
            .into_iter()
            .zip(curves)
            .filter(|(_, keys)| keys.iter().any(|key| key.value != keys[0].value))
            .map(|(name, keyframes)| {
                let curve = AutomationCurve {
                    keyframes,
                    motion: None,
                };
                (name.into(), curve)
            })
            .collect();
        let mut operations = vec![self.add(start, keyframes)?];
        if mask.enabled {
            operations.push(Operation::SetEffectEnabled {
                clip: donor.id,
                effect: mask.id,
                enabled: false,
            });
        }
        Ok(operations)
    }
}

impl Timeline {
    fn pin_target(&self, at: TimeCode) -> Result<(&Clip, Range<TimeCode>), String> {
        let doc = self.editable()?;
        let clip = super::video_clip(doc, self.selected.ok_or("Select a clip")?)
            .filter(|clip| {
                matches!(
                    clip.content,
                    ClipContent::Media
                        | ClipContent::Freeze(_)
                        | ClipContent::Solid(_)
                        | ClipContent::Title(_)
                        | ClipContent::Shape(_)
                        | ClipContent::Composite(_)
                )
            })
            .ok_or(UNAVAILABLE)?;
        let span = span(doc, clip)?;
        if !span.contains(&at) {
            return Err("Move the playhead over the clip".into());
        }
        Ok((clip, span))
    }

    fn pin(&self, at: TimeCode) -> Result<Pin<'_>, String> {
        let (clip, span) = self.pin_target(at)?;
        let mut pins = corner_pins(clip);
        let effect = pins.next();
        if pins.next().is_some()
            || effect.is_some_and(|effect| {
                !effect.enabled
                    || effect.enabled_curve.is_some()
                    || effect
                        .keyframes
                        .values()
                        .any(|curve| curve.motion.is_some())
            })
        {
            return Err(UNAVAILABLE.into());
        }
        Ok(Pin {
            doc: self.document(),
            clip,
            effect,
            at: TimeCode(at.0 - span.start.0),
            span,
        })
    }

    fn change_pins(&mut self, operations: Vec<Operation>) -> Result<(), String> {
        if !operations.is_empty() {
            self.apply(operations, NextSelection::Keep)?;
        }
        Ok(())
    }

    pub fn pin_active_at(&self, at: TimeCode) -> bool {
        let Some(clip) = self.inspected().and_then(|id| self.document().clip(id)) else {
            return false;
        };
        let Some(local) = at.checked_sub(clip.timeline_start) else {
            return false;
        };
        corner_pins(clip).any(|effect| effect.is_enabled_at(local))
    }

    pub fn pins_at(&self, at: TimeCode) -> Option<(Points, bool, bool)> {
        let pin = self.pin(at).ok()?;
        Some(pin.effect.map_or((PIN_IDENTITY, false, false), |effect| {
            let moving = PIN_NAMES
                .iter()
                .any(|name| pin.live(effect, name).is_some());
            (corners(effect, pin.at), true, moving)
        }))
    }

    pub fn preview_pins(&self, at: TimeCode, points: Points) -> Result<Arc<Document>, String> {
        self.preview_ops(self.pin(at)?.set(points)?)
    }

    pub fn set_pins(&mut self, at: TimeCode, points: Points) -> Result<(), String> {
        let operations = self.pin(at)?.set(points)?;
        self.change_pins(operations)
    }

    pub fn can_clear_pins(&self, at: TimeCode) -> bool {
        self.pin_target(at)
            .is_ok_and(|(clip, _)| corner_pins(clip).next().is_some())
    }

    pub fn clear_pins(&mut self, at: TimeCode) -> Result<(), String> {
        let (clip, _) = self.pin_target(at)?;
        let operations = corner_pins(clip)
            .map(|effect| Operation::RemoveEffect {
                clip: clip.id,
                effect: effect.id,
            })
            .collect();
        self.change_pins(operations)
    }

    pub fn pin_to_track(&mut self, at: TimeCode) -> Result<(), String> {
        let operations = self.pin(at)?.follow()?;
        self.change_pins(operations)
    }
}

#[cfg(test)]
mod tests;
