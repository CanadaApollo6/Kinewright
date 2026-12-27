use super::*;
use crate::mo2_fixtures::opacity;
use kinewright_core::{
    AudioMix, ColorContext, CompositeId, CompositeShot, ModelScreen, TemplateFields,
};

const RED: [u8; 3] = [230, 78, 15];
const BLUE: [u8; 3] = [10, 115, 247];
const SCREEN: CompositeId = CompositeId(7);

fn screen_scene(temp: &TempDirectory, renderer: &mut FrameRenderer) -> Document {
    screen_with(temp, renderer, crate::model_screen_fixture())
}

fn screen_with(temp: &TempDirectory, renderer: &mut FrameRenderer, glb: Vec<u8>) -> Document {
    let source = temp.path("display.glb");
    let store = ModelStore::for_project(&temp.path("display.kinewright")).unwrap();
    fs::write(&source, glb).unwrap();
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
        audio_mix: AudioMix::default(),
        fps: Rational::new(30_000, 1001).unwrap(),
        resolution: (128, 96),
        duration: TimeCode(42),
        template_fields: TemplateFields::default(),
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
            // The fitted sphere occupies 75% of the short side. Look for
            // leakage across the whole plate, allowing two filter pixels.
            for (i, (sample, plate)) in actual
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(background.pixels.as_chunks::<4>().0)
                .enumerate()
            {
                let dx = (i % 240).abs_diff(120);
                let dy = (i / 240).abs_diff(72);
                if dx * dx + dy * dy > 56 * 56 {
                    assert_eq!(sample, plate, "off model at {i}, frame {at}");
                }
            }
            let pixel = center(&actual.pixels);
            for (v, e) in pixel.into_iter().zip(expected) {
                assert!(
                    (v - e).abs() <= 0.001,
                    "screen at {at}: {pixel:?} vs {expected:?}"
                );
            }
            assert_eq!(actual.pixels, working(&mut renderer, &doc, at).pixels);
        }
    }
}

#[test]
fn part_pick_uses_visible_coverage_and_verifies_a_legacy_catalog() {
    use crate::mo2_fixtures::effect;
    use kinewright_core::{MatteChannel, TrackMatte};
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("pick-screen");
    let mut renderer = FrameRenderer::legacy_fixture(gpu.clone());
    let mut doc = screen_scene(&temp, &mut renderer);
    let reads = gpu.full_frame_readbacks();
    let clip = doc.tracks[1].clips[0].id;
    let mut pick = |doc: &Document, pixel| {
        renderer
            .pick_model_part(doc, TimeCode(3), clip, pixel)
            .unwrap()
    };
    let center = (120, 72);
    let part = doc.model_assets[0].parts.as_ref().unwrap()[0].clone();
    let hit = pick(&doc, center).unwrap();
    assert_eq!(hit.part, part);
    assert!(hit.parts.is_none());
    assert_eq!(pick(&doc, (1, 1)), None);
    Operation::SetModelScreen { clip, screen: None }
        .apply(&mut doc)
        .unwrap();
    let keys = doc.model_assets[0].parts.take();
    let old = pick(&doc, center).unwrap();
    assert_eq!(old.part, part);
    assert_eq!(old.parts, keys);
    let mask = pick_mask();
    let edge = (147, 72);
    assert!(pick(&doc, edge).is_some());
    doc.tracks[1].clips[0].effects.push(mask.clone());
    assert!(pick(&doc, center).is_some());
    assert_eq!(pick(&doc, edge), None);
    doc.tracks[1].clips[0].effects.pop();
    doc.tracks[0].clips[0].effects.push(mask);
    doc.tracks[1].clips[0].track_matte = Some(TrackMatte {
        track: TrackId(1),
        channel: MatteChannel::Alpha,
        invert: true,
    });
    assert!(pick(&doc, edge).is_some());
    assert_eq!(pick(&doc, center), None);
    doc.tracks[1].clips[0].track_matte = None;
    doc.tracks[1].clips[0].effects.push(effect(
        16,
        "transform",
        &[("scale_percent", 50), ("x_percent", 25)],
    ));
    assert!(pick(&doc, (180, 72)).is_some());
    assert_eq!(pick(&doc, center), None);
    assert_eq!(gpu.full_frame_readbacks(), reads);
}

