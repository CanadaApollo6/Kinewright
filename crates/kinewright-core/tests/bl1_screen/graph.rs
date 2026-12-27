use super::*;
use kinewright_core::{
    AssetId, COMPOSITE_CLIPS_MAX, COMPOSITE_DEPTH_MAX, COMPOSITE_LAYERS_MAX, Clip,
    ColorDescription, DeliveryAspect, DeliveryEncodeDepth, DeliveryProfile, DeliveryVariant,
    ExportCancellation, MediaAsset, MediaKind, Rational, TrackMatte, document_for_delivery_variant,
    isolate_clip, size_change,
};

fn show(id: CompositeId, track: u64) -> Operation {
    Operation::AddCompositeClip {
        track: TrackId(track),
        composite: id,
        at: TimeCode::ZERO,
        source: TimeCode::ZERO..TimeCode(40),
    }
}

#[test]
fn model_and_ordinary_edges_cannot_cycle_even_inside_an_open_or_disabled_shot() {
    let mut doc = project();
    let outer = CompositeId(4);
    let first = ClipId(2);
    let second = ClipId(3);
    apply_batch(
        &mut doc,
        &[
            add_shot(outer),
            track(2).inside(outer),
            place(2, 0).inside(outer),
            set(first, SHOT).inside(outer),
            track(3).inside(SHOT),
            place(3, 0).inside(SHOT),
            track(4).inside(SHOT),
            Operation::SetClipEnabled {
                clip: second,
                enabled: false,
            }
            .inside(SHOT),
            set(CLIP, outer),
        ],
    )
    .unwrap();
    let before = doc.clone();
    let mut opened = doc.opened_at(SHOT).unwrap();
    for target in [SHOT, outer] {
        let edit = set(second, target);
        assert!(matches!(
            edit.apply(&mut opened),
            Err(OpError::CompositeContainsItself(_))
        ));
        assert!(matches!(
            edit.inside(SHOT).apply(&mut doc),
            Err(OpError::CompositeContainsItself(_))
        ));
    }
    assert!(matches!(
        show(outer, 4).inside(SHOT).apply(&mut doc),
        Err(OpError::CompositeContainsItself(_))
    ));
    let copied = CopiedClips::copy(&doc, &[CLIP].into()).unwrap();
    assert_eq!(
        copied.paste(&opened, TimeCode(40), ThreePointMode::Insert),
        Err(PasteError::ShotInsideItself(outer))
    );
    assert!(doc.composite_shows(outer, SHOT));
    assert_eq!(doc, before);
    assert_eq!(
        Operation::RemoveComposite { composite: SHOT }.apply(&mut doc),
        Err(OpError::CompositeInUse(SHOT))
    );
    assert!(matches!(
        Operation::BreakComposite { clips: vec![CLIP] }.apply(&mut doc),
        Err(OpError::NotACompositeClip(_))
    ));
    assert_eq!(
        isolate_clip(&doc, CLIP).unwrap().document.composites.len(),
        2
    );
    let mut illegal = doc.clone();
    illegal.composites[0].tracks[0].clips[0].content = ClipContent::Model(ModelClip::Screen {
        asset: MODEL,
        screen: Box::new(ModelScreen {
            shot: outer,
            ..screen()
        }),
    });
    assert!(matches!(
        illegal.validate(),
        Err(OpError::CompositeContainsItself(_))
    ));
    apply_batch(
        &mut doc,
        &[
            clear(),
            Operation::RemoveComposite { composite: outer },
            Operation::RemoveComposite { composite: SHOT },
            Operation::DeleteClip { clip: CLIP },
            Operation::RemoveModelAsset { model_asset: MODEL },
        ],
    )
    .unwrap();
    assert!(doc.model_assets.is_empty());
    assert!(doc.composites.is_empty());
}

