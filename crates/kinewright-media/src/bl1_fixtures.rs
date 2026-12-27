//! Native model integration across the project clock, stored geometry and the GPU.
use std::{fs, sync::Arc};

use kinewright_core::{
    AutomationCurve, BlendMode, Document, Keyframe, KeyframeInterpolation, ModelAsset,
    ModelAssetId, Operation, Rational, TimeCode, Track, TrackId, TrackKind,
};

use crate::{
    LutLibrary, ModelStore,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{document_sized, solid},
    mo3_fixtures::{grouped, working},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    test_support::TempDirectory,
    timeline::{TimelineVisualLayer, visual_layers_at},
};

fn project(asset: ModelAsset) -> Document {
    let model_asset = asset.id;
    let mut doc = document_sized(
        (240, 144),
        vec![solid(1, [20, 32, 62], BlendMode::Normal, vec![])],
    );
    doc.tracks[0].clips[0].source_range.end = TimeCode(60);
    doc.duration = TimeCode(60);
    doc.fps = Rational::new(24_000, 1001).unwrap();
    for op in [
        Operation::AddTrack {
            track: Track {
                id: TrackId(2),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            },
        },
        Operation::AddModelAsset { asset },
        Operation::AddModelClip {
            track: TrackId(2),
            model_asset,
            timeline_start: TimeCode(3),
            duration: TimeCode(51),
            effects: vec![],
        },
    ] {
        op.apply(&mut doc).unwrap();
    }
    let clip = &doc.tracks[1].clips[0];
    Operation::SetEffectKeyframes {
        clip: clip.id,
        effect: clip.effects[0].id,
        name: "rotation_z_tenths".into(),
        curve: AutomationCurve {
            keyframes: [(0, 0), (50, 1500)]
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .to_vec(),
            motion: None,
        },
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    doc
}

fn split(mut project: Document) -> Document {
    let clip = project.tracks[1].clips[0].id;
    Operation::TrimClip {
        clip,
        new_source: TimeCode(7)..TimeCode(44),
    }
    .apply(&mut project)
    .unwrap();
    Operation::SplitClip {
        clip,
        at: TimeCode(28),
    }
    .apply(&mut project)
    .unwrap();
    project.validate().unwrap();
    project
}

mod perspective;

fn animated_project() -> Document {
    project(ModelAsset {
        id: ModelAssetId(1),
        sha256: "a".repeat(64),
        byte_len: 256,
        title: "Test".into(),
        source_path: "/example.glb".into(),
        cameras: None,
        parts: None,
        triangles: 1,
        animation: Some("Roll".into()),
        ignored_extensions: vec![],
    })
}

#[test]
fn model_pose_and_keys_keep_the_original_clock_in_a_split_shot() {
    let original = animated_project();
    let cut = split(original.clone());
    let nested = grouped(&cut, 1, &[1, 2, 3]);
    for i in 10..47 {
        let layers = visual_layers_at(&nested, TimeCode(i)).unwrap();
        let TimelineVisualLayer::Composite(shot) = &layers[0] else {
            panic!("missing shot")
        };
        let TimelineVisualLayer::Model(model) = &shot.layers[1] else {
            panic!("missing model")
        };
        assert_eq!(model.at, TimeCode(i - 3));
        assert_eq!(model.fps, original.fps);
        assert_eq!(model.model_asset, ModelAssetId(1));
        assert_eq!(
            model.effects,
            visual_layers_at(&original, TimeCode(i)).unwrap()[1].effects()
        );
    }
}

#[test]
fn stored_model_is_repeatable_through_cuts_and_refuses_a_changed_copy() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("bl1-frames");
    let source = temp.path("shape.glb");
    let store = ModelStore::for_project(&temp.path("a.kinewright")).unwrap();
    fs::write(&source, crate::model_fixture()).unwrap();
    let asset = store.import(&source, ModelAssetId(1)).unwrap();
    let path = store.path_for(&asset.sha256).unwrap();
    fs::remove_file(&source).unwrap();
    let original = project(asset);
    let cut = split(original.clone());
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut lib = LutLibrary::default();
    let mut published = crate::model::PublishedModels::default();
    let grant = renderer.legacy_grant().unwrap();
    published.publish(grant, &original.model_assets, &store);
    lib.models = published.bind(Some(grant), &original.model_assets);
    renderer.set_lut_library(Arc::new(lib));
    let times = [10, 11, 16, 27, 28, 29, 36, 46];
    let frames = times.map(|at| working(&mut renderer, &original, at));
    assert_ne!(frames[0].pixels, frames[4].pixels);
    for i in [7, 6, 5, 4, 3, 2, 1, 0, 5, 1, 7, 0, 3] {
        let actual = working(&mut renderer, &cut, times[i]);
        assert!(
            actual.pixels == frames[i].pixels,
            "cut differs at {}",
            times[i]
        );
    }
    let mut bytes = crate::model_fixture();
    bytes[0] ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(
        renderer
            .render_working(
                &cut,
                TimeCode(27),
                cut.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek
            )
            .is_err()
    );
    fs::write(&path, crate::model_fixture()).unwrap();
    assert!(
        working(&mut renderer, &cut, 27).pixels == frames[3].pixels,
        "restored model differs"
    );
}