fn nested_displays(temp: &TempDirectory, renderer: &mut FrameRenderer) -> Document {
    let mut doc = screen_scene(temp, renderer);
    let outer = &mut doc.tracks[1].clips[0];
    outer.effects[0].keyframes.clear();
    let mut inner = outer.clone();
    inner.id = kinewright_core::ClipId(31);
    inner.effects[0].id = kinewright_core::EffectId(31);
    inner.timeline_start = TimeCode::ZERO;
    let mut shot = doc.composites[0].clone();
    shot.id = CompositeId(12);
    shot.name = "Inner model".into();
    shot.tracks[0].id = TrackId(12);
    shot.tracks[0].clips = vec![inner];
    shot.duration = TimeCode(51);
    doc.composites.push(shot);
    Operation::SetModelScreen {
        clip: doc.tracks[1].clips[0].id,
        screen: Some(ModelScreen {
            part: doc.model_assets[0].parts.as_ref().unwrap()[0].clone(),
            shot: CompositeId(12),
        }),
    }
    .apply(&mut doc)
    .unwrap();
    doc
}

#[test]
fn nested_phones_cast_separate_shadows_on_the_screen_and_the_plate() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("screen-floors");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = nested_displays(&temp, &mut renderer);
    let plate = |id| {
        let mut clip = solid(id, [180, 180, 180], BlendMode::Normal, vec![]);
        clip.source_range.end = TimeCode(51);
        clip
    };
    doc.tracks[0].clips[0].content = plate(1).content;
    let background = Track {
        id: TrackId(17),
        clips: vec![plate(32)],
        ..doc.tracks[0].clone()
    };
    doc.composites[1].tracks.insert(0, background);
    let mut render = |outer, inner| {
        let mut scene = doc.clone();
        let shadow = |id, height| {
            crate::mo2_fixtures::effect(
                id,
                "model_floor",
                &[
                    ("height_basis_points", height),
                    ("opacity_basis_points", 8500),
                ],
            )
        };
        if outer {
            scene.tracks[1].clips[0].effects.push(shadow(45, -1000));
        }
        if inner {
            scene.composites[1].tracks[1].clips[0]
                .effects
                .push(shadow(46, -3000));
        }
        working(&mut renderer, &scene, 3).pixels
    };
    let neither = render(false, false);
    let shot = render(false, true);
    let plate = render(true, false);
    let both = render(true, true);
    let mut counts = [0; 2];
    for (i, off) in neither.iter().enumerate().step_by(4) {
        let inside = shot[i] < *off - 0.01;
        let outside = plate[i] < *off - 0.01;
        counts[0] += usize::from(inside);
        counts[1] += usize::from(outside);
        assert!(!inside || !outside);
        assert!((both[i] - (shot[i] + plate[i] - off)).abs() < 0.002);
    }
    assert!(counts[0] > 5 && counts[1] > 5, "{counts:?}");
    assert_eq!(both, render(true, true));
}

