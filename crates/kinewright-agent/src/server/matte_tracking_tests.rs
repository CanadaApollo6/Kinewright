mod matte_tracking_editor {
    use super::{NoopMedia, fixture, half_scale_transform, matte_box_frame};
    use crate::{
        matte_tracking::{Range, plan},
        tracked_graphics::TrackingProgress,
    };
    use kinewright_core::{
        AutomationCurve, ClipId, Command, Document, EffectId, Event, Keyframe,
        KeyframeInterpolation, MediaAvailabilityKind, MediaAvailabilityStatus, ParamValue, Query,
        QueryResult, TimeCode, apply_batch, effect_descriptor,
    };

    const RANGE: Range = Range {
        first: 5,
        last: 15,
        step: 5,
    };

    fn scene() -> (Document, NoopMedia) {
        let (core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(base)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("missing document")
        };
        let mut doc = (*base).clone();
        let mut grade = crate::motion::new_motion_effect(
            effect_descriptor("primary_correction").unwrap(),
            EffectId(2),
        );
        for (name, value) in [
            ("matte_enabled", 1),
            ("matte_window_count", 2),
            ("matte_window0_center_x_basis_points", 1200),
            ("matte_window1_feather_basis_points", 420),
            ("matte_qualifier_enabled", 1),
            ("matte_hue_center_centidegrees", 2222),
        ] {
            grade
                .parameters
                .insert(name.into(), ParamValue::Integer(value));
        }
        let clip = &mut doc.tracks[0].clips[0];
        clip.effects.push(grade);
        clip.timeline_start = TimeCode(12);
        clip.source_range = TimeCode(12)..TimeCode(60);
        let media = NoopMedia {
            availability_by_asset: [(
                clip.asset,
                MediaAvailabilityStatus {
                    kind: MediaAvailabilityKind::OnlineVerified,
                    observed_fingerprint: None,
                    reason: None,
                },
            )]
            .into(),
            thumbnail_frames: [17, 22, 27]
                .into_iter()
                .zip([160, 170, 180])
                .map(|(at, x)| (TimeCode(at), matte_box_frame([x, 90])))
                .collect(),
            ..NoopMedia::default()
        };
        (doc, media)
    }

    #[test]
    fn only_the_selected_windows_centre_keys_in_the_local_range_change() {
        let (mut doc, media) = scene();
        let curve = AutomationCurve {
            motion: None,
            keyframes: [0, 5, 12, 15, 23]
                .map(|frame| Keyframe {
                    at: TimeCode(frame),
                    value: 5000,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .to_vec(),
        };
        let effect = &mut doc.tracks[0].clips[0].effects[0];
        let x = "matte_window1_center_x_basis_points";
        effect.keyframes.insert(x.into(), curve.clone());
        effect
            .keyframes
            .insert("matte_window0_center_y_basis_points".into(), curve.clone());
        let before = doc.clone();
        let progress = TrackingProgress::default();
        let result = plan(&doc, &media, ClipId(1), EffectId(2), 1, RANGE, &progress).unwrap();
        assert_eq!(progress.completed(), 3);
        assert_eq!(result.replaced_keys, 3);
        assert_eq!(result.samples[1].local, TimeCode(10));
        assert!(result.samples[1].window.center_x_bp > 5100);
        apply_batch(&mut doc, &result.operations).unwrap();
        let effect = &mut doc.tracks[0].clips[0].effects[0];
        let keys = &effect.keyframes[x].keyframes;
        assert_eq!(keys.first(), curve.keyframes.first());
        assert_eq!(keys.last(), curve.keyframes.last());
        assert_eq!(
            keys.iter().map(|k| k.at.0).collect::<Vec<_>>(),
            [0, 5, 10, 15, 23]
        );
        effect.keyframes.insert(x.into(), curve);
        effect
            .keyframes
            .remove("matte_window1_center_y_basis_points")
            .unwrap();
        assert_eq!(doc, before);
    }

    #[test]
    fn disabled_parented_rotated_cancelled_and_offline_targets_never_render() {
        let (mut doc, mut media) = scene();
        let progress = TrackingProgress::default();
        let refused = |doc: &Document, media: &NoopMedia, reason: &str| {
            let error = plan(doc, media, ClipId(1), EffectId(2), 1, RANGE, &progress)
                .err()
                .unwrap();
            assert!(error.contains(reason), "{error}");
            assert_eq!(progress.completed(), 0);
        };
        doc.tracks[0].clips[0].enabled = false;
        refused(&doc, &media, "active");
        doc.tracks[0].clips[0].enabled = true;
        doc.tracks[0].clips[0].parent = Some(Box::new(kinewright_core::ParentLink {
            clip: Some(ClipId(5)),
            offset: kinewright_core::ParentOffset::default(),
        }));
        refused(&doc, &media, "parent");
        doc.tracks[0].clips[0].parent = None;
        let mut transform = half_scale_transform();
        transform
            .parameters
            .insert("rotation_centidegrees".into(), ParamValue::Integer(1200));
        doc.tracks[0].clips[0].effects.push(transform);
        refused(&doc, &media, "unrotated");
        doc.tracks[0].clips[0].effects.pop();
        media
            .availability_by_asset
            .values_mut()
            .next()
            .unwrap()
            .kind = MediaAvailabilityKind::OfflineMissing;
        refused(&doc, &media, "offline");
        progress.cancel();
        refused(&doc, &media, "cancelled");
    }

    #[test]
    fn a_cut_with_no_confident_match_returns_no_edit() {
        let (doc, mut media) = scene();
        for (at, frame) in &mut media.thumbnail_frames {
            frame.pixels.fill(if at.0 == 17 { 0 } else { 255 });
        }
        let progress = TrackingProgress::default();
        let range = Range { last: 10, ..RANGE };
        let error = plan(&doc, &media, ClipId(1), EffectId(2), 1, range, &progress)
            .err()
            .unwrap();
        assert!(error.contains("Low confidence"), "{error}");
        assert_eq!(progress.completed(), 2);
    }
}
