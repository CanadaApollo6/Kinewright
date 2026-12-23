mod tracked_graphic {
    use super::{NoopMedia, fixture, half_scale_transform, transform_box_frame};
    use crate::tracked_graphics::{Correction, TrackGraphicArgs, TrackingProgress, plan, sources};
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
}
