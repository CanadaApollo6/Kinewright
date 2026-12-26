//! The keys of a colour: its three channels, kept and edited as one key per
//! frame.

use std::collections::BTreeMap;

use eframe::egui;
use kinewright_core::{
    AutomationCurve, Clip, Effect, Keyframe, KeyframeInterpolation, Operation, TimeCode,
    effect_descriptor,
};

use super::{
    InspectorEdits, KeyframeRowAction, MAX_KEY_FRAME_OFFSET, apply_keyframe_row_action,
    focused_key_frame, intent_drag_value, interpolation_choice, is_live_drag, motion_coalesce_key,
    relative_value_changed, show_focused_key, upsert_keyframe,
};
use crate::{
    mixer_ui::record_strip_rect,
    theme::{size, space},
};

/// One colour of an effect, by the names of its red, green and blue.
pub(super) struct ColorKeys<'a> {
    pub(super) clip: &'a Clip,
    pub(super) effect: &'a Effect,
    pub(super) names: [&'static str; 3],
    pub(super) duration: TimeCode,
}

impl ColorKeys<'_> {
    pub(super) fn keyed(&self) -> bool {
        (self.names.iter()).any(|name| self.effect.keyframes.contains_key(*name))
    }

    /// A curve for every channel, all with keys on the same frames: the frames
    /// where any channel has one. A key that was missing holds what its channel
    /// shows there, so a later write leaves the colour of those frames alone.
    fn curves(&self) -> [AutomationCurve; 3] {
        let mut frames: BTreeMap<TimeCode, Keyframe> = BTreeMap::new();
        for name in self.names {
            for key in (self.effect.keyframes.get(name)).map_or(&[][..], |curve| &curve.keyframes) {
                frames.entry(key.at).or_insert(*key);
            }
        }
        self.names.map(|name| {
            let stored = self.effect.keyframes.get(name);
            let keys = stored.map_or(&[][..], |curve| curve.keyframes.as_slice());
            AutomationCurve {
                keyframes: (frames.iter())
                    .map(|(at, other)| {
                        let i = keys.partition_point(|key| key.at <= *at);
                        let previous = i.checked_sub(1).map(|index| keys[index]);
                        if let Some(key) = previous
                            && key.at == *at
                        {
                            return key;
                        }
                        Keyframe {
                            at: *at,
                            value: self.channel(name, *at),
                            interpolation: previous.unwrap_or(*other).interpolation,
                            tangent_in: 0,
                            tangent_out: 0,
                        }
                    })
                    .collect(),
                motion: stored.and_then(|curve| curve.motion.clone()),
            }
        })
    }

    fn channel(&self, name: &str, at: TimeCode) -> i64 {
        (self.effect.integer_parameter_at(name, at))
            .or_else(|| {
                Some(
                    effect_descriptor(&self.effect.name)?
                        .parameter(name)?
                        .neutral,
                )
            })
            .unwrap_or(0)
    }

    /// The operations that store `curves`, and whether they change nothing.
    fn stored(&self, curves: [AutomationCurve; 3]) -> (Vec<Operation>, bool) {
        let mut unchanged = true;
        let operations = (self.names.into_iter().zip(curves))
            .map(|(name, mut curve)| {
                let before = self.effect.keyframes.get(name);
                if let Some(before) = before {
                    curve.reanchor_moved_keys(before, self.duration);
                }
                unchanged &= before == Some(&curve);
                Operation::SetEffectKeyframes {
                    clip: self.clip.id,
                    effect: self.effect.id,
                    name: name.to_owned(),
                    curve,
                }
            })
            .collect();
        (operations, unchanged)
    }

    /// Add a key for the whole colour, or change the channels the picker edited.
    pub(super) fn with_key(&self, at: TimeCode, rgb: Option<[u8; 3]>) -> (Vec<Operation>, bool) {
        let curves = self.curves();
        self.stored(std::array::from_fn(|index| {
            let name = self.names[index];
            let current = self.channel(name, at);
            let value = rgb.map_or(current, |color| i64::from(color[index]));
            // Splitting an untouched eased segment would change its motion.
            if rgb.is_some()
                && value == current
                && let Some(kept) = self.effect.keyframes.get(name)
            {
                return kept.clone();
            }
            let curve = &curves[index];
            let mut next = upsert_keyframe(Some(curve), at, value);
            let before = curve.keyframes.partition_point(|key| key.at < at);
            if before > 0 && curve.keyframes.get(before).is_none_or(|key| key.at != at) {
                next.keyframes[before].interpolation = curve.keyframes[before - 1].interpolation;
            }
            next
        }))
    }

    /// One row for each frame that has a key.
    pub(super) fn rows(&self, ui: &mut egui::Ui, pending: &mut InspectorEdits) {
        if !self.keyed() {
            return;
        }
        let curves = self.curves();
        let focus = focused_key_frame(ui, self.clip.id);
        for index in 0..curves[0].keyframes.len() {
            let key = curves[0].keyframes[index];
            let action = self.row(ui, &curves, index, focus == Some(key.at));
            if action.gesture_started {
                pending.begin_gesture();
            }
            if action.removed {
                let held = (self.names.iter()).filter(|name| {
                    (self.effect.keyframes.get(**name))
                        .is_some_and(|curve| curve.keyframes.iter().any(|held| held.at == key.at))
                });
                pending.extend_operations(held.map(|name| Operation::RemoveEffectKeyframe {
                    clip: self.clip.id,
                    effect: self.effect.id,
                    name: (*name).to_owned(),
                    at: key.at,
                }));
            } else if let Some((at, rgb, easing)) = action.edited {
                let (operations, unchanged) = if at == key.at && easing.is_none() {
                    self.with_key(at, Some(rgb))
                } else {
                    let mut values = rgb.into_iter();
                    let next = curves.clone().map(|curve| {
                        let value = values.next().map_or(0, i64::from);
                        let held = curve.keyframes[index];
                        let action = KeyframeRowAction {
                            edited: Some(Keyframe {
                                at,
                                value,
                                interpolation: easing.unwrap_or(held.interpolation),
                                ..held
                            }),
                            ..KeyframeRowAction::default()
                        };
                        apply_keyframe_row_action(
                            &curve,
                            index,
                            &action,
                            0..=255,
                            -MAX_KEY_FRAME_OFFSET,
                        )
                        .and_then(super::CurveWrite::into_curve)
                        .unwrap_or(curve)
                    });
                    self.stored(next)
                };
                if action.live {
                    let key = motion_coalesce_key(self.clip.id, self.effect.id, self.names[0]);
                    pending.extend_live_value(operations, key, unchanged);
                } else {
                    pending.extend_operations(operations);
                }
            }
        }
    }

    fn easing(&self, at: TimeCode) -> Option<KeyframeInterpolation> {
        let mut actual = self.names.iter().filter_map(|name| {
            let keys = &self.effect.keyframes.get(*name)?.keyframes;
            let index = keys.binary_search_by_key(&at, |key| key.at).ok()?;
            Some(keys[index].interpolation)
        });
        let first = actual.next()?;
        actual.all(|other| other == first).then_some(first)
    }

    fn row(
        &self,
        ui: &mut egui::Ui,
        curves: &[AutomationCurve; 3],
        index: usize,
        focused: bool,
    ) -> RowAction {
        let mut action = RowAction::default();
        let mut key = curves[0].keyframes[index];
        let current = self.easing(key.at);
        let stored = curves
            .each_ref()
            .map(|curve| u8::try_from(curve.keyframes[index].value).unwrap_or(u8::MAX));
        let mut rgb = stored;
        let id = (
            "color",
            self.clip.id.0,
            self.effect.id.0,
            self.names[0],
            index,
        );
        let row = ui.push_id(id, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = size::ICON_SM;
                ui.spacing_mut().item_spacing.x = space::HALF;
                ui.spacing_mut().button_padding = egui::vec2(space::HALF, 0.0);
                let frame = ui.add(intent_drag_value(&mut key.at.0, |field| {
                    field
                        .range(-MAX_KEY_FRAME_OFFSET..=i64::from(u32::MAX))
                        .suffix(" f")
                        .update_while_editing(false)
                }));
                record_strip_rect("color_key_frame", frame.rect);
                let picker = ui.color_edit_button_srgb(&mut rgb);
                record_strip_rect("color_key_value", picker.rect);
                let easing = interpolation_choice(ui, current);
                let remove = ui.small_button("×");
                record_strip_rect("color_key_remove", remove.rect);
                action.removed = remove.clicked();
                action.gesture_started = frame.drag_started() || picker.clicked();
                action.live = is_live_drag(&frame) || picker.changed();
                if easing.is_some() || relative_value_changed(&frame) || picker.changed() {
                    action.edited = Some((key.at, rgb, easing));
                }
            });
        });
        if focused {
            show_focused_key(ui, row.response.rect);
        }
        action
    }
}

/// What one row asked for.
#[derive(Default)]
struct RowAction {
    edited: Option<(TimeCode, [u8; 3], Option<KeyframeInterpolation>)>,
    removed: bool,
    live: bool,
    gesture_started: bool,
}
