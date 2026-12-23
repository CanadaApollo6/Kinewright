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
        doc.tracks[0].clips[0].enabled_curve = Some(
            serde_json::from_value(serde_json::json!({
                "keyframes":[
                    {"at":10,"value":1,"interpolation":"linear"},
                    {"at":20,"value":0,"interpolation":"linear"}
                ]
            }))
            .unwrap(),
        );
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
        let (sin, cos) = (f64::from(frame) * turn).to_radians().sin_cos();
        let scale = 1.0 + zoom * f64::from(frame);
        for row in 0..216 {
            for col in 0..384 {
                let dx = f64::from(col - 192 - 3 * frame) + 0.5;
                let dy = f64::from(row - 108 + frame) + 0.5;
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
        image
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
}