/// Each three-dimensional display depends on the next shot. The two
/// placements share one mesh, even when they need a different picture.
#[test]
fn a_model_showing_a_model_uses_separate_pictures_in_dependency_order() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("screen-on-screen");
    let mut renderer = FrameRenderer::legacy_fixture(gpu.clone());
    let doc = nested_displays(&temp, &mut renderer);
    let mut nested = grouped(&doc, 13, &[1, 2]);
    let plain = crate::mo3_fixtures::shot_clip(&mut nested, 13).id;
    let mut clipped = nested.clone();
    clipped
        .tracks
        .iter_mut()
        .flat_map(|t| &mut t.clips)
        .find(|c| c.id == plain)
        .unwrap()
        .effects
        .push(opacity(48, 50));
    let reads = gpu.full_frame_readbacks();
    for at in [3, 29, 37, 3] {
        let pic = working(&mut renderer, &nested, at);
        let [r, _, b, a] = center(&pic.pixels);
        assert!((a - 1.).abs() < 0.001);
        match at {
            3 => assert!(r > 0.75 && b < 0.01),
            29 => assert!(r < 0.01 && b > 0.4),
            _ => assert!(r + b < 0.001),
        }
        let under = pic.pixels.as_chunks::<4>().0[72 * 240 + 148];
        assert_eq!(under, [0., 0., 0., 1.]);
        let faded = center(&working(&mut renderer, &clipped, at).pixels);
        assert!((faded[0] - r * 0.5).abs() < 0.001 && (faded[2] - b * 0.5).abs() < 0.001);
    }
    assert_eq!(gpu.full_frame_readbacks() - reads, 8);
}

fn reversed_counting_screen(doc: &mut Document) -> Document {
    use kinewright_core::{FrameSampling, TimeRemap};
    doc.tracks[1].clips[0].effects[0].keyframes.clear();
    let right = doc.next_clip_id().unwrap();
    let mut reverse = grouped(&split(doc.clone()), 1, &[1, 2, right.0]);
    let clip = crate::mo3_fixtures::shot_clip(&mut reverse, 1).id;
    let keyframes = [(0, 43_000), (32, 11_000)]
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
            duration: TimeCode(33),
            sampling: FrameSampling::Nearest,
        },
    }
    .apply(&mut reverse)
    .unwrap();
    reverse
}

// The quad spans x=82.4..157.6 at the 240x144 base size. Delivery is 2x.
// Read one pixel from the middle of each of the ten binary stripes.
const STRIPES: [usize; 10] = [86, 93, 101, 108, 116, 123, 131, 138, 146, 153];
fn stripe_number(mut white: impl FnMut(usize) -> bool) -> i64 {
    STRIPES
        .into_iter()
        .enumerate()
        .map(|(bit, x)| i64::from(white(144 * 480 + 2 * x)) << bit)
        .sum()
}

