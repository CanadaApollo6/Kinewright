//! Independent projection and exposure controls on a stored, screened GLB.

use super::*;
use crate::mo2_fixtures::effect;
use kinewright_core::{MatchedCamera, ModelCamera, ModelLook};

fn display(temp: &TempDirectory, renderer: &mut FrameRenderer, bytes: Vec<u8>) -> Document {
    let mut doc = screen_with(temp, renderer, bytes);
    doc.fps = Rational::new(24, 1).unwrap();
    doc.tracks[1].clips[0].effects[0].keyframes.clear();
    doc
}

fn set_camera(doc: &mut Document, camera: ModelCamera) {
    Operation::SetModelCamera {
        clip: doc.tracks[1].clips[0].id,
        camera: Some(camera),
    }
    .apply(doc)
    .unwrap();
    doc.validate().unwrap();
}

fn file_camera(temp: &TempDirectory, renderer: &mut FrameRenderer, bytes: Vec<u8>) -> Document {
    let mut doc = display(temp, renderer, bytes);
    let key = doc.model_assets[0].cameras.as_ref().unwrap()[0].clone();
    set_camera(&mut doc, ModelCamera::File { key });
    doc
}

fn isolated(renderer: &mut FrameRenderer, doc: &Document, frame: i64) -> Vec<f32> {
    renderer
        .render_isolated(doc, doc.tracks[1].clips[0].id, TimeCode(frame))
        .unwrap()
        .unwrap()
        .image
        .pixels
}

fn check_pick(renderer: &mut FrameRenderer, doc: &Document, at: i64, pixel: (u32, u32), hit: bool) {
    let key = &doc.model_assets[0].parts.as_ref().unwrap()[0];
    let picked = renderer
        .pick_model_part(doc, TimeCode(at), doc.tracks[1].clips[0].id, pixel)
        .unwrap();
    assert_eq!(
        picked.as_ref().map(|pick| pick.part.as_str()),
        hit.then_some(key.as_str()),
        "frame {at} pixel {pixel:?}"
    );
}

#[test]
fn file_camera_and_inverse_object_motion_agree_on_the_exact_rectangle_and_picks() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-display");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    // The authored 4:3 camera sees 4 units vertically at z = 4. Centred
    // cover at width 240 gives 45 pixels per unit. The panel is 2x2.
    for inverse in [false, true] {
        let bytes = crate::model::fixture::camera_panel(inverse, 1., 8.);
        let doc = file_camera(&temp, &mut renderer, bytes);
        for (at, left) in [(15, 75_u32), (18, 27), (12, 123), (15, 75)] {
            let image = isolated(&mut renderer, &doc, at);
            for (i, pixel) in image.as_chunks::<4>().0.iter().enumerate() {
                let x = u32::try_from(i % 240).unwrap();
                let y = i / 240;
                let covered = (left..left + 90).contains(&x) && (27..117).contains(&y);
                let expected = if covered { 1. } else { 0. };
                assert!(
                    (pixel[3] - expected).abs() < 0.001 && (pixel[0] > 0.75) == covered,
                    "inverse {inverse} at {at} ({x},{y}): {pixel:?}"
                );
            }
            for (x, hit) in [
                (left - 1, false),
                (left, true),
                (left + 89, true),
                (left + 90, false),
            ] {
                check_pick(&mut renderer, &doc, at, (x, 72), hit);
            }
        }
    }
}

#[test]
fn file_camera_clip_planes_apply_to_the_screen_and_its_pick() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-planes");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    for (near, far, hit) in [(4.1, 8., false), (1., 3.9, false), (3.9, 4.1, true)] {
        let bytes = crate::model::fixture::camera_panel(false, near, far);
        let doc = file_camera(&temp, &mut renderer, bytes);
        assert_eq!(center(&isolated(&mut renderer, &doc, 15))[3] > 0.99, hit);
        check_pick(&mut renderer, &doc, 15, (120, 72), hit);
    }
}

