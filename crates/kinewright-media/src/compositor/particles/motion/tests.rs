use super::*;

fn emitter() -> ParticleLook {
    ParticleLook {
        x_basis_points: 2500,
        y_basis_points: 0,
        amount: 2,
        size_basis_points: 100,
        speed_basis_points: 0,
        gravity_basis_points: 10_000,
        direction_tenths: 0,
        spread_tenths: 0,
        lifetime_ms: 1000,
        seed: 37,
        red: 255,
        green: 255,
        blue: 255,
        line_basis_points: 0,
        shutter_degrees: 0,
    }
}

fn sample(preset: ParticlePreset, look: ParticleLook, frame: i64) -> Vec<Instance> {
    instances(
        preset,
        look,
        TimeCode(frame),
        Rational::new(24_000, 1001).unwrap(),
        (1600, 1000),
    )
    .unwrap()
}

fn near(actual: f32, expected: f64, tolerance: f64) {
    assert!(
        (f64::from(actual) - expected).abs() <= tolerance,
        "{actual} vs {expected} ± {tolerance}"
    );
}

#[test]
fn staggered_free_fall_at_fractional_rate_wraps_each_slot_independently() {
    // Seed 37 starts slots 0 and 1 at 2333839761 and 1382594032 ticks of 2^32.
    // Free fall from rest gives y = 500 * (age in seconds)^2.
    for (frame, heights) in [
        (0, [147.636_027, 51.813_107]),
        (10, [461.253_949, 273.055_764]),
        (11, [0.002_379, 304.747_748]),
        (i64::MAX - 1, [7.037_655, 402.448_265]),
        (i64::MAX, [12.855_700, 440.737_116]),
    ] {
        let pair = sample(ParticlePreset::Sparks, emitter(), frame);
        assert_eq!(pair.len(), 2);
        for (particle, expected) in pair.iter().zip(heights) {
            near(particle.center[0], 400.0, 0.0001);
            near(particle.center[1], expected, 0.0001);
        }
    }
}

#[test]
fn shutter_follows_the_instantaneous_ballistic_velocity() {
    let mut look = emitter();
    look.speed_basis_points = 8000;
    look.direction_tenths = 300;
    look.shutter_degrees = 180;
    let spark = sample(ParticlePreset::Sparks, look, 0)[0];
    let age = 2_333_839_761.0 / 4_294_967_296.0;
    let vx = (f64::from(spark.center[0]) - 400.0) / age;
    let initial_vy = vx / 3.0_f64.sqrt();
    assert!((544.0..=1056.0).contains(&vx.hypot(initial_vy)));
    let vy = initial_vy + 1000.0 * age;
    let speed = vx.hypot(vy);
    near(
        spark.center[1],
        initial_vy * age + 500.0 * age * age,
        0.0001,
    );
    near(spark.axis[0], vx / speed, 1e-6);
    near(spark.axis[1], vy / speed, 1e-6);
    near(
        2.0 * (spark.radii[0] - spark.radii[1]),
        speed * 1001.0 / 48_000.0,
        0.0001,
    );
    look.shutter_degrees = 0;
    let point = sample(ParticlePreset::Sparks, look, 0)[0];
    near(point.radii[0], f64::from(point.radii[1]), 1e-6);
    assert_eq!(point.center, spark.center);
}

#[test]
fn only_reborn_slots_change_line_position_even_across_long_seeks() {
    let mut look = emitter();
    look.line_basis_points = 5000;
    let at = |frame| sample(ParticlePreset::Sparks, look, frame);
    let start = at(0);
    let before = at(10);
    let after = at(11);
    assert_eq!(start[0].center[0], before[0].center[0]);
    assert_ne!(before[0].center[0], after[0].center[0]);
    assert_eq!(before[1].center[0], after[1].center[0]);
    assert_eq!(at(0), start);

    look.lifetime_ms = 125;
    let distant = |frame| {
        instances(
            ParticlePreset::Sparks,
            look,
            TimeCode(frame),
            Rational::new(1, u32::MAX).unwrap(),
            (1600, 1000),
        )
        .unwrap()[0]
    };
    // These two births are an exact multiple of 2^64 generations apart.
    let early = distant(0);
    let late = distant(1 << 61);
    near(late.center[1], f64::from(early.center[1]), 1e-6);
    assert_ne!(early.center[0], late.center[0]);
    near(distant(i64::MAX).center[1], 147.636_027 / 64.0, 1e-6);
}

