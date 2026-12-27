//! Matching a model's camera to lines in the picture, up to the committed edit.

use super::cameras::{camera_project, model};
use super::*;
use kinewright_core::{
    ClipId, CompositeId, MODEL_SHUTTER_EFFECT, MatchedCamera, ModelCamera, Operation,
};

const AT: TimeCode = TimeCode(3);

/// Corners of one rectangle seen by a known camera, worked out apart from the
/// solver: 36 mm, 23 degrees of tilt, 37 of yaw and 8 of roll either way.
const WIDE: [[f64; 2]; 4] = [
    [1_077.068_254_091_516_3, 957.306_746_884_129_7],
    [1_508.542_926_367_989, 664.866_055_424_571_3],
    [1_122.826_179_656_882_5, 542.452_009_254_494_8],
    [716.959_696_322_732_4, 741.697_814_753_217_6],
];
const TALL: [[f64; 2]; 4] = [
    [537.775_873_002_101_5, 1_346.805_331_730_025_5],
    [1_030.015_252_854_129_8, 1_229.653_863_001_878],
    [709.674_484_402_455_6, 1_011.430_597_058_442_9],
    [247.507_458_312_870_82, 1_088.328_854_107_273_4],
];

fn known(roll_mdeg: i32, center_x_ppm: i32) -> MatchedCamera {
    MatchedCamera {
        lens_um: 36_000,
        tilt_mdeg: 23_000,
        yaw_mdeg: 37_000,
        roll_mdeg,
        center_x_ppm,
        center_y_ppm: 500_000,
    }
}

fn request(revision: u64, [a, b, c, d]: [[f64; 2]; 4]) -> Value {
    json!({
        "expected_revision": revision, "clip_id": 1, "at": AT,
        "pairs": [[[a, b], [d, c]], [[b, c], [a, d]]]
    })
}

async fn ask(project: &Project, arguments: Value) -> CallToolResult {
    invoke_capability(&project.client, "plan_camera_match", arguments).await
}

fn picture(result: &CallToolResult) -> image::RgbaImage {
    let data = result.content.iter().find_map(|block| block.as_image());
    let png = BASE64.decode(&data.expect("an image").data).unwrap();
    image::load_from_memory(&png).unwrap().to_rgba8()
}

/// A saved project of `size` with the model, "Panel" on its screen and a keyed
/// shutter, all inside "Desk" when `nested`. Returns the next revision too.
async fn desk(size: (u32, u32), nested: bool) -> (Project, u64) {
    let (project, whole) = camera_project(|_| {}).await;
    let client = &project.client;
    let start = revision(&project).await;
    let fps = query_document(&project.core).fps;
    let format = json!({"op":"set_project_format","resolution":size,"fps":fps});
    mo3_commit(client, start, json!([format])).await;
    panel_and_model(&project).await;
    let mut edits = vec![
        show(&whole.parts.as_ref().unwrap()[0], 1),
        json!({"op":"add_effect","clip":1,"effect":{
            "id":6,"name":MODEL_SHUTTER_EFFECT,"parameters":{"shutter_degrees":180}}}),
        json!({"op":"set_effect_keyframes","clip":1,"effect":6,"name":"shutter_degrees",
            "curve":{"keyframes":[
                {"at":0,"value":0,"interpolation":"linear"},
                {"at":29,"value":360,"interpolation":"linear"}]}}),
    ];
    if nested {
        edits.push(json!({"op":"make_composite","composite":2,"name":"Desk","clips":[1]}));
    }
    let now = revision(&project).await;
    mo3_commit(client, now, json!(edits)).await;
    (project, now + 1)
}

/// The frame a person sees now, from the ordinary frame tools.
async fn seen(project: &Project, nested: bool) -> image::RgbaImage {
    let (tool, args) = if nested {
        ("get_composite_shot", json!({"composite":2,"timecode":AT}))
    } else {
        ("get_frame_at", json!({"timecode":AT}))
    };
    let reply = invoke_capability(&project.client, tool, args).await;
    assert_eq!(reply.is_error, Some(false), "{reply:?}");
    picture(&reply)
}

