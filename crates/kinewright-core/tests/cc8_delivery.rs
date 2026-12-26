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

mod visibility {
    use super::{hdr, job};
    use kinewright_core::{
        AssetId, Clip, ClipContent, ClipId, ColorDescription, Document, MediaAsset, MediaKind,
        Rational, TimeCode, Track, TrackId, TrackKind, TrackMatte,
    };

    fn matte(track: u64) -> TrackMatte {
        TrackMatte {
            track: TrackId(track),
            channel: kinewright_core::MatteChannel::Alpha,
            invert: false,
        }
    }

    fn scene() -> Document {
        let mut doc = hdr();
        doc.duration = TimeCode(12);
        doc.fps = Rational::new(24, 1).unwrap();
        for id in 1..=3 {
            let mut clip = Clip::showing(
                ClipId(id),
                ClipContent::Media,
                TimeCode::ZERO..doc.duration,
                TimeCode::ZERO,
            );
            clip.asset = AssetId(id);
            doc.media_pool.push(MediaAsset {
                id: clip.asset,
                name: format!("layer {id}"),
                path: format!("{id}.mp4").into(),
                remote_locator: None,
                duration: doc.duration,
                fps: doc.fps,
                kind: MediaKind::Video,
                resolution: Some(doc.resolution),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                color_description: ColorDescription::unknown(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            });
            doc.tracks.push(Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            });
        }
        doc.tracks[1].clips[0].track_matte = Some(matte(3));
        doc
    }

    fn expect(doc: &Document, start: i64, end: i64, expected: &[u64]) {
        let assets = job(doc)
            .delivery_visual_assets(doc, TimeCode(start)..TimeCode(end))
            .unwrap();
        assert_eq!(assets, expected.iter().copied().map(AssetId).collect());
    }

    #[test]
    fn cc8_s4_matte_empty_disabled_and_inverted() {
        let mut doc = scene();
        doc.tracks[2].clips[0].enabled = false;
        expect(&doc, 0, 12, &[1]);
        doc.tracks[2].clips.clear();
        expect(&doc, 0, 12, &[1]);
        doc.tracks[1].clips[0].track_matte.as_mut().unwrap().invert = true;
        expect(&doc, 0, 12, &[1, 2]);
    }

    #[test]
    fn cc8_s4_matte_push_moves_the_plate_until_its_last_frame() {
        use kinewright_core::Transition;
        let mut doc = scene();
        doc.tracks[2].clips.clear();
        let overlay = &mut doc.tracks[1].clips[0];
        overlay.timeline_start = TimeCode(3);
        overlay.source_range.end = TimeCode(9);
        overlay.transition_in = Some(Transition {
            name: "push_left".into(),
            duration: TimeCode(3),
        });
        expect(&doc, 0, 3, &[1]);
        expect(&doc, 3, 4, &[1, 2]);
        expect(&doc, 4, 5, &[1, 2]);
        expect(&doc, 5, 12, &[1]);
        doc.tracks[1].clips[0].transition_in.as_mut().unwrap().name = "slide_left".into();
        expect(&doc, 3, 5, &[1]);
    }

    #[test]
    fn cc8_s4_matte_isolated_adjustment_discards_its_own_source() {
        let mut doc = scene();
        let mut fourth = doc.tracks[2].clone();
        fourth.id = TrackId(4);
        fourth.clips[0].id = ClipId(4);
        doc.tracks.push(fourth);
        let adjustment = &mut doc.tracks[2].clips[0];
        adjustment.content = ClipContent::Adjustment;
        adjustment.asset = AssetId(0);
        adjustment.track_matte = Some(matte(4));
        expect(&doc, 0, 12, &[1]);
        doc.tracks[1].clips[0].enabled = false;
        expect(&doc, 0, 12, &[1, 3]);
        doc.tracks[1].clips[0].enabled = true;
        doc.tracks[0].clips[0].track_matte = Some(matte(4));
        expect(&doc, 0, 12, &[1, 3]);
    }

