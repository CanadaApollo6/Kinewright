//! MO9 integration through the ordinary clip, shot and delivery paths.

use kinewright_core::{
    AutomationCurve, BlendMode, ClipContent, ColorContext, Document, Keyframe,
    KeyframeInterpolation, MatteChannel, Operation, ParamValue, ParticlePreset, Rational,
    SolidColor, TimeCode, Track, TrackId, TrackKind, TrackMatte,
};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{blend3, document_sized, opacity, solid},
    mo3_fixtures::{grouped, working},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    timeline::{TimelineVisualLayer, visual_layers_at},
};

fn project(preset: ParticlePreset) -> Document {
    let plate = solid(1, [40, 57, 88], BlendMode::Normal, vec![]);
    let mut doc = document_sized((256, 144), vec![plate]);
    doc.tracks[0].clips[0].source_range.end = TimeCode(90);
    doc.duration = TimeCode(90);
    doc.fps = Rational::new(30_000, 1_001).unwrap();
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        },
    }
    .apply(&mut doc)
    .unwrap();
    Operation::AddParticleClip {
        track: TrackId(2),
        timeline_start: TimeCode(5),
        duration: TimeCode(80),
        preset,
        effects: vec![],
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    doc
}

fn animated() -> Document {
    let mut doc = project(ParticlePreset::Sparks);
    let emitter = &doc.tracks[1].clips[0];
    let (clip, effect) = (emitter.id, emitter.effects[0].id);
    for (name, values) in [
        ("x_basis_points", [3800, 6400]),
        ("y_basis_points", [7800, 6500]),
        ("size_basis_points", [90, 160]),
        ("amount", [150, 350]),
    ] {
        let keyframes = [0, 79]
            .into_iter()
            .zip(values)
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect();
        Operation::SetEffectKeyframes {
            clip,
            effect,
            name: name.into(),
            curve: AutomationCurve {
                keyframes,
                motion: None,
            },
        }
        .apply(&mut doc)
        .unwrap();
    }
    doc
}

fn edited(original: &Document) -> Document {
    let mut doc = original.clone();
    let clip = doc.tracks[1].clips[0].id;
    Operation::TrimClip {
        clip,
        new_source: TimeCode(9)..TimeCode(76),
    }
    .apply(&mut doc)
    .unwrap();
    Operation::SplitClip {
        clip,
        at: TimeCode(47),
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    doc
}

#[test]
fn emitter_time_and_keys_follow_the_original_through_trim_and_split() {
    let original = animated();
    let cut = edited(&original);
    for frame in 14..81 {
        let layers = visual_layers_at(&cut, TimeCode(frame)).unwrap();
        let TimelineVisualLayer::Particles(layer) = &layers[1] else {
            panic!("missing emitter")
        };
        assert_eq!(layer.at, TimeCode(frame - 5));
        assert_eq!(layer.fps, original.fps);
        assert_eq!(layer.preset, ParticlePreset::Sparks);
        let expected = visual_layers_at(&original, TimeCode(frame)).unwrap();
        assert_eq!(layer.effects, expected[1].effects());
        assert_eq!(layer.blend_mode, BlendMode::Add);
    }
}

fn same_pixels<T: PartialEq>(actual: &[T], reference: &[T], label: &str) {
    assert_eq!(actual.len(), reference.len(), "{label}");
    if let Some(i) = actual.iter().zip(reference).position(|(a, b)| a != b) {
        panic!("{label} differs at element {i}");
    }
}

#[test]
fn all_presets_draw_and_survive_a_shot_on_the_same_raster() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut r = FrameRenderer::legacy_fixture(gpu);
    let mut pictures = Vec::new();
    for preset in ParticlePreset::ALL {
        let doc = project(preset);
        let plate = working(&mut r, &doc, 0);
        let image = working(&mut r, &doc, 31);
        let next = working(&mut r, &doc, 32);
        assert_ne!(image.pixels, plate.pixels, "{preset:?} is invisible");
        assert_ne!(image.pixels, next.pixels, "{preset:?} did not move");
        assert!(
            !pictures.contains(&image.pixels),
            "{preset:?} was indistinguishable"
        );
        let shot = grouped(&doc, 1, &[1, 2]);
        let nested = working(&mut r, &shot, 31);
        let step = |value| half::f16::from_f32(value).to_bits();
        assert_eq!(image.pixels.len(), nested.pixels.len());
        let worst = image
            .pixels
            .iter()
            .zip(&nested.pixels)
            .map(|(&flat, &group)| step(flat).abs_diff(step(group)))
            .max()
            .unwrap();
        println!("MO9 {preset:?} grouped vs flat: {worst} half steps");
        assert!(worst <= 1, "{preset:?} changed by {worst} half steps");
        pictures.push(image.pixels);
    }
}