#[test]
fn model_publication_reaches_preview_and_checked_export_with_local_authority_only() {
    use kinewright_core::{
        Analysis, DeliveryEncodeDepth, DeliveryProfile, DeliveryVerificationRequest, Export,
        ExportCancellation, MediaSourceOrigin,
    };
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("bl1-published");
    let engine = Arc::new(
        crate::FfmpegMediaEngine::new_with_paced_test_audio(gpu, temp.path("analysis")).unwrap(),
    );
    let origin = MediaSourceOrigin::new_project();
    let session = engine.legacy_media(
        origin.legacy_media().unwrap(),
        Arc::new(Document::default()),
    );
    let project_path = temp.path("saved.kinewright");
    let source = temp.path("white.glb");
    fs::write(&source, crate::model_fixture()).unwrap();
    let asset = session
        .import_model(&project_path, &source, ModelAssetId(1))
        .unwrap();
    let mut document = project(asset);
    document.tracks[0].clips[0] = solid(1, [0; 3], BlendMode::Normal, vec![]);
    document.tracks[0].clips[0].source_range.end = TimeCode(12);
    document.duration = TimeCode(54);
    let id = document.tracks[1].clips[0].id;
    Operation::TrimClip {
        clip: id,
        new_source: TimeCode::ZERO..TimeCode(8),
    }
    .apply(&mut document)
    .unwrap();
    document.validate().unwrap();
    let document = Arc::new(document);
    let thumbnail = |at| session.thumbnail_for_document(Arc::clone(&document), TimeCode(at), 240);
    assert!(
        thumbnail(5).is_err(),
        "unpublished model must not resolve from the original"
    );
    session.publish_model_store(&document, &project_path);
    fs::remove_file(&source).unwrap();
    let other = engine.legacy_media(
        MediaSourceOrigin::new_project().legacy_media().unwrap(),
        Arc::clone(&document),
    );
    assert!(
        other.thumbnail_at(TimeCode(5), 240).is_err(),
        "a different project cannot borrow the published store"
    );
    other.publish_model_store(&document, &temp.path("elsewhere.kinewright"));
    let plate = thumbnail(1).unwrap();
    let model = thumbnail(5).unwrap();
    let center = ((model.height / 2 * model.width + model.width / 2) * 4) as usize;
    assert_eq!(plate.pixels[0..4], model.pixels[0..4]);
    assert!(model.pixels[center] > plate.pixels[center].saturating_add(30));
    let out = temp.path("delivery.mp4");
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
    assert!(report.technical_pass, "{:?}", report.exceptions);
    let mut decoder =
        crate::verify::DeliveryDecoder::open(&out, settings.fps, &report.probed).unwrap();
    let plain = decoder.sample(1).unwrap().native;
    let drawn = decoder.sample(5).unwrap().native;
    let i = (drawn.height / 2 * drawn.width + drawn.width / 2) as usize;
    assert!(drawn.luma[i] > plain.luma[i] + 30);
    assert!(drawn.luma[0].abs_diff(plain.luma[0]) <= 4);
    let delivered = fs::read(&out).unwrap();
    let store = ModelStore::for_project(&project_path).unwrap();
    fs::remove_file(store.path_for(&document.model_assets[0].sha256).unwrap()).unwrap();
    let (tx, _rx) = crossbeam_channel::unbounded();
    assert!(
        session
            .export_document(Arc::clone(&document), &out, settings, tx)
            .is_err()
    );
    assert!(
        fs::read(&out).unwrap() == delivered,
        "failed export replaced the destination"
    );
    origin.revoke_legacy_media();
    assert!(thumbnail(5).is_err());
    fs::write(&source, crate::model_fixture()).unwrap();
    assert!(
        session
            .import_model(&project_path, &source, ModelAssetId(2))
            .is_err()
    );
}

