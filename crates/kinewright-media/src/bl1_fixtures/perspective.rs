//! Program-pixel controls for camera matching. The four corners are projections
//! of a 2 × 1.8 rectangle through a 36 mm pinhole, with 23° tilt and 37° yaw.
use super::*;
use crate::{match_model_camera, mo2_fixtures::effect, model_camera_grid};
use kinewright_core::{
    AssetId, ClipContent, ClipId, ColorDescription, MatchedCamera, MediaAsset, MediaKind,
    MediaSourceFingerprint,
};

const CORNERS: [[f64; 2]; 4] = [
    [1_077.068_254, 957.306_747],
    [1_508.542_926, 664.866_055],
    [1_122.826_180, 542.452_009],
    [716.959_696, 741.697_815],
];

fn guides([a, b, c, d]: [[f64; 2]; 4]) -> [[[[f64; 2]; 2]; 2]; 2] {
    [[[a, b], [d, c]], [[b, c], [a, d]]]
}

fn stage() -> Document {
    let mut doc = animated_project();
    doc.resolution = (1920, 1080);
    doc
}

fn plate(doc: &mut Document) {
    doc.media_pool.push(MediaAsset {
        id: AssetId(1),
        remote_locator: None,
        path: "plate.png".into(),
        name: "Table".into(),
        duration: TimeCode(300),
        fps: doc.fps,
        kind: MediaKind::Image,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: vec![],
        assumed_from: None,
    });
    let clip = &mut doc.tracks[0].clips[0];
    clip.asset = AssetId(1);
    clip.content = ClipContent::Media;
}

fn expected(center_x_ppm: i32) -> MatchedCamera {
    MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: 23_000,
        yaw_mdeg: 37_000,
        roll_mdeg: 8_000,
        center_x_ppm,
        center_y_ppm: 500_000,
    }
}

const AT: TimeCode = TimeCode(3);
const MODEL: ClipId = ClipId(2);

#[test]
fn a_shifted_model_needs_the_program_center_in_its_own_coordinates() {
    let mut doc = stage();
    doc.tracks[1].clips[0]
        .effects
        .push(effect(43, "transform", &[("x_percent", -25)]));
    doc.validate().unwrap();
    let solved = match_model_camera(&doc, MODEL, AT, None, guides(CORNERS)).unwrap();
    assert_eq!(solved.camera, expected(750_000));
    assert!(solved.line_error_px < 0.01);
    assert!(match_model_camera(&doc, MODEL, TimeCode(1), None, guides(CORNERS)).is_err());
    assert!(match_model_camera(&doc, ClipId(1), AT, None, guides(CORNERS)).is_err());
}

#[test]
fn the_grid_and_optical_center_follow_a_shared_parent() {
    let mut doc = stage();
    plate(&mut doc);
    Operation::SetClipParent {
        clip: MODEL,
        parent: Some(ClipId(1)),
        keep_at: None,
        offset: None,
    }
    .apply(&mut doc)
    .unwrap();
    let original = model_camera_grid(&doc, MODEL, AT, expected(500_000)).unwrap();
    doc.tracks[0].clips[0].effects.push(effect(
        44,
        "transform",
        &[("x_percent", 10), ("scale_percent", 60)],
    ));
    doc.validate().unwrap();
    let placed = |[x, y]: [f64; 2]| [1152. + 0.6 * (x - 960.), 540. + 0.6 * (y - 540.)];
    let solved = match_model_camera(&doc, MODEL, AT, None, guides(CORNERS.map(placed))).unwrap();
    assert_eq!(solved.camera, expected(500_000));
    let shifted = model_camera_grid(&doc, MODEL, AT, solved.camera).unwrap();
    assert!(!original.is_empty());
    assert_eq!(original.len(), shifted.len());
    for (point, reference) in shifted
        .iter()
        .flatten()
        .zip(original.into_iter().flatten().map(placed))
    {
        assert!((point[0] - reference[0]).hypot(point[1] - reference[1]) < 0.001);
    }
}

