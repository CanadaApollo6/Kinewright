use crate::{Effect, EffectParameterDescriptor, EffectUniform};

pub const MASK_MOTION_NAMES: [&str; 8] = [
    "mask_tx", "mask_ty", "mask_xx", "mask_xy", "mask_yx", "mask_yy", "mask_px", "mask_py",
];
pub const MASK_MOTION_IDENTITY: [i64; 8] = [0, 0, UNIT, 0, 0, UNIT, 0, 0];

const UNIT: i64 = 62_500;
pub const MASK_MOTION_SCALE: [i64; 8] = [1_000_000, 1_000_000, UNIT, UNIT, UNIT, UNIT, UNIT, UNIT];

pub(crate) const fn motion_parameter(index: usize) -> EffectParameterDescriptor {
    let max = 1_000_000;
    EffectParameterDescriptor {
        name: MASK_MOTION_NAMES[index],
        min: -max,
        max,
        neutral: MASK_MOTION_IDENTITY[index],
        uniform: EffectUniform::MaskWindow,
    }
}

#[must_use]
pub fn mask_motion(effect: &Effect) -> [i64; 8] {
    std::array::from_fn(|index| {
        let descriptor = motion_parameter(index);
        effect
            .static_integer_parameter(descriptor.name)
            .unwrap_or(descriptor.neutral)
            .clamp(descriptor.min, descriptor.max)
    })
}

#[must_use]
pub fn has_mask_motion(effect: &Effect) -> bool {
    mask_motion(effect) != MASK_MOTION_IDENTITY
        || MASK_MOTION_NAMES
            .iter()
            .any(|name| effect.keyframes.contains_key(*name))
}