fn nested_models(depth: usize, width: usize, simultaneous: bool) -> Document {
    let mut doc = project();
    let mut prototype = doc.clip(CLIP).unwrap().clone();
    let mut next_id = 2;
    for level in 1..depth {
        let shot = &mut doc.composites[level - 1];
        let mut next = shot.clone();
        next.id = CompositeId(shot.id.0 + 1);
        prototype.content = ClipContent::Model(ModelClip::Screen {
            asset: MODEL,
            screen: Box::new(ModelScreen {
                shot: next.id,
                ..screen()
            }),
        });
        for index in 0..width {
            prototype.id = ClipId(next_id);
            if index == 0 || simultaneous {
                shot.tracks.push(Track {
                    id: TrackId(next_id),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![],
                });
            }
            prototype.timeline_start = if simultaneous {
                TimeCode::ZERO
            } else {
                shot.duration
            };
            shot.duration = TimeCode(prototype.timeline_start.0 + 40);
            shot.tracks
                .last_mut()
                .unwrap()
                .clips
                .push(prototype.clone());
            next_id += 1;
        }
        doc.composites.push(next);
    }
    doc
}

#[test]
fn screen_depth_and_repeated_clips_are_bounded_even_in_unused_shots() {
    let mut deepest = nested_models(COMPOSITE_DEPTH_MAX, 1, true);
    set(CLIP, SHOT).apply(&mut deepest).unwrap();
    assert_eq!(deepest.reachable_tracks().len(), COMPOSITE_DEPTH_MAX);
    assert_eq!(
        nested_models(COMPOSITE_DEPTH_MAX + 1, 1, true).validate(),
        Err(OpError::CompositeTooDeep {
            limit: COMPOSITE_DEPTH_MAX
        })
    );
    let mut many = nested_models(6, 9, false);
    let wrapper = CompositeId(10);
    apply_batch(
        &mut many,
        &[
            add_shot(wrapper),
            track(60).inside(wrapper),
            place(60, 0).inside(wrapper),
            place(60, 40).inside(wrapper),
        ],
    )
    .unwrap();
    let clips = &many.composite(wrapper).unwrap().tracks[0].clips;
    let (first, second) = (clips[0].id, clips[1].id);
    set(first, SHOT).inside(wrapper).apply(&mut many).unwrap();
    assert_eq!(
        set(second, SHOT).inside(wrapper).apply(&mut many),
        Err(OpError::CompositeTooManyClips {
            limit: COMPOSITE_CLIPS_MAX
        })
    );
}

#[test]
fn nested_screen_layers_charge_the_model_and_every_matte_reuse() {
    let mut doc = nested_models(8, 2, true);
    let leaf = doc.composites.last_mut().unwrap();
    for id in 100..104 {
        let clip = Clip::showing(
            ClipId(id),
            ClipContent::Solid(kinewright_core::SolidColor::default()),
            TimeCode::ZERO..TimeCode(40),
            TimeCode::ZERO,
        );
        leaf.tracks.push(Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        });
    }
    leaf.duration = TimeCode(40);
    // Each pair of models adds two layers to twice the inner cost.
    // Four at the leaf grow to 766. Sampling a model again adds 383.
    doc.validate().unwrap();
    let outer = &mut doc.composites[0].tracks;
    outer[0].clips[0].track_matte = Some(TrackMatte {
        track: outer[1].id,
        channel: kinewright_core::MatteChannel::default(),
        invert: false,
    });
    assert_eq!(
        doc.validate(),
        Err(OpError::CompositeTooManyLayers {
            limit: COMPOSITE_LAYERS_MAX
        })
    );
}

