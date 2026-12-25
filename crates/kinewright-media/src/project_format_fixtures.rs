//! What the picture looks like after the project takes a new size.

use kinewright_core::{CompositeId, Document, FrameTexture, LinearRgbaImage, Operation, TimeCode};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    mo1_fixtures::{mo1_still_document, transform_effect},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    test_support::{GeneratedMedia, TempDirectory},
};

fn resized(document: &Document, resolution: (u32, u32), keep_shapes: bool) -> Document {
    let mut after = document.clone();
    Operation::SetProjectFormat {
        resolution,
        fps: document.fps,
        keep_shapes,
    }
    .apply(&mut after)
    .expect("the project takes the size");
    after
}

/// The width and height of the bright square in the middle of a frame.
fn square(frame: &FrameTexture) -> (u32, u32) {
    let bright = |x: u32, y: u32| {
        let index = usize::try_from((y * frame.width + x) * 4).unwrap();
        frame.rgba[index] > 127
    };
    let (x, y) = (frame.width / 2, frame.height / 2);
    let across = (0..frame.width).filter(|x| bright(*x, y)).count();
    let down = (0..frame.height).filter(|y| bright(x, *y)).count();
    (u32::try_from(across).unwrap(), u32::try_from(down).unwrap())
}

/// A square stays square when shapes are kept: footage is cropped to the new
/// frame and a fitted still is shown whole. Otherwise both are stretched.
#[test]
fn a_square_stays_square_only_when_shapes_are_kept() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut shown = |document: &Document| {
        let frame = renderer
            .render(
                document,
                TimeCode::ZERO,
                document.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .expect("the frame renders");
        assert_eq!((frame.width, frame.height), document.resolution);
        square(&frame)
    };
    let wide = (128, 72);
    let tall = (72, 128);
    let near = |(width, height): (u32, u32), expected: (u32, u32)| {
        assert!(
            width.abs_diff(expected.0) <= 1 && height.abs_diff(expected.1) <= 1,
            "{width}x{height}, not {expected:?}"
        );
    };
    for (size, fitted, before, kept, stretched) in [
        // Filling the frame: cropped at 128 / 72 of its size, or squeezed.
        (wide, false, (32, 32), (57, 57), (18, 57)),
        // A 4:3 still shown whole: 72 of 96 pixels of its width are left.
        ((96, 72), true, (32, 32), (24, 24), (18, 57)),
    ] {
        let media = GeneratedMedia::ffmpeg(
            "project-format-square",
            &[
                "-f",
                "lavfi",
                "-i",
                &format!(
                    "color=c=black:size={}x{}:rate=1:duration=1,\
                     drawbox=x={}:y=20:w=32:h=32:c=white:t=fill",
                    size.0,
                    size.1,
                    size.0 / 2 - 16,
                ),
                "-frames:v",
                "1",
                "-c:v",
                "png",
            ],
            "png",
        );
        let (x, y, fine) = kinewright_core::scale_to_frame_fit(size, wide);
        let fit = transform_effect(
            1,
            &[
                ("scale_x_percent", x),
                ("scale_y_percent", y),
                ("scale_fine_hundredths", fine),
            ],
        );
        let effects = if fitted { vec![fit] } else { Vec::new() };
        let (document, _) = mo1_still_document(&media, 10, wide, effects);
        near(shown(&document), before);
        near(shown(&resized(&document, tall, true)), kept);
        near(shown(&resized(&document, tall, false)), stretched);
        let back = resized(&resized(&document, tall, true), wide, true);
        near(shown(&back), before);
    }
}

fn working(renderer: &mut FrameRenderer, document: &Document, at: i64) -> LinearRgbaImage {
    renderer
        .render_working(
            document,
            TimeCode(at),
            document.resolution,
            RenderScale::FullResolution,
            DecodeStrategy::Seek,
        )
        .expect("the frame renders")
}

/// A renderer that has shown the project in its old size draws the new one as
/// if it had never seen the old: footage, titles, grades and shots alike.
#[test]
fn a_renderer_follows_a_new_size() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let directory = TempDirectory::new("project-format");
    let (flat, lut, _media) = crate::preview::tests::c5_document(&directory);
    let flat = Document::clone(&flat);
    let mut shot = flat.clone();
    let clips = (flat.tracks.iter())
        .flat_map(|track| track.clips.iter().map(|clip| clip.id))
        .collect();
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".to_owned(),
        clips,
    }
    .apply(&mut shot)
    .expect("the clips make a shot");
    let renderer = || {
        let mut renderer = FrameRenderer::legacy_fixture(gpu.clone());
        renderer.set_lut_library(lut.clone());
        renderer
    };
    let mut warm = renderer();
    let tall = (flat.resolution.1, flat.resolution.0);
    for frame in [3, 8] {
        let mut frames = Vec::new();
        for original in [&flat, &shot] {
            let before = working(&mut warm, original, frame);
            let after = resized(original, tall, true);
            let shown = working(&mut warm, &after, frame);
            assert_eq!((shown.width, shown.height), tall);
            let cold = working(&mut renderer(), &after, frame);
            assert!(shown == cold, "the new size at {frame}");
            let again = working(&mut warm, original, frame);
            assert!(before == again, "the old size at {frame}");
            frames.push(shown);
        }
        assert!(frames[0] == frames[1], "the shot follows at {frame}");
    }
}
