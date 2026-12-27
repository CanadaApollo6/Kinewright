use super::{camera::Uniform, check_cancel, invalid, storage, valid_name};
use glam::{DMat3, DMat4, DQuat, DVec3, DVec4, Mat4, Quat, Vec3, Vec4};
use gltf::{
    accessor::{DataType, Dimensions},
    animation::{Channel, Interpolation, Property, util::ReadOutputs},
};
use kinewright_core::MediaError;

/// The moment to pose. Stepped channels hold their value at the center of an
/// exposure, and the others move with each sample.
#[derive(Clone, Copy)]
pub(super) struct Clock {
    seconds: f64,
    center: f64,
}

impl Clock {
    pub fn new(seconds: f64, center: f64) -> Result<Self, MediaError> {
        if !seconds.is_finite() || !center.is_finite() {
            return Err(invalid("Invalid model animation time."));
        }
        Ok(Self { seconds, center })
    }

    fn of(self, interpolation: Interpolation) -> f64 {
        if interpolation == Interpolation::Step {
            self.center
        } else {
            self.seconds
        }
    }
}

#[derive(Debug)]
pub(super) struct Track {
    target: Property,
    interpolation: Interpolation,
    times: Vec<f32>,
    values: Vec<Vec4>,
}

pub(super) struct Animation {
    pub name: Option<String>,
    pub channels: Vec<Vec<Track>>,
}

pub(super) fn read(
    doc: &gltf::Document,
    bin: &[u8],
    cancelled: &dyn Fn() -> bool,
) -> Result<Animation, MediaError> {
    let mut channels: Vec<Vec<Track>> = std::iter::repeat_with(Vec::new)
        .take(doc.nodes().len())
        .collect();
    let Some(animation) = doc.animations().next() else {
        return Ok(Animation {
            name: None,
            channels,
        });
    };
    let name = animation
        .name()
        .filter(|s| !s.is_empty())
        .unwrap_or("Animation 1");
    if !valid_name(name) {
        return Err(invalid(
            "Use an animation name up to 256 bytes without control characters.",
        ));
    }
    if !(1..=8192).contains(&animation.channels().count()) {
        return Err(invalid("Use an animation with 1 to 8,192 channels."));
    }
    let mut outputs = 0;
    for channel in animation.channels() {
        check_cancel(cancelled)?;
        let target = channel.target();
        let list = &mut channels[target.node().index()];
        if list.iter().any(|track| track.target == target.property()) {
            return Err(invalid(
                "The animation targets a node property more than once.",
            ));
        }
        outputs += channel.sampler().output().count();
        if outputs > 500_000 {
            return Err(invalid("Reduce the animation to 500,000 output values."));
        }
        list.push(Track::read(&channel, bin, cancelled)?);
    }
    Ok(Animation {
        name: Some(name.to_owned()),
        channels,
    })
}