#[test]
fn the_shutter_averages_linear_light_and_coverage_without_looking_across_a_cut() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-exposure");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut scene = file_camera(&temp, &mut renderer, crate::model_camera_fixture());
    let sharp = isolated(&mut renderer, &scene, 15);
    let red = center(&sharp);
    assert!(red[0] > 0.75 && red[3] > 0.99);
    let clip = &mut scene.tracks[1].clips[0];
    let id = clip.id;
    clip.effects
        .push(effect(45, "model_shutter", &[("shutter_degrees", 0)]));
    assert_eq!(isolated(&mut renderer, &scene, 15), sharp);
    scene.tracks[1].clips[0].effects.pop();
    scene.tracks[1].clips[0]
        .effects
        .push(effect(45, "model_shutter", &[("shutter_degrees", 360)]));
    for (start, end) in [(0, 24), (12, 24), (0, 13), (12, 13)] {
        let mut doc = scene.clone();
        Operation::TrimClip {
            clip: id,
            new_source: TimeCode(start)..TimeCode(end),
        }
        .apply(&mut doc)
        .unwrap();
        let image = isolated(&mut renderer, &doc, 15);
        // The camera travels 16 px/frame. Eight exposure midpoints at
        // source frame 12 shift the left edge by the odd pixels from −7 to 7.
        for x in 0..240 {
            let mut covered = 0_u8;
            for mut left in [68, 70, 72, 74, 76, 78, 80, 82] {
                if (start == 12 && left > 75) || (end == 13 && left < 75) {
                    left = 75;
                }
                covered += u8::from((left..left + 90).contains(&x));
            }
            let weight = f32::from(covered) / 8.;
            let pixel = image.as_chunks::<4>().0[72 * 240 + x];
            for (actual, reference) in pixel.into_iter().zip(red) {
                assert!(
                    (actual - weight * reference).abs() < 0.002,
                    "{start}..{end} at {x}: {pixel:?}, expected {weight} × {red:?}"
                );
            }
        }
    }
    check_pick(&mut renderer, &scene, 15, (74, 72), false);
    check_pick(&mut renderer, &scene, 15, (75, 72), true);
    scene.tracks[1].clips[0].effects.push(pick_mask());
    check_pick(&mut renderer, &scene, 15, (120, 72), true);
    check_pick(&mut renderer, &scene, 15, (147, 72), false);
}

// The convex polygons below come from projecting the four corners of
// [-1,1]² with f = 215.73 px, centre (132,66.24) and scale 0.45/sqrt(2).
// The shadow projects the top edge down along the key at (-35°, 45°).
// Check interiors and exteriors, leaving one pixel for edge sampling.
fn inside(quad: [[f64; 2]; 4], x: u32, y: u32) -> Option<bool> {
    let x = f64::from(x) + 0.5;
    let y = f64::from(y) + 0.5;
    let mut distance = f64::INFINITY;
    for i in 0..4 {
        let [left, top] = quad[i];
        let [right, bottom] = quad[(i + 1) % 4];
        let dx = right - left;
        let dy = bottom - top;
        distance = distance.min((dy * (x - left) - dx * (y - top)) / dx.hypot(dy));
    }
    (distance.abs() > 1.).then_some(distance > 0.)
}

