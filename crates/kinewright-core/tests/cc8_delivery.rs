use kinewright_core::{
    ColorBitDepth, ColorContext, ColorDescription, ColorMatrix, ColorPrimaries, ColorRange,
    ColorTransfer, DeliveryEncodeDepth, DeliveryLane, DeliveryProfile, DeliveryTagSource, Document,
    ExportCancellation, ExportSettings, MediaError, delivery_color_mismatches, delivery_tag_check,
};

fn job(doc: &Document) -> ExportSettings {
    DeliveryProfile::SourceMaster.export_settings(
        doc,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    )
}

fn hdr() -> Document {
    Document {
        color_context: ColorContext::hdr_rec2020(),
        ..Document::default()
    }
}

fn refused(settings: &ExportSettings, document: &Document, field: &str) -> String {
    let error = settings.managed_lane(document).unwrap_err();
    let MediaError::DeliveryColor(error) = error else {
        panic!("{error:?}")
    };
    assert_eq!(error.field(), field);
    error.allowed_values()
}

#[test]
fn cc8_s4_job_and_timeline_choose_the_lane() {
    let sdr = Document::default();
    let hdr = hdr();
    for depth in DeliveryEncodeDepth::ALL {
        let settings = DeliveryProfile::SourceMaster.export_settings(
            &sdr,
            depth,
            ExportCancellation::default(),
        );
        assert_eq!(settings.managed_lane(&sdr).unwrap(), None);
        assert_eq!(
            settings.managed_lane(&hdr).unwrap(),
            Some(DeliveryLane::SdrFromHdr)
        );
    }
    let mut settings = job(&hdr);
    settings.delivery_color = ColorDescription::youtube_hlg();
    assert_eq!(
        settings.managed_lane(&hdr).unwrap(),
        Some(DeliveryLane::YoutubeHlg)
    );
    assert_eq!(refused(&settings, &sdr, "primaries"), "bt709");
    let expected = &settings.delivery_color;
    assert_eq!(expected.primaries, ColorPrimaries::Bt2020);
    assert_eq!(expected.matrix, ColorMatrix::Bt2020Ncl);
    assert_eq!(expected.transfer, ColorTransfer::AribStdB67);
    assert_eq!(expected.range, ColorRange::Limited);
    assert_eq!(expected.bit_depth, ColorBitDepth::Ten);
    let tags = delivery_tag_check(
        expected,
        expected,
        DeliveryTagSource::MaterialisedExportSettings,
    );
    assert!(tags.conforming);
    let wrong = delivery_tag_check(
        expected,
        &sdr.color_context.delivery,
        DeliveryTagSource::ProbedOutputFile,
    );
    assert!(!wrong.conforming);
    assert!(wrong.not_representable[0].reason.contains("bt2020"));
    settings.delivery_color.bit_depth = ColorBitDepth::Integer(10);
    assert_eq!(
        settings.managed_lane(&hdr).unwrap(),
        Some(DeliveryLane::YoutubeHlg)
    );
    settings.video_codec = "other".into();
    refused(&settings, &hdr, "video_codec");
}

#[test]
fn cc8_s4_rejects_mixed_lanes_pq_full_range_and_eight_bit_hdr() {
    let doc = hdr();
    let mut settings = job(&doc);
    let hlg = ColorDescription::youtube_hlg();
    settings.delivery_color = ColorDescription {
        transfer: ColorTransfer::Smpte2084,
        ..hlg.clone()
    };
    assert!(refused(&settings, &doc, "transfer").contains("CC9"));
    settings.delivery_color = ColorDescription {
        matrix: ColorMatrix::Bt709,
        ..hlg.clone()
    };
    refused(&settings, &doc, "matrix");
    settings.delivery_color = ColorDescription {
        primaries: ColorPrimaries::Bt709,
        ..hlg.clone()
    };
    refused(&settings, &doc, "primaries");
    settings.delivery_color = ColorDescription {
        bit_depth: ColorBitDepth::Eight,
        ..hlg.clone()
    };
    refused(&settings, &doc, "bit_depth");
    settings.delivery_color.range = ColorRange::Full;
    refused(&settings, &doc, "range");
    settings.delivery_color.matrix = ColorMatrix::Bt2020Cl;
    let fields = delivery_color_mismatches(&settings.delivery_color);
    assert_eq!(
        fields.iter().map(|m| m.field.as_str()).collect::<Vec<_>>(),
        ["matrix", "range", "bit_depth"]
    );
    settings.delivery_color = ColorDescription {
        transfer: ColorTransfer::Bt709,
        ..hlg
    };
    refused(&settings, &doc, "transfer");
}

#[test]
fn cc8_s4_programme_measures_all_pixels_and_expires_with_the_job() {
    use kinewright_core::{ProgrammeLight, TimeCode};
    let mut doc = hdr();
    doc.duration = TimeCode(2);
    doc.resolution = (2, 2);
    let mut settings = job(&doc);
    settings.delivery_color = ColorDescription::youtube_hlg();
    let mut light =
        ProgrammeLight::for_export(&doc, &settings, TimeCode::ZERO..doc.duration, None).unwrap();
    assert!(light.record_frame(1, 203.0, 203.0, 53.3281).is_err());
    assert!(light.record_frame(4, f64::NAN, 203.0, 53.3281).is_err());
    light.record_frame(4, 203.0, 203.0, 53.3281).unwrap();
    assert!(!light.is_complete_for(&doc, &settings, None));
    assert!((light.max_frame_mean_luminance_nits - 53.3281).abs() < 1e-6);
    light.record_frame(4, 400.0, 100.0, 67.8).unwrap();
    assert!(light.is_complete_for(&doc, &settings, None));
    assert!((light.max_cll_nits - 400.0).abs() < 1e-6);
    assert!((light.max_fall_nits - 203.0).abs() < 1e-6);
    assert!((light.max_frame_mean_luminance_nits - 67.8).abs() < 1e-6);
    assert!(!light.is_complete_for(&doc, &settings, Some([7; 32])));
    assert!(light.record_frame(4, 0.0, 0.0, 0.0).is_err());
    let mut excerpt =
        ProgrammeLight::for_export(&doc, &settings, TimeCode(1)..TimeCode(2), None).unwrap();
    excerpt.record_frame(4, 400.0, 100.0, 67.8).unwrap();
    assert!(excerpt.complete);
    assert!(!excerpt.is_complete_for(&doc, &settings, None));
    let mut invalid = light.clone();
    invalid.max_cll_nits = f64::NAN;
    assert!(!invalid.is_complete_for(&doc, &settings, None));
    settings.video_bitrate += 1;
    assert!(!light.is_complete_for(&doc, &settings, None));
    settings.video_bitrate -= 1;
    doc.color_context.management.working_reference.peak_nits = 2_000;
    assert!(!light.is_complete_for(&doc, &settings, None));
    let report = kinewright_core::ExportReport {
        audio: None,
        programme_light: Some(Box::new(light)),
    };
    let encoded = serde_json::to_value(&report).unwrap();
    assert_eq!(encoded["programme_light"]["frames_measured"], 2);
    assert_eq!(
        serde_json::from_value::<kinewright_core::ExportReport>(encoded).unwrap(),
        report
    );
    let old = serde_json::from_str::<kinewright_core::ExportReport>("{}").unwrap();
    assert_eq!(serde_json::to_string(&old).unwrap(), "{}");
}