#[test]
fn scrubbed_cut_matches_sequential_delivery_at_each_edge() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut r = FrameRenderer::legacy_fixture(gpu.clone());
    let doc = animated();
    let cut = edited(&doc);
    let (w, h) = doc.resolution;
    let stride = w as usize * 8;
    let mut bytes = vec![0; stride * h as usize];
    let mut saved = Vec::new();
    let full = RenderScale::FullResolution;
    for at in [14, 15, 46, 47, 48, 79, 80] {
        let delivery = r
            .render_delivery(&doc, TimeCode(at), (w, h), full, DecodeStrategy::Seek)
            .unwrap();
        r.render_delivery_into(
            &cut,
            TimeCode(at),
            (w, h),
            full,
            DecodeStrategy::Sequential,
            &mut bytes,
            stride,
        )
        .unwrap();
        same_pixels(&bytes, &delivery.rgba64le, &format!("export frame {at}"));
        let reference = working(&mut r, &doc, at);
        saved.push((at, reference.pixels));
    }
    let mut cold = FrameRenderer::legacy_fixture(gpu);
    for index in [6, 5, 4, 3, 2, 1, 0, 4, 0, 6, 3] {
        let (at, expected) = &saved[index];
        let actual = working(&mut cold, &cut, *at);
        same_pixels(
            bytemuck::cast_slice::<f32, u32>(&actual.pixels),
            bytemuck::cast_slice::<f32, u32>(expected),
            &format!("seek frame {at}"),
        );
    }
}

fn paint_plate(doc: &mut Document, rgb: [u8; 3]) {
    let [r, g, b] = rgb;
    doc.tracks[0].clips[0].content = ClipContent::Solid(SolidColor { r, g, b });
}

#[test]
fn every_blend_uses_the_same_particle_coverage_as_an_alpha_matte() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut r = FrameRenderer::legacy_fixture(gpu);
    let mut doc = project(ParticlePreset::Confetti);
    let at = 46;
    let mut mask = doc.clone();
    paint_plate(&mut mask, [255; 3]);
    mask.tracks[0].clips[0].track_matte = Some(TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    });
    mask.validate().unwrap();
    let alpha = working(&mut r, &mask, at);
    let mut black = doc.clone();
    paint_plate(&mut black, [0; 3]);
    let source = working(&mut r, &black, at);
    assert!(alpha.pixels.as_chunks::<4>().0.iter().any(|p| p[0] > 0.5));
    assert!(alpha.pixels.as_chunks::<4>().0.iter().any(|p| p[0] == 0.0));
    let background = [75, 148, 220];
    paint_plate(&mut doc, background);
    let plate = crate::mo2_fixtures::working(background);
    doc.tracks[1].clips[0].effects.push(opacity(2, 60));
    for blend in BlendMode::ALL {
        doc.tracks[1].clips[0].blend_mode = blend;
        doc.validate().unwrap();
        let actual = working(&mut r, &doc, at);
        for ((pixel, s), a) in actual
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(source.pixels.as_chunks::<4>().0)
            .zip(alpha.pixels.as_chunks::<4>().0)
        {
            let unassociated = std::array::from_fn(|c| if a[0] > 0.0 { s[c] / a[0] } else { 0.0 });
            let expected = blend3(blend, unassociated, plate, 0.6 * a[0]);
            for c in 0..3 {
                assert!(
                    (expected[c] - pixel[c]).abs() <= 0.002,
                    "{blend:?}: expected {expected:?}, actual {pixel:?}, alpha {}",
                    a[0]
                );
            }
        }
    }
}

#[test]
fn a_full_hdr_emitter_clears_at_zero_with_one_readback_per_frame() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut r = FrameRenderer::legacy_fixture(gpu.clone());
    let mut doc = project(ParticlePreset::Snow);
    doc.color_context = ColorContext::hdr_rec2020();
    let control = working(&mut r, &doc, 0);
    let mut first: Option<Vec<f32>> = None;
    for amount in [4096, 0, 4096] {
        doc.tracks[1].clips[0].effects[0]
            .parameters
            .insert("amount".into(), ParamValue::Integer(amount));
        doc.validate().unwrap();
        let count = gpu.full_frame_readbacks();
        let pixels = working(&mut r, &doc, 37).pixels;
        assert_eq!(gpu.full_frame_readbacks() - count, 1);
        assert!(pixels.iter().all(|v| v.is_finite()));
        if amount == 0 {
            assert!(pixels == control.pixels, "stale particles at zero amount");
        } else {
            assert!(pixels != control.pixels, "empty maximum field");
            if let Some(reference) = &first {
                same_pixels(&pixels, reference, "full count after zero");
            } else {
                first = Some(pixels);
            }
        }
    }
}

#[test]
fn reversing_a_shot_replays_the_same_keyed_particles_across_the_cut() {
    use kinewright_core::{FrameSampling, TimeRemap};

    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let original = animated();
    let mut reversed = grouped(&edited(&original), 1, &[1, 2, 3]);
    let clip = crate::mo3_fixtures::shot_clip(&mut reversed, 1).id;
    let keyframes = [(0, 80_000), (66, 14_000)]
        .map(|(at, value)| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        })
        .to_vec();
    Operation::SetClipTimeRemap {
        clip,
        remap: TimeRemap {
            fractions: None,
            curve: AutomationCurve {
                keyframes,
                motion: None,
            },
            duration: TimeCode(67),
            sampling: FrameSampling::Nearest,
        },
    }
    .apply(&mut reversed)
    .unwrap();
    reversed.validate().unwrap();
    let mut reference = FrameRenderer::legacy_fixture(gpu.clone());
    let mut preview = FrameRenderer::legacy_fixture(gpu);
    for frame in [0, 1, 32, 33, 34, 65, 66] {
        let expected = working(&mut reference, &original, 80 - frame);
        let actual = working(&mut preview, &reversed, frame);
        same_pixels(
            bytemuck::cast_slice::<f32, u32>(&actual.pixels),
            bytemuck::cast_slice::<f32, u32>(&expected.pixels),
            &format!("reversed frame {frame}"),
        );
    }
}