#[test]
fn portrait_cover_can_put_the_plate_center_outside_the_picture() {
    let mut doc = stage();
    plate(&mut doc);
    doc.resolution = (1080, 1920);
    // Stretch alone would turn circles into ellipses.
    assert!(match_model_camera(&doc, MODEL, AT, None, guides(CORNERS)).is_err());
    doc.tracks[0].clips[0].effects.push(effect(
        45,
        "reframe",
        &[
            ("target_aspect_basis_points", 5625),
            ("focus_x_percent", 30),
        ],
    ));
    doc.validate().unwrap();
    // The visible width of the plate is 607.5 px. Its midpoint is 384
    // source pixels to the right of the cover window's midpoint.
    let shift = 384. * 1080. / 607.5;
    let lines = guides(
        [
            [537.775_873, 1_346.805_332],
            [1_030.015_253, 1_229.653_863],
            [709.674_484, 1_011.430_597],
            [247.507_458, 1_088.328_854],
        ]
        .map(|[x, y]| [x + shift, y]),
    );
    let camera = match_model_camera(&doc, MODEL, AT, None, lines)
        .unwrap()
        .camera;
    assert_eq!(
        camera,
        MatchedCamera {
            roll_mdeg: -8000,
            ..expected(1_132_099)
        }
    );
    let mut duplicate = doc.tracks[0].clone();
    duplicate.id = TrackId(3);
    duplicate.clips[0].id = ClipId(3);
    duplicate.clips[0].effects[0].id = kinewright_core::EffectId(46);
    doc.tracks.insert(0, duplicate);
    doc.validate().unwrap();
    assert!(match_model_camera(&doc, MODEL, AT, None, lines).is_err());
    let manual = match_model_camera(&doc, MODEL, AT, Some([540. + shift, 960.]), lines).unwrap();
    assert_eq!(manual.camera, camera);
    // A differently shaped insert does not disqualify the reference
    // when its optical centre is supplied by the editor.
    for i in [0, 1] {
        let mut mixed = doc.clone();
        mixed.tracks[i].clips[0]
            .effects
            .push(effect(47, "transform", &[("scale_x_percent", 90)]));
        mixed.validate().unwrap();
        assert!(match_model_camera(&mixed, MODEL, AT, None, lines).is_err());
        let manual =
            match_model_camera(&mixed, MODEL, AT, Some([540. + shift, 960.]), lines).unwrap();
        assert_eq!(manual.camera, camera);
    }
}

#[test]
fn crop_clips_the_grid_instead_of_moving_the_center_or_refitting_the_lens() {
    let mut doc = stage();
    let camera = expected(500_000);
    let whole = model_camera_grid(&doc, MODEL, AT, camera).unwrap();
    doc.tracks[1].clips[0].effects.push(effect(
        47,
        "crop",
        &[
            ("left_percent", 35),
            ("right_percent", 20),
            ("top_percent", 15),
            ("bottom_percent", 10),
        ],
    ));
    doc.validate().unwrap();
    let fit = match_model_camera(&doc, MODEL, AT, None, guides(CORNERS)).unwrap();
    assert_eq!(fit.camera, camera);
    let clipped = model_camera_grid(&doc, MODEL, AT, fit.camera).unwrap();
    assert!(!clipped.is_empty());
    assert_ne!(clipped, whole);
    let mut left = false;
    let mut right = false;
    for [x, y] in clipped.into_iter().flatten() {
        assert!((671.999..=1536.001).contains(&x));
        assert!((161.999..=972.001).contains(&y));
        left |= (x - 672.).abs() < 0.001;
        right |= (x - 1536.).abs() < 0.001;
    }
    assert!(left && right);
}

#[test]
fn explicit_center_cannot_turn_stretched_guides_into_a_pinhole() {
    let mut doc = stage();
    doc.tracks[1].clips[0]
        .effects
        .push(effect(48, "transform", &[("scale_x_percent", 90)]));
    doc.validate().unwrap();
    for center in [None, Some([960., 540.])] {
        assert!(
            matches!(match_model_camera(&doc, MODEL, AT, center, guides(CORNERS)),
            Err(kinewright_core::MediaError::Backend(reason)) if reason.contains("stretched"))
        );
    }
}