#[test]
fn matched_display_and_hard_shadow_follow_the_contact_on_a_fixed_table() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-table");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = display(&temp, &mut renderer, crate::model_screen_fixture());
    set_camera(
        &mut doc,
        ModelCamera::Matched(MatchedCamera {
            lens_um: 35_955,
            tilt_mdeg: 23_049,
            yaw_mdeg: -3000,
            roll_mdeg: 8049,
            center_x_ppm: 550_000,
            center_y_ppm: 460_000,
        }),
    );
    doc.tracks[1].clips[0].effects.push(effect(
        45,
        "model_floor",
        &[
            ("opacity_basis_points", 7500),
            ("softness_basis_points", 0),
            ("tilt_tenths", 500),
        ],
    ));
    for (y_basis_points, panel, back_edge) in [
        (
            7500,
            [
                [82.258, 112.206],
                [158.396, 103.721],
                [151.081, 27.519],
                [62.845, 38.875],
            ],
            [[187.810, 71.845], [126.818, 79.030]],
        ),
        (
            5000,
            [
                [92.428, 75.297],
                [147.919, 68.662],
                [141.632, 11.623],
                [79.980, 19.795],
            ],
            [[172.259, 49.688], [125.271, 55.475]],
        ),
    ] {
        let shadow = [panel[0], panel[1], back_edge[0], back_edge[1]];
        doc.tracks[1].clips[0].effects[0].parameters = ModelLook {
            scale_basis_points: 4500,
            y_basis_points,
            lens_mm: 200,
            ..ModelLook::default()
        }
        .parameters();
        let image = isolated(&mut renderer, &doc, 3);
        let mut shadow_pixels = 0;
        for (i, pixel) in image.as_chunks::<4>().0.iter().enumerate() {
            let x = u32::try_from(i % 240).unwrap();
            let y = u32::try_from(i / 240).unwrap();
            let (Some(hit), Some(dark)) = (inside(panel, x, y), inside(shadow, x, y)) else {
                continue;
            };
            let alpha = if hit {
                1.
            } else if dark {
                shadow_pixels += 1;
                0.75
            } else {
                0.
            };
            assert!(
                (pixel[3] - alpha).abs() < 0.002 && (pixel[0] > 0.75) == hit,
                "anchor {y_basis_points} at ({x},{y}): {pixel:?}, expected alpha {alpha}"
            );
        }
        assert!(shadow_pixels > 100);
        check_pick(&mut renderer, &doc, 3, (120, 92), y_basis_points == 7500);
        check_pick(&mut renderer, &doc, 3, (120, 54), true);
    }
}

#[test]
fn shutter_holds_the_camera_step_and_can_show_a_surface_collapsed_at_center() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    for collapse in [false, true] {
        let temp = TempDirectory::new("shutter-edge");
        let mut renderer = FrameRenderer::legacy_fixture(gpu.clone());
        let mut doc = file_camera(
            &temp,
            &mut renderer,
            crate::model::fixture::shutter_edge(collapse),
        );
        let sharp = center(&isolated(&mut renderer, &doc, 15));
        assert_eq!(sharp[3] > 0.99, !collapse);
        doc.tracks[1].clips[0].effects.push(effect(
            45,
            "model_shutter",
            &[("shutter_degrees", 360)],
        ));
        let image = isolated(&mut renderer, &doc, 15);
        let pixel = center(&image);
        // The STEP snaps to centre at 12. A continuous collapse instead
        // covers centre in precisely four samples, none at nominal time.
        let alpha = if collapse { 0.5 } else { 1. };
        assert!(
            (pixel[3] - alpha).abs() < 0.002 && pixel[0] > 0.75 * alpha && pixel[1] < 0.11 * alpha,
            "{collapse}: {pixel:?}"
        );
        check_pick(&mut renderer, &doc, 15, (120, 72), !collapse);
    }
}

#[test]
fn the_screen_survives_compaction_before_the_hdr_layer_is_faded() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-stand");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let bytes = crate::model::fixture::shutter_stand();
    let scene = crate::model::decode(&bytes, &|| false).unwrap();
    let mut doc = file_camera(&temp, &mut renderer, bytes);
    let part = &doc.model_assets[0].parts.as_ref().unwrap()[0];
    assert_eq!(scene.screen_draw(part), Some(1));
    doc.color_context = ColorContext::hdr_rec2020();
    let sharp = center(&isolated(&mut renderer, &doc, 15));
    assert!(sharp[0] > 0.4 && sharp[1] < 0.3 && sharp[3] > 0.99);
    doc.tracks[1].clips[0].effects.extend([
        effect(45, "model_shutter", &[("shutter_degrees", 360)]),
        opacity(46, 50),
    ]);
    doc.validate().unwrap();
    // The stand survives before frame 12. Its zero scale afterwards moves
    // the display from packed record 1 to record 0. Its colour stays put.
    let blurred = center(&isolated(&mut renderer, &doc, 15));
    for (actual, reference) in blurred.into_iter().zip(sharp) {
        assert!(
            (actual - reference * 0.5).abs() < 0.002,
            "{blurred:?} vs {sharp:?}"
        );
    }
    check_pick(&mut renderer, &doc, 15, (120, 72), true);
}