/// How far `at` is from the nearest grid line, in the same pixels.
fn off_grid(grid: &[[[f64; 2]; 2]], at: [f64; 2]) -> f64 {
    grid.iter()
        .map(|[a, b]| {
            let along = [b[0] - a[0], b[1] - a[1]];
            let from = [at[0] - a[0], at[1] - a[1]];
            let length = along[0].hypot(along[1]).powi(2).max(f64::EPSILON);
            let t = ((from[0] * along[0] + from[1] * along[1]) / length).clamp(0.0, 1.0);
            (from[0] - t * along[0]).hypot(from[1] - t * along[1])
        })
        .fold(f64::INFINITY, f64::min)
}

/// Mean difference between `proof`, brought to the size of `frame`, and
/// `frame`, where no grid line is near.
fn difference(
    proof: &image::RgbaImage,
    frame: &image::RgbaImage,
    grid: &[[[f64; 2]; 2]],
    width: u32,
) -> f64 {
    let filter = image::imageops::FilterType::Triangle;
    let proof = image::imageops::resize(proof, frame.width(), frame.height(), filter);
    let scale = f64::from(width) / f64::from(frame.width());
    let (mut total, mut count) = (0.0, 0.0);
    for (x, y, pixel) in frame.enumerate_pixels() {
        let at = [x, y].map(|at| (f64::from(at) + 0.5) * scale);
        if off_grid(grid, at) < 6.0 * scale {
            continue;
        }
        for (a, b) in pixel.0.iter().zip(proof.get_pixel(x, y).0) {
            total += f64::from(a.abs_diff(b));
            count += 1.0;
        }
    }
    assert!(count > 1_000.0, "the grid leaves too little to compare");
    total / count
}

