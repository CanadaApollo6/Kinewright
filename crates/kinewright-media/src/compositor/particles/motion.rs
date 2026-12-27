use std::f64::consts::TAU;

use kinewright_core::{MediaError, ParticleLook, ParticlePreset, Rational, TimeCode};

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Instance {
    pub(super) center: [f32; 2],
    pub(super) axis: [f32; 2],
    pub(super) radii: [f32; 2],
    pub(super) tint: [f32; 4],
}

pub(super) fn instances(
    preset: ParticlePreset,
    look: ParticleLook,
    at: TimeCode,
    fps: Rational,
    raster: (u32, u32),
) -> Result<Vec<Instance>, MediaError> {
    if !fps.is_valid() || at.frames() < 0 || !(50..=30_000).contains(&look.lifetime_ms) {
        return Err(MediaError::Backend("Invalid particle clock".into()));
    }
    if !(0..=4096).contains(&look.amount) || raster.0 == 0 || raster.1 == 0 {
        return Err(MediaError::Backend("Invalid particle draw size".into()));
    }
    let ticks = u128::from(at.frames().cast_unsigned()) * u128::from(fps.denominator()) * 1000;
    let period = u128::from(look.lifetime_ms.cast_unsigned()) * u128::from(fps.numerator());
    let cycles = ticks / period;
    let remainder = ticks % period;
    #[allow(clippy::cast_precision_loss)]
    let exposure = f64::from(fps.denominator()) / f64::from(fps.numerator())
        * look.shutter_degrees as f64
        / 360.0;
    let seed = look.seed.cast_unsigned() << 32;
    let amount = u32::try_from(look.amount).unwrap();
    Ok((0..amount)
        .map(|slot| {
            let birth = Birth::at(seed | u64::from(slot), cycles, remainder, period);
            birth.sample(preset, &look, exposure, raster)
        })
        .collect())
}