impl Track {
    fn read(
        channel: &Channel<'_>,
        bin: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, MediaError> {
        let target = channel.target().property();
        let sampler = channel.sampler();
        let interpolation = sampler.interpolation();
        let cubic = interpolation == Interpolation::CubicSpline;
        let input = sampler.input();
        let output = sampler.output();
        let rotation = target == Property::Rotation;
        let valid_type = match output.data_type() {
            DataType::F32 => !output.normalized(),
            DataType::I8 | DataType::I16 | DataType::U8 | DataType::U16 => {
                rotation && output.normalized()
            }
            DataType::U32 => false,
        };
        if !valid_type
            || input.dimensions() != Dimensions::Scalar
            || input.data_type() != DataType::F32
            || input.normalized()
            || output.dimensions()
                != if rotation {
                    Dimensions::Vec4
                } else {
                    Dimensions::Vec3
                }
            || output.count() != input.count() * if cubic { 3 } else { 1 }
            || (cubic && input.count() < 2)
            || [input, output]
                .iter()
                .any(|a| a.view().is_some_and(|v| v.stride().is_some()))
        {
            return Err(invalid("Invalid animation key type or count."));
        }
        let reader = channel.reader(|_| Some(bin));
        let times = reader
            .read_inputs()
            .ok_or_else(|| invalid("Invalid GLB animation input."))?
            .collect::<Vec<_>>();
        if times.iter().any(|t| !t.is_finite() || *t < 0.) || times.windows(2).any(|w| w[1] <= w[0])
        {
            return Err(invalid(
                "Animation times must be finite, nonnegative and increasing.",
            ));
        }
        check_cancel(cancelled)?;
        let mut values: Vec<Vec4> = match reader.read_outputs() {
            Some(ReadOutputs::Translations(v) | ReadOutputs::Scales(v)) => {
                v.map(|v| Vec3::from(v).extend(0.)).collect()
            }
            Some(ReadOutputs::Rotations(v)) => v.into_f32().map(Vec4::from).collect(),
            _ => return Err(invalid("Invalid GLB animation output.")),
        };
        for (i, value) in values.iter_mut().enumerate() {
            if i.is_multiple_of(4096) {
                check_cancel(cancelled)?;
            }
            if !value.is_finite() {
                return Err(invalid("Invalid animation key value."));
            }
            if rotation && (!cubic || i % 3 == 1) {
                if (value.length_squared() - 1.).abs() > 0.02 {
                    return Err(invalid("Invalid animation rotation."));
                }
                *value = value.normalize();
            }
        }
        Ok(Self {
            target,
            interpolation,
            times,
            values,
        })
    }

    /// Every value of the track is a weighted average of these. A cubic segment
    /// stays inside its Bezier control points.
    fn hull(&self) -> impl Iterator<Item = DVec3> {
        let cubic = self.interpolation == Interpolation::CubicSpline;
        (0..self.times.len()).flat_map(move |i| {
            let value = |key: usize| self.values[key].truncate().as_dvec3();
            if !cubic {
                return [value(i); 3];
            }
            let third = |from: usize, to: usize| {
                let to = to.min(self.times.len() - 1);
                (f64::from(self.times[to]) - f64::from(self.times[from])) / 3.
            };
            let key = value(3 * i + 1);
            [
                key - value(3 * i) * third(i.saturating_sub(1), i),
                key,
                key + value(3 * i + 2) * third(i, i + 1),
            ]
        })
    }

    fn sample(&self, seconds: f64) -> DVec4 {
        let end = self.times.partition_point(|&t| f64::from(t) <= seconds);
        let start = end.saturating_sub(1);
        let cubic = self.interpolation == Interpolation::CubicSpline;
        let key = if cubic { 3 * start + 1 } else { start };
        let a = self.values[key].as_dvec4();
        if end == 0 || end == self.times.len() || self.interpolation == Interpolation::Step {
            return a;
        }
        let first = f64::from(self.times[start]);
        let dt = f64::from(self.times[end]) - first;
        let t = (seconds - first) / dt;
        if cubic {
            let b = self.values[key + 3].as_dvec4();
            let out_tangent = self.values[key + 1].as_dvec4();
            let in_tangent = self.values[key + 2].as_dvec4();
            let u = 1. - t;
            return a * ((1. + 2. * t) * u * u)
                + out_tangent * (dt * t * u * u)
                + b * ((1. + 2. * u) * t * t)
                - in_tangent * (dt * t * t * u);
        }
        let b = self.values[end].as_dvec4();
        if self.target == Property::Rotation {
            let q = DQuat::from_vec4(a)
                .normalize()
                .slerp(DQuat::from_vec4(b).normalize(), t);
            DVec4::from_array(q.to_array())
        } else {
            a.lerp(b, t)
        }
    }
}

#[derive(Debug)]
pub(super) enum Local {
    Static(Mat4),
    Animated {
        translation: Vec3,
        rotation: Quat,
        scale: Vec3,
        tracks: Vec<Track>,
    },
}

impl Local {
    pub fn new(node: &gltf::json::scene::Node, tracks: Vec<Track>) -> Result<Self, MediaError> {
        if let Some(matrix) = node.matrix {
            let m = Mat4::from_cols_array(&matrix);
            if node.rotation.is_some()
                || node.scale.is_some()
                || node.translation.is_some()
                || m.row(3) != Vec4::W
            {
                return Err(invalid("Invalid GLB node matrix."));
            }
            return Ok(Self::Static(m));
        }
        let rotation = Quat::from_array(node.rotation.unwrap_or_default().0);
        if (rotation.length_squared() - 1.).abs() > 0.001 || !rotation.is_finite() {
            return Err(invalid("Invalid GLB node rotation."));
        }
        let translation = node.translation.unwrap_or_default().into();
        let rotation = rotation.normalize();
        let scale = node.scale.unwrap_or([1.; 3]).into();
        if tracks.is_empty() {
            return Ok(Self::Static(Mat4::from_scale_rotation_translation(
                scale,
                rotation,
                translation,
            )));
        }
        Ok(Self::Animated {
            translation,
            rotation,
            scale,
            tracks,
        })
    }

    pub fn matrix(&self, clock: Option<Clock>) -> Result<DMat4, MediaError> {
        let (mut t, mut r, mut s, tracks) = match self {
            Self::Static(m) => return Ok(m.as_dmat4()),
            Self::Animated {
                translation,
                rotation,
                scale,
                tracks,
            } => (
                translation.as_dvec3(),
                rotation.as_dquat().normalize(),
                scale.as_dvec3(),
                tracks,
            ),
        };
        if let Some(clock) = clock {
            for track in tracks {
                let value = track.sample(clock.of(track.interpolation));
                match track.target {
                    Property::Translation => t = value.truncate(),
                    Property::Scale => s = value.truncate(),
                    Property::Rotation => {
                        r = DQuat::from_vec4(
                            value
                                .try_normalize()
                                .ok_or_else(|| invalid("Invalid interpolated GLB rotation."))?,
                        );
                    }
                    Property::MorphTargetWeights => unreachable!(),
                }
            }
        }
        Ok(DMat4::from_scale_rotation_translation(s, r, t))
    }

    /// Bounds the scale over every pose. `None` if one of them could be flat or reflected.
    pub fn uniform(&self) -> Option<Uniform> {
        match self {
            Self::Static(m) => Uniform::of_matrix(DMat3::from_mat4(m.as_dmat4())),
            Self::Animated { scale, tracks, .. } => {
                match tracks.iter().find(|track| track.target == Property::Scale) {
                    Some(track) => Uniform::of_scales(track.hull()),
                    None => Uniform::of_matrix(DMat3::from_diagonal(scale.as_dvec3())),
                }
            }
        }
    }

    pub fn heap_bytes(&self) -> usize {
        let Self::Animated { tracks, .. } = self else {
            return 0;
        };
        storage(tracks)
            + tracks
                .iter()
                .map(|track| storage(&track.times) + storage(&track.values))
                .sum::<usize>()
    }
}