#[test]
fn a_screen_reads_numbered_video_through_a_reversed_cut_and_exports_those_frames() {
    use crate::render::{FrameSizes, reader_demand};
    use kinewright_core::{
        Analysis, ClipContent, DeliveryEncodeDepth, DeliveryProfile, DeliveryVerificationRequest,
        Export, ExportCancellation, MediaSourceOrigin,
    };
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    crate::initialize_ffmpeg().unwrap();
    let temp = TempDirectory::new("screen-counting");
    let mut renderer = FrameRenderer::legacy_fixture(gpu.clone());
    let mut doc = screen_scene(&temp, &mut renderer);
    let (_media, asset) = crate::mo4_fixtures::counting((320, 80), 60, 10);
    let display = &mut doc.composites[0];
    display.fps = asset.fps;
    display.duration = asset.duration;
    display.tracks[0].clips.truncate(1);
    let source = &mut display.tracks[0].clips[0];
    source.asset = asset.id;
    source.content = ClipContent::Media;
    source.source_range.end = asset.duration;
    doc.media_pool.push(asset);
    // A neutral plate isolates the binary pattern from colour conversion
    // across the surrounding picture.
    doc.tracks[0].clips[0].content = solid(1, [0; 3], BlendMode::Normal, vec![]).content;
    doc.resolution = (480, 288);
    let reverse = reversed_counting_screen(&mut doc);
    let expected = |at| (40 - at) * 1001 / 800;
    let mut sizes = FrameSizes::default();
    for at in [0, 15, 16, 32, 5, 16] {
        let demand = reader_demand(
            &reverse,
            TimeCode(at),
            doc.resolution,
            RenderScale::FullResolution,
            5,
            &mut sizes,
        )
        .unwrap();
        let actual: Vec<_> = demand.required.iter().map(|(_, frame)| *frame).collect();
        assert_eq!(actual, [expected(at)], "reader at {at}");
        let pic = working(&mut renderer, &reverse, at);
        assert_eq!(
            stripe_number(|index| pic.pixels[index * 4] > 0.5),
            expected(at),
            "working at {at}"
        );
    }
    let engine = Arc::new(
        crate::FfmpegMediaEngine::new_with_paced_test_audio(gpu, temp.path("analysis")).unwrap(),
    );
    let origin = MediaSourceOrigin::new_project();
    let document = Arc::new(reverse);
    let session = engine.legacy_media(origin.legacy_media().unwrap(), Arc::clone(&document));
    session.publish_model_store(&document, &temp.path("display.kinewright"));
    fs::remove_file(temp.path("display.glb")).unwrap();
    let out = temp.path("counting.mp4");
    let depth = DeliveryEncodeDepth::Eight;
    let settings = DeliveryProfile::SourceMaster.export_settings(
        &document,
        depth,
        ExportCancellation::default(),
    );
    let (tx, _rx) = crossbeam_channel::unbounded();
    session
        .export_document(Arc::clone(&document), &out, settings.clone(), tx)
        .unwrap();
    let request = DeliveryVerificationRequest::new(depth, settings.delivery_color.clone());
    let report = session
        .verify_delivery_output(Arc::clone(&document), &out, &settings, request)
        .unwrap();

    let mut decoder =
        crate::verify::DeliveryDecoder::open(&out, settings.fps, &report.probed).unwrap();
    for at in [0, 5, 15, 16, 32] {
        let native = decoder.sample(u64::try_from(at).unwrap()).unwrap().native;
        assert_eq!(
            stripe_number(|index| native.luma[index] > 128),
            expected(at),
            "delivery at {at}"
        );
    }
    assert!(report.technical_pass, "{:?}", report.exceptions);
}

#[test]
fn the_chosen_mesh_instance_respects_uv_one_cutout_and_clearing() {
    use crate::mo2_fixtures::effect;
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("two-panels");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_with(&temp, &mut renderer, crate::model::fixture::two_panels());
    doc.tracks[1].clips[0].effects[0].keyframes.clear();
    let clip = doc.tracks[1].clips[0].id;
    let parts = doc.model_assets[0].parts.as_ref().unwrap().clone();
    assert_eq!(parts.len(), 2);
    doc.composites[0].tracks[0].clips[0]
        .effects
        .push(effect(72, "crop", &[("top_percent", 40)]));
    let when = TimeCode(3);
    let picture = |r: &mut FrameRenderer, d: &Document| working(r, d, when.0).pixels;
    let px = |pic: &[f32], x: usize, y: usize| pic.as_chunks::<4>().0[240 * y + x];
    let show = |d: &mut Document, selected: Option<usize>| {
        Operation::SetModelScreen {
            clip,
            screen: selected.map(|id| ModelScreen {
                part: parts[id].clone(),
                shot: SCREEN,
            }),
        }
        .apply(d)
        .unwrap();
    };
    let xs = [93, 147];
    show(&mut doc, None);
    let plain = picture(&mut renderer, &doc);
    for (slot, x) in xs.into_iter().enumerate() {
        show(&mut doc, Some(slot));
        let selected = renderer
            .pick_model_part(&doc, when, clip, (x, 83))
            .unwrap()
            .unwrap();
        assert_eq!(selected.part, parts[slot]);
        assert!(
            renderer
                .pick_model_part(&doc, when, clip, (x - 16, 83))
                .unwrap()
                .is_none()
        );
        let lit = picture(&mut renderer, &doc);
        let x = x as usize;
        assert_eq!(px(&lit, x - 16, 83), px(&plain, x - 16, 83));
        assert_eq!(px(&lit, x, 59), [0., 0., 0., 1.]);
        let color = px(&lit, x, 83);
        assert!(color[0] > 0.77 && color[2] < 0.01, "{color:?}");
        assert_eq!(px(&lit, 240 - x, 83), px(&plain, 240 - x, 83));
        show(&mut doc, None);
        assert_eq!(picture(&mut renderer, &doc), plain);
    }
}