#[test]
fn amount_ramps_and_scrubbing_preserve_the_surviving_slots() {
    for preset in ParticlePreset::ALL {
        let mut look = preset.look();
        look.amount = 4096;
        let full = sample(preset, look, 798);
        assert_eq!(full.len(), 4096);
        assert_eq!(bytemuck::cast_slice::<_, u8>(&full).len(), 163_840);
        for particle in &full {
            assert!(particle.center.iter().all(|v| v.is_finite()));
            assert!(particle.radii.iter().all(|v| v.is_finite() && *v >= 1.0));
            assert!(particle.tint.iter().all(|v| (0.0..=1.0).contains(v)));
            near(particle.axis[0].hypot(particle.axis[1]), 1.0, 1e-6);
        }
        for count in [0, 1, 250, 2048, 17, 4096] {
            look.amount = count;
            let ramp = sample(preset, look, 798);
            assert_eq!(ramp, full[..usize::try_from(count).unwrap()]);
        }
        look.amount = 1;
        look.seed += 1;
        assert_ne!(sample(preset, look, 798)[0], full[0]);
        look.seed -= 1;
        assert_ne!(sample(preset, look, 799)[0], full[0]);
        assert_eq!(sample(preset, look, 798)[0], full[0]);
    }
}

#[test]
fn reject_invalid_draws_before_sampling() {
    for (frame, amount, lifetime_ms) in [(-1, 0, 50), (0, 4097, 50), (0, -1, 50), (0, 1, 0)] {
        let look = ParticleLook {
            amount,
            lifetime_ms,
            ..emitter()
        };
        assert!(matches!(
            instances(
                ParticlePreset::Snow,
                look,
                TimeCode(frame),
                Rational::default(),
                (16, 16)
            ),
            Err(MediaError::Backend(_))
        ));
    }
}

#[test]
fn emitter_translation_and_size_keys_preserve_motion_and_tint() {
    for preset in ParticlePreset::ALL {
        let mut look = preset.look();
        look.amount = 24;
        look.size_basis_points = 500;
        look.shutter_degrees = 0;
        let original = sample(preset, look, 77);
        look.x_basis_points -= 1250;
        look.y_basis_points += 2500;
        look.size_basis_points *= 2;
        look.red = 0;
        look.green = 0;
        let edited = sample(preset, look, 77);
        for (a, b) in original.iter().zip(edited) {
            near(b.center[0] - a.center[0], -200.0, 0.00025);
            near(b.center[1] - a.center[1], 250.0, 0.00025);
            assert_eq!(a.axis, b.axis);
            assert_eq!(a.radii.map(|v| 2.0 * v), b.radii);
            assert_eq!(b.tint, [0.0, 0.0, a.tint[2], a.tint[3]]);
        }
    }
}

#[test]
fn tiny_round_particles_retain_area_and_confetti_turns_edge_on() {
    let mut look = emitter();
    look.size_basis_points = 1;
    let tiny = sample(ParticlePreset::Snow, look, 0)[0];
    look.size_basis_points = 2;
    let larger = sample(ParticlePreset::Snow, look, 0)[0];
    assert_eq!(tiny.radii, [1.0, 1.0]);
    assert!(tiny.tint[3] > 0.0);
    near(larger.tint[3] / tiny.tint[3], 4.0, 1e-6);

    look.size_basis_points = 500;
    look.amount = 32;
    let paper = sample(ParticlePreset::Confetti, look, 0);
    let later = sample(ParticlePreset::Confetti, look, 4)[0];
    assert!(paper.iter().any(|p| p.tint[..3] != paper[0].tint[..3]));
    assert_ne!(paper[0].axis, later.axis);
    assert_eq!(paper[0].radii[0], later.radii[0]);
    assert!((paper[0].radii[1] - later.radii[1]).abs() > 0.1);
}