#[test]
fn a_manual_center_still_checks_the_shape_of_the_reference_picture() {
    let mut doc = stage();
    plate(&mut doc);
    doc.tracks[0].clips[0]
        .effects
        .push(effect(48, "transform", &[("scale_x_percent", 90)]));
    doc.validate().unwrap();
    let lines = guides(CORNERS.map(|[x, y]| [960. + 0.9 * (x - 960.), y]));
    for center in [None, Some([960., 540.])] {
        let result = match_model_camera(&doc, MODEL, AT, center, lines);
        assert!(
            matches!(&result,Err(kinewright_core::MediaError::Backend(reason)) if reason.contains("stretched")),
            "{center:?}: {result:?}"
        );
    }
}

#[test]
fn a_manual_center_preserves_a_common_layer_transform() {
    let mut doc = stage();
    plate(&mut doc);
    for (track, id) in [(0, 48), (1, 49)] {
        doc.tracks[track].clips[0].effects.push(effect(
            id,
            "transform",
            &[("scale_x_percent", 90), ("x_percent", 10)],
        ));
    }
    doc.validate().unwrap();
    let lines = guides(CORNERS.map(|[x, y]| [1152. + 0.9 * (x - 960.), y]));
    for center in [None, Some([1152., 540.])] {
        let fit = match_model_camera(&doc, MODEL, AT, center, lines).unwrap();
        assert_eq!(fit.camera, expected(500_000));
    }
}