#[test]
fn a_parent_and_reframe_change_the_pixel_for_the_same_surface() {
    use crate::mo2_fixtures::effect;
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("surface-mapping");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_scene(&temp, &mut renderer);
    let clip = doc.tracks[1].clips[0].id;
    let at = TimeCode(3);
    doc.tracks[1].clips[0].effects.push(effect(
        46,
        "reframe",
        &[
            ("target_aspect_basis_points", 10_000),
            ("focus_x_percent", 0),
        ],
    ));
    Operation::SetClipParent {
        clip,
        parent: Some(doc.tracks[0].clips[0].id),
        keep_at: None,
        offset: None,
    }
    .apply(&mut doc)
    .unwrap();
    doc.tracks[0].clips[0].effects.push(effect(
        47,
        "transform",
        &[
            ("x_percent", -25),
            ("scale_percent", 50),
            ("rotation_centidegrees", 9_000),
        ],
    ));
    // Cover with left focus takes the first 60% of the source. Its middle
    // lands at (200,72) before the parent's half-size quarter turn.
    let pic = working(&mut renderer, &doc, at.0);
    for (x, y, visible) in [
        (60_u32, 112_u32, true),
        (60, 72, false),
        (200, 72, false),
        (120, 72, false),
    ] {
        let red = pic.pixels[((y * 240 + x) * 4) as usize] > 0.75;
        assert_eq!(red, visible, "rendered {x},{y}");
        let hit = renderer.pick_model_part(&doc, at, clip, (x, y)).unwrap();
        assert_eq!(hit.is_some(), visible, "picked {x},{y}");
    }
}

fn pick_mask() -> kinewright_core::Effect {
    crate::mo2_fixtures::effect(
        15,
        "mask",
        &[
            ("shape_token", 2),
            ("width_percent", 10),
            ("height_percent", 10),
            ("feather_percent", 0),
        ],
    )
}

#[test]
fn an_offset_shadow_cannot_make_the_masked_surface_clickable() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("shadow-pick");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_scene(&temp, &mut renderer);
    let clip = doc.tracks[1].clips[0].id;
    let at = TimeCode(3);
    let pixel = (147, 72);
    let mut shaded =
        |doc: &Document| working(&mut renderer, doc, at.0).pixels[(72 * 240 + 147) * 4 + 2];
    doc.tracks[1].clips[0].effects.push(pick_mask());
    let before = shaded(&doc);
    doc.tracks[1].clips[0]
        .effects
        .push(crate::mo2_fixtures::effect(
            24,
            "drop_shadow",
            &[
                ("angle_centidegrees", 9000),
                ("distance_basis_points", 1875),
                ("softness_basis_points", 0),
                ("opacity_percent", 100),
            ],
        ));
    assert!(before > 0.02 && shaded(&doc) < 0.001);
    assert_eq!(
        renderer.pick_model_part(&doc, at, clip, pixel).unwrap(),
        None
    );
    assert!(
        renderer
            .pick_model_part(&doc, at, clip, (120, 72))
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_masked_panel_can_be_picked_to_replace_missing_screen_media() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    crate::initialize_ffmpeg().unwrap();
    let temp = TempDirectory::new("missing-pick");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_scene(&temp, &mut renderer);
    let (_file, mut asset) = crate::mo4_fixtures::counting((320, 80), 60, 10);
    asset.path = temp.path("missing.mp4");
    let source = &mut doc.composites[0].tracks[0].clips[0];
    source.content = kinewright_core::ClipContent::Media;
    source.asset = asset.id;
    doc.media_pool.push(asset);
    doc.tracks[1].clips[0].effects.push(pick_mask());
    let clip = doc.tracks[1].clips[0].id;
    let part = &doc.model_assets[0].parts.as_ref().unwrap()[0];
    assert_eq!(
        renderer
            .pick_model_part(&doc, TimeCode(3), clip, (120, 72))
            .unwrap()
            .map(|pick| pick.part),
        Some(part.clone())
    );
    assert_eq!(
        renderer
            .pick_model_part(&doc, TimeCode(3), clip, (147, 72))
            .unwrap(),
        None
    );
}