#[tokio::test(flavor = "multi_thread")]
async fn a_match_shows_the_frame_its_operations_make_when_prepared_and_applied() {
    for (size, corners, camera, nested) in [
        ((1_920, 1_080), WIDE, known(8_000, 500_000), false),
        ((1_920, 1_080), WIDE, known(8_000, 500_000), true),
        ((1_080, 1_920), TALL, known(-8_000, 500_000), false),
    ] {
        let (project, now) = desk(size, nested).await;
        let client = &project.client;
        let before = query_document(&project.core);
        let old = seen(&project, nested).await;

        let matched = ask(&project, request(now, corners)).await;
        assert_eq!(matched.is_error, Some(false), "{matched:?}");
        assert_eq!(query_document(&project.core), before);
        let body = matched.structured_content.clone().unwrap();
        assert_eq!(body["camera"], json!(camera), "{body}");
        assert!(body["line_error_px"].as_f64().unwrap() < 0.1, "{body}");
        assert_eq!(
            (&body["timeline_revision"], &body["applied"], &body["at"]),
            (&json!(now), &json!(false), &json!(AT))
        );
        assert_eq!(body["composite"], if nested { 2 } else { 0 });
        assert!(body.get("prepared_edit_plan").is_none(), "{body}");
        let set = Operation::SetModelCamera {
            clip: ClipId(1),
            camera: Some(ModelCamera::Matched(camera)),
        };
        let shot = body["composite"].as_u64().map(CompositeId).unwrap();
        assert_eq!(body["operations"], json!([set.clone().inside(shot)]));

        let proof = picture(&matched);
        assert_eq!(proof.width().max(proof.height()), 768);
        // The operations go back exactly as they came.
        mo3_commit(client, now, body["operations"].clone()).await;
        let after = query_document(&project.core);
        let mut expected = before.clone();
        kinewright_core::apply_batch(&mut expected, &[set.inside(shot)]).unwrap();
        assert_eq!(after, expected);
        assert_eq!(
            model(&after).content.model_camera(),
            Some(&ModelCamera::Matched(camera))
        );
        assert!(model(&after).content.model_screen().is_some());
        assert_eq!(
            model(&after).content.model_screen(),
            model(&before).content.model_screen()
        );
        assert_eq!(model(&after).effects, model(&before).effects);

        let shown = after.opened_at(shot).unwrap();
        let grid = kinewright_media::model_camera_grid(&shown, ClipId(1), AT, camera).unwrap();
        assert!(grid.len() > 4, "{grid:?}");
        assert_eq!(body["grid_lines"], grid.len());
        let scale = f64::from(proof.width()) / f64::from(size.0);
        for [a, b] in &grid {
            let middle = [0, 1].map(|axis| f64::midpoint(a[axis], b[axis]) * scale);
            let cyan = proof.enumerate_pixels().any(|(x, y, pixel)| {
                let near = (f64::from(x) + 0.5 - middle[0]).hypot(f64::from(y) + 0.5 - middle[1]);
                near < 1.0
                    && pixel[2] > 150
                    && pixel[1] > 120
                    && pixel[2].saturating_sub(pixel[0]) > 60
            });
            assert!(cyan, "no line at {middle:?}");
        }
        let new = seen(&project, nested).await;
        let same = difference(&proof, &new, &grid, size.0);
        let changed = difference(&proof, &old, &grid, size.0);
        println!("proof differs by {same:.3} from the edit and {changed:.3} from before");
        assert!(same < 2.0 && changed > 3.0 * same, "{same} {changed}");

        project.core.request(Command::Undo).unwrap();
        assert_eq!(query_document(&project.core), before);
        project.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_optical_centre_stays_on_the_picture_when_the_model_is_moved() {
    let (project, now) = desk((1_920, 1_080), false).await;
    let moved = json!({"op":"add_effect","clip":1,"effect":{
        "id":9,"name":"transform","parameters":{"x_percent":-25}}});
    mo3_commit(&project.client, now, json!([moved])).await;
    let camera = async |center: Option<[f64; 2]>| {
        let mut arguments = request(now + 1, WIDE);
        if let Some(center) = center {
            arguments["center"] = json!(center);
        }
        let matched = ask(&project, arguments).await;
        assert_eq!(matched.is_error, Some(false), "{matched:?}");
        matched.structured_content.unwrap()["camera"].clone()
    };
    // With no picture below, the centre is the middle of the frame.
    let expected = json!(known(8_000, 750_000));
    assert_eq!(camera(None).await, expected);
    assert_eq!(camera(Some([960.0, 540.0])).await, expected);
    let shifted = camera(Some([1_000.0, 540.0])).await;
    assert_ne!(shifted, expected);
    assert_eq!(shifted["center_x_ppm"], 770_833);
    project.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_match_is_refused_when_stale_unusable_or_without_the_files() {
    let (project, now) = desk((1_920, 1_080), true).await;
    let before = query_document(&project.core);
    let refused = async |arguments: Value| {
        let reply = ask(&project, arguments).await;
        assert_eq!(reply.is_error, Some(true), "{reply:?}");
        assert_eq!(reply.content.len(), 1, "a refusal carries no picture");
        assert_eq!(query_document(&project.core), before);
        reply.content[0].as_text().unwrap().text.clone()
    };
    let stale = refused(request(now - 1, WIDE)).await;
    assert!(stale.contains("revision"), "{stale}");
    let mut solid = request(now, WIDE);
    solid["clip_id"] = json!(2);
    let solid = refused(solid).await;
    assert!(solid.contains("No model is visible"), "{solid}");
    let [a, b, ..] = WIDE;
    let line = refused(request(now, [a, b, b, a])).await;
    assert!(line.contains("Cannot match this camera"), "{line}");
    project.origin.revoke_legacy_media();
    let revoked = refused(request(now, WIDE)).await;
    assert!(revoked.contains("active media access"), "{revoked}");
    project.finish().await;
}