#[test]
fn shutter_keeps_a_held_anchor_but_blurs_the_continuous_half_of_a_move() {
    use KeyframeInterpolation::{Hold, Linear};
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("shutter-hold");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = file_camera(
        &temp,
        &mut renderer,
        crate::model::fixture::shutter_edge(false),
    );
    let clip = &mut doc.tracks[1].clips[0];
    let key = |at, value, interpolation| Keyframe {
        at: TimeCode(at),
        value,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    };
    let curve = |keyframes| AutomationCurve {
        keyframes,
        motion: None,
    };
    clip.effects[0].keyframes.insert(
        "x_basis_points".into(),
        curve(vec![
            key(11, 2500, Hold),
            key(12, 5000, Linear),
            key(13, 7000, Linear),
        ]),
    );
    let mut shutter = effect(45, "model_shutter", &[("shutter_degrees", 0)]);
    shutter.keyframes.insert(
        "shutter_degrees".into(),
        curve(vec![key(11, 0, Linear), key(13, 360, Linear)]),
    );
    clip.effects.push(shutter);
    doc.validate().unwrap();
    let image = isolated(&mut renderer, &doc, 15);
    // 180 degrees at centre and 48 px/frame give exposed offsets
    // 1.5, 4.5, 7.5, 10.5 on the continuous side of the key.
    for (x, expected) in [
        (74, 0.),
        (75, 0.5),
        (78, 0.625),
        (81, 0.75),
        (84, 0.875),
        (86, 1.),
        (174, 0.125),
        (176, 0.),
    ] {
        let alpha = image.as_chunks::<4>().0[72 * 240 + x][3];
        assert!(
            (alpha - expected).abs() < 0.002,
            "{x}: {alpha} vs {expected}"
        );
    }
    // The right half can hold independently. A split immediately after
    // the centre must give the same result, even with the ramp restored.
    let x = "x_basis_points";
    let clip = &mut doc.tracks[1].clips[0];
    let id = clip.id;
    clip.effects[0].keyframes.get_mut(x).unwrap().keyframes[1].interpolation = Hold;
    let still = isolated(&mut renderer, &doc, 15);
    for (x, expected) in [(74, 0.), (75, 1.), (164, 1.), (165, 0.)] {
        let alpha = still.as_chunks::<4>().0[72 * 240 + x][3];
        assert!(
            (alpha - expected).abs() < 0.002,
            "{x}: {alpha} vs {expected}"
        );
    }
    doc.tracks[1].clips[0].effects[0]
        .keyframes
        .get_mut(x)
        .unwrap()
        .keyframes[1]
        .interpolation = Linear;
    Operation::SplitClip {
        clip: id,
        at: TimeCode(16),
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    assert_eq!(isolated(&mut renderer, &doc, 15), still);
}

#[test]
fn two_open_shutters_request_the_reversed_screen_video_once_per_frame() {
    use kinewright_core::ClipContent;
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    crate::initialize_ffmpeg().unwrap();
    let temp = TempDirectory::new("shutter-video");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = nested_displays(&temp, &mut renderer);
    let (_media, asset) = crate::mo4_fixtures::counting((320, 80), 60, 10);
    let inner = &mut doc.composites[0];
    inner.fps = asset.fps;
    inner.duration = asset.duration;
    inner.tracks[0].clips.truncate(1);
    let video = &mut inner.tracks[0].clips[0];
    video.asset = asset.id;
    video.content = ClipContent::Media;
    video.source_range.end = asset.duration;
    doc.media_pool.push(asset);
    // The same address is revisited after the cut. Count requests, including
    // a cache hit, to distinguish staging once from decoding per sample.
    let sharp = reversed_counting_screen(&mut doc);
    for (id, clip) in [
        (55, &mut doc.tracks[1].clips[0]),
        (56, &mut doc.composites[1].tracks[0].clips[0]),
    ] {
        clip.effects
            .push(effect(id, "model_shutter", &[("shutter_degrees", 360)]));
    }
    let blurred = reversed_counting_screen(&mut doc);
    let mut pictures = vec![];
    for at in [0, 15, 16, 32, 5, 16] {
        let before = renderer.video_requests;
        let reference = working(&mut renderer, &sharp, at);
        assert_eq!(renderer.video_requests - before, 1);
        let actual = working(&mut renderer, &blurred, at);
        assert_eq!(renderer.video_requests - before, 2, "nested frame {at}");
        let max = reference
            .pixels
            .iter()
            .zip(&actual.pixels)
            .map(|(a, b)| (a - b).abs())
            .fold(0_f32, f32::max);
        assert!(max < 0.005, "frame {at}, maximum channel error {max}");
        pictures.push(reference.pixels);
    }
    assert_ne!(pictures[1], pictures[2], "the clock moves across the cut");
    assert_eq!(pictures[2], pictures[5]);
}

#[test]
fn a_reversed_dolly_keeps_the_cutout_and_uses_the_shots_exposure_clock() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("reversed-dolly");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = file_camera(&temp, &mut renderer, crate::model::fixture::camera_cutout());
    doc.tracks[0].clips[0].effects.push(opacity(71, 0));
    doc.tracks[1].clips[0]
        .effects
        .push(effect(72, "model_shutter", &[("shutter_degrees", 360)]));
    // At centre x=97.5 is the cutout boundary. The shutter moves the
    // edge, but the pick still tests the middle pose.
    check_pick(&mut renderer, &doc, 15, (96, 72), false);
    check_pick(&mut renderer, &doc, 15, (99, 72), true);
    let mut reverse = reversed_counting_screen(&mut doc);
    let shot = crate::mo3_fixtures::shot_clip(&mut reverse, 1).id;
    for at in [27, 28, 29, 28] {
        let source = 40 - at;
        let right = 165 + (12 - source) * 16;
        // The full program includes an opaque black background. Keep
        // the group's alpha to test both coverage and premultiplication.
        let picture = renderer
            .render_isolated(&reverse, shot, TimeCode(at))
            .unwrap()
            .unwrap()
            .image;
        let pixels = picture.pixels.as_chunks::<4>().0;
        let sample = |x: i64| pixels[72 * 240 + usize::try_from(x).unwrap()];
        assert!(sample(right - 50)[0] > 0.75);
        // The cutout and right edge both fall between the middle samples.
        for (x, weight) in [
            (right - 80, 0.),
            (right - 68, 0.5),
            (right - 50, 1.),
            (right - 4, 0.75),
            (right, 0.5),
            (right + 4, 0.25),
            (right + 8, 0.),
        ] {
            let pixel = sample(x);
            assert!(
                (pixel[3] - weight).abs() < 0.002,
                "frame {at} x={x} {pixel:?}"
            );
            assert!((pixel[0] - weight * sample(right - 50)[0]).abs() < 0.003);
        }
    }
}