    fn curve(points: &[(i64, i64)]) -> kinewright_core::AutomationCurve {
        use kinewright_core::{AutomationCurve, Keyframe, KeyframeInterpolation};
        AutomationCurve {
            motion: None,
            keyframes: points
                .iter()
                .map(|&(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn cc8_s4_matte_samples_the_enabled_chain_on_the_excerpt_grid() {
        let mut doc = scene();
        let source = &mut doc.tracks[2].clips[0];
        source.timeline_start = TimeCode(4);
        source.source_range.end = TimeCode(8);
        source.enabled = false;
        source.enabled_curve = Some(Box::new(curve(&[(0, 0), (1, 1), (2, 0)])));
        expect(&doc, 0, 5, &[1]);
        expect(&doc, 5, 6, &[1, 2, 3]);
        expect(&doc, 6, 12, &[1]);
        let mut settings = job(&doc);
        settings.fps = Rational::new(12, 1).unwrap();
        for (start, ids) in [(0, vec![1]), (1, vec![1, 2, 3])] {
            let assets = settings
                .delivery_visual_assets(&doc, TimeCode(start)..doc.duration)
                .unwrap();
            assert_eq!(assets, ids.into_iter().map(AssetId).collect());
        }
        doc.tracks[2].clips[0].track_matte = Some(matte(4));
        doc.tracks.push(Track {
            id: TrackId(4),
            clips: vec![],
            ..doc.tracks[0].clone()
        });
        expect(&doc, 0, 12, &[1]);
        doc.tracks[2].clips[0].track_matte.as_mut().unwrap().invert = true;
        expect(&doc, 0, 12, &[1, 2, 3]);
    }

    #[test]
    fn cc8_s4_matte_on_a_trimmed_shot_obeys_speed_and_source_time() {
        use kinewright_core::{CompositeId, CompositeShot, FrameSampling, TimeRemap};
        let mut doc = scene();
        let mut tracks = doc.tracks.split_off(1);
        let source = &mut tracks[1].clips[0];
        source.timeline_start = TimeCode(8);
        source.source_range.end = TimeCode(1);
        doc.composites.push(CompositeShot {
            id: CompositeId(1),
            name: "insert".into(),
            tracks,
            markers: Vec::new(),
            audio_mix: kinewright_core::AudioMix::default(),
            fps: Rational::new(48, 1).unwrap(),
            resolution: doc.resolution,
            duration: TimeCode(24),
            template_fields: kinewright_core::TemplateFields::default(),
        });
        let shot = Clip::showing(
            ClipId(4),
            ClipContent::Composite(CompositeId(1)),
            TimeCode(4)..TimeCode(16),
            TimeCode(3),
        );
        doc.tracks.push(Track {
            id: TrackId(4),
            clips: vec![shot],
            ..doc.tracks[0].clone()
        });
        expect(&doc, 3, 5, &[1]);
        expect(&doc, 5, 6, &[1, 2, 3]);
        expect(&doc, 6, 9, &[1]);
        let mut settings = job(&doc);
        settings.fps = Rational::new(12, 1).unwrap();
        assert_eq!(
            settings
                .delivery_visual_assets(&doc, TimeCode(2)..TimeCode(9))
                .unwrap(),
            [AssetId(1)].into()
        );
        let mut ramp = curve(&[(0, 12_000), (2, 4_000), (5, 10_000)]);
        for key in &mut ramp.keyframes {
            key.interpolation = kinewright_core::KeyframeInterpolation::Linear;
        }
        doc.tracks[1].clips[0].source_range.end = TimeCode(13);
        doc.tracks[1].clips[0].time_remap = Some(Box::new(TimeRemap {
            curve: ramp,
            fractions: None,
            duration: TimeCode(6),
            sampling: FrameSampling::Nearest,
        }));
        // Shot frames 12, 8, 4, 6, 8, 10 cross the matte twice.
        expect(&doc, 3, 4, &[1]);
        expect(&doc, 4, 5, &[1, 2, 3]);
        expect(&doc, 5, 7, &[1]);
        expect(&doc, 7, 8, &[1, 2, 3]);
        expect(&doc, 8, 9, &[1]);
    }

    #[test]
    fn cc8_s4_sparse_matte_on_a_shot_skips_an_unsampled_insert() {
        use kinewright_core::{CompositeId, CompositeShot};
        let mut doc = scene();
        doc.duration = TimeCode(1_000_000_000);
        let mut insert = doc.tracks.remove(1);
        insert.clips[0].timeline_start = TimeCode(doc.duration.0 - 1);
        insert.clips[0].source_range.end = TimeCode(1);
        let matte_track = insert.clips[0].track_matte.take();
        let mut source = doc.tracks.pop().unwrap();
        source.clips[0].timeline_start = TimeCode(doc.duration.0 - 2);
        source.clips[0].source_range.end = TimeCode(1);
        let shot = CompositeShot {
            id: CompositeId(1),
            name: "late insert".into(),
            tracks: vec![insert],
            markers: Vec::new(),
            audio_mix: kinewright_core::AudioMix::default(),
            fps: doc.fps,
            resolution: doc.resolution,
            duration: doc.duration,
            template_fields: kinewright_core::TemplateFields::default(),
        };
        let mut clip = Clip::showing(
            ClipId(4),
            ClipContent::Composite(shot.id),
            TimeCode::ZERO..doc.duration,
            TimeCode::ZERO,
        );
        clip.track_matte = matte_track;
        doc.composites.push(shot);
        doc.tracks.push(Track {
            id: TrackId(4),
            clips: vec![clip],
            ..source.clone()
        });
        doc.tracks.push(source);
        expect(&doc, 0, doc.duration.0, &[1, 3]);
        doc.tracks[2].clips[0].timeline_start = TimeCode(doc.duration.0 - 1);
        expect(&doc, 0, doc.duration.0, &[1, 2, 3]);
        let job = job(&doc);
        job.cancellation.cancel();
        assert!(matches!(
            job.delivery_visual_assets(&doc, TimeCode::ZERO..doc.duration),
            Err(kinewright_core::MediaError::Cancelled)
        ));
    }
}
