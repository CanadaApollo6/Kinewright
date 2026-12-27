use super::*;
use crate::mo2_fixtures::opacity;
use kinewright_core::{ColorContext, CompositeId, CompositeShot, ModelScreen};

const RED: [u8; 3] = [230, 78, 15];
const BLUE: [u8; 3] = [10, 115, 247];
const SCREEN: CompositeId = CompositeId(7);

fn screen_scene(temp: &TempDirectory, renderer: &mut FrameRenderer) -> Document {
    let source = temp.path("display.glb");
    let store = ModelStore::for_project(&temp.path("display.kinewright")).unwrap();
    fs::write(&source, crate::model_screen_fixture()).unwrap();
    let asset = store.import(&source, ModelAssetId(1)).unwrap();
    let part = asset.parts.as_ref().unwrap()[0].clone();
    let mut doc = project(asset);
    let mut red = solid(11, RED, BlendMode::Normal, vec![]);
    red.source_range.end = TimeCode(32);
    let mut blue = solid(12, BLUE, BlendMode::Normal, vec![opacity(29, 50)]);
    blue.timeline_start = TimeCode(32);
    blue.source_range.end = TimeCode(10);
    doc.composites.push(CompositeShot {
        id: SCREEN,
        name: "Screen".into(),
        tracks: vec![Track {
            id: TrackId(9),
            clips: vec![red, blue],
            ..doc.tracks[0].clone()
        }],
        markers: vec![],
        audio_mix: Default::default(),
        fps: Rational::new(30_000, 1001).unwrap(),
        resolution: (128, 96),
        duration: TimeCode(42),
        template_fields: Default::default(),
    });
    Operation::SetModelScreen {
        clip: doc.tracks[1].clips[0].id,
        screen: Some(ModelScreen { part, shot: SCREEN }),
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    let grant = renderer.legacy_grant().unwrap();
    let mut published = crate::model::PublishedModels::default();
    published.publish(grant, &doc.model_assets, &store);
    let mut library = LutLibrary::default();
    library.models = published.bind(Some(grant), &doc.model_assets);
    renderer.set_lut_library(Arc::new(library));
    doc
}

fn center(pixels: &[f32]) -> [f32; 4] {
    pixels.as_chunks::<4>().0[72 * 240 + 120]
}

#[test]
fn a_screen_replaces_its_surface_without_leaking_or_relighting_the_shot() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("surface-rgb");
    let mut renderer = FrameRenderer::legacy_fixture(gpu.clone());
    let mut doc = screen_scene(&temp, &mut renderer);
    for color in [ColorContext::default(), ColorContext::hdr_rec2020()] {
        doc.color_context = color;
        let mut plate = doc.clone();
        plate.tracks.pop();
        let background = working(&mut renderer, &plate, 4);
        let mut control = |rgb, opacity_pct| {
            let mut flat = document_sized(
                doc.resolution,
                vec![
                    solid(1, [0; 3], BlendMode::Normal, vec![]),
                    solid(2, rgb, BlendMode::Normal, vec![opacity(3, opacity_pct)]),
                ],
            );
            flat.color_context = doc.color_context.clone();
            center(&working(&mut renderer, &flat, 0).pixels)
        };
        let red = control(RED, 100);
        let blue = control(BLUE, 50);
        let black = [0., 0., 0., 1.];
        let mut cut = doc.clone();
        let clip = cut.tracks[1].clips[0].id;
        Operation::TrimClip {
            clip,
            new_source: TimeCode(7)..TimeCode(44),
        }
        .apply(&mut cut)
        .unwrap();
        Operation::SplitClip {
            clip,
            at: TimeCode(28),
        }
        .apply(&mut cut)
        .unwrap();
        for (at, expected) in [
            (28, red),
            (29, blue),
            (36, blue),
            (37, black),
            (10, red),
            (29, blue),
        ] {
            let before = gpu.full_frame_readbacks();
            let actual = working(&mut renderer, &cut, at);
            assert_eq!(gpu.full_frame_readbacks() - before, 1);
            assert_eq!(actual.pixels[..4], background.pixels[..4]);
            let pixel = center(&actual.pixels);
            for (v, e) in pixel.into_iter().zip(expected) {
                assert!(
                    (v - e).abs() <= 0.001,
                    "screen at {at}: {pixel:?} vs {expected:?}"
                );
            }
            assert!(actual.pixels == working(&mut renderer, &doc, at).pixels);
        }
    }
}
