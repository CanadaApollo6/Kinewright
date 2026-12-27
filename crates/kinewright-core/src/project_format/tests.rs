use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::{
    AssetId, Clip, ClipContent, ClipId, ColorDescription, Command, CompositeId, CompositeShot,
    Effect, EffectId, Marker, MarkerId, MediaAsset, MediaKind, MediaSourceFingerprint,
    MotionSample, MotionTrack, Operation, ParamValue, SolidColor, SyncGroup, SyncGroupId,
    SyncGroupMember, TemplateFields, TimeCode, Title, Track, TrackId, TrackKind, TrackMotion,
    undo::{History, RetentionPolicy, RoleBounds},
};

pub(super) const PORTRAIT: (u32, u32) = (1080, 1920);

pub(super) fn fps(rate: u32) -> Rational {
    Rational::new(rate, 1).unwrap()
}

pub(super) fn asset(id: u64, resolution: Option<(u32, u32)>) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: format!("/media/{id}.mov").into(),
        name: format!("{id}.mov"),
        duration: TimeCode(1_000),
        fps: fps(30),
        kind: MediaKind::Video,
        resolution,
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

pub(super) fn clip(id: u64, content: ClipContent, asset: u64) -> Clip {
    let at = TimeCode(i64::try_from(id).unwrap() * 100);
    let mut clip = Clip::showing(ClipId(id), content, TimeCode::ZERO..TimeCode(50), at);
    clip.asset = AssetId(asset);
    clip
}