#[test]
fn a_reversed_shot_replays_the_embedded_animation_through_a_split() {
    use kinewright_core::{FrameSampling, TimeRemap};
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("bl1-reverse");
    let store = ModelStore::for_project(&temp.path("p.kinewright")).unwrap();
    let source = temp.path("slide.glb");
    fs::write(&source, crate::model::fixture::animated_triangle()).unwrap();
    let asset = store.import(&source, ModelAssetId(1)).unwrap();
    assert_eq!(asset.animation.as_deref(), Some("Slide"));
    let mut doc = project(asset);
    doc.tracks[1].clips[0].effects[0].keyframes.clear();
    let forward = grouped(&doc, 1, &[1, 2]);
    let mut reverse = grouped(&split(doc), 1, &[1, 2, 3]);
    let clip = crate::mo3_fixtures::shot_clip(&mut reverse, 1).id;
    let keyframes = [(0, 46_000), (36, 10_000)]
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
            duration: TimeCode(37),
            sampling: FrameSampling::Nearest,
        },
    }
    .apply(&mut reverse)
    .unwrap();
    reverse.validate().unwrap();
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let grant = renderer.legacy_grant().unwrap();
    let mut published = crate::model::PublishedModels::default();
    published.publish(grant, &forward.model_assets, &store);
    let mut lib = LutLibrary::default();
    lib.models = published.bind(Some(grant), &forward.model_assets);
    renderer.set_lut_library(Arc::new(lib));
    let mut frames = Vec::new();
    for at in [0, 36, 17, 18, 19, 27, 1] {
        let expected = working(&mut renderer, &forward, 46 - at);
        let actual = working(&mut renderer, &reverse, at);
        assert!(actual.pixels == expected.pixels, "wrong animation at {at}");
        assert!(
            frames.iter().all(|other| other != &actual.pixels),
            "animation stopped at {at}"
        );
        frames.push(actual.pixels);
    }
}

#[test]
fn a_cold_model_receives_export_cancellation_after_context_binding() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("bl1-cancel");
    let source = temp.path("cancel.glb");
    fs::write(&source, crate::model_fixture()).unwrap();
    let store = ModelStore::for_project(&temp.path("cancel.kinewright")).unwrap();
    let asset = store.import(&source, ModelAssetId(1)).unwrap();
    let document = project(asset);
    let mut context = crate::export::LegacyRenderContext::fixture(Arc::new(LutLibrary::default()));
    Arc::make_mut(&mut context.library).models =
        crate::model::ModelBindings::for_snapshot(&context.grant, &document.model_assets, store);
    let stop = kinewright_core::ExportCancellation::default();
    let mut renderer = FrameRenderer::new_export(gpu);
    context.bind(&mut renderer, &stop);
    stop.cancel();
    assert!(matches!(
        renderer.render_working(
            &document,
            TimeCode(7),
            document.resolution,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
        ),
        Err(kinewright_core::MediaError::Cancelled)
    ));
}

#[test]
fn legacy_model_parts_and_cameras_come_from_the_saved_copy_under_the_live_grant() {
    use kinewright_core::{Analysis, MediaSourceOrigin};
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("bl1-legacy-parts");
    let engine = Arc::new(
        crate::FfmpegMediaEngine::new_with_paced_test_audio(gpu, temp.path("analysis")).unwrap(),
    );
    let origin = MediaSourceOrigin::new_project();
    let session = engine.legacy_media(
        origin.legacy_media().unwrap(),
        Arc::new(Document::default()),
    );
    let path = temp.path("saved.kinewright");
    let source = temp.path("display.glb");
    fs::write(&source, crate::model_camera_fixture()).unwrap();
    let mut asset = session
        .import_model(&path, &source, ModelAssetId(1))
        .unwrap();
    asset.parts = None;
    asset.cameras = None;
    fs::write(&source, crate::model_fixture()).unwrap();
    let parts = session.model_parts(&path, &asset).unwrap();
    assert_eq!(parts.len(), 1);
    assert!(parts[0].starts_with("Display#"));
    assert!(
        session
            .model_parts(&temp.path("other.kinewright"), &asset)
            .is_err()
    );
    let cameras = session.model_cameras(&path, &asset).unwrap();
    assert_eq!(cameras.len(), 1);
    assert!(cameras[0].starts_with("Dolly#"));
    assert!(
        session
            .model_cameras(&temp.path("other.kinewright"), &asset)
            .is_err()
    );
    origin.revoke_legacy_media();
    assert!(session.model_cameras(&path, &asset).is_err());
    assert!(session.model_parts(&path, &asset).is_err());
}

mod screens;
