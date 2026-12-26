//! Check actual reads and GPU passes across changes to a live document.
use super::*;
use kinewright_core::{ColorContext, SolidColor};

fn working(renderer: &mut FrameRenderer, doc: &Document) -> Vec<f32> {
    doc.validate().unwrap();
    renderer
        .render_working(
            doc,
            TimeCode::ZERO,
            doc.resolution,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
        )
        .unwrap()
        .pixels
}

fn preview(renderer: &mut FrameRenderer, doc: &Document) -> Arc<Vec<u8>> {
    renderer
        .render(
            doc,
            TimeCode::ZERO,
            doc.resolution,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
        )
        .unwrap()
        .rgba
}

fn delivery(renderer: &mut FrameRenderer, doc: &Document) -> Vec<u8> {
    let stride = doc.resolution.0 as usize * 8;
    let mut bytes = vec![0; stride * doc.resolution.1 as usize];
    let light = renderer
        .render_output_into(
            doc,
            TimeCode::ZERO,
            doc.resolution,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
            Some(DeliveryLane::YoutubeHlg),
            &mut bytes,
            stride,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        light.pixels,
        u64::from(doc.resolution.0) * u64::from(doc.resolution.1)
    );
    bytes
}

fn compare_cold(renderer: &mut FrameRenderer, doc: &Document) -> Vec<f32> {
    let warm = working(renderer, doc);
    let mut cold = test_renderer().unwrap();
    assert_eq!(warm, working(&mut cold, doc));
    warm
}

#[test]
fn graphics_follow_the_project_and_delivery_ignores_the_monitor() {
    let Some(mut renderer) = test_renderer() else {
        return;
    };
    let mut doc = title_document(vec![]);
    doc.tracks[0].clips[0].content = ClipContent::Solid(SolidColor {
        r: 193,
        g: 81,
        b: 26,
    });
    let sdr = working(&mut renderer, &doc);
    doc.color_context = ColorContext::hdr_rec2020();
    let initial = compare_cold(&mut renderer, &doc);
    assert_ne!(&initial[..3], &sdr[..3]);
    let monitor = preview(&mut renderer, &doc);
    let hlg = delivery(&mut renderer, &doc);
    doc.color_context.management.preview.target_peak_nits = Some(500);
    assert_ne!(&preview(&mut renderer, &doc)[..3], &monitor[..3]);
    assert_eq!(delivery(&mut renderer, &doc), hlg);
    assert_eq!(working(&mut renderer, &doc), initial);
    doc.color_context.management.working_reference.peak_nits = 2000;
    compare_cold(&mut renderer, &doc);
    doc.color_context
        .management
        .working_reference
        .reference_white_nits = 160;
    compare_cold(&mut renderer, &doc);
    assert_ne!(&delivery(&mut renderer, &doc)[..6], &hlg[..6]);
    doc.color_context = ColorContext::sdr_rec709();
    assert_eq!(working(&mut renderer, &doc), sdr);
}

#[test]
fn decoded_video_does_not_reuse_pixels_from_the_previous_interpretation() {
    initialize_ffmpeg().unwrap();
    let Some(mut renderer) = test_renderer() else {
        return;
    };
    let fixture = generated_solid_source("cc8-repeat-video", "0x99552b");
    let mut asset = probe_path(fixture.path(), AssetId(1)).unwrap();
    asset.color_description = ColorDescription {
        primaries: ColorPrimaries::Bt709,
        transfer: ColorTransfer::Bt709,
        matrix: ColorMatrix::Bt709,
        range: ColorRange::Limited,
        white_point: ColorWhitePoint::D65,
        bit_depth: ColorBitDepth::Eight,
        confidence_basis_points: 10000,
        provenance: ColorProvenance::UserOverride,
    };
    let mut doc = single_clip_document(asset);
    let sdr = working(&mut renderer, &doc);
    doc.color_context = ColorContext::hdr_rec2020();
    let hdr = compare_cold(&mut renderer, &doc);
    assert_ne!(&hdr[..3], &sdr[..3]);
    let original = delivery(&mut renderer, &doc);
    doc.color_context
        .management
        .working_reference
        .reference_white_nits = 160;
    doc.color_context.management.working_reference.peak_nits = 2000;
    compare_cold(&mut renderer, &doc);
    assert_ne!(&delivery(&mut renderer, &doc)[..6], &original[..6]);
    doc.color_context = ColorContext::hdr_rec2020();
    assert_eq!(working(&mut renderer, &doc), hdr);
    doc.color_context = ColorContext::sdr_rec709();
    assert_eq!(working(&mut renderer, &doc), sdr);
}
