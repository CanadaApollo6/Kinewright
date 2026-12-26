use super::*;
use kinewright_core::{ColorContext, ColorDescription};

fn titles() -> Document {
    let mut doc = document_with(
        tracks(
            1,
            vec![
                solid_clip(1, 7, PLATE),
                title_clip(2, 1, 2, Title::default()),
                showing(3, 1, 4, 2),
            ],
        ),
        Vec::new(),
        7,
    );
    doc.color_context = ColorContext::hdr_rec2020();
    doc.composites = vec![shot(
        1,
        "Title",
        2,
        vec![title_clip(4, 0, 2, Title::default())],
    )];
    doc
}

fn review(
    frozen: &Document,
    encoded: &Document,
    settings: &ExportSettings,
) -> OverlayVerificationReport {
    let dir = TempDirectory::new("review-managed-titles");
    let (file, timing) =
        encode_doc_with_settings(encoded, BTreeMap::new(), settings, &dir.path("cut.mp4"));
    verify(frozen, file, &timing)
}

fn verify(frozen: &Document, file: File, timing: &ReviewOutputTiming) -> OverlayVerificationReport {
    verify_review_overlays(
        file,
        timing,
        &expected(frozen, &BTreeMap::new()),
        &admit_inputs(frozen, BTreeMap::new()),
        fallback_gpu().context(),
        &OverlayVerificationConfig::default(),
        &ExportCancellation::default(),
    )
    .unwrap()
}

fn check_titles(doc: &Document, settings: &ExportSettings) {
    let clean = review(doc, doc, settings);
    println!(
        "clean {:?} {:?} {:?}, background RMS {}",
        settings.delivery_color.transfer,
        settings.delivery_color.bit_depth,
        clean.row_result,
        clean.max_frame_global_noise_rms
    );
    assert_eq!(clean.row_result, ReviewRowResult::Pass, "{clean:#?}");
    assert_eq!(clean.checked_frames, 4);
    assert_eq!(clean.boundary_checked_frames, 4);
    assert!(clean.max_frame_global_noise_rms < 2.0, "{clean:#?}");

    let mut missing = doc.clone();
    missing.tracks[1].clips[0].enabled = false;
    in_shot(&mut missing, 0, 0).enabled = false;
    let report = review(doc, &missing, settings);
    println!(
        "missing {:?} {:?} {:?}, {} findings",
        settings.delivery_color.transfer,
        settings.delivery_color.bit_depth,
        report.row_result,
        report.total_findings
    );
    assert_eq!(report.row_result, ReviewRowResult::Failed, "{report:#?}");
    for (clip, through) in [(ClipId(2), vec![]), (ClipId(4), vec![ClipId(3)])] {
        assert!(
            report.findings.iter().any(|finding| {
                finding.element == Some(clip)
                    && finding.through == through
                    && matches!(
                        finding.detail,
                        OverlayFindingKind::CompositorReferenceMismatch { .. }
                    )
            }),
            "{report:#?}"
        );
    }
}

fn hlg(doc: &Document) -> ExportSettings {
    let mut settings = DeliveryProfile::SourceMaster.export_settings(
        doc,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    );
    settings.delivery_color = ColorDescription::youtube_hlg();
    settings
}

#[test]
fn hlg_checks_main_and_shot_titles_in_the_export_signal() {
    let doc = titles();
    check_titles(&doc, &hlg(&doc));
}

#[test]
fn sdr_from_hdr_checks_main_and_shot_titles_at_both_depths() {
    let doc = titles();
    for depth in [DeliveryEncodeDepth::Eight, DeliveryEncodeDepth::Ten] {
        let settings = DeliveryProfile::SourceMaster.export_settings(
            &doc,
            depth,
            ExportCancellation::default(),
        );
        check_titles(&doc, &settings);
    }
}

#[test]
fn hlg_against_a_legacy_sdr_document_is_unknown() {
    let doc = titles();
    let mut frozen = doc.clone();
    frozen.color_context = ColorContext::sdr_rec709();
    let report = review(&frozen, &doc, &hlg(&doc));
    assert_eq!(report.row_result, ReviewRowResult::Unknown, "{report:#?}");
    assert_eq!(report.checked_frames, 0);
    assert!(matches!(
        report.findings[0].detail,
        OverlayFindingKind::StreamUnreadable { .. }
    ));
}

fn red_plate(tags: &str) -> OverlayVerificationReport {
    let mut doc = titles();
    doc.tracks[0].clips[0] = solid_clip(1, 7, SolidColor { r: 0, g: 0, b: 0 });
    let dir = TempDirectory::new("review-red");
    let raw = dir.path("red.yuv");
    let output = dir.path("red.mp4");
    let (width, height) = RESOLUTION;
    let area = (width * height) as usize;
    let mut frame = 294_u16.to_le_bytes().repeat(area);
    frame.extend(387_u16.to_le_bytes().repeat(area / 4));
    frame.extend(960_u16.to_le_bytes().repeat(area / 4));
    std::fs::write(&raw, frame.repeat(7)).unwrap();
    run_ffmpeg(
        &[
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p10le",
            "-s",
            &format!("{width}x{height}"),
            "-framerate",
            "24",
            "-i",
            raw.to_str().unwrap(),
            "-c:v",
            "libx264",
            "-qp",
            "1",
            "-threads",
            "1",
            "-pix_fmt",
            "+yuv420p10le",
            "-color_range",
            "tv",
            "-x264-params",
            tags,
        ],
        &output,
    );
    let timing =
        inspect_review_output(File::open(&output).unwrap(), &ExportCancellation::default())
            .unwrap();
    verify(&doc, File::open(output).unwrap(), &timing)
}

#[test]
fn hlg_plate_noise_uses_bt2020_ncl() {
    let report = red_plate("colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc");
    // Limited 10-bit red [294, 387, 960] relative to black, in the L14 0..255 scale.
    let y = (294_f32 - 64.) / 876.;
    let cb = (387_f32 - 512.) / 896.;
    let cr = (960_f32 - 512.) / 896.;
    let distance = 255.0 * (y * y + 0.25 * (cb * cb + cr * cr)).sqrt();
    println!(
        "HLG red plate RMS {}, expected {distance}",
        report.max_frame_global_noise_rms
    );
    assert!(
        (report.max_frame_global_noise_rms - distance).abs() < 1.0,
        "{report:#?}"
    );
}

#[test]
fn unsupported_or_incomplete_colour_never_reports_overlay_defects() {
    for tags in [
        "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        "colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt709",
        "threads=1",
    ] {
        let report = red_plate(tags);
        assert_eq!(
            report.row_result,
            ReviewRowResult::Unknown,
            "{tags} {report:#?}"
        );
        assert_eq!(report.checked_frames, 0);
        assert!(matches!(
            report.findings[0].detail,
            OverlayFindingKind::StreamUnreadable { .. }
        ));
    }
}