#[test]
fn point_line_and_cone_follow_the_keyed_emitter() {
    let mut look = ParticleLook {
        speed_basis_points: 1000,
        gravity_basis_points: 0,
        direction_tenths: -900,
        amount: 128,
        ..emitter()
    };
    let point = sample(ParticlePreset::Sparks, look, 0);
    for p in &point {
        near(p.center[0], 400.0, 0.0001);
        assert!(p.center[1] < 0.0);
    }
    look.line_basis_points = 5000;
    let line = sample(ParticlePreset::Sparks, look, 0);
    assert!(line.iter().all(|p| (0.0..=800.0).contains(&p.center[0])));
    assert!(line.iter().any(|p| p.center[0] < 40.0));
    assert!(line.iter().any(|p| p.center[0] > 760.0));
    look.line_basis_points = 0;
    look.spread_tenths = 600;
    let cone = sample(ParticlePreset::Sparks, look, 0);
    assert!(
        cone.iter()
            .all(|p| p.axis[0].abs() <= 0.5 && p.axis[1] < 0.0)
    );
    assert!(cone.iter().any(|p| p.axis[0] < -0.45));
    assert!(cone.iter().any(|p| p.axis[0] > 0.45));
}

#[test]
fn swaying_streaks_follow_the_tangent_to_the_path() {
    for preset in [
        ParticlePreset::Dust,
        ParticlePreset::Snow,
        ParticlePreset::Embers,
    ] {
        let look = ParticleLook {
            speed_basis_points: 3000,
            direction_tenths: 900,
            spread_tenths: 450,
            gravity_basis_points: -1250,
            shutter_degrees: 360,
            lifetime_ms: 3000,
            ..emitter()
        };
        let at = |frame| {
            instances(
                preset,
                look,
                TimeCode(frame),
                Rational::new(1000, 1).unwrap(),
                (1600, 1000),
            )
            .unwrap()[0]
        };
        let (prev, now, next) = (at(499), at(500), at(501));
        let distance = 2.0 * (now.radii[0] - now.radii[1]);
        for i in 0..2 {
            let displacement = (next.center[i] - prev.center[i]) / 2.0;
            near(now.axis[i] * distance, f64::from(displacement), 0.0001);
        }
    }
}

#[test]
fn shared_controls_still_give_each_preset_its_own_motion_and_light() {
    let look = ParticleLook {
        speed_basis_points: 2400,
        spread_tenths: 450,
        gravity_basis_points: 0,
        ..emitter()
    };
    let field = ParticlePreset::ALL.map(|preset| sample(preset, look, 0));
    for (index, pair) in field.iter().enumerate() {
        for other in &field[..index] {
            assert_ne!(pair[0].center, other[0].center);
            assert_ne!(pair[0].tint, other[0].tint);
        }
    }
    let at = |preset, frame| sample(preset, look, frame)[0].tint;
    let snow = at(ParticlePreset::Snow, 0);
    assert!(snow[2] > snow[0]);
    let dust = at(ParticlePreset::Dust, 0);
    assert!(dust[3] < snow[3]);
    assert!(dust[0] > dust[2]);
    let spark = at(ParticlePreset::Sparks, 0);
    assert!(spark[1] > at(ParticlePreset::Sparks, 4)[1]);
    let ember = at(ParticlePreset::Embers, 0);
    assert!(ember[0] > ember[1] && ember[1] > ember[2]);
    assert!((ember[3] - at(ParticlePreset::Embers, 2)[3]).abs() > 0.001);
}