#[test]
fn file_camera_exposes_the_moving_shadow_only_above_the_tilted_plane() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-floor");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = file_camera(&temp, &mut renderer, crate::model_camera_fixture());
    doc.fps = Rational::new(12, 1).unwrap();
    let panel = isolated(&mut renderer, &doc, 9);
    let floor = |tilt, alpha| {
        effect(
            45,
            "model_floor",
            &[
                ("opacity_basis_points", alpha),
                ("softness_basis_points", 0),
                ("tilt_tenths", tilt),
            ],
        )
    };
    // Relative to the bottom of the panel the eye is one unit up and
    // four forward. At +20 degrees it is under the tilted receiver.
    doc.tracks[1].clips[0].effects.push(floor(200, 6000));
    assert_eq!(isolated(&mut renderer, &doc, 9), panel);
    doc.tracks[1].clips[0].effects[1] = floor(-100, 6000);
    // At 12 fps the dolly moves 32 px per frame across the panel.
    // Each shutter midpoint is a whole frame on a 192 fps reference
    // timeline. The light turns 64 degrees per frame at 12 fps.
    let mut sharp = doc.clone();
    sharp.fps = Rational::new(192, 1).unwrap();
    sharp.duration = TimeCode(110);
    sharp.tracks[1].clips[0].source_range.end = TimeCode(107);
    sharp.validate().unwrap();
    let mut reference = vec![0_f32; panel.len()];
    for step in [-7, -5, -3, -1, 1, 3, 5, 7] {
        let effects = &mut sharp.tracks[1].clips[0].effects;
        effects[0].parameters = ModelLook {
            light_azimuth_tenths: -650 + step * 40,
            ..ModelLook::default()
        }
        .parameters();
        effects[1] = floor(-100, 6000 + step * 200);
        for (sum, value) in reference
            .iter_mut()
            .zip(isolated(&mut renderer, &sharp, 99 + step))
        {
            *sum += value / 8.;
        }
    }
    let ramp = |lo, hi| AutomationCurve {
        keyframes: [(5, lo), (7, hi)]
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .to_vec(),
        motion: None,
    };
    let effects = &mut doc.tracks[1].clips[0].effects;
    effects[0]
        .keyframes
        .insert("light_azimuth_tenths".into(), ramp(-1290, -10));
    effects[1]
        .keyframes
        .insert("opacity_basis_points".into(), ramp(2800, 9200));
    effects.push(effect(46, "model_shutter", &[("shutter_degrees", 360)]));
    doc.validate().unwrap();
    let exposed = isolated(&mut renderer, &doc, 9);
    let mut dark = 0;
    for (i, (&actual, &expected)) in exposed.iter().zip(&reference).enumerate() {
        assert!(
            (actual - expected).abs() < 0.003,
            "index {i}: {actual} vs {expected}"
        );
        if i % 4 == 3 && i / (240 * 4) >= 117 && expected > 0.01 {
            dark += 1;
        }
    }
    assert!(dark > 100, "shadow only covers {dark} pixels");
}

