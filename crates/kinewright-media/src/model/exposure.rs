//! A shutter spans at most half a frame on either side of the nominal pose.
//! Keep the two adjacent endpoints instead of copying animation curves into
//! the renderer. The screen and all ordinary clip effects use nominal time.

use super::ModelFrame;
use kinewright_core::{
    Clip, Effect, MODEL_EFFECT, MODEL_FLOOR_EFFECT, MediaError, ModelCamera, ModelFloorLook,
    ModelLook, ModelShutterLook, ParamValue, TimeCode,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shutter {
    angle: i16,
    before: Option<Endpoint>,
    after: Option<Endpoint>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Endpoint {
    pub look: ModelLook,
    pub floor: Option<ModelFloorLook>,
}

impl Shutter {
    pub(crate) fn at(clip: &Clip, at: TimeCode, effects: &[Effect]) -> Option<Self> {
        let angle = i16::try_from(ModelShutterLook::of(effects)?.shutter_degrees).ok()?;
        if angle == 0 || clip.source_range.end.0 - clip.source_range.start.0 == 1 {
            return None;
        }
        let center = at.0 - clip.source_range.start.0;
        let endpoint = |next: i64| {
            let mut neighbors = Vec::with_capacity(2);
            for effect in &clip.effects {
                if !matches!(effect.name.as_str(), MODEL_EFFECT | MODEL_FLOOR_EFFECT)
                    || !effect.is_enabled_at(TimeCode(center))
                {
                    continue;
                }
                // Visibility stays at the nominal frame. If one parameter is
                // held, other continuous parameters can still move.
                let mut value = effect.evaluated_at(TimeCode(next));
                value.enabled = true;
                for (name, curve) in &effect.keyframes {
                    if curve.holds_at(TimeCode(center.min(next)))
                        && let Some(held) = effect.integer_parameter_at(name, TimeCode(center))
                    {
                        value
                            .parameters
                            .insert(name.clone(), ParamValue::Integer(held));
                    }
                }
                neighbors.push(value);
            }
            Endpoint {
                look: ModelLook::of(&neighbors),
                floor: ModelFloorLook::of(&neighbors),
            }
        };
        Some(Self {
            angle,
            before: (center > 0).then(|| endpoint(center - 1)),
            after: (at.0 + 1 < clip.source_range.end.0).then(|| endpoint(center + 1)),
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Exposure {
    pub shutter: std::sync::Arc<Shutter>,
    pub seconds: f64,
    pub frame_duration: f64,
    pub camera: Option<ModelCamera>,
}

impl Exposure {
    /// Each step is the midpoint of one eighth of the shutter interval.
    /// A missing endpoint means a cut. Repeat the centre for that half.
    pub(crate) fn poses<'a>(
        &'a self,
        model: &'a ModelFrame,
    ) -> impl Iterator<Item = Result<(ModelFrame, Option<(Endpoint, f32)>), MediaError>> + 'a {
        [-7_i16, -5, -3, -1, 1, 3, 5, 7]
            .into_iter()
            // The four samples on the closed side of a cut have the same
            // centre pose. Draw it once and count its four contributions.
            .filter(|&step| match step {
                -7 | 1 => true,
                n if n < 0 => self.shutter.before.is_some(),
                _ => self.shutter.after.is_some(),
            })
            .map(|step| {
                let endpoint = if step < 0 {
                    self.shutter.before
                } else {
                    self.shutter.after
                };
                let Some(endpoint) = endpoint else {
                    return Ok((
                        ModelFrame {
                            exposure: None,
                            ..model.clone()
                        },
                        None,
                    ));
                };
                let ticks = step * self.shutter.angle;
                let seconds = self.seconds + self.frame_duration * (f64::from(ticks) / 5760.);
                let draws = model.scene.exposure_pose(seconds, self.seconds)?.into();
                let camera = match &self.camera {
                    Some(ModelCamera::File { key }) => Some(super::View::File(
                        model.scene.camera_pose(key, seconds, self.seconds)?,
                    )),
                    _ => model.camera,
                };
                let pose = ModelFrame {
                    draws,
                    camera,
                    exposure: None,
                    ..model.clone()
                };
                Ok((pose, Some((endpoint, f32::from(ticks.abs()) / 5760.))))
            })
    }
}