#[test]
fn review_tracks_screen_titles_without_inventing_a_flat_rectangle() {
    use kinewright_core::{MediaError, TitlePosition, output_review::OverlayUnknown};
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("screen-review");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_scene(&temp, &mut renderer);
    let title = &mut doc.composites[0].tracks[0].clips[0];
    title.content =
        crate::mo2_fixtures::title_clip(title.id.0, TitlePosition::Center, vec![]).content;
    let id = title.id;
    let model = doc.tracks[1].clips[0].id;
    doc.validate().unwrap();
    let mut grouped = grouped(&doc, 13, &[1, 2]);
    let shot = crate::mo3_fixtures::shot_clip(&mut grouped, 13).id;
    for (project, path) in [(&doc, vec![model, id]), (&grouped, vec![shot, model, id])] {
        let runs = crate::shot_picture_runs(project, Some((480, 288)), |_| Ok::<_, MediaError>(()))
            .unwrap();
        let run = runs
            .iter()
            .find(|run| run.clip_path == path)
            .expect("screen title run");
        assert_eq!(run.picture, crate::ShotPicture::Title);
        assert_eq!(run.project, TimeCode(3)..TimeCode(29));
        assert_eq!(run.raster, (256, 192));
        assert_eq!(
            run.placed,
            [crate::ShotOverlayRun {
                project: run.project.clone(),
                bounds: Err(OverlayUnknown::GeometryUnavailable)
            }]
        );
        assert!(
            runs.iter()
                .filter(|r| r.picture != crate::ShotPicture::Title)
                .all(|r| r.placed.is_empty())
        );
    }
    for target in [model, id] {
        let mut hidden = doc.clone();
        if target == model {
            hidden.tracks[1].clips[0].effects.push(opacity(52, 0));
        } else {
            hidden.composites[0].tracks[0].clips[0]
                .effects
                .push(opacity(52, 0));
        }
        let runs = crate::shot_picture_runs(&hidden, Some((480, 288)), |_| Ok::<_, MediaError>(()))
            .unwrap();
        let title = runs
            .iter()
            .find(|run| run.clip_path == [model, id])
            .unwrap();
        assert!(title.placed.is_empty(), "invisible clip {target:?}");
    }
    let kinewright_core::ClipContent::Title(text) =
        &mut doc.composites[0].tracks[0].clips[0].content
    else {
        unreachable!();
    };
    text.words_revealed = 0;
    doc.validate().unwrap();
    let runs =
        crate::shot_picture_runs(&doc, Some((480, 288)), |_| Ok::<_, MediaError>(())).unwrap();
    let title = runs
        .iter()
        .find(|run| run.clip_path == [model, id])
        .unwrap();
    assert!(
        title.placed.is_empty(),
        "unrevealed text: {:?}",
        title.placed
    );
}

#[test]
fn review_tracks_screen_titles_from_the_first_frame_with_ink() {
    use kinewright_core::{
        ClipContent, KeyframeInterpolation, Lettering, MediaError, TextMove, TextOffsets,
        TextOrder, TextUnit, Title,
    };
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("screen-lettering");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_scene(&temp, &mut renderer);
    let title = &mut doc.composites[0].tracks[0].clips[0];
    title.content = ClipContent::Title(Title {
        text: "Screen".into(),
        background_scrim: false,
        lettering: Some(Box::new(Lettering {
            entrance: Some(TextMove {
                unit: TextUnit::Letter,
                order: TextOrder::Forwards,
                delay_hundredths: 0,
                length_frames: 3,
                offsets: TextOffsets {
                    scale_percent: 0,
                    ..TextOffsets::REST
                },
                easing: KeyframeInterpolation::Linear,
            }),
            ..Lettering::default()
        })),
        ..Title::default()
    });
    let id = title.id;
    let model = doc.tracks[1].clips[0].id;
    doc.validate().unwrap();
    let runs =
        crate::shot_picture_runs(&doc, Some((480, 288)), |_| Ok::<_, MediaError>(())).unwrap();
    let title = runs
        .iter()
        .find(|run| run.clip_path == [model, id])
        .unwrap();
    assert_eq!(title.project.start, TimeCode(3));
    assert_eq!(title.placed[0].project.start, TimeCode(4));
}