pub(super) fn effect(name: &str, parameters: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(4),
        name: name.to_owned(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

pub(super) fn track(id: u64, clips: Vec<Clip>) -> Track {
    Track {
        id: TrackId(id),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips,
    }
}

pub(super) fn shot(id: u64, resolution: (u32, u32), clips: Vec<Clip>) -> CompositeShot {
    CompositeShot {
        id: CompositeId(id),
        name: format!("Shot {id}"),
        tracks: vec![track(10 + id, clips)],
        markers: Vec::new(),
        audio_mix: crate::AudioMix::default(),
        fps: fps(30),
        resolution,
        duration: TimeCode::ZERO,
        template_fields: TemplateFields::All,
    }
}

/// Clips 1 to 7 on one track: wide footage, tall footage, footage of unknown
/// size, wide footage with a crop, a title off centre, and two shots.
fn project() -> Document {
    let mut cropped = clip(4, ClipContent::Media, 1);
    cropped.effects = vec![effect("reframe", &[("target_aspect_basis_points", 5_625)])];
    let mut title = clip(5, ClipContent::Title(Title::default()), 0);
    title.effects = vec![effect(
        "transform",
        &[("x_percent", 25), ("y_basis_points", -150)],
    )];
    let mut graded = clip(1, ClipContent::Media, 1);
    graded.effects = vec![effect("opacity", &[("percent", 50)])];
    let inside = clip(20, ClipContent::Media, 1);
    let mut document = Document {
        tracks: vec![track(
            1,
            vec![
                graded,
                clip(2, ClipContent::Media, 2),
                clip(3, ClipContent::Media, 3),
                cropped,
                title,
                clip(6, ClipContent::Composite(CompositeId(1)), 0),
                clip(7, ClipContent::Composite(CompositeId(2)), 0),
            ],
        )],
        media_pool: vec![
            asset(1, Some((3840, 2160))),
            asset(2, Some((1080, 1920))),
            asset(3, None),
        ],
        composites: vec![
            shot(1, (1920, 1080), vec![inside]),
            shot(2, (640, 360), vec![clip(21, ClipContent::Media, 1)]),
        ],
        fps: fps(30),
        ..Document::default()
    };
    document.recompute_duration().unwrap();
    document.composites[0].duration = TimeCode(2_050);
    document.composites[1].duration = TimeCode(2_150);
    document.validate().unwrap();
    document
}

pub(super) fn format(resolution: (u32, u32), rate: u32, keep_shapes: bool) -> Operation {
    Operation::SetProjectFormat {
        resolution,
        fps: fps(rate),
        keep_shapes,
    }
}

pub(super) fn applied(document: &Document, operation: &Operation) -> Document {
    let mut after = document.clone();
    operation.apply(&mut after).unwrap();
    after.validate().unwrap();
    after
}

#[test]
fn a_new_size_says_what_it_does_and_does_only_that() {
    let document = project();
    let change = size_change(&document, PORTRAIT, true);
    assert_eq!(
        change,
        SizeChange {
            shots: vec![CompositeId(1)],
            other_shots: vec![CompositeId(2)],
            stretched: vec![
                (MAIN_TIMELINE, ClipId(1)),
                (MAIN_TIMELINE, ClipId(3)),
                (MAIN_TIMELINE, ClipId(7)),
                (CompositeId(1), ClipId(20)),
            ],
            placed: vec![PlacedLayer {
                timeline: MAIN_TIMELINE,
                clip: ClipId(5),
                position: [[480, -16], [270, -29]],
                size: [[1920, 1080], [1080, 1920]],
                moves: false,
            }],
            titles: vec![(MAIN_TIMELINE, ClipId(5))],
            checks: BTreeSet::new(),
        }
    );

    let after = applied(&document, &format(PORTRAIT, 30, false));
    assert_eq!(after.resolution, PORTRAIT);
    let mut expected = document.clone();
    expected.resolution = PORTRAIT;
    expected.composites[0].resolution = PORTRAIT;
    assert_eq!(after, expected, "no layer is rescaled");

    // Four times the pixels in the same shape stretches nothing.
    let larger = size_change(&document, (3840, 2160), true);
    assert_eq!(larger.stretched, [], "nor does it crop anything");
    assert_eq!(larger.titles, []);
    assert_eq!(larger.placed[0].position, [[480, -16], [960, -32]]);
    assert_eq!(
        size_change(&document, (1920, 1080), true),
        SizeChange::default()
    );
}

#[test]
fn cropping_adds_one_crop_to_each_stretched_clip() {
    let document = project();
    let after = applied(&document, &format(PORTRAIT, 30, true));
    let crops = |clip: u64| {
        let clip = after
            .every_clip()
            .find(|held| held.id == ClipId(clip))
            .unwrap();
        (clip.effects.iter())
            .filter(|effect| effect.name == "reframe")
            .map(|effect| effect.static_integer_parameter("target_aspect_basis_points"))
            .collect::<Vec<_>>()
    };
    for clip in [1, 3, 4, 7, 20] {
        assert_eq!(crops(clip), [Some(5_625)], "clip {clip}");
    }
    for clip in [2, 5, 6, 21] {
        assert_eq!(crops(clip), [], "clip {clip}");
    }
    let first = after.clip(ClipId(1)).unwrap();
    assert_eq!(first.effects[1].id, EffectId(5), "after the effect it had");

    // A crop cannot be stored for a frame this wide, so it says so.
    let wide = applied(&document, &format((8192, 1024), 30, true));
    assert_eq!(wide.tracks, document.tracks);
    let checks = size_change(&document, (8192, 1024), true).checks;
    assert!(checks.contains(&(MAIN_TIMELINE, ClipId(1), FormatCheck::Crop)));
}

/// A still keeps the fit it was imported with, and a crop to the frame's shape
/// follows the frame, however often it changes.
#[test]
fn keeping_shapes_fits_stills_again_and_moves_earlier_crops() {
    let still = (1200, 900);
    let fitted = |frame| {
        let (x, y, fine) = crate::scale_to_frame_fit(still, frame);
        effect(
            "transform",
            &[
                ("scale_x_percent", x),
                ("scale_y_percent", y),
                ("scale_fine_hundredths", fine),
                ("x_percent", 10),
            ],
        )
    };
    let own = effect("reframe", &[("target_aspect_basis_points", 10_000)]);
    let project = |frame: (u32, u32), crop: Option<i64>| {
        let mut picture = clip(1, ClipContent::Media, 1);
        picture.effects = vec![fitted(frame)];
        let mut footage = clip(2, ClipContent::Media, 2);
        footage.effects = (crop.iter())
            .map(|shape| Effect {
                id: EffectId(1),
                ..effect("reframe", &[("target_aspect_basis_points", *shape)])
            })
            .collect();
        let mut chosen = clip(3, ClipContent::Media, 2);
        chosen.effects = vec![own.clone()];
        let mut document = Document {
            tracks: vec![track(1, vec![picture, footage, chosen])],
            media_pool: vec![asset(1, Some(still)), asset(2, Some((1920, 1080)))],
            fps: fps(30),
            resolution: frame,
            ..Document::default()
        };
        document.recompute_duration().unwrap();
        document
    };
    let wide = project((1920, 1080), None);
    let tall = applied(&wide, &format(PORTRAIT, 30, true));
    assert_eq!(tall, project(PORTRAIT, Some(5_625)));
    let square = applied(&tall, &format((1080, 1080), 30, true));
    assert_eq!(square, project((1080, 1080), Some(10_000)));
    let back = applied(&square, &format((1920, 1080), 30, true));
    // The crop to a square was the frame's own shape there.
    let mut expected = project((1920, 1080), Some(17_778));
    expected.tracks[0].clips[2].effects =
        vec![effect("reframe", &[("target_aspect_basis_points", 17_778)])];
    assert_eq!(back, expected);
}

#[test]
fn one_undo_restores_the_old_format_and_redo_repeats_it() {
    let saved = |document: &Document| serde_json::to_string(document).unwrap();
    let document = project();
    for keep_shapes in [true, false] {
        let mut history = History::new(
            document.clone(),
            RetentionPolicy::Fold,
            RoleBounds::ORDINARY,
        )
        .unwrap();
        history
            .execute(Command::Do(format(PORTRAIT, 30, keep_shapes)))
            .unwrap();
        let changed = saved(history.document());
        assert_eq!(history.document().resolution, PORTRAIT);
        for _ in 0..2 {
            history.execute(Command::Undo).unwrap();
            assert_eq!(saved(history.document()), saved(&document));
            history.execute(Command::Redo).unwrap();
            assert_eq!(saved(history.document()), changed);
        }
    }
}

#[test]
fn a_size_set_inside_a_shot_is_the_projects() {
    let document = project();
    let outside = format(PORTRAIT, 30, true);
    for shot in [1, 2] {
        let inside = outside.clone().inside(CompositeId(shot));
        assert_eq!(applied(&document, &inside), applied(&document, &outside));
    }
}

#[test]
fn sizes_the_renderer_or_encoder_cannot_take_are_refused() {
    let document = project();
    for (width, height) in [
        (0, 1080),
        (1919, 1080),
        (1920, 1081),
        (14, 14),
        (8194, 1080),
    ] {
        let mut after = document.clone();
        assert_eq!(
            format((width, height), 30, false).apply(&mut after),
            Err(OpError::UnsupportedProjectSize { width, height })
        );
        assert_eq!(after, document);
    }
    for size in [(16, 16), (8192, 8192)] {
        applied(&document, &format(size, 30, false));
    }
    // An older project of another size keeps it until it is changed.
    let mut odd = document;
    odd.resolution = (853, 479);
    applied(&odd, &format((853, 479), 30, false));
}

/// `empty` with one thing in it that is stored in frames.
fn counting_frames(empty: &Document) -> Vec<(&'static str, Document)> {
    let mut cases = Vec::new();
    let mut with = |holds, change: &dyn Fn(&mut Document)| {
        let mut document = empty.clone();
        change(&mut document);
        cases.push((holds, document));
    };
    let solid = ClipContent::Solid(SolidColor { r: 1, g: 2, b: 3 });
    let marker = Marker {
        id: MarkerId(1),
        position: TimeCode(4),
        label: String::new(),
        color_token: 0,
    };
    with("clips on the timeline", &|document| {
        document
            .tracks
            .push(track(1, vec![clip(1, solid.clone(), 0)]));
        document.duration = TimeCode(150);
    });
    with("clips in composite shots", &|document| {
        document.composites[0].tracks[0].clips = vec![clip(1, solid.clone(), 0)];
        document.composites[0].duration = TimeCode(150);
    });
    with("markers", &|document| document.markers.push(marker.clone()));
    with("markers", &|document| {
        document.composites[1].markers.push(marker.clone());
    });
    with("motion tracks", &|document| {
        let sample = |frame| MotionSample {
            frame: TimeCode(frame),
            center: [5_000; 2],
            scale_basis_points: 10_000,
            rotation_centidegrees: 0,
            confidence: 9_000,
            held: false,
            pose_carried: false,
            recovered: false,
        };
        let path = MotionTrack {
            timeline: MAIN_TIMELINE,
            source_clip: None,
            source_signature: "0".repeat(64),
            center: [5_000; 2],
            box_size: [1_000; 2],
            step_frames: 1,
            corrections: Vec::new(),
            motion: TrackMotion::Position,
            samples: vec![sample(0), sample(1)],
            followers: Vec::new(),
        };
        document.motion_tracks.insert("face".to_owned(), path);
    });
    with("synced cameras", &|document| {
        document.media_pool = vec![asset(1, None), asset(2, None)];
        let member = |asset| SyncGroupMember {
            asset: AssetId(asset),
            offset: TimeCode::ZERO,
            angle_name: format!("Angle {asset}"),
        };
        document.catalog.sync_groups.push(SyncGroup {
            id: SyncGroupId(1),
            name: "Interview".to_owned(),
            members: vec![member(1), member(2)],
        });
    });
    cases
}

#[test]
fn the_frame_rate_changes_only_while_nothing_counts_frames() {
    let mut empty = Document {
        fps: fps(30),
        composites: vec![
            shot(1, (1920, 1080), Vec::new()),
            shot(2, (64, 36), Vec::new()),
        ],
        ..Document::default()
    };
    empty.composites[1].fps = fps(12);
    let film = Rational::new(24_000, 1_001).unwrap();
    let after = applied(
        &empty,
        &Operation::SetProjectFormat {
            resolution: empty.resolution,
            fps: film,
            keep_shapes: false,
        },
    );
    assert_eq!(after.fps, film);
    assert_eq!(after.composites[0].fps, film, "it had the project's rate");
    assert_eq!(after.composites[1].fps, fps(12));

    for (holds, document) in counting_frames(&empty) {
        document.validate().unwrap();
        let mut after = document.clone();
        assert_eq!(
            format(PORTRAIT, 24, false).apply(&mut after),
            Err(OpError::ProjectRateInUse(holds))
        );
        assert_eq!(after, document, "the size does not change on its own");
        applied(&document, &format(PORTRAIT, 30, false));
    }

    for (numerator, denominator) in [(241, 1), (1, 2)] {
        let refused = Operation::SetProjectFormat {
            resolution: empty.resolution,
            fps: Rational::new(numerator, denominator).unwrap(),
            keep_shapes: false,
        };
        assert_eq!(
            refused.apply(&mut empty.clone()),
            Err(OpError::UnsupportedProjectRate)
        );
    }
}

/// The dialog asks this instead of trying the edit on a copy of the project.
#[test]
fn the_check_says_what_the_operation_says() {
    let empty = Document {
        fps: fps(30),
        composites: vec![
            shot(1, (1920, 1080), Vec::new()),
            shot(2, (64, 36), Vec::new()),
        ],
        ..Document::default()
    };
    let mut documents = vec![project(), empty.clone()];
    documents.extend(counting_frames(&empty).into_iter().map(|(_, held)| held));
    let mut odd = project();
    odd.resolution = (853, 479);
    documents.push(odd);
    let sizes = [
        (1920, 1080),
        PORTRAIT,
        (853, 479),
        (64, 36),
        (1441, 1080),
        (16, 16),
        (14, 14),
        (8192, 8192),
        (8194, 1080),
    ];
    let rates = [(30, 1), (24_000, 1_001), (240, 1), (241, 1), (1, 1), (1, 2)];
    let mut refused = 0;
    for document in &documents {
        for resolution in sizes {
            for (numerator, denominator) in rates {
                let fps = Rational::new(numerator, denominator).unwrap();
                let said = check_format(document, resolution, fps);
                for keep_shapes in [false, true] {
                    let operation = Operation::SetProjectFormat {
                        resolution,
                        fps,
                        keep_shapes,
                    };
                    let mut after = document.clone();
                    assert_eq!(operation.apply(&mut after), said, "{operation:?}");
                }
                for open in &document.composites {
                    let inside = document.opened_at(open.id).unwrap();
                    assert_eq!(check_format(&inside, resolution, fps), said);
                }
                refused += usize::from(said.is_err());
            }
        }
    }
    assert!(refused > 100, "{refused}");
}