// SplitMix64. Each slot owns its phase and each birth owns its variations.
fn mix(value: u64) -> u64 {
    let value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

struct Birth {
    key: u64,
    phase: f64,
}

impl Birth {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn at(slot: u64, cycles: u128, remainder: u128, period: u128) -> Self {
        // Reduce the frame clock before appending the slot's 32 fractional bits.
        // Even at i64::MAX only the final fraction needs floating point.
        let staggered = (remainder << 32) + u128::from(mix(slot) >> 32) * period;
        let period = period << 32;
        let (generation, elapsed) = if staggered >= period {
            (cycles + 1, staggered - period)
        } else {
            (cycles, staggered)
        };
        let key =
            mix(slot ^ mix((generation >> 64) as u64) ^ mix(generation as u64).rotate_left(17));
        Self {
            key,
            phase: elapsed as f64 / period as f64,
        }
    }

    fn variation(&self, channel: u64) -> f64 {
        let bits = u32::try_from(mix(self.key.wrapping_add(channel)) >> 32).unwrap();
        f64::from(bits) / 4_294_967_296.0
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn sample(
        &self,
        preset: ParticlePreset,
        look: &ParticleLook,
        exposure: f64,
        raster: (u32, u32),
    ) -> Instance {
        let scale = f64::from(raster.0.min(raster.1)) / 10_000.0;
        let age = self.phase * look.lifetime_ms as f64 / 1000.0;
        let gravity = scale * look.gravity_basis_points as f64;
        let depth = self.variation(0);
        let speed = scale * look.speed_basis_points as f64 * (0.68 + depth * 0.64);
        let angle = (look.direction_tenths as f64
            + (self.variation(1) - 0.5) * look.spread_tenths as f64)
            * TAU
            / 3600.0;
        let (dy, dx) = angle.sin_cos();
        let start =
            look.x_basis_points as f64 + (self.variation(2) - 0.5) * look.line_basis_points as f64;
        let (sway, drift) = self.sway(
            preset,
            age,
            speed * (look.spread_tenths as f64 / 360.0).min(1.0),
        );
        let center = [
            f64::from(raster.0) * start / 10_000.0 + dx * speed * age - dy * sway,
            f64::from(raster.1) * look.y_basis_points as f64 / 10_000.0
                + (dy * speed + 0.5 * gravity * age) * age
                + dx * sway,
        ];
        let velocity = [
            dx * speed - dy * drift,
            dy * speed + gravity * age + dx * drift,
        ];
        let travel = velocity[0].hypot(velocity[1]);
        let mut axis = if travel > 0.0 {
            velocity.map(|v| v / travel)
        } else {
            [dx, dy]
        };
        let radius = look.size_basis_points as f64 * scale * (0.26 + 0.39 * depth);
        let mut radii = [radius + 0.5 * travel * exposure, radius];
        let (color, mut alpha) = self.appearance(preset, age, depth);
        if matches!(preset, ParticlePreset::Confetti) {
            let spin = (self.variation(3) * TAU + age * (2.0 + 3.0 * depth))
                * if self.variation(4) < 0.5 { -1.0 } else { 1.0 };
            if exposure == 0.0 || travel == 0.0 {
                axis = [spin.cos(), spin.sin()];
            }
            radii[1] *= 0.1
                + 0.46
                    * (self.variation(5) * TAU + age * (4.0 + 5.0 * depth))
                        .cos()
                        .abs();
        }
        // Keep a sample under narrow billboards and conserve integrated coverage.
        for extent in &mut radii {
            if *extent < 1.0 {
                alpha *= *extent;
                *extent = 1.0;
            }
        }
        let [r, g, b] = [look.red, look.green, look.blue].map(|value| value as f64 / 255.0);
        Instance {
            center: center.map(|v| v as f32),
            axis: axis.map(|v| v as f32),
            radii: radii.map(|v| v as f32),
            tint: [
                (r * color[0]) as f32,
                (g * color[1]) as f32,
                (b * color[2]) as f32,
                alpha as f32,
            ],
        }
    }

    fn sway(&self, preset: ParticlePreset, age: f64, speed: f64) -> (f64, f64) {
        let (strength, frequency) = match preset {
            ParticlePreset::Dust => (0.31, 1.2),
            ParticlePreset::Sparks => return (0.0, 0.0),
            ParticlePreset::Snow => (0.56, 2.1),
            ParticlePreset::Confetti => (0.48, 5.3),
            ParticlePreset::Embers => (0.36, 3.5),
        };
        let phase = TAU * self.variation(6);
        let rate = frequency * (0.75 + self.variation(7) * 0.5);
        // Wind starts at zero velocity so the launch stays in the emitter cone.
        let elapsed = rate * age;
        let ramp = 1.0 / (1.0 + elapsed);
        let (sin, cos) = (phase + elapsed * (1.0 - ramp)).sin_cos();
        let peak = speed * strength;
        (
            peak * (sin - phase.sin()) / rate,
            peak * cos * (1.0 - ramp * ramp),
        )
    }

    fn appearance(&self, preset: ParticlePreset, age: f64, depth: f64) -> ([f64; 3], f64) {
        let tone = self.variation(8);
        let fade = |start: f64, end: f64| {
            (self.phase / start).min(1.0) * ((1.0 - self.phase) / end).min(1.0)
        };
        match preset {
            ParticlePreset::Dust => {
                let glint = (age * 1.9 + tone * TAU).sin();
                (
                    [1.0, 0.95 + tone * 0.05, 0.86 + tone * 0.14],
                    fade(0.12, 0.22) * (0.22 + 0.28 * depth + 0.1 * glint),
                )
            }
            ParticlePreset::Sparks => {
                let heat = (1.0 - self.phase) * (0.6 + 0.4 * tone);
                (
                    [1.0, 0.62 + 0.38 * heat, 0.24 + 0.76 * heat],
                    fade(0.025, 0.38) * (0.72 + 0.28 * depth),
                )
            }
            ParticlePreset::Snow => (
                [0.92 + tone * 0.08, 0.97 + tone * 0.03, 1.0],
                fade(0.04, 0.11) * (0.54 + 0.45 * depth),
            ),
            ParticlePreset::Confetti => {
                const PAPER: [[f64; 3]; 6] = [
                    [1.0, 0.22, 0.36],
                    [1.0, 0.78, 0.16],
                    [0.18, 0.93, 0.73],
                    [0.23, 0.62, 1.0],
                    [0.74, 0.38, 1.0],
                    [1.0, 0.45, 0.16],
                ];
                let color = PAPER[usize::try_from(self.key % PAPER.len() as u64).unwrap()];
                (color, fade(0.035, 0.12) * 0.98)
            }
            ParticlePreset::Embers => {
                let flicker = (age * (8.0 + 6.0 * tone) + self.variation(9) * TAU).sin();
                (
                    [1.0, 0.55 + 0.45 * tone, 0.32 + 0.68 * tone],
                    fade(0.075, 0.31) * (0.57 + 0.23 * depth + 0.19 * flicker),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests;