#[test]
fn a_glowing_picture_keeps_the_light_above_a_black_screen_backing() {
    use crate::mo2_fixtures::effect;
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("screen-light");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_scene(&temp, &mut renderer);
    doc.tracks[1].clips[0].effects[0].keyframes.clear();
    doc.composites[0].tracks[0].clips[0]
        .effects
        .push(effect(44, "crop", &[("left_percent", 40)]));
    for context in [ColorContext::default(), ColorContext::hdr_rec2020()] {
        doc.color_context = context;
        let sample = |picture: &[f32], x| picture.as_chunks::<4>().0[72usize * 240 + x];
        let off = working(&mut renderer, &doc, 3);
        let mut glowing = doc.clone();
        glowing.composites[0].tracks[0].clips[0]
            .effects
            .push(effect(
                45,
                "glow",
                &[
                    ("threshold_percent", 0),
                    ("strength_percent", 150),
                    ("radius_basis_points", 1500),
                ],
            ));
        let on = working(&mut renderer, &glowing, 3);
        assert_eq!(sample(&off.pixels, 108), [0., 0., 0., 1.]);
        let near = sample(&on.pixels, 108);
        assert!(
            near[0] > 0.01 && near[0] > near[1] && near[3].to_bits() == 1.0_f32.to_bits(),
            "{near:?}"
        );
        assert!(sample(&on.pixels, 96)[0] < near[0]);
        assert_eq!(sample(&off.pixels, 40), sample(&on.pixels, 40));
    }
}

#[test]
fn a_part_is_pickable_while_a_colour_fade_still_shows_its_picture() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("screen-fade");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = screen_scene(&temp, &mut renderer);
    let clip = doc.tracks[1].clips[0].id;
    let part = doc.model_assets[0].parts.as_ref().unwrap()[0].clone();
    let pixel = (120, 72);
    let at = TimeCode(6);
    let red = center(&working(&mut renderer, &doc, at.0).pixels)[0];
    assert!(red > 0.5);
    doc.tracks[1].clips[0].effects.push(opacity(42, 0));
    assert!(center(&working(&mut renderer, &doc, at.0).pixels)[0] < 0.1);
    assert_eq!(
        renderer.pick_model_part(&doc, at, clip, pixel).unwrap(),
        None
    );
    doc.tracks[1].clips[0].transition_in = Some(kinewright_core::Transition {
        name: "fade_from_black".into(),
        duration: TimeCode(7),
    });
    let black = center(&working(&mut renderer, &doc, 3).pixels);
    assert!(black[..3].iter().all(|value| value.abs() < 0.001));
    assert_eq!(
        renderer
            .pick_model_part(&doc, TimeCode(3), clip, pixel)
            .unwrap(),
        None
    );
    let halfway = center(&working(&mut renderer, &doc, at.0).pixels)[0];
    assert!((halfway - 0.5 * red).abs() < 0.001, "{halfway} vs {red}");
    assert_eq!(
        renderer
            .pick_model_part(&doc, at, clip, pixel)
            .unwrap()
            .map(|pick| pick.part),
        Some(part)
    );
    assert_eq!(
        renderer
            .pick_model_part(&doc, TimeCode(9), clip, pixel)
            .unwrap(),
        None
    );
}

mod camera;