fn footage(id: u64, kind: MediaKind) -> MediaAsset {
    MediaAsset {
        id: AssetId(id),
        path: format!("asset-{id}.mp4").into(),
        name: format!("Asset {id}"),
        remote_locator: None,
        duration: TimeCode(100),
        fps: Rational::new(60, 1).unwrap(),
        kind,
        resolution: Some((1920, 1080)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
        color_description: ColorDescription::unknown(),
        hdr_source_metadata: vec![],
        assumed_from: None,
    }
}

fn audio_track(id: u64) -> Operation {
    let Operation::AddTrack { mut track } = track(id) else {
        unreachable!();
    };
    track.kind = TrackKind::Audio;
    Operation::AddTrack { track }
}

fn playing_screen() -> Document {
    let mut doc = project();
    doc.fps = Rational::new(30, 1).unwrap();
    doc.composites[0].fps = Rational::new(60, 1).unwrap();
    doc.media_pool = vec![
        footage(1, MediaKind::AudioVideo),
        footage(2, MediaKind::AudioVideo),
        footage(3, MediaKind::Audio),
    ];
    let insert = |track, asset, at, end| {
        Operation::AddClip {
            track: TrackId(track),
            asset: AssetId(asset),
            at: TimeCode(at),
            source: TimeCode::ZERO..TimeCode(end),
        }
        .inside(SHOT)
    };
    apply_batch(
        &mut doc,
        &[
            track(2).inside(SHOT),
            audio_track(3).inside(SHOT),
            insert(2, 1, 5, 1),
            insert(2, 2, 6, 1),
            insert(3, 3, 0, 8),
            Operation::TrimClip {
                clip: CLIP,
                new_source: TimeCode(2)..TimeCode(10),
            },
            Operation::MoveClip {
                clip: CLIP,
                to_track: TrackId(1),
                to: TimeCode::ZERO,
            },
            set(CLIP, SHOT),
        ],
    )
    .unwrap();
    doc
}

#[test]
fn screen_samples_the_trimmed_model_clock_and_ignores_shot_sound() {
    let mut doc = playing_screen();
    let clip = doc.clip(CLIP).unwrap();
    assert!(!clip.content.can_carry_audio());
    for heard in [true, false] {
        assert!(!doc.clip_has_sound(clip, TrackKind::Video, heard));
        assert!(!doc.clip_has_sound(clip, TrackKind::Audio, heard));
    }
    assert_eq!(doc.clip_duration(clip).unwrap(), TimeCode(8));
    assert_eq!(doc.sound_reachable_tracks(), [&doc.tracks[0]]);
    assert_eq!(
        doc.timeline_referenced_media_assets()
            .iter()
            .map(|a| a.id)
            .collect::<Vec<_>>(),
        [AssetId(1), AssetId(2)]
    );
    let job = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let visible = |doc: &Document, start, end| {
        job.delivery_visual_assets(doc, TimeCode(start)..TimeCode(end))
            .unwrap()
    };
    assert_eq!(visible(&doc, 0, 8), [AssetId(2)].into());
    assert!(visible(&doc, 0, 1).is_empty());
    assert_eq!(visible(&doc, 1, 2), [AssetId(2)].into());
    assert!(visible(&doc, 2, 8).is_empty());
    Operation::SplitClip {
        clip: CLIP,
        at: TimeCode(1),
    }
    .apply(&mut doc)
    .unwrap();
    assert_eq!(visible(&doc, 1, 2), [AssetId(2)].into());
    let right = doc.tracks[0].clips[1].id;
    Operation::SetClipEnabled {
        clip: right,
        enabled: false,
    }
    .apply(&mut doc)
    .unwrap();
    assert!(visible(&doc, 0, 8).is_empty());
    clear().apply(&mut doc).unwrap();
    assert_eq!(
        Operation::RemoveComposite { composite: SHOT }.apply(&mut doc),
        Err(OpError::CompositeInUse(SHOT))
    );
    assert!(matches!(
        set(ClipId(2), SHOT).inside(SHOT).apply(&mut doc),
        Err(OpError::InvalidModel { .. })
    ));
}

#[test]
fn shared_shot_keeps_ordinary_sound_layout_and_nested_clipboard_dependencies() {
    let mut doc = playing_screen();
    let copy = CopiedClips::copy(&doc, &[CLIP].into()).unwrap();
    let before = doc.clone();
    doc.media_pool[1].path = "changed.mp4".into();
    assert!(!copy.same_after(&before, &doc, None));
    let mut doc = before;
    apply_batch(&mut doc, &[track(4), show(SHOT, 4)]).unwrap();
    let ordinary = &doc.tracks[1].clips[0];
    assert!(doc.clip_has_sound(ordinary, TrackKind::Video, true));
    assert_eq!(doc.sound_reachable_tracks(), doc.reachable_tracks());
    assert_eq!(doc.timeline_referenced_media_assets().len(), 3);
    let vertical = DeliveryVariant::centered(DeliveryAspect::Vertical);
    let shared = document_for_delivery_variant(&doc, vertical).unwrap();
    clear().apply(&mut doc).unwrap();
    let ordinary = document_for_delivery_variant(&doc, vertical).unwrap();
    assert_eq!(shared.composites, ordinary.composites);
    assert_eq!(shared.composites[0].resolution, shared.resolution);
}

#[test]
fn an_audio_placement_does_not_crop_the_model_screen() {
    let mut doc = playing_screen();
    apply_batch(&mut doc, &[audio_track(4), show(SHOT, 4)]).unwrap();
    for aspect in [DeliveryAspect::Vertical, DeliveryAspect::Square] {
        let result =
            document_for_delivery_variant(&doc, DeliveryVariant::centered(aspect)).unwrap();
        assert_eq!(result.composite(SHOT).unwrap().resolution, doc.resolution);
        assert_eq!(result.composites, doc.composites);
        assert_eq!(result.tracks[1], doc.tracks[1]);
        assert!(result.clip_has_sound(&result.tracks[1].clips[0], TrackKind::Audio, true));
    }
}

#[test]
fn an_audio_placement_inside_a_screen_does_not_constrain_the_flat_picture() {
    let mut doc = playing_screen();
    let outer = CompositeId(4);
    apply_batch(
        &mut doc,
        &[
            add_shot(outer),
            audio_track(4).inside(outer),
            show(SHOT, 4).inside(outer),
            set(CLIP, outer),
            track(5),
            show(SHOT, 5),
        ],
    )
    .unwrap();
    for aspect in [DeliveryAspect::Vertical, DeliveryAspect::Square] {
        let result =
            document_for_delivery_variant(&doc, DeliveryVariant::centered(aspect)).unwrap();
        assert_eq!(
            result.composite(SHOT).unwrap().resolution,
            result.resolution
        );
        let resized = &result.composite(SHOT).unwrap().tracks;
        assert_eq!(resized[1], doc.composite(SHOT).unwrap().tracks[1]);
        assert!(
            resized[0]
                .clips
                .iter()
                .all(|clip| clip.effects[0].name == "reframe")
        );
        assert_eq!(result.composite(outer), doc.composite(outer));
        assert!(result.tracks[1].clips[0].effects.is_empty());
    }
}

const PORTRAIT: (u32, u32) = (1080, 1920);

fn portrait(doc: &Document, keep_shapes: bool) -> Operation {
    Operation::SetProjectFormat {
        resolution: PORTRAIT,
        fps: doc.fps,
        keep_shapes,
    }
}

#[test]
fn project_resize_preserves_a_screen_and_its_sound_only_placement_through_undo() {
    let mut doc = playing_screen();
    apply_batch(&mut doc, &[audio_track(4), show(SHOT, 4)]).unwrap();
    let edit = portrait(&doc, true);
    let mut history =
        History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
    history.execute(Command::Do(edit)).unwrap();
    let after = history.document().clone();
    assert_eq!(after.resolution, PORTRAIT);
    assert_eq!(after.composite(SHOT).unwrap().resolution, doc.resolution);
    assert_eq!(after.composites, doc.composites);
    let change = size_change(&doc, PORTRAIT, true);
    assert_eq!(change.other_shots, [SHOT]);
    assert!(change.shots.is_empty() && change.stretched.is_empty());
    history.drop_cache();
    history.execute(Command::Undo).unwrap();
    assert_eq!(history.document().as_ref(), &doc);
    history.execute(Command::Redo).unwrap();
    assert_eq!(history.document(), &after);
}

#[test]
fn project_resize_distinguishes_nested_screen_content_from_shared_and_unused_shots() {
    let mut doc = playing_screen();
    let outer = CompositeId(4);
    let unused = CompositeId(5);
    apply_batch(
        &mut doc,
        &[
            add_shot(outer),
            track(4).inside(outer),
            show(SHOT, 4).inside(outer),
            set(CLIP, outer),
            add_shot(unused),
        ],
    )
    .unwrap();
    for keep in [true, false] {
        let mut resized = doc.clone();
        let change = size_change(&doc.opened_at(outer).unwrap(), PORTRAIT, keep);
        assert_eq!(change.shots, [unused]);
        assert_eq!(change.other_shots, [SHOT, outer]);
        assert!(change.stretched.is_empty());
        portrait(&doc, keep)
            .inside(outer)
            .apply(&mut resized)
            .unwrap();
        assert_eq!(resized.composite(SHOT), doc.composite(SHOT));
        assert_eq!(resized.composite(outer), doc.composite(outer));
        assert_eq!(resized.composite(unused).unwrap().resolution, PORTRAIT);
    }

    // The inner shot is now also a regular video placement. It follows the
    // project, and its clip in the fixed-size outer shot needs a crop.
    apply_batch(&mut doc, &[track(5), show(SHOT, 5)]).unwrap();
    let change = size_change(&doc, PORTRAIT, true);
    assert_eq!(change.shots, [SHOT, unused]);
    assert_eq!(change.other_shots, [outer]);
    let inside = doc.composite(outer).unwrap().tracks[0].clips[0].id;
    assert!(change.stretched.contains(&(outer, inside)));
    let mut history =
        History::new(doc.clone(), RetentionPolicy::Fold, RoleBounds::ORDINARY).unwrap();
    history
        .execute(Command::Do(portrait(&doc, true).inside(outer)))
        .unwrap();
    let after = history.document().clone();
    assert_eq!(after.composite(SHOT).unwrap().resolution, PORTRAIT);
    let screen = after.composite(outer).unwrap();
    assert_eq!(screen.resolution, (1920, 1080));
    assert_eq!(screen.tracks[0].clips[0].effects[0].name, "reframe");
    history.drop_cache();
    history.execute(Command::Undo).unwrap();
    assert_eq!(history.document().as_ref(), &doc);
    history.execute(Command::Redo).unwrap();
    assert_eq!(history.document(), &after);
}

#[test]
fn a_shot_inside_a_screen_keeps_its_shape_even_when_also_shown_flat() {
    let mut doc = project();
    let inner = CompositeId(4);
    apply_batch(
        &mut doc,
        &[
            add_shot(inner),
            track(2).inside(inner),
            place(2, 0).inside(inner),
            track(3).inside(SHOT),
            show(inner, 3).inside(SHOT),
            track(4),
            show(inner, 4),
            set(CLIP, SHOT),
        ],
    )
    .unwrap();
    let mut flat_only = doc.clone();
    clear().apply(&mut flat_only).unwrap();
    for aspect in [DeliveryAspect::Vertical, DeliveryAspect::Square] {
        let variant = DeliveryVariant::centered(aspect);
        let both = document_for_delivery_variant(&doc, variant).unwrap();
        assert_eq!(both.composite(SHOT).unwrap().resolution, doc.resolution);
        assert_eq!(both.composite(inner).unwrap().resolution, doc.resolution);
        assert_eq!(both.tracks[1].clips[0].effects[0].name, "reframe");
        let flat = document_for_delivery_variant(&flat_only, variant).unwrap();
        assert_eq!(flat.composite(inner).unwrap().resolution, flat.resolution);
        assert!(flat.tracks[1].clips[0].effects.is_empty());
    }
}

#[test]
fn isolating_a_screen_retains_even_the_shots_on_its_silent_audio_tracks() {
    let mut doc = playing_screen();
    let audio = CompositeId(4);
    apply_batch(
        &mut doc,
        &[
            add_shot(audio),
            Operation::AddCompositeClip {
                track: TrackId(3),
                composite: audio,
                at: TimeCode(8),
                source: TimeCode::ZERO..TimeCode(4),
            }
            .inside(SHOT),
        ],
    )
    .unwrap();
    let isolated = isolate_clip(&doc, CLIP).unwrap();
    let picture = &isolated.document;
    assert!(picture.composite(audio).is_some());
    assert!(
        picture
            .reachable_tracks()
            .iter()
            .all(|t| t.id != TrackId(3))
    );
    picture.validate().unwrap();
}

fn reversed(doc: &mut Document) {
    use kinewright_core::{
        AutomationCurve, FrameSampling, Keyframe, KeyframeInterpolation, MILLI_FRAMES, TimeRemap,
    };
    Operation::MakeComposite {
        composite: CompositeId(4),
        name: "Reversed".into(),
        clips: doc.tracks[0].clips.iter().map(|clip| clip.id).collect(),
    }
    .apply(doc)
    .unwrap();
    let last = doc.duration.0 - 1;
    let key = |t| Keyframe {
        at: TimeCode(t),
        value: (last - t) * MILLI_FRAMES,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    Operation::SetClipTimeRemap {
        clip: doc.tracks[0].clips[0].id,
        remap: TimeRemap {
            curve: AutomationCurve {
                keyframes: vec![key(0), key(last)],
                motion: None,
            },
            duration: doc.duration,
            fractions: None,
            sampling: FrameSampling::Nearest,
        },
    }
    .apply(doc)
    .unwrap();
}

#[test]
fn fractional_screen_clock_survives_a_split_and_a_reversed_parent() {
    for (fps, denominator) in [(30, 1), (18, 1), (30_000, 1001)] {
        let mut doc = playing_screen();
        doc.fps = Rational::new(24, 1).unwrap();
        let rate = Rational::new(fps, denominator).unwrap();
        doc.composites[0].fps = rate;
        for asset in &mut doc.media_pool {
            asset.fps = rate;
        }
        Operation::SplitClip {
            clip: CLIP,
            at: TimeCode(1),
        }
        .apply(&mut doc)
        .unwrap();
        for reverse in [false, true] {
            if reverse {
                reversed(&mut doc);
            }
            let mut job = DeliveryProfile::SourceMaster.export_settings(
                &doc,
                DeliveryEncodeDepth::Eight,
                ExportCancellation::default(),
            );
            job.fps = Rational::new(12, 1).unwrap();
            for start in 0..8 {
                for end in start + 1..=8 {
                    // A 12 fps delivery samples every second parent frame. Only
                    // shot frames 5 and 6 have pictures, each from a different file.
                    let expected = (start..end)
                        .step_by(2)
                        .filter_map(|at| {
                            let trimmed = 2 + if reverse { 7 - at } else { at };
                            match trimmed * i64::from(fps) / (24 * i64::from(denominator)) {
                                5 => Some(AssetId(1)),
                                6 => Some(AssetId(2)),
                                _ => None,
                            }
                        })
                        .collect();
                    let assets = job
                        .delivery_visual_assets(&doc, TimeCode(start)..TimeCode(end))
                        .unwrap();
                    assert_eq!(
                        assets, expected,
                        "{fps}/{denominator} fps, reverse={reverse}, {start}..{end}"
                    );
                }
            }
        }
    }
}