#[test]
fn wider_and_automatic_file_aspects_both_preserve_the_vertical_angle() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-aspect");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    // The 2x2 display fills half the vertical field. For 2:1 coverage
    // trims the sides. For an omitted aspect the frame sets the width.
    for aspect in [Some(2.), None] {
        let doc = file_camera(
            &temp,
            &mut renderer,
            crate::model::fixture::camera_aspect(aspect),
        );
        let sharp = isolated(&mut renderer, &doc, 15);
        let pixels = sharp.as_chunks::<4>().0;
        for (i, p) in pixels.iter().enumerate() {
            let hit = (84..156).contains(&(i % 240)) && (36..108).contains(&(i / 240));
            assert_eq!(p[3] > 0.5, hit, "pixel {i} for {aspect:?}");
        }
        check_pick(&mut renderer, &doc, 15, (83, 72), false);
        check_pick(&mut renderer, &doc, 15, (84, 72), true);
    }
}

#[test]
fn no_contact_above_the_horizon_hides_both_the_product_and_shadow() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let temp = TempDirectory::new("camera-horizon");
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut doc = display(&temp, &mut renderer, crate::model_screen_fixture());
    set_camera(
        &mut doc,
        ModelCamera::Matched(MatchedCamera {
            lens_um: 36_000,
            tilt_mdeg: 0,
            yaw_mdeg: 0,
            roll_mdeg: 0,
            center_x_ppm: 500_000,
            center_y_ppm: 500_000,
        }),
    );
    doc.tracks[1].clips[0].effects.push(effect(
        45,
        "model_floor",
        &[("opacity_basis_points", 7500)],
    ));
    for y_basis_points in [7500, 2500, 5000] {
        doc.tracks[1].clips[0].effects[0].parameters = ModelLook {
            scale_basis_points: 4500,
            y_basis_points,
            ..ModelLook::default()
        }
        .parameters();
        let image = isolated(&mut renderer, &doc, 3);
        let visible = y_basis_points == 7500;
        assert_eq!(image.as_chunks::<4>().0.iter().any(|p| p[3] > 0.), visible);
        check_pick(&mut renderer, &doc, 3, (120, 104), visible);
    }
}
