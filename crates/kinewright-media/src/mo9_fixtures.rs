//! MO9 integration through the ordinary clip, shot and delivery paths.

use kinewright_core::{
    AutomationCurve, BlendMode, Document, Keyframe, KeyframeInterpolation, Operation,
    ParticlePreset, Rational, TimeCode, Track, TrackId, TrackKind,
};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{document_sized, solid},
    mo3_fixtures::{grouped, working},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    timeline::{TimelineVisualLayer, visual_layers_at},
};

fn project(preset: ParticlePreset) -> Document {
    let mut plate = solid(1, [40, 57, 88], BlendMode::Normal, vec![]);
    plate.source_range.end = TimeCode(90);
    let mut doc = document_sized((256, 144), vec![plate]);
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
        assert_eq!(image.pixels, nested.pixels, "in a shot: {preset:?}");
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
        assert_eq!(bytes, delivery.rgba64le, "export frame {at}");
        let reference = working(&mut r, &doc, at);
        saved.push((at, reference.pixels));
    }
    let mut cold = FrameRenderer::legacy_fixture(gpu);
    for index in [6, 5, 4, 3, 2, 1, 0, 4, 0, 6, 3] {
        let (at, expected) = &saved[index];
        let actual = working(&mut cold, &cut, *at);
        assert_eq!(
            bytemuck::cast_slice::<f32, u32>(&actual.pixels),
            bytemuck::cast_slice::<f32, u32>(expected),
            "seek frame {at}"
        );
    }
}
