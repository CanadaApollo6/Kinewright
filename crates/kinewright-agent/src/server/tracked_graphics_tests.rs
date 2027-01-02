mod tracked_graphic {
    use super::{NoopMedia, fixture, half_scale_transform, transform_box_frame};
    use crate::tracked_graphics::{
        Correction, SubjectPose, TrackGraphicArgs, TrackMotion, TrackingProgress, plan, sources,
    };
    use kinewright_core::{
        AssetId, ClipContent, ClipId, Command, Document, Event, ParamValue, Query, QueryResult,
        TimeCode, TimelineRevision, TrackId, TrackKind, apply_batch,
    };

    fn scene() -> (Document, NoopMedia, TrackGraphicArgs) {
        let (core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(base)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("missing document")
        };
        let mut document = (*base).clone();
        let mut layer = document.tracks[0].clone();
        layer.id = TrackId(2);
        let title = &mut layer.clips[0];
        title.asset = AssetId::default();
        title.content = ClipContent::Title(kinewright_core::Title::default());
        title.id = ClipId(2);
        title.timeline_start = TimeCode(10);
        title.source_range = TimeCode(0)..TimeCode(9);
        let mut transform = half_scale_transform();
        transform
            .parameters
            .insert("x_basis_points".into(), ParamValue::Integer(-50));
        title.effects.push(transform);
        document.tracks.push(layer);
        let media = NoopMedia {
            thumbnail_frames: [
                (10, 100),
                (12, 108),
                (14, 0),
                (16, 124),
                (17, 200),
                (18, 208),
            ]
            .into_iter()
            .map(|(frame, x)| {
                (
                    TimeCode(frame),
                    transform_box_frame([x, 90], if x == 0 { 0 } else { 6 }),
                )
            })
            .collect(),
            ..NoopMedia::default()
        };
        let args = TrackGraphicArgs {
            graphic_clip: ClipId(2),
            source_clip: ClipId(1),
            expected_revision: TimelineRevision(0),
            center: [3125, 5000],
            box_size: [1000, 1600],
            step_frames: 2,
            motion: TrackMotion::Position,
            corrections: vec![],
            replace: false,
        };
        (document, media, args)
    }

    fn tracked(
        doc: &Document,
        media: &NoopMedia,
        args: &TrackGraphicArgs,
    ) -> crate::tracked_graphics::GraphicPlan {
        plan(
            doc,
            TimelineRevision(0),
            media,
            args,
            &TrackingProgress::default(),
        )
        .unwrap()
    }

    fn blank_frame() -> kinewright_core::RgbaImage {
        kinewright_core::RgbaImage {
            width: 384,
            height: 216,
            pixels: [0, 0, 0, 255].repeat(384 * 216),
        }
    }

    fn small_square(x: usize, halfway: bool) -> kinewright_core::RgbaImage {
        let mut image = blank_frame();
        for y in 105..=111 {
            for i in x - 3..=x + 4 {
                let value = match i - (x - 3) {
                    0 | 7 if halfway => 128,
                    7 => 0,
                    _ => 255,
                };
                let at = (y * 384 + i) * 4;
                image.pixels[at..at + 3].fill(value);
            }
        }
        image
    }

    fn square_scene() -> (Document, NoopMedia, TrackGraphicArgs) {
        let (doc, mut media, mut args) = scene();
        args.center = [5000; 2];
        args.box_size = [1500; 2];
        for (frame, x, halfway) in [
            (10, 192, false),
            (12, 195, false),
            (14, 195, true),
            (17, 271, false),
            (18, 272, false),
        ] {
            media
                .thumbnail_frames
                .insert(TimeCode(frame), small_square(x, halfway));
        }
        media.thumbnail_frames.insert(TimeCode(16), blank_frame());
        args.corrections.push(Correction {
            frame: TimeCode(17),
            center: [7100, 5000],
        });
        (doc, media, args)
    }

    #[test]
    fn small_subject_tracks_whole_and_half_pixels_and_realigns_a_nearby_correction() {
        let (doc, media, args) = square_scene();
        let result = tracked(&doc, &media, &args);
        assert_eq!(result.samples.len(), 6);
        for (sample, expected) in result
            .samples
            .iter()
            .zip([5013, 5091, 5104, 5104, 7070, 7096])
        {
            assert_eq!(sample.held, sample.frame == TimeCode(16), "{sample:?}");
            assert!(sample.center[0].abs_diff(expected) <= 1, "{sample:?}");
        }
    }

    #[test]
    fn a_small_manual_correction_on_a_trusted_frame_overrides_the_match() {
        let (doc, media, mut args) = square_scene();
        args.corrections.insert(
            0,
            Correction {
                frame: TimeCode(12),
                center: [5140, 5000],
            },
        );
        let result = tracked(&doc, &media, &args);
        assert_eq!(result.samples[1].center[0], 5143);
        assert!(result.samples[2].center[0].abs_diff(5156) <= 1);
    }

    #[test]
    fn realigned_correction_uses_the_new_patch_to_judge_a_missing_subject() {
        let (doc, mut media, mut args) = square_scene();
        args.corrections[0].center[0] = 7120;
        let correction = media.thumbnail_frames.get_mut(&TimeCode(17)).unwrap();
        for row in correction.pixels.as_chunks_mut::<{ 384 * 4 }>().0 {
            row[301 * 4..304 * 4].fill(255);
        }
        let mut bar = blank_frame();
        for y in 107..109 {
            let start = (y * 384 + 265) * 4;
            bar.pixels[start..start + 12 * 4].fill(255);
        }
        media.thumbnail_frames.insert(TimeCode(18), bar);
        let result = tracked(&doc, &media, &args);
        let corrected = &result.samples[4];
        assert_eq!(u32::from(corrected.center[0]) * 384 / 10_000, 271);
        assert!(result.samples[5].held, "{:?}", result.samples[5]);
        assert_eq!(result.samples[5].center, corrected.center);
    }

    #[test]
    fn a_tiny_marker_disappearing_against_white_holds_until_recovery() {
        let (doc, mut media, mut args) = scene();
        let mut white = blank_frame();
        white.pixels.fill(255);
        let marker = |x: usize| {
            let mut image = white.clone();
            for y in 106..110 {
                for i in x - 2..x + 2 {
                    let at = (y * 384 + i) * 4;
                    image.pixels[at..at + 3].fill(0);
                }
            }
            image
        };
        media.thumbnail_frames = [
            (TimeCode(10), marker(192)),
            (TimeCode(12), white.clone()),
            (TimeCode(14), marker(195)),
            (TimeCode(16), marker(195)),
            (TimeCode(18), marker(195)),
        ]
        .into();
        args.center = [5000; 2];
        args.box_size = [1500; 2];
        args.corrections.push(Correction {
            frame: TimeCode(14),
            center: [5140, 5000],
        });
        let result = tracked(&doc, &media, &args);
        let missing = &result.samples[1];
        assert!(missing.held, "{missing:?}");
        assert_eq!(
            result.center_at(TimeCode(13)),
            Some(result.samples[0].center)
        );
        assert_eq!(result.samples[2].center[0], 5091);
        assert!(result.samples[2..].iter().all(|s| !s.held));
    }

    #[test]
    fn cancellation_during_the_last_render_discards_the_plan() {
        let (doc, mut media, args) = scene();
        media.cancel_at_thumbnail = Some(TimeCode(18));
        let cancel = kinewright_core::AgentCancel::default();
        let result = cancel.scope(|| {
            plan(
                &doc,
                TimelineRevision(0),
                &media,
                &args,
                &TrackingProgress::default(),
            )
        });
        assert!(cancel.is_cancelled());
        assert!(result.unwrap_err().contains("cancelled"));
    }

    #[test]
    fn stationary_subject_stays_still_through_loss_and_recovery() {
        let (doc, mut media, mut args) = scene();
        let mut image = small_square(192, false);
        image.pixels[125 * 384 * 4..].fill(255);
        media.thumbnail_frames = (10..=18)
            .step_by(2)
            .map(|f| (TimeCode(f), image.clone()))
            .collect();
        args.center = [5000; 2];
        args.box_size = [1500; 2];
        media.thumbnail_frames.insert(TimeCode(14), blank_frame());
        args.corrections.push(Correction {
            frame: TimeCode(16),
            center: args.center,
        });
        let result = tracked(&doc, &media, &args);
        for sample in &result.samples {
            assert_eq!(sample.held, sample.frame == TimeCode(14));
            assert_eq!(sample.center, result.samples[0].center, "{sample:?}");
        }
    }

    #[test]
    fn tracking_requires_a_common_coordinate_space_for_the_whole_shot() {
        let (mut doc, media, args) = scene();
        let mut adjustment = doc.tracks[1].clone();
        adjustment.id = TrackId(3);
        let clip = &mut adjustment.clips[0];
        clip.id = ClipId(3);
        clip.timeline_start = TimeCode(13);
        clip.source_range.end = TimeCode(1);
        clip.content = ClipContent::Adjustment;
        clip.effects[0].id = kinewright_core::EffectId(3);
        doc.tracks.insert(1, adjustment);
        let track = |doc: &Document| {
            plan(
                doc,
                TimelineRevision(0),
                &media,
                &args,
                &TrackingProgress::default(),
            )
        };
        let error = track(&doc).unwrap_err();
        assert!(error.contains("frame 13"), "{error}");
        doc.tracks.swap(1, 2);
        track(&doc).unwrap();
    }

    #[test]
    fn a_fade_to_disabled_just_past_the_graphic_can_hide_the_last_frame() {
        let (mut doc, _, args) = scene();
        doc.tracks[0].clips[0].enabled_curve = Some(Box::new(
            serde_json::from_value(serde_json::json!({
                "keyframes":[
                    {"at":10,"value":1,"interpolation":"linear"},
                    {"at":20,"value":0,"interpolation":"linear"}
                ]
            }))
            .unwrap(),
        ));
        assert!(!doc.tracks[0].clips[0].is_enabled_at(TimeCode(18)));
        assert!(sources(&doc, args.graphic_clip).is_empty());
    }

    #[test]
    fn a_wide_box_resolves_one_pixel_moves_between_coarse_samples() {
        let (doc, mut media, mut args) = scene();
        args.step_frames = 1;
        args.box_size = [1500; 2];
        for i in 0..9 {
            media
                .thumbnail_frames
                .insert(TimeCode(10 + i), transform_box_frame([100 + i, 90], 5));
        }
        let result = tracked(&doc, &media, &args);
        assert_eq!(
            result
                .samples
                .iter()
                .map(|s| u32::from(s.center[0]) * 320 / 10_000)
                .collect::<Vec<_>>(),
            (100..109).collect::<Vec<_>>()
        );
    }

    #[test]
    fn follows_the_outline_when_fine_stripes_alias_between_frames() {
        let (doc, mut media, args) = scene();
        for i in 0..5 {
            let center = 100 + i;
            let mut image = transform_box_frame([center, 90], 10);
            for y in 82..98 {
                for x in center - 8..center + 8 {
                    if x % 2 == 0 {
                        let index = usize::try_from((y * 320 + x) * 4).unwrap();
                        image.pixels[index..index + 3].fill(85);
                    }
                }
            }
            media.thumbnail_frames.insert(TimeCode(10 + 2 * i), image);
        }
        let result = tracked(&doc, &media, &args);
        for (x, sample) in (100..105).zip(result.samples) {
            assert!(!sample.held);
            assert_eq!(u32::from(sample.center[0]) * 320 / 10_000, x);
        }
    }

    #[test]
    fn exact_step_includes_a_short_tail_and_only_adds_off_grid_corrections() {
        let (doc, mut media, mut args) = scene();
        args.step_frames = 3;
        media
            .thumbnail_frames
            .insert(TimeCode(13), transform_box_frame([112, 90], 6));
        args.corrections = vec![
            Correction {
                frame: TimeCode(13),
                center: [3500, 5000],
            },
            Correction {
                frame: TimeCode(17),
                center: [6250, 5000],
            },
        ];
        let result = tracked(&doc, &media, &args);
        assert_eq!(
            result.samples.iter().map(|s| s.frame.0).collect::<Vec<_>>(),
            [10, 13, 16, 17, 18]
        );
        assert!(result.samples.iter().all(|s| !s.held));
    }

    #[test]
    fn holds_a_lost_subject_then_reacquires_and_accepts_an_off_grid_correction() {
        let (mut doc, media, mut args) = scene();
        let progress = TrackingProgress::default();
        let track = |doc: &Document, args: &TrackGraphicArgs| {
            plan(doc, TimelineRevision(0), &media, args, &progress).unwrap()
        };
        let uncorrected = track(&doc, &args);
        assert_eq!(
            uncorrected
                .samples
                .iter()
                .map(|s| s.held)
                .collect::<Vec<_>>(),
            [false, false, true, false, true]
        );
        args.corrections.push(Correction {
            frame: TimeCode(17),
            center: [6250, 5000],
        });
        let corrected = track(&doc, &args);
        assert_eq!(progress.completed(), corrected.samples.len());
        assert_eq!(corrected.center_at(TimeCode(11)), Some([3266, 5028]));
        assert_eq!(
            corrected.center_at(TimeCode(15)),
            corrected.center_at(TimeCode(14))
        );
        let original = doc.tracks[1].clips[0].effects[0].clone();
        apply_batch(&mut doc, &corrected.operations).unwrap();
        let effect = &doc.tracks[1].clips[0].effects[0];
        assert_eq!(effect.id, original.id);
        assert_eq!(effect.parameters, original.parameters);
        let x = &effect.keyframes["x_basis_points"];
        assert_eq!(
            x.keyframes
                .iter()
                .map(|key| (key.at.0, key.value))
                .collect::<Vec<_>>(),
            [(0, -50), (2, 200), (4, 200), (6, 700), (7, 3075), (8, 3325)]
        );
        assert_eq!(x.value_at(TimeCode(5)), Some(200));
        assert_eq!(
            effect.integer_parameter_at("y_basis_points", TimeCode(8)),
            Some(0)
        );
        assert!(plan(&doc, TimelineRevision(0), &media, &args, &progress).is_err());
        args.replace = true;
        let repeat = track(&doc, &args);
        assert_eq!(repeat.operations, corrected.operations);
    }

    #[test]
    fn checks_the_entire_graphic_span_and_revision_before_rendering() {
        let (mut doc, media, mut args) = scene();
        let check = |doc: &Document, args: &TrackGraphicArgs| {
            plan(
                doc,
                TimelineRevision(0),
                &media,
                args,
                &TrackingProgress::default(),
            )
            .unwrap_err()
        };
        assert!(
            plan(
                &doc,
                TimelineRevision(1),
                &media,
                &args,
                &TrackingProgress::default()
            )
            .unwrap_err()
            .contains("changed")
        );
        let cancelled = TrackingProgress::default();
        cancelled.cancel();
        assert!(
            plan(&doc, TimelineRevision(0), &media, &args, &cancelled)
                .unwrap_err()
                .contains("cancelled")
        );
        assert_eq!(sources(&doc, ClipId(2)), [ClipId(1)]);
        args.corrections = vec![Correction {
            frame: TimeCode(19),
            center: args.center,
        }];
        assert!(check(&doc, &args).contains("corrections"));
        args.corrections.clear();
        args.center = [7000, 5000];
        assert!(check(&doc, &args).contains("detail"));
        doc.tracks[0].clips[0].source_range.end = TimeCode(18);
        assert!(sources(&doc, ClipId(2)).is_empty());
        doc.tracks[0].clips[0].source_range.end = TimeCode(19);
        assert_eq!(sources(&doc, ClipId(2)), [ClipId(1)]);
        doc.tracks[0].kind = TrackKind::Audio;
        assert!(check(&doc, &args).contains("separate video"));
    }

    fn card(frame: i32, turn: f64, zoom: f64) -> kinewright_core::RgbaImage {
        let mut image = blank_frame();
        stamp_card(
            &mut image,
            [192 + 3 * frame, 108 - frame],
            f64::from(frame) * turn,
            1.0 + zoom * f64::from(frame),
        );
        image
    }

    fn stamp_card(image: &mut kinewright_core::RgbaImage, at: [i32; 2], degrees: f64, scale: f64) {
        let (sin, cos) = degrees.to_radians().sin_cos();
        for row in 0..216 {
            for col in 0..384 {
                let dx = f64::from(col - at[0]) + 0.5;
                let dy = f64::from(row - at[1]) + 0.5;
                let x = (dx * cos + dy * sin) / scale;
                let y = (dy * cos - dx * sin) / scale;
                let color = if x.abs() > 23.0 || y.abs() > 13.0 {
                    continue;
                } else if x < -12.0 || (x > 3.0 && y > 2.0) {
                    [230, 55, 75]
                } else if y < -6.0 || (x + 5.0).abs() < 3.0 {
                    [20, 200, 110]
                } else {
                    [220, 200, 245]
                };
                let at = usize::try_from((row * 384 + col) * 4).unwrap();
                image.pixels[at..at + 3].copy_from_slice(&color);
            }
        }
    }

    fn turning_scene(turn: f64, zoom: f64) -> (Document, NoopMedia, TrackGraphicArgs) {
        let (doc, mut media, mut args) = scene();
        media.thumbnail_frames = (0..9)
            .map(|f| (TimeCode(10 + i64::from(f)), card(f, turn, zoom)))
            .collect();
        args.center = [5000, 5000];
        args.box_size = [1500, 1600];
        args.motion = TrackMotion::PositionScaleRotation;
        (doc, media, args)
    }

    #[test]
    fn zoom_turn_and_translation_keep_the_first_transform_and_follow_a_moving_card() {
        for direction in [-1.0, 1.0] {
            let (mut doc, media, args) = turning_scene(4.0 * direction, 0.04 * direction);
            let effect = &mut doc.tracks[1].clips[0].effects[0];
            effect
                .parameters
                .insert("scale_fine_hundredths".into(), ParamValue::Integer(8500));
            effect
                .parameters
                .insert("rotation_centidegrees".into(), ParamValue::Integer(3000));
            let result = tracked(&doc, &media, &args);
            assert_eq!(
                result.pose_at(TimeCode(10)),
                Some(SubjectPose::initial([5000; 2]))
            );
            for i in 0..=8 {
                let frame = TimeCode(i64::from(i + 10));
                let pose = result.pose_at(frame).unwrap();
                let expected = direction * f64::from(i) * 400.0;
                assert!(
                    (f64::from(pose.scale_basis_points) - 10_000.0 - expected).abs() < 220.0,
                    "{frame} {:?}",
                    result.samples
                );
                assert!(
                    (f64::from(pose.rotation_centidegrees) - expected).abs() < 140.0,
                    "{frame} {:?}",
                    result.samples
                );
                let [x, y] = pose.center;
                assert!((f64::from(x) - 5000.0 - f64::from(3 * i) * 10_000.0 / 384.0).abs() < 20.0);
                assert!((f64::from(y) - 5000.0 + f64::from(i) * 10_000.0 / 216.0).abs() < 35.0);
            }
            apply_batch(&mut doc, &result.operations).unwrap();
            let effect = &doc.tracks[1].clips[0].effects[0];
            let read = |name, frame| effect.integer_parameter_at(name, TimeCode(frame)).unwrap();
            assert_eq!(read("x_basis_points", 0), -50);
            assert_eq!(read("scale_percent", 8), 50);
            assert_eq!(read("scale_fine_hundredths", 0), 8500);
            assert_eq!(read("rotation_centidegrees", 0), 3000);
            let pose = result.pose_at(TimeCode(18)).unwrap();
            assert_eq!(
                read("scale_fine_hundredths", 8),
                (8500 * i64::from(pose.scale_basis_points) + 5000) / 10_000
            );
            assert_eq!(
                read("rotation_centidegrees", 8),
                3000 + i64::from(pose.rotation_centidegrees)
            );
        }
    }

    #[test]
    fn turns_cross_a_half_revolution_without_reversing_the_interpolated_keys() {
        let (mut doc, mut media, mut args) = scene();
        doc.tracks[1].clips[0].source_range.end = TimeCode(21);
        media.thumbnail_frames = (0..=20)
            .map(|f| (TimeCode(10 + i64::from(f)), card(f, 10.0, 0.0)))
            .collect();
        args.center = [5000, 5000];
        args.box_size = [1500, 1600];
        args.motion = TrackMotion::PositionRotation;
        args.step_frames = 1;
        let result = tracked(&doc, &media, &args);
        apply_batch(&mut doc, &result.operations).unwrap();
        let curve = &doc.tracks[1].clips[0].effects[0].keyframes["rotation_centidegrees"];
        for frame in 0..=20 {
            let degrees = curve.value_at(TimeCode(frame)).unwrap();
            assert!(
                degrees.abs_diff(frame * 1000) < 130,
                "frame {frame}, {degrees}"
            );
        }
    }

    #[test]
    fn loss_freezes_the_whole_pose_and_a_correction_resumes_without_resetting_it() {
        let (mut doc, mut media, mut args) = turning_scene(2.0, 0.03);
        media.thumbnail_frames.insert(TimeCode(14), blank_frame());
        args.corrections.push(Correction {
            frame: TimeCode(16),
            center: [5469, 4722],
        });
        let result = tracked(&doc, &media, &args);
        assert_eq!(
            result
                .samples
                .iter()
                .filter(|s| s.held)
                .map(|s| s.frame.0)
                .collect::<Vec<_>>(),
            [14]
        );
        assert_eq!(result.pose_at(TimeCode(15)), result.pose_at(TimeCode(12)));
        let pose = result.pose_at(TimeCode(18)).unwrap();
        assert!(
            pose.scale_basis_points.abs_diff(12400) < 240
                && pose.rotation_centidegrees.abs_diff(1600) < 140,
            "{:?}",
            result.samples
        );
        apply_batch(&mut doc, &result.operations).unwrap();
        for curve in doc.tracks[1].clips[0].effects[0].keyframes.values() {
            assert_eq!(curve.value_at(TimeCode(5)), curve.value_at(TimeCode(2)));
        }
    }

    #[test]
    fn only_selected_channels_need_replace_and_retracking_is_idempotent() {
        let (mut doc, media, mut args) = turning_scene(2.0, 0.03);
        let effect = &mut doc.tracks[1].clips[0].effects[0];
        let animation = serde_json::from_value(
            serde_json::json!({"keyframes":[{"at":0,"value":1200,"interpolation":"linear"},{"at":8,"value":3200,"interpolation":"linear"}]}),
        )
        .unwrap();
        effect
            .keyframes
            .insert("rotation_centidegrees".to_owned(), animation);
        let untouched = effect.keyframes["rotation_centidegrees"].clone();
        let refused = |doc: &Document, args: &TrackGraphicArgs| {
            plan(
                doc,
                TimelineRevision(0),
                &media,
                args,
                &TrackingProgress::default(),
            )
            .unwrap_err()
        };
        assert!(refused(&doc, &args).contains("rotation_centidegrees"));
        args.motion = TrackMotion::PositionScale;
        let scale_only = tracked(&doc, &media, &args);
        apply_batch(&mut doc, &scale_only.operations).unwrap();
        assert_eq!(
            doc.tracks[1].clips[0].effects[0].keyframes["rotation_centidegrees"],
            untouched
        );
        assert!(refused(&doc, &args).contains("scale_fine_hundredths"));
        args.replace = true;
        assert_eq!(
            tracked(&doc, &media, &args).operations,
            scale_only.operations
        );
        let keep = doc.tracks[1].clips[0].effects[0].keyframes["scale_fine_hundredths"].clone();
        args.motion = TrackMotion::PositionRotation;
        let rotation = tracked(&doc, &media, &args);
        apply_batch(&mut doc, &rotation.operations).unwrap();
        let keys = &doc.tracks[1].clips[0].effects[0].keyframes;
        assert_eq!(keys["scale_fine_hundredths"], keep);
        assert!(
            keys["rotation_centidegrees"]
                .value_at(TimeCode(8))
                .unwrap()
                .abs_diff(2800)
                < 140
        );
    }

    #[test]
    fn an_out_of_range_zoom_or_turn_is_refused_instead_of_clipping_the_path() {
        for (channel, start) in [
            ("scale_fine_hundredths", 39_000),
            ("rotation_centidegrees", 35_900),
        ] {
            let (mut doc, media, args) = turning_scene(2.0, 0.03);
            doc.tracks[1].clips[0].effects[0]
                .parameters
                .insert(channel.into(), ParamValue::Integer(start));
            let error = plan(
                &doc,
                TimelineRevision(0),
                &media,
                &args,
                &TrackingProgress::default(),
            )
            .unwrap_err();
            assert!(
                error.contains(channel) && error.contains("frame 12"),
                "{error}"
            );
        }
    }
    #[test]
    fn sparse_turn_keeps_an_offset_graphic_on_the_arc_between_samples() {
        let (mut doc, media, args) = turning_scene(8.0, 0.04);
        doc.resolution = (3840, 2160);
        doc.tracks[1].clips[0].effects[0].parameters.clear();
        doc.tracks[1].clips[0].effects[0]
            .parameters
            .insert("x_basis_points".into(), ParamValue::Integer(2500));
        doc.tracks[1].clips[0].effects[0]
            .parameters
            .insert("scale_fine_hundredths".into(), ParamValue::Integer(150));
        let result = tracked(&doc, &media, &args);
        apply_batch(&mut doc, &result.operations).unwrap();
        let effect = &doc.tracks[1].clips[0].effects[0];
        for local in 0..=8 {
            let pose = result.pose_at(TimeCode(10 + local)).unwrap();
            let (sin, cos) = (f64::from(pose.rotation_centidegrees) / 100.0)
                .to_radians()
                .sin_cos();
            let r = f64::from(pose.scale_basis_points) * 0.25;
            let read = |name| {
                f64::from(
                    i32::try_from(effect.integer_parameter_at(name, TimeCode(local)).unwrap())
                        .unwrap(),
                )
            };
            assert!(
                (read("x_basis_points") - (f64::from(pose.center[0]) - 5000.0 + r * cos)).abs()
                    <= 2.0,
                "x at {local}"
            );
            assert!(
                (read("y_basis_points")
                    - (f64::from(pose.center[1]) - 5000.0 + r * sin * 16.0 / 9.0))
                    .abs()
                    <= 2.0,
                "y at {local}"
            );
        }
    }

    #[test]
    fn moving_anchor_blocks_orbit_but_position_only_stays_available() {
        let (mut doc, media, mut args) = turning_scene(2.0, 0.01);
        doc.tracks[1].clips[0].effects[0].keyframes.insert("anchor_x_basis_points".into(), serde_json::from_value(serde_json::json!({"keyframes":[{"at":0,"value":5000,"interpolation":"linear"},{"at":8,"value":6000,"interpolation":"linear"}]})).unwrap());
        let error = plan(
            &doc,
            TimelineRevision(0),
            &media,
            &args,
            &TrackingProgress::default(),
        )
        .unwrap_err();
        assert!(error.contains("anchor"), "{error}");
        args.motion = TrackMotion::Position;
        tracked(&doc, &media, &args);
    }

    #[test]
    fn correction_after_loss_recovers_a_large_turn_and_zoom_at_a_distant_centre() {
        let (doc, mut media, mut args) = turning_scene(0.0, 0.0);
        for frame in [12, 14] {
            media
                .thumbnail_frames
                .insert(TimeCode(frame), blank_frame());
        }
        media
            .thumbnail_frames
            .insert(TimeCode(16), card(20, 3.0, 0.03));
        media
            .thumbnail_frames
            .insert(TimeCode(18), card(22, 3.0, 0.03));
        args.corrections.push(Correction {
            frame: TimeCode(16),
            center: [6563, 4259],
        });
        let result = tracked(&doc, &media, &args);
        let correction = &result.samples[3];
        assert!(correction.center[1].abs_diff(4074) < 24, "{correction:?}");
        assert!(correction.confidence < 10_000);
        for (i, sample) in result.samples[3..].iter().enumerate() {
            let step = i32::try_from(i).unwrap();
            assert!(
                !sample.held && sample.rotation_centidegrees.abs_diff(6000 + 600 * step) < 180,
                "{sample:?}"
            );
            assert!(
                sample
                    .scale_basis_points
                    .abs_diff(u32::try_from(16000 + 600 * step).unwrap())
                    < 350,
                "{sample:?}"
            );
            assert!(!sample.pose_carried, "{sample:?}");
        }
    }

    #[test]
    fn exact_border_seed_is_accepted_but_outside_and_flat_boxes_are_refused() {
        let (doc, mut media, mut args) = turning_scene(0.0, 0.0);
        let mut image = blank_frame();
        for row in image.pixels.as_chunks_mut::<{ 384 * 4 }>().0 {
            row[..23 * 4].fill(255);
        }
        media.thumbnail_frames.insert(TimeCode(10), image);
        args.center = [600, 5000];
        args.box_size = [1200, 1500];
        tracked(&doc, &media, &args);
        for (x, reason) in [(599, "past the picture"), (5000, "Too little detail")] {
            args.center[0] = x;
            let error = plan(
                &doc,
                TimelineRevision(0),
                &media,
                &args,
                &TrackingProgress::default(),
            )
            .unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn correction_beyond_the_search_window_keeps_the_click_and_flags_the_previous_pose() {
        let (doc, media, mut args) = turning_scene(3.0, 0.02);
        let center = [5156, 5278];
        args.corrections.push(Correction {
            frame: TimeCode(12),
            center,
        });
        let result = tracked(&doc, &media, &args);
        let sample = &result.samples[1];
        assert_eq!(sample.center, center);
        assert!(sample.pose_carried && !sample.held, "{sample:?}");
        assert_eq!(sample.scale_basis_points, 10_000);
        assert_eq!(sample.rotation_centidegrees, 0);
    }

    #[test]
    fn a_top_edge_box_on_ultrawide_footage_needs_one_tracking_pixel() {
        let (doc, mut media, mut args) = turning_scene(0.0, 0.0);
        for image in media.thumbnail_frames.values_mut() {
            image.height = 108;
            image.pixels.truncate(384 * 108 * 4);
            for row in image.pixels.as_chunks_mut::<{ 384 * 4 }>().0 {
                row[..192 * 4].fill(255);
            }
        }
        args.center = [5000, 126];
        args.box_size = [1200, 251];
        let result = tracked(&doc, &media, &args);
        assert!(
            result
                .samples
                .iter()
                .all(|s| !s.held && s.center == args.center)
        );
        for image in media.thumbnail_frames.values_mut() {
            image.height = 48;
            image.pixels.truncate(384 * 48 * 4);
        }
        args.center[1] = 100;
        args.box_size[1] = 200;
        let error = plan(
            &doc,
            TimelineRevision(0),
            &media,
            &args,
            &TrackingProgress::default(),
        )
        .unwrap_err();
        assert!(error.contains("one pixel"), "{error}");
    }

    #[test]
    fn corrections_keep_precise_clicks_and_report_unmatched_pose_carry_over() {
        let (doc, mut media, mut args) = turning_scene(3.0, 0.02);
        media.thumbnail_frames.insert(TimeCode(14), blank_frame());
        let mut changed = card(6, 0.0, 0.0);
        for pixel in changed.pixels.as_chunks_mut::<4>().0 {
            for color in &mut pixel[..3] {
                *color = 255 - *color;
            }
        }
        media.thumbnail_frames.insert(TimeCode(16), changed.clone());
        media.thumbnail_frames.insert(TimeCode(18), changed);
        args.corrections = vec![
            Correction {
                frame: TimeCode(12),
                center: [5208, 5000],
            },
            Correction {
                frame: TimeCode(16),
                center: [5469, 4722],
            },
        ];
        let result = tracked(&doc, &media, &args);
        let corrected = &result.samples[1];
        assert_eq!(corrected.center, args.corrections[0].center);
        assert!(!corrected.pose_carried, "{corrected:?}");
        assert!(
            corrected.scale_basis_points.abs_diff(10_400) < 200,
            "{corrected:?}"
        );
        assert!(
            corrected.rotation_centidegrees.abs_diff(600) < 120,
            "{corrected:?}"
        );
        assert!(result.samples[2].held);
        let reseeded = &result.samples[3];
        assert_eq!(reseeded.center, args.corrections[1].center);
        assert!(
            reseeded.pose_carried && !reseeded.held && reseeded.confidence < 9000,
            "{reseeded:?}"
        );
        assert_eq!(reseeded.scale_basis_points, corrected.scale_basis_points);
        assert_eq!(
            reseeded.rotation_centidegrees,
            corrected.rotation_centidegrees
        );
        let recovered = &result.samples[4];
        assert!(!recovered.held && !recovered.pose_carried);
        assert_eq!(SubjectPose::from(recovered), SubjectPose::from(reseeded));
        args.corrections[1].center = [0, 5000];
        let error = plan(
            &doc,
            TimelineRevision(0),
            &media,
            &args,
            &TrackingProgress::default(),
        )
        .unwrap_err();
        assert!(
            error.contains("frame 16") && error.contains("past the picture"),
            "{error}"
        );
    }

    fn saved(mut doc: Document, media: &NoopMedia, args: &TrackGraphicArgs) -> Document {
        use crate::tracked_graphics::shared;
        let result = tracked(&doc, media, args);
        let ops = shared::save(&doc, args.expected_revision, "Runner", args, &result).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        doc
    }

    fn second_title(doc: &mut Document, first: i64, len: i64) {
        let mut layer = doc.tracks[1].clone();
        layer.id = TrackId(3);
        let title = &mut layer.clips[0];
        title.id = ClipId(3);
        title.effects.clear();
        title.timeline_start = TimeCode(first);
        title.source_range = TimeCode(0)..TimeCode(len);
        doc.tracks.push(layer);
    }

    fn saved_track_with_empty_video_layer() -> Document {
        let (doc, media, args) = scene();
        let mut doc = saved(doc, &media, &args);
        let mut layer = doc.tracks[1].clone();
        layer.id = TrackId(3);
        layer.clips.clear();
        doc.tracks.push(layer);
        doc
    }

    #[test]
    fn a_saved_track_moves_a_model_without_rekeying_its_position() {
        use kinewright_core::{ModelAsset, ModelAssetId, Operation, model_effect};
        let mut doc = saved_track_with_empty_video_layer();
        let model_asset = ModelAssetId(1);
        doc.model_assets.push(ModelAsset {
            id: model_asset,
            title: "Triangle".into(),
            sha256: "a".repeat(64),
            byte_len: 24,
            source_path: "Triangle.glb".into(),
            triangles: 1,
            animation: None,
            ignored_extensions: vec![],
            parts: None,
            cameras: None,
        });
        Operation::AddModelClip {
            track: TrackId(3),
            timeline_start: TimeCode(10),
            duration: TimeCode(9),
            model_asset,
            effects: vec![],
        }
        .apply(&mut doc)
        .unwrap();
        check_tracked_layer(doc, model_effect);
    }

    #[test]
    fn a_saved_track_moves_the_particle_field_without_rekeying_the_emitter() {
        use kinewright_core::{Operation, ParticlePreset, particle_effect};
        let mut doc = saved_track_with_empty_video_layer();
        Operation::AddParticleClip {
            track: TrackId(3),
            timeline_start: TimeCode(10),
            duration: TimeCode(9),
            preset: ParticlePreset::Sparks,
            effects: vec![],
        }
        .apply(&mut doc)
        .unwrap();
        check_tracked_layer(doc, particle_effect);
    }

    fn check_tracked_layer(
        mut doc: Document,
        intrinsic: fn(&kinewright_core::Clip) -> Option<&kinewright_core::Effect>,
    ) {
        use crate::tracked_graphics::shared::{self, Target};
        use kinewright_core::{Keyframe, KeyframeInterpolation, Operation};
        let clip = doc.tracks[2].clips[0].id;
        let effect = intrinsic(doc.clip(clip).unwrap()).unwrap().id;
        for (at, value) in [(0, 2_000), (8, 6_000)] {
            Operation::UpsertEffectKeyframe {
                clip,
                effect,
                name: "x_basis_points".into(),
                key: Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            }
            .apply(&mut doc)
            .unwrap();
        }
        let look = intrinsic(doc.clip(clip).unwrap()).unwrap().clone();
        assert_eq!(
            look.keyframes["x_basis_points"].value_at(TimeCode(4)),
            Some(4_000)
        );
        let target = Target::Graphic {
            motion: TrackMotion::Position,
        };
        assert!(shared::targets(&doc, &doc.motion_tracks["Runner"], clip).contains(&target));
        let attach = shared::attach(&doc, "Runner", clip, target, false).unwrap();
        apply_batch(&mut doc, &attach).unwrap();
        let attached = doc.clip(clip).unwrap();
        assert_eq!(intrinsic(attached), Some(&look));
        let transform = attached
            .effects
            .iter()
            .find(|e| e.name == "transform")
            .unwrap();
        let x = &transform.keyframes["x_basis_points"];
        assert_eq!(x.value_at(TimeCode(0)), Some(0));
        assert_eq!(x.value_at(TimeCode(8)), Some(750));
        assert!(shared::follower_current(
            &doc,
            &doc.motion_tracks["Runner"].followers[1]
        ));
    }

    #[test]
    fn shared_motion_reopens_corrects_two_offsets_once_and_detaches_without_clearing_keys() {
        use crate::tracked_graphics::shared::{self, Target};
        use kinewright_project::project::{ProjectFile, serialize_project_document};
        let (mut doc, media, args) = scene();
        second_title(&mut doc, 10, 9);
        let saved = saved(doc, &media, &args);
        let bytes = serialize_project_document(&saved).unwrap();
        let mut doc = serde_json::from_str::<ProjectFile>(&bytes)
            .unwrap()
            .document;
        assert_eq!(doc, saved);
        let target = Target::Graphic {
            motion: TrackMotion::Position,
        };
        let ops = shared::attach(&doc, "Runner", ClipId(3), target, false).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        let x = |doc: &Document, id: u64| {
            doc.clip(ClipId(id)).unwrap().effects[0]
                .integer_parameter_at("x_basis_points", TimeCode(8))
                .unwrap()
        };
        assert_eq!((x(&doc, 2), x(&doc, 3)), (700, 750));
        assert!(shared::attach(&doc, "Runner", ClipId(3), target, true).is_err());
        assert!(shared::remove(&doc, "Runner").is_err());
        let ClipContent::Title(title) = &mut doc.tracks[1].clips[0].content else {
            unreachable!()
        };
        title.text = "New label".into();
        let progress = TrackingProgress::default();
        let correction = Correction {
            frame: TimeCode(17),
            center: [6250, 5000],
        };
        let edit = shared::correct(&doc, &media, "Runner", &[correction], &progress).unwrap();
        assert_eq!(progress.completed(), 6);
        let before = doc.clone();
        apply_batch(&mut doc, &edit.operations).unwrap();
        assert_eq!((x(&doc, 2), x(&doc, 3)), (3325, 3375));
        let core = kinewright_project::operation_actor::Core::for_test(before.clone()).unwrap();
        let read = || {
            let Event::QueryResult(QueryResult::Document(d)) =
                core.request(Command::Query(Query::Document)).unwrap()
            else {
                panic!("missing document")
            };
            d
        };
        core.request(Command::DoBatchIfRevision {
            expected: TimelineRevision(0),
            operations: edit.operations,
        })
        .unwrap();
        assert_eq!(*read(), doc);
        core.request(Command::Undo).unwrap();
        assert_eq!(*read(), before);
        core.request(Command::Redo).unwrap();
        assert_eq!(*read(), doc);
        let link = &doc.motion_tracks["Runner"].followers[0];
        let detach = shared::detach(&doc, "Runner", link).unwrap();
        apply_batch(&mut doc, &detach).unwrap();
        assert_eq!(x(&doc, 2), 3325);
        let reset = shared::correct(&doc, &media, "Runner", &[], &progress).unwrap();
        apply_batch(&mut doc, &reset.operations).unwrap();
        assert_eq!((x(&doc, 2), x(&doc, 3)), (3325, 750));
    }

    fn speckle(at: [i32; 2]) -> [u8; 3] {
        let [column, row] = at.map(|v| v.div_euclid(6).cast_unsigned());
        let mut hash = column.wrapping_mul(0x9E37_79B1) ^ row.wrapping_mul(0x85EB_CA77);
        for factor in [0x2C1B_3C6D, 0x297A_2D39] {
            hash = (hash ^ (hash >> 15)).wrapping_mul(factor);
        }
        let [_, color @ ..] = hash.to_le_bytes();
        color.map(|v| 40 + v / 8 * 5)
    }

    fn busy_subject(frame: i64) -> [u16; 2] {
        let i = frame - 10;
        [(72 + 6 * i, 384), (148 - 2 * i, 216)]
            .map(|(pixel, extent)| u16::try_from((pixel * 10_000 + 5000) / extent).unwrap())
    }

    fn busy_scene(len: i64, box_size: [u16; 2]) -> (Document, NoopMedia, TrackGraphicArgs) {
        let (mut doc, mut media, mut args) = scene();
        doc.tracks[1].clips[0].source_range.end = TimeCode(len);
        media.thumbnail_frames = (0..i32::try_from(len).unwrap())
            .step_by(2)
            .map(|i| {
                let mut image = card(2 * i - 40, 0.0, 0.0);
                let pillar_left = 264 - 14 * i;
                for (at, pixel) in (0..).zip(image.pixels.as_chunks_mut::<4>().0) {
                    let (x, y) = (at % 384, at / 384);
                    if (pillar_left..pillar_left + 100).contains(&x) {
                        pixel[..3].copy_from_slice(&speckle([x - pillar_left + 6000, y]));
                    } else if pixel[..3] == [0; 3] {
                        pixel[..3].copy_from_slice(&speckle([x + 4 * i, y - 3 * i]));
                    }
                }
                (TimeCode(10 + i64::from(i)), image)
            })
            .collect();
        args.center = busy_subject(10);
        args.box_size = box_size;
        (doc, media, args)
    }

    mod recovery {
        use super::*;
        include!("tracked_graphics/recovery_tests.rs");
    }

    fn within_half_a_pixel(actual: [i64; 2], expected: [i64; 2]) -> bool {
        actual[0].abs_diff(expected[0]) <= 13 && actual[1].abs_diff(expected[1]) <= 23
    }

    #[test]
    fn busy_background_holds_through_occlusion_then_moves_both_titles_with_or_without_a_click() {
        use crate::tracked_graphics::shared::{self, Target};
        let (mut doc, media, args) = busy_scene(25, [1500, 1600]);
        second_title(&mut doc, 13, 20);
        let mut doc = saved(doc, &media, &args);
        let target = Target::Graphic {
            motion: TrackMotion::Position,
        };
        let attach = shared::attach(&doc, "Runner", ClipId(3), target, false).unwrap();
        apply_batch(&mut doc, &attach).unwrap();

        let check = |doc: &Document, regained: i64| {
            let shown = |frame| {
                busy_subject(if (19..regained).contains(&frame) {
                    18
                } else {
                    frame
                })
                .map(i64::from)
            };
            for sample in &doc.motion_tracks["Runner"].samples {
                let frame = sample.frame.0;
                assert_eq!(sample.held, (20..regained).contains(&frame), "{sample:?}");
                assert!(
                    within_half_a_pixel(sample.center.map(i64::from), shown(frame)),
                    "{sample:?}"
                );
            }
            for (clip, placement, frames) in [(2, [-50, 0], 10..35), (3, [0, 0], 13..33)] {
                let effect = &doc.clip(ClipId(clip)).unwrap().effects[0];
                let start = frames.start;
                for frame in frames {
                    let actual = ["x_basis_points", "y_basis_points"].map(|name| {
                        effect
                            .integer_parameter_at(name, TimeCode(frame - start))
                            .unwrap()
                    });
                    let expected = [0, 1].map(|i| placement[i] + shown(frame)[i] - shown(start)[i]);
                    assert!(
                        within_half_a_pixel(actual, expected),
                        "clip {clip} frame {frame}: {actual:?}, expected {expected:?}"
                    );
                }
            }
        };
        check(&doc, 26);

        let [x, y] = busy_subject(26);
        let correction = Correction {
            frame: TimeCode(26),
            center: [x + 52, y - 46],
        };
        let progress = TrackingProgress::default();
        let edit = shared::correct(&doc, &media, "Runner", &[correction], &progress).unwrap();
        let core = super::Core::for_test(doc.clone()).unwrap();
        let read = || {
            let Event::QueryResult(QueryResult::Document(doc)) =
                core.request(Command::Query(Query::Document)).unwrap()
            else {
                panic!("missing document")
            };
            doc
        };
        core.request(Command::DoBatchIfRevision {
            expected: TimelineRevision(0),
            operations: edit.operations,
        })
        .unwrap();
        let corrected = read();
        check(&corrected, 26);
        assert_eq!(
            corrected.motion_tracks["Runner"].samples[..8],
            doc.motion_tracks["Runner"].samples[..8]
        );
        core.request(Command::Undo).unwrap();
        assert_eq!(*read(), doc);
        core.request(Command::Redo).unwrap();
        assert_eq!(read(), corrected);
    }

    #[test]
    fn disappearing_outline_does_not_lock_onto_the_background_inside_it() {
        let (doc, mut media, args) = busy_scene(3, [1500, 1600]);
        for (frame, i) in [(TimeCode(10), 0), (TimeCode(12), 2)] {
            let image = media.thumbnail_frames.get_mut(&frame).unwrap();
            for (at, pixel) in (0..).zip(image.pixels.as_chunks_mut::<4>().0) {
                let (x, y) = (at % 384, at / 384);
                let dx = (x - 72_i32).abs();
                let dy = (y - 148_i32).abs();
                if i == 0 && dx <= 23 && dy <= 13 && (dx > 20 || dy > 10) {
                    pixel[..3].fill(240);
                } else {
                    let background = speckle([x + 4 * i, y - 3 * i]);
                    pixel[..3].copy_from_slice(&background.map(|v| 64 + v / 2));
                }
            }
        }
        let plan = tracked(&doc, &media, &args);
        assert!(plan.samples[1].held, "{:?}", plan.samples[1]);
        assert_eq!(plan.samples[0].center, plan.samples[1].center);
    }

    #[test]
    fn a_loose_box_on_a_busy_background_keeps_following_a_visible_subject() {
        let (doc, mut media, args) = busy_scene(9, [1700, 1900]);
        let brighter = media.thumbnail_frames.get_mut(&TimeCode(18)).unwrap();
        for value in &mut brighter.pixels {
            *value = value.saturating_add(8);
        }
        for sample in tracked(&doc, &media, &args).samples {
            assert!(!sample.held, "{sample:?}");
            assert!(
                within_half_a_pixel(
                    sample.center.map(i64::from),
                    busy_subject(sample.frame.0).map(i64::from)
                ),
                "{sample:?}"
            );
        }
    }

    #[test]
    fn verified_media_can_move_but_reframing_or_replacing_the_source_invalidates_reuse() {
        use crate::tracked_graphics::shared;
        let (mut doc, media, args) = scene();
        doc.media_pool[0].source_fingerprint = kinewright_core::MediaSourceFingerprint {
            content_sha256: Some("a".repeat(64)),
            byte_len: Some(512),
        };
        let mut doc = saved(doc, &media, &args);
        doc.media_pool[0].path = "moved.mp4".into();
        let path = &doc.motion_tracks["Runner"];
        assert!(shared::source_current(&doc, path));
        let reframe = crate::motion::new_motion_effect(
            kinewright_core::effect_descriptor("reframe").unwrap(),
            kinewright_core::EffectId(88),
        );
        doc.tracks[0].clips[0].effects.push(reframe);
        assert!(!shared::source_current(&doc, path));
        doc.tracks[0].clips[0].effects.pop();
        doc.media_pool[0].source_fingerprint.byte_len = Some(513);
        assert!(!shared::source_current(&doc, path));
    }

    #[test]
    fn source_program_edits_can_add_footage_after_a_saved_track() {
        let (doc, media, args) = scene();
        let doc = saved(doc, &media, &args);
        let service = super::KinewrightMcp::new(
            super::Core::for_test(doc.clone()).unwrap(),
            fixture().1,
            super::verified_source_analysis(),
            super::ConfirmationBroker::default(),
        );
        let result = service
            .source_program_edit_plan(&super::SourceProgramEditArgs {
                expected_revision: TimelineRevision(0),
                asset: AssetId(1),
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(10)),
                timeline_in: Some(TimeCode(30)),
                timeline_out: None,
                mode: super::ThreePointMode::Insert,
                video_track: Some(TrackId(2)),
                audio_track: None,
            })
            .unwrap();
        let body = result.structured_content.unwrap();
        assert_eq!(
            body["timeline_range"],
            super::json!({"start":30, "end":40}),
            "{body}"
        );
        assert!(body["prepared_edit_plan"]["plan_id"].is_number());
        assert_eq!(*service.snapshot().unwrap().1, doc);
    }

    #[test]
    fn track_changes_merge_atomically_and_refuse_cherry_picks_after_live_edits() {
        use crate::{BranchApplyOutcome, BranchError, TimelineBranch};
        use kinewright_project::operation_actor::Core;
        let (doc, media, args) = scene();
        let result = tracked(&doc, &media, &args);
        let ops = crate::tracked_graphics::shared::save(
            &doc,
            args.expected_revision,
            "Runner",
            &args,
            &result,
        )
        .unwrap();
        let live = Core::for_test(doc).unwrap();
        let branch = TimelineBranch::fork("Tracking", &live, false).unwrap();
        branch
            .core()
            .request(Command::DoBatch(ops.clone()))
            .unwrap();
        assert!(branch.compare().unwrap().requires_full_merge());
        assert_eq!(
            branch.cherry_pick_into(&live, TimelineRevision(0), &[1]),
            Err(BranchError::MotionTrackRequiresMerge)
        );
        let stale = TimelineBranch::fork("Also tracking", &live, false).unwrap();
        stale.core().request(Command::DoBatch(ops)).unwrap();
        let BranchApplyOutcome::Applied { revision, .. } = branch.merge_into(&live).unwrap() else {
            panic!("merge failed")
        };
        assert_eq!(
            stale.cherry_pick_into(&live, revision, &[1]),
            Err(BranchError::MotionTrackRequiresMerge)
        );
        assert!(matches!(
            stale.merge_into(&live).unwrap(),
            BranchApplyOutcome::Conflict { .. }
        ));
    }

    #[test]
    fn deleting_a_saved_track_requires_confirmation() {
        use crate::tracked_graphics::shared;
        let (doc, media, args) = scene();
        let mut doc = saved(doc, &media, &args);
        let follower = &doc.motion_tracks["Runner"].followers[0];
        let detach = shared::detach(&doc, "Runner", follower).unwrap();
        apply_batch(&mut doc, &detach).unwrap();
        let remove = shared::remove(&doc, "Runner").unwrap();
        assert!(crate::runtime::is_destructive_operation(&remove[0]));
        assert!(
            crate::server::KinewrightMcp::confirmation_description(&doc, &remove[0])
                .unwrap()
                .contains("Runner")
        );
        assert!(
            crate::server::plan_confirmation_description(&doc, &remove)
                .unwrap()
                .contains("1 saved motion track")
        );
        let composite = kinewright_core::CompositeId(1);
        kinewright_core::Operation::AddComposite {
            composite,
            name: "Shot".into(),
        }
        .apply(&mut doc)
        .unwrap();
        let path = doc.motion_tracks.get_mut("Runner").unwrap();
        path.timeline = composite;
        path.source_clip = None;
        doc.validate().unwrap();
        let shot = kinewright_core::Operation::RemoveComposite { composite };
        assert!(
            crate::server::KinewrightMcp::confirmation_description(&doc, &shot)
                .unwrap()
                .contains("saved motion track")
        );
        assert!(
            crate::server::plan_confirmation_description(&doc, std::slice::from_ref(&shot))
                .unwrap()
                .contains("1 saved motion track")
        );
        let live = kinewright_project::operation_actor::Core::for_test(doc).unwrap();
        let branch = crate::TimelineBranch::fork("Remove shot", &live, false).unwrap();
        branch.core().request(Command::Do(shot)).unwrap();
        assert_eq!(
            branch.cherry_pick_into(&live, TimelineRevision(0), &[1]),
            Err(crate::BranchError::MotionTrackRequiresMerge)
        );
    }

    #[test]
    fn stale_selection_cannot_overwrite_newly_linked_keys_but_can_edit_other_channels() {
        use crate::{BranchApplyOutcome, BranchError, TimelineBranch, tracked_graphics::shared};
        use kinewright_core::Operation;
        let (doc, media, args) = scene();
        let plan = tracked(&doc, &media, &args);
        let save = shared::save(&doc, args.expected_revision, "Runner", &args, &plan).unwrap();
        let effect = &doc.tracks[1].clips[0].effects[0];
        let mut curve = saved(doc.clone(), &media, &args).tracks[1].clips[0]
            .effects[0].keyframes["x_basis_points"].clone();
        curve.keyframes[0].value += 10;
        let write = |name: &str| Operation::SetEffectKeyframes {
            clip: args.graphic_clip,
            effect: effect.id,
            name: name.into(),
            curve: curve.clone(),
        };
        let edits = vec![write("rotation_centidegrees"), write("x_basis_points")];
        let live = kinewright_project::operation_actor::Core::for_test(doc).unwrap();
        let branch = TimelineBranch::fork("Title animation", &live, false).unwrap();
        assert!(matches!(
            branch.core().request(Command::DoBatch(edits)).unwrap(),
            Event::DocumentChanged { .. }
        ));
        let Event::DocumentChanged { revision, doc, .. } =
            live.request(Command::DoBatch(save)).unwrap()
        else {
            panic!("save failed");
        };
        assert_eq!(
            branch.cherry_pick_into(&live, revision, &[1, 2]),
            Err(BranchError::MotionTrackRequiresMerge)
        );
        let BranchApplyOutcome::Applied { document, .. } =
            branch.cherry_pick_into(&live, revision, &[1]).unwrap()
        else {
            panic!("unlinked rotation should still apply");
        };
        let keys = &document.tracks[1].clips[0].effects[0].keyframes;
        assert_eq!(keys["rotation_centidegrees"], curve);
        assert_eq!(
            keys["x_basis_points"],
            doc.tracks[1].clips[0].effects[0].keyframes["x_basis_points"]
        );
    }

    #[test]
    fn cherry_pick_cannot_remove_a_path_created_on_live_after_fork() {
        use crate::{BranchApplyOutcome, BranchError, TimelineBranch};
        use kinewright_core::{CompositeId, Operation};
        let (doc, media, args) = scene();
        let mut doc = saved(doc, &media, &args);
        let mut path = doc.motion_tracks.remove("Runner").unwrap();
        let composite = CompositeId(1);
        Operation::AddComposite {
            composite,
            name: "Shot".into(),
        }
        .apply(&mut doc)
        .unwrap();
        let live = kinewright_project::operation_actor::Core::for_test(doc).unwrap();
        let branch = TimelineBranch::fork("Remove unused shot", &live, false).unwrap();
        branch
            .core()
            .request(Command::DoBatch(vec![
                Operation::AddComposite {
                    composite: CompositeId(2),
                    name: "Other".into(),
                },
                Operation::RemoveComposite { composite },
            ]))
            .unwrap();
        path.timeline = composite;
        path.source_clip = None;
        path.followers.clear();
        let saved = Operation::SetMotionTrack {
            name: "Runner".into(),
            track: Some(Box::new(path)),
        }
        .inside(composite);
        let Event::DocumentChanged { revision, doc, .. } =
            live.request(Command::Do(saved)).unwrap()
        else {
            panic!("save failed");
        };
        assert_eq!(
            branch.cherry_pick_into(&live, revision, &[1, 2]),
            Err(BranchError::MotionTrackRequiresMerge)
        );
        let BranchApplyOutcome::Applied { document, .. } =
            branch.cherry_pick_into(&live, revision, &[1]).unwrap()
        else {
            panic!("unrelated edit should still apply");
        };
        assert_eq!(document.motion_tracks, doc.motion_tracks);
    }

    #[test]
    fn edited_follower_or_changed_source_blocks_shared_writes_before_render() {
        use crate::tracked_graphics::shared::{self, Target};
        let (mut doc, media, args) = scene();
        second_title(&mut doc, 11, 5);
        let mut doc = saved(doc, &media, &args);
        let progress = TrackingProgress::default();
        doc.tracks[1].clips[0].effects[0]
            .keyframes
            .get_mut("x_basis_points")
            .unwrap()
            .keyframes[1]
            .value += 1;
        assert!(
            shared::correct(&doc, &media, "Runner", &[], &progress)
                .unwrap_err()
                .contains("Detach")
        );
        assert_eq!(progress.completed(), 0);
        let link = &doc.motion_tracks["Runner"].followers[0];
        let detach = shared::detach(&doc, "Runner", link).unwrap();
        apply_batch(&mut doc, &detach).unwrap();
        doc.tracks[0].clips[0].timeline_start.0 += 1;
        doc.duration.0 += 1;
        assert!(
            shared::correct(&doc, &media, "Runner", &[], &progress)
                .unwrap_err()
                .contains("source")
        );
        assert!(
            shared::attach(
                &doc,
                "Runner",
                ClipId(3),
                Target::Graphic {
                    motion: args.motion
                },
                true
            )
            .is_err()
        );
        let remove = shared::remove(&doc, "Runner").unwrap();
        apply_batch(&mut doc, &remove).unwrap();
        assert!(doc.motion_tracks.is_empty());
    }

    #[test]
    fn reuse_preserves_the_first_overlapping_placement_when_replacing_longer_animation() {
        use crate::tracked_graphics::shared::{self, Target};
        let (mut doc, media, args) = scene();
        second_title(&mut doc, 0, 30);
        let mut doc = saved(doc, &media, &args);
        let mut transform = doc.tracks[1].clips[0].effects[0].clone();
        transform.id = kinewright_core::EffectId(7);
        let x = transform.keyframes.get_mut("x_basis_points").unwrap();
        for key in &mut x.keyframes {
            key.at.0 += 8;
        }
        let at_overlap = x.value_at(TimeCode(10)).unwrap();
        assert_ne!(x.value_at(TimeCode(0)), Some(at_overlap));
        doc.tracks[2].clips[0].effects.push(transform);
        let target = Target::Graphic {
            motion: TrackMotion::Position,
        };
        assert!(shared::attach(&doc, "Runner", ClipId(3), target, false).is_err());
        let ops = shared::attach(&doc, "Runner", ClipId(3), target, true).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        let keys = &doc.tracks[2].clips[0].effects[0].keyframes["x_basis_points"].keyframes;
        assert_eq!((keys[0].at, keys[0].value), (TimeCode(10), at_overlap));
        assert_eq!(keys.last().unwrap().at, TimeCode(18));
    }

    #[test]
    fn a_pin_invalidates_only_the_motion_signature_of_the_changed_clip() {
        use crate::tracked_graphics::shared;
        use kinewright_core::{EffectId, effect_descriptor};
        let (doc, media, args) = scene();
        let doc = saved(doc, &media, &args);
        let path = &doc.motion_tracks["Runner"];
        let [follower] = path.followers.as_slice() else {
            panic!("expected a single graphic follower")
        };
        let mut pin = crate::motion::new_motion_effect(
            effect_descriptor("corner_pin").unwrap(),
            EffectId(83),
        );
        pin.parameters
            .insert("tl_x".into(), ParamValue::Integer(40_000));
        for layer in [0, 1] {
            let mut pinned = doc.clone();
            pinned.tracks[layer].clips[0].effects.push(pin.clone());
            pinned.validate().unwrap();
            assert_eq!(shared::source_current(&pinned, path), layer != 0);
            assert_eq!(shared::follower_current(&pinned, follower), layer != 1);
        }
    }

    #[test]
    fn source_mask_and_colour_window_follow_together_without_masking_the_next_analysis() {
        use crate::tracked_graphics::{
            shared::{self, Target},
            tracking_document,
        };
        use kinewright_core::{EffectId, effect_descriptor};
        let (doc, media, args) = scene();
        let mut doc = saved(doc, &media, &args);
        let effect = |id, name| {
            crate::motion::new_motion_effect(effect_descriptor(name).unwrap(), EffectId(id))
        };
        let mut grade = effect(82, "primary_correction");
        for name in ["matte_enabled", "matte_window_count"] {
            grade.parameters.insert(name.into(), ParamValue::Integer(1));
        }
        doc.tracks[0].clips[0]
            .effects
            .extend([effect(81, "mask"), grade]);
        for target in [
            Target::Mask {
                effect: EffectId(81),
            },
            Target::MatteWindow {
                effect: EffectId(82),
                window: 0,
            },
        ] {
            assert!(
                shared::targets(&doc, &doc.motion_tracks["Runner"], ClipId(1)).contains(&target)
            );
            let ops = shared::attach(&doc, "Runner", ClipId(1), target, false).unwrap();
            apply_batch(&mut doc, &ops).unwrap();
        }
        let progress = TrackingProgress::default();
        let refusal = crate::matte_tracking::plan(
            &doc,
            &media,
            ClipId(1),
            EffectId(82),
            0,
            crate::matte_tracking::Range {
                first: 10,
                last: 18,
                step: 2,
            },
            &progress,
        )
        .err()
        .unwrap();
        assert!(refusal.contains("Detach"), "{refusal}");
        assert_eq!(progress.completed(), 0);
        let without_grade =
            crate::server::tracking::tracking_isolation(&doc, ClipId(1), Some(EffectId(82)));
        without_grade.validate().unwrap();
        let isolated = tracking_document(&doc, ClipId(1));
        assert!(
            isolated.tracks[0].clips[0]
                .effects
                .iter()
                .all(|e| !e.enabled)
        );
        let path = &doc.motion_tracks["Runner"];
        assert!(shared::source_current(&doc, path));
        assert!(
            path.followers
                .iter()
                .all(|link| shared::follower_current(&doc, link))
        );
        let correction = Correction {
            frame: TimeCode(17),
            center: [6250, 5000],
        };
        let progress = TrackingProgress::default();
        let edit = shared::correct(&doc, &media, "Runner", &[correction], &progress).unwrap();
        apply_batch(&mut doc, &edit.operations).unwrap();
        assert_eq!(progress.completed(), 6);
        for effect in &doc.tracks[0].clips[0].effects {
            assert!(effect.enabled);
            assert_eq!(effect.keyframes.len(), 2);
            let x = effect
                .keyframes
                .iter()
                .find(|(name, _)| name.contains("center_x"))
                .unwrap()
                .1;
            assert_eq!(
                x.value_at(TimeCode(18)),
                Some(if effect.name == "mask" { 65 } else { 6516 })
            );
        }
        doc.tracks[0].clips[0].enabled = false;
        let followers = &doc.motion_tracks["Runner"].followers;
        assert!(shared::follower_current(&doc, &followers[0]));
        assert!(
            followers[1..]
                .iter()
                .all(|link| !shared::follower_current(&doc, link))
        );
    }

    #[test]
    fn a_mask_window_follows_a_track_and_its_other_windows_stay() {
        use crate::tracked_graphics::shared::{self, Target};
        use kinewright_core::{EffectId, Operation};
        let (doc, media, args) = scene();
        let mut doc = saved(doc, &media, &args);
        let (clip, effect) = (ClipId(1), EffectId(83));
        doc.tracks[0].clips[0]
            .effects
            .push(kinewright_core::Effect {
                id: effect,
                name: "mask".into(),
                parameters: [("window_count".to_owned(), ParamValue::Integer(2))].into(),
                keyframes: std::collections::BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            });
        let target = Target::MaskWindow { effect, window: 1 };
        for wrong in [
            Target::Mask { effect },
            Target::MatteWindow { effect, window: 1 },
            Target::MaskWindow { effect, window: 2 },
        ] {
            assert!(shared::attach(&doc, "Runner", clip, wrong, false).is_err());
        }
        assert!(shared::targets(&doc, &doc.motion_tracks["Runner"], clip).contains(&target));
        let ops = shared::attach(&doc, "Runner", clip, target, false).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        let link = doc.motion_tracks["Runner"]
            .followers
            .last()
            .unwrap()
            .clone();
        assert_eq!(shared::target(&link), target);
        assert!(shared::follower_current(&doc, &link));
        let mask = &doc.tracks[0].clips[0].effects[0];
        assert_eq!(
            mask.keyframes.keys().collect::<Vec<_>>(),
            [
                "window1_center_x_basis_points",
                "window1_center_y_basis_points"
            ]
        );

        // Correcting the track moves the window with the other followers.
        let correction = Correction {
            frame: TimeCode(17),
            center: [6250, 5000],
        };
        let progress = TrackingProgress::default();
        let edit = shared::correct(&doc, &media, "Runner", &[correction], &progress).unwrap();
        apply_batch(&mut doc, &edit.operations).unwrap();
        let x = &doc.tracks[0].clips[0].effects[0].keyframes["window1_center_x_basis_points"];
        assert_eq!(x.value_at(TimeCode(18)), Some(6516));

        // Hiding the window makes the link stale, and removing it is refused.
        let count = |n| Operation::SetEffectParam {
            clip,
            effect,
            name: "window_count".into(),
            value: ParamValue::Integer(n),
        };
        let error = apply_batch(&mut doc, &[count(1)]).unwrap_err();
        assert!(error.to_string().contains("Detach"), "{error}");
        let mut more = doc.clone();
        apply_batch(&mut more, &[count(3)]).unwrap();
        let link = more.motion_tracks["Runner"].followers.last().unwrap();
        assert!(!shared::follower_current(&more, link));
    }

    #[test]
    fn window_slot_reuse_cannot_transfer_a_link_to_a_detached_window() {
        use crate::tracked_graphics::shared::{self, Target};
        use kinewright_core::{EffectId, Operation, effect_descriptor};
        let (doc, media, args) = scene();
        let mut doc = saved(doc, &media, &args);
        let effect = EffectId(82);
        let clip = ClipId(1);
        let mut grade = crate::motion::new_motion_effect(
            effect_descriptor("primary_correction").unwrap(),
            effect,
        );
        grade
            .parameters
            .insert("matte_enabled".into(), ParamValue::Integer(1));
        grade
            .parameters
            .insert("matte_window_count".into(), ParamValue::Integer(2));
        doc.tracks[0].clips[0].effects.push(grade);
        for window in 0..2 {
            let ops = shared::attach(
                &doc,
                "Runner",
                clip,
                Target::MatteWindow { effect, window },
                false,
            )
            .unwrap();
            apply_batch(&mut doc, &ops).unwrap();
        }
        let unlink = |doc: &Document| {
            shared::detach(
                doc,
                "Runner",
                doc.motion_tracks["Runner"].followers.last().unwrap(),
            )
            .unwrap()
        };
        let detach = unlink(&doc);
        apply_batch(&mut doc, &detach).unwrap();
        let count = |n| Operation::SetEffectParam {
            clip,
            effect,
            name: "matte_window_count".into(),
            value: ParamValue::Integer(n),
        };
        let before = doc.clone();
        let hide = Operation::SetEffectKeyframes {
            clip,
            effect,
            name: "matte_window_count".into(),
            curve: kinewright_core::AutomationCurve {
                keyframes: vec![kinewright_core::Keyframe {
                    at: TimeCode::ZERO,
                    value: 0,
                    interpolation: kinewright_core::KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
                motion: None,
            },
        };
        hide.apply(&mut doc).unwrap();
        assert_eq!(doc.motion_tracks, before.motion_tracks);
        assert!(!shared::follower_current(
            &doc,
            &doc.motion_tracks["Runner"].followers[1]
        ));
        Operation::ClearEffectKeyframes {
            clip,
            effect,
            name: "matte_window_count".into(),
        }
        .apply(&mut doc)
        .unwrap();
        assert_eq!(doc, before);
        let error = apply_batch(&mut doc, &[count(1), count(2)]).unwrap_err();
        assert!(error.to_string().contains("Detach"), "{error}");
        assert_eq!(doc, before);
        let detach = unlink(&doc);
        apply_batch(&mut doc, &detach).unwrap();
        apply_batch(&mut doc, &[count(1), count(2)]).unwrap();
        assert_eq!(doc.tracks, before.tracks);
    }

    #[test]
    fn two_frame_follower_interpolates_both_endpoints_from_the_original_samples() {
        use crate::tracked_graphics::shared::{self, Target};
        let (mut doc, media, mut args) = scene();
        second_title(&mut doc, 11, 2);
        args.step_frames = 8;
        let mut doc = saved(doc, &media, &args);
        let path = doc.motion_tracks.get_mut("Runner").unwrap();
        path.samples[1].center[0] = path.samples[0].center[0] + 2;
        path.samples[1].held = false;
        let attach = shared::attach(
            &doc,
            "Runner",
            ClipId(3),
            Target::Graphic {
                motion: args.motion,
            },
            false,
        )
        .unwrap();
        apply_batch(&mut doc, &attach).unwrap();
        let x = &doc.tracks[2].clips[0].effects[0].keyframes["x_basis_points"];
        assert_eq!(x.value_at(TimeCode(0)), Some(0));
        assert_eq!(x.value_at(TimeCode(1)), Some(1));
    }

    #[test]
    fn overlapping_follower_uses_interpolated_start_and_holds_through_loss() {
        use crate::tracked_graphics::shared::{self, Target};
        let (mut doc, media, args) = scene();
        second_title(&mut doc, 11, 5);
        let mut doc = saved(doc, &media, &args);
        let attach = shared::attach(
            &doc,
            "Runner",
            ClipId(3),
            Target::Graphic {
                motion: args.motion,
            },
            false,
        )
        .unwrap();
        apply_batch(&mut doc, &attach).unwrap();
        let x = &doc.tracks[2].clips[0].effects[0].keyframes["x_basis_points"];
        assert_eq!(
            x.keyframes
                .iter()
                .map(|k| (k.at.0, k.value))
                .collect::<Vec<_>>(),
            [(0, 0), (1, 125), (3, 125), (4, 125)]
        );
        assert_eq!(
            x.keyframes[2].interpolation,
            kinewright_core::KeyframeInterpolation::Hold
        );
    }

    #[test]
    fn partial_followers_start_at_neutral_pose_and_use_only_the_requested_channels() {
        use crate::tracked_graphics::shared::{self, Target};
        let (mut doc, media, args) = turning_scene(4.0, 0.04);
        second_title(&mut doc, 12, 7);
        let doc = saved(doc, &media, &args);
        for motion in [
            TrackMotion::Position,
            TrackMotion::PositionRotation,
            TrackMotion::PositionScale,
            TrackMotion::PositionScaleRotation,
        ] {
            let mut doc = doc.clone();
            let attach =
                shared::attach(&doc, "Runner", ClipId(3), Target::Graphic { motion }, false)
                    .unwrap();
            apply_batch(&mut doc, &attach).unwrap();
            let curves = &doc.tracks[2].clips[0].effects[0].keyframes;
            assert_eq!(
                curves.len(),
                2 + usize::from(motion.rotation()) + usize::from(motion.scale())
            );
            if motion.rotation() {
                let curve = &curves["rotation_centidegrees"];
                assert_eq!(curve.value_at(TimeCode(0)), Some(0));
                assert!(curve.value_at(TimeCode(6)).unwrap().abs_diff(2400) < 160);
            }
            if motion.scale() {
                let curve = &curves["scale_fine_hundredths"];
                assert_eq!(curve.value_at(TimeCode(0)), Some(10_000));
                assert!(curve.value_at(TimeCode(6)).unwrap().abs_diff(12_222) < 350);
            }
        }
    }
}