fn moving_product() -> Document {
    use kinewright_core::{CompositeId, ModelScreen};
    let mut doc = stage();
    plate(&mut doc);
    doc.resolution = (3840, 2160);
    doc.tracks[0].clips[0]
        .effects
        .push(effect(49, "transform", &[("x_percent", 10)]));
    let part = "Display#0123456789abcdef0123456789abcdef".to_owned();
    doc.model_assets[0].parts = Some(vec![part.clone()]);
    let mut shutter = effect(50, "model_shutter", &[("shutter_degrees", 0)]);
    shutter.keyframes.insert(
        "shutter_degrees".into(),
        AutomationCurve {
            keyframes: [(0, 0), (20, 360)]
                .map(|(at, value)| Keyframe {
                    at: TimeCode(at),
                    value,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .to_vec(),
            motion: None,
        },
    );
    let shot = CompositeId(1);
    for op in [
        Operation::SetClipParent {
            clip: MODEL,
            parent: Some(ClipId(1)),
            keep_at: None,
            offset: None,
        },
        Operation::AddEffect {
            clip: MODEL,
            effect: shutter,
        },
        Operation::AddComposite {
            composite: shot,
            name: "Display".into(),
        },
        Operation::SetModelScreen {
            clip: MODEL,
            screen: Some(ModelScreen { part, shot }),
        },
    ] {
        op.apply(&mut doc).unwrap();
    }
    doc.validate().unwrap();
    doc
}

#[test]
fn rematching_a_shifted_plate_keeps_its_floor_mark_and_the_models_shutter() {
    use kinewright_core::{ModelCamera, ModelShutterLook, ParamValue};
    let mut doc = moving_product();
    let screen = doc
        .clip(MODEL)
        .unwrap()
        .content
        .model_screen()
        .cloned()
        .unwrap();
    let shutter = doc.clip(MODEL).unwrap().effects[1].clone();
    let pose = doc.clip(MODEL).unwrap().effects[0].id;
    // Independent 4 × 4 rectangle at depth 6, 0.35 below the optical
    // centre, then translated ten percent of the frame width in the edit.
    let lines = guides(
        [
            [454.596_722, 2_124.491_723],
            [3_542.149_848, 1_793.420_290],
            [2_767.068_669, 795.156_701],
            [1_128.700_756, 997.089_793],
        ]
        .map(|[x, y]| [x + 384., y]),
    );
    let at = TimeCode(13);
    let expected = MatchedCamera {
        lens_um: 35_955,
        tilt_mdeg: 23_049,
        yaw_mdeg: -3000,
        roll_mdeg: 8049,
        ..expected(500_000)
    };
    let mut grid = None;
    for (anchor, depth) in [(8200, 1.706_104_279), (6500, 2.071_496_503)] {
        let solved = match_model_camera(&doc, MODEL, at, None, lines).unwrap();
        assert_eq!(solved.camera, expected);
        for op in [
            Operation::SetModelCamera {
                clip: MODEL,
                camera: Some(ModelCamera::Matched(solved.camera)),
            },
            Operation::SetModelScreen {
                clip: MODEL,
                screen: None,
            },
            Operation::SetModelScreen {
                clip: MODEL,
                screen: Some(screen.clone()),
            },
            Operation::SetEffectParam {
                clip: MODEL,
                effect: pose,
                name: "y_basis_points".into(),
                value: ParamValue::Integer(anchor),
            },
        ] {
            op.apply(&mut doc).unwrap();
        }
        doc = serde_json::from_slice(&serde_json::to_vec(&doc).unwrap()).unwrap();
        doc.validate().unwrap();
        let clip = doc.clip(MODEL).unwrap();
        assert_eq!(clip.effects[1], shutter);
        assert_eq!(
            ModelShutterLook::of(&[clip.effects[1].evaluated_at(TimeCode(10))])
                .unwrap()
                .shutter_degrees,
            180
        );
        assert_eq!(clip.content.model_screen(), Some(&screen));
        let Some(ModelCamera::Matched(saved)) = clip.content.model_camera() else {
            panic!("lost match");
        };
        assert_eq!(*saved, expected);
        let view = saved.view(doc.resolution).unwrap();
        let look = kinewright_core::ModelLook::at(clip, TimeCode(10));
        let hit = view
            .floor_contact_basis_points(look.x_basis_points, look.y_basis_points)
            .unwrap();
        assert!((hit.depth - depth).abs() < 1e-8);
        // A point 0.35 across and 0.8 towards the camera from the
        // rectangle centre, expressed in camera heights from the foot.
        let [x, y] = view
            .project_floor_point([0.025_540_764, -1.713_336_890])
            .unwrap();
        assert!((x - 2_165.672_501).hypot(y - 1_462.467_114) < 0.01);
        let lines = model_camera_grid(&doc, MODEL, at, *saved).unwrap();
        assert!(!lines.is_empty());
        if let Some(previous) = grid.replace(lines.clone()) {
            assert_eq!(lines, previous);
        }
    }
}

#[test]
fn match_avoids_a_push_that_shows_the_plate_at_two_positions() {
    let mut doc = stage();
    plate(&mut doc);
    let model = &mut doc.tracks[1].clips[0];
    *model = crate::mo2_fixtures::with_transition(model.clone(), "push_left", 9);
    doc.validate().unwrap();
    for center in [None, Some([960., 540.])] {
        let error =
            match_model_camera(&doc, MODEL, TimeCode(7), center, guides(CORNERS)).unwrap_err();
        assert!(error.to_string().contains("Push"), "{error}");
    }
    let fit = match_model_camera(&doc, MODEL, TimeCode(11), None, guides(CORNERS)).unwrap();
    assert_eq!(fit.camera, expected(500_000));
}

#[test]
fn a_crop_outside_the_picture_cannot_set_the_optical_center() {
    let mut doc = stage();
    plate(&mut doc);
    doc.tracks[0].clips[0].effects.extend([
        effect(47, "transform", &[("x_percent", 75)]),
        effect(48, "crop", &[("left_percent", 40)]),
    ]);
    doc.validate().unwrap();
    let fit = match_model_camera(&doc, MODEL, AT, None, guides(CORNERS)).unwrap();
    assert_eq!(fit.camera, expected(500_000));
}

#[test]
fn a_rotated_strip_requires_an_optical_center_only_when_it_overlaps_the_frame() {
    for shift in [-51, -60] {
        let mut doc = stage();
        plate(&mut doc);
        let mut strip = doc.tracks[0].clone();
        strip.id = TrackId(3);
        strip.clips[0].id = ClipId(3);
        strip.clips[0].effects.extend([
            effect(
                47,
                "transform",
                &[
                    ("x_percent", shift),
                    ("y_percent", shift),
                    ("rotation_centidegrees", -4_500),
                ],
            ),
            effect(48, "crop", &[("top_percent", 45), ("bottom_percent", 45)]),
        ]);
        doc.tracks.insert(1, strip);
        doc.validate().unwrap();
        // The nearest corner is 30/sqrt(2) or 300/sqrt(2) pixels
        // from the strip centreline. Its half-width is 54 pixels.
        let fit = match_model_camera(&doc, MODEL, AT, None, guides(CORNERS));
        if shift == -51 {
            let error = fit.unwrap_err();
            assert!(error.to_string().contains("overlapping"), "{error}");
        } else {
            assert_eq!(fit.unwrap().camera, expected(500_000));
        }
    }
}
