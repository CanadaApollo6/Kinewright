//! What a project looks like at 1920x1080 and at 1080x1920, against the change
//! the Project settings dialog announces, as it previews and as it exports.

use std::fmt::Write as _;

use kinewright_core::{
    AssetId, AutomationCurve, BlendMode, Clip, ClipContent, ClipId, CompositeId, Document,
    ExportCancellation, ExportSettings, FormatCheck, FrameTexture, FreezeFrame, Keyframe,
    KeyframeInterpolation, MatteChannel, Operation, Rational, SizeChange, TimeCode, Track, TrackId,
    TrackKind, TrackMatte, scale_to_frame_fit, size_change,
};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{clip, effect, solid},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    test_support::{GeneratedMedia, TempDirectory},
};

const WIDE: (u32, u32) = (1920, 1080);
const TALL: (u32, u32) = (1080, 1920);
const RED: [u8; 3] = [230, 20, 20];

/// A black picture with boxes, each given as `x, y, width, height` and a colour.
fn drawing(size: (u32, u32), boxes: &[([u32; 4], &str)], film: bool) -> GeneratedMedia {
    let mut filter = format!(
        "color=c=black:size={}x{}:rate=10:duration=1",
        size.0, size.1
    );
    for ([x, y, width, height], colour) in boxes {
        write!(
            filter,
            ",drawbox=x={x}:y={y}:w={width}:h={height}:c={colour}:t=fill"
        )
        .expect("writing to a string");
    }
    let mut arguments = vec!["-f", "lavfi", "-i", &filter];
    let extension = if film {
        arguments.extend([
            "-vf",
            "scale=out_color_matrix=bt709:out_range=limited,setparams=color_primaries=bt709:\
             color_trc=bt709:colorspace=bt709:range=limited",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-crf",
            "4",
        ]);
        "mp4"
    } else {
        arguments.extend([
            "-vf",
            "setparams=color_primaries=bt709:color_trc=iec61966-2-1",
            "-frames:v",
            "1",
            "-c:v",
            "png",
        ]);
        "png"
    };
    GeneratedMedia::ffmpeg("project-format-layout", &arguments, extension)
}

/// A project of these layers, bottom to top, with one source each.
fn project(layers: Vec<(Clip, Option<&GeneratedMedia>)>) -> Document {
    let mut sources = Vec::new();
    let tracks = (1..)
        .zip(layers)
        .map(|(id, (mut clip, media))| {
            if let Some(media) = media {
                clip.asset = AssetId(clip.id.0);
                let asset = crate::decode::probe_path(media.path(), clip.asset);
                sources.push(asset.expect("the source probes"));
            }
            Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            }
        })
        .collect();
    let document = Document {
        resolution: WIDE,
        fps: Rational::new(10, 1).expect("a frame rate"),
        duration: TimeCode(9),
        tracks,
        media_pool: sources,
        ..Document::default()
    };
    document.validate().expect("a valid project");
    document
}

fn film(id: u64) -> Clip {
    clip(id, ClipContent::Media, BlendMode::Normal, Vec::new())
}

/// A 1200x900 still with the fit it is imported with.
fn still(id: u64, parameters: &[(&str, i64)]) -> Clip {
    let (x, y, fine) = scale_to_frame_fit((1200, 900), WIDE);
    let mut fit = vec![
        ("scale_x_percent", x),
        ("scale_y_percent", y),
        ("scale_fine_hundredths", fine),
    ];
    fit.extend(parameters);
    let content = ClipContent::Freeze(FreezeFrame {
        source_frame: TimeCode::ZERO,
    });
    clip(
        id,
        content,
        BlendMode::Normal,
        vec![effect(1, "transform", &fit)],
    )
}

fn made_tall(document: &Document) -> (Document, SizeChange) {
    let change = size_change(document, TALL, true);
    let mut after = document.clone();
    Operation::SetProjectFormat {
        resolution: TALL,
        fps: document.fps,
        keep_shapes: true,
    }
    .apply(&mut after)
    .expect("the project takes the size");
    (after, change)
}

/// The project's first frame as it previews, and as it exports.
fn shown(document: &Document) -> [FrameTexture; 2] {
    let mut renderer = FrameRenderer::legacy_fixture(fixture_gpu_or_skip().expect("a GPU"));
    let mut frame = |document: &Document| {
        renderer
            .render(
                document,
                TimeCode::ZERO,
                document.resolution,
                RenderScale::FullResolution,
                DecodeStrategy::Seek,
            )
            .expect("the frame renders")
    };
    let preview = frame(document);
    let directory = TempDirectory::new("project-format-export");
    let path = directory.path("out.mp4");
    let settings = ExportSettings {
        fps: document.fps,
        resolution: document.resolution,
        delivery_color: kinewright_core::ColorContext::sdr_rec709().delivery,
        video_codec: "libx264".to_owned(),
        audio_codec: "aac".to_owned(),
        video_bitrate: 20_000_000,
        audio_bitrate: 128_000,
        loudness_normalization: None,
        cancellation: ExportCancellation::default(),
    };
    let (progress, _) = crossbeam_channel::unbounded();
    let gpu = fixture_gpu_or_skip().expect("a GPU");
    crate::export::export_document(document, &path, &settings, &progress, gpu)
        .expect("the export runs");
    let asset = crate::decode::probe_path(&path, AssetId(1)).expect("the export probes");
    assert_eq!(asset.resolution, Some(document.resolution));
    let mut exported = document.clone();
    let mut clip = film(1);
    clip.asset = asset.id;
    exported.tracks.truncate(1);
    exported.tracks[0].clips = vec![clip];
    exported.media_pool = vec![asset];
    exported.composites.clear();
    [preview, frame(&exported)]
}

/// The left, top, right and bottom edge of the pixels that pass, from the middle
/// of the frame.
fn extent(frame: &FrameTexture, passes: impl Fn([u8; 3]) -> bool) -> [i64; 4] {
    let mut found: Option<[u32; 4]> = None;
    for y in 0..frame.height {
        for x in 0..frame.width {
            let at = usize::try_from((y * frame.width + x) * 4).expect("an index");
            if passes([frame.rgba[at], frame.rgba[at + 1], frame.rgba[at + 2]]) {
                let [left, top, right, bottom] = found.unwrap_or([x, y, x, y]);
                found = Some([left.min(x), top.min(y), right.max(x), bottom.max(y)]);
            }
        }
    }
    let [left, top, right, bottom] = found.expect("the colour is in the frame").map(i64::from);
    let (x, y) = (i64::from(frame.width / 2), i64::from(frame.height / 2));
    [left - x, top - y, right + 1 - x, bottom + 1 - y]
}

fn is_near(found: [i64; 4], expected: [i64; 4], what: &str) {
    let off = found.iter().zip(expected).map(|(a, b)| a.abs_diff(b)).max();
    assert!(off <= Some(3), "{what}: {found:?}, not {expected:?}");
}

fn box_at([x, y]: [i64; 2], [width, height]: [i64; 2]) -> [i64; 4] {
    [x - width / 2, y - height / 2, x + width / 2, y + height / 2]
}

fn is_red([r, g, b]: [u8; 3]) -> bool {
    r > 120 && g < 90 && b < 90
}

fn is_green([r, g, b]: [u8; 3]) -> bool {
    g > 70 && r < 60 && b < 60
}

fn is_blue([r, g, b]: [u8; 3]) -> bool {
    b > 120 && r < 90 && g < 90
}

/// The colour and the still land where the change says, and a square in the
/// middle of the footage grows by as much as its crop enlarges it.
#[test]
fn a_new_size_gives_the_layout_it_announces() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let footage = drawing(WIDE, &[([860, 440, 200, 200], "0x00b000")], true);
    let photo = drawing((1200, 900), &[([0, 0, 1200, 900], "0x1010e0")], false);
    let sizes = [("scale_percent", 20), ("x_percent", 25), ("y_percent", -30)];
    let wide = project(vec![
        (film(1), Some(&footage)),
        (
            solid(
                2,
                RED,
                BlendMode::Normal,
                vec![effect(1, "transform", &sizes)],
            ),
            None,
        ),
        (
            still(
                3,
                &[("scale_percent", 25), ("x_percent", -20), ("y_percent", 30)],
            ),
            Some(&photo),
        ),
    ]);
    let (tall, change) = made_tall(&wide);
    assert_eq!(change.checks.len(), 0);
    assert_eq!(change.stretched.len(), 2, "the footage and the still");
    let placed = |id: u64| {
        let layer = change.placed.iter().find(|layer| layer.clip == ClipId(id));
        layer.expect("the layer is listed")
    };
    assert_eq!(placed(2).position, [[480, -324], [270, -576]]);
    assert_eq!(placed(3).size, [[360, 270], [270, 202]], "4:3 in both");
    for (index, (project, square)) in [(&wide, 200), (&tall, 356)].into_iter().enumerate() {
        for (frame, how) in shown(project).iter().zip(["preview", "export"]) {
            assert_eq!((frame.width, frame.height), project.resolution);
            let announced = |id| box_at(placed(id).position[index], placed(id).size[index]);
            is_near(
                extent(frame, is_red),
                announced(2),
                &format!("{how} {index}, colour"),
            );
            is_near(
                extent(frame, is_blue),
                announced(3),
                &format!("{how} {index}, still"),
            );
            let square = box_at([0, 0], [square, square]);
            is_near(
                extent(frame, is_green),
                square,
                &format!("{how} {index}, footage"),
            );
        }
    }
    // The delivery of the same shape adds no crop of its own.
    let delivery =
        kinewright_core::DeliveryVariant::centered(kinewright_core::DeliveryAspect::Vertical);
    let delivered = kinewright_core::document_for_delivery_variant(&tall, delivery);
    assert_eq!(delivered.expect("it delivers"), tall);
}

/// A still cuts a green square out of blue footage. If either slipped against
/// the other, some of the square would be missing or some blue would show.
#[test]
fn a_matte_and_its_footage_stay_in_register() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    // The square is 100 to 250 pixels right of the middle of both. The still is
    // drawn at 1.2 times its size to fit.
    let footage = drawing(
        WIDE,
        &[
            ([0, 0, 1920, 1080], "0x1010e0"),
            ([1050, 480, 180, 180], "0x00b000"),
        ],
        true,
    );
    let cutout = drawing((1200, 900), &[([679, 404, 142, 142], "white")], false);
    let mut shaped = film(1);
    shaped.track_matte = Some(TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Luma,
        invert: false,
    });
    let wide = project(vec![
        (shaped, Some(&footage)),
        (still(2, &[]), Some(&cutout)),
    ]);
    let (tall, change) = made_tall(&wide);
    assert_eq!(change.checks.len(), 0);
    // 142 * 1.2 = 170, at 679 * 1.2 - 720 = 95 from the middle.
    let square = [95, -55, 265, 115];
    let larger = square.map(|edge| edge * 16 / 9);
    for (project, expected) in [(&wide, square), (&tall, larger)] {
        for (frame, how) in shown(project).iter().zip(["preview", "export"]) {
            is_near(extent(frame, is_green), expected, how);
            let blue = (frame.rgba.as_chunks::<4>().0.iter())
                .filter(|[r, g, b, _]| is_blue([*r, *g, *b]))
                .count();
            assert_eq!(blue, 0, "{how} shows footage beside the square");
        }
    }
    // Fitted on its own, the still would show another part of the footage.
    let mut apart = tall.clone();
    let (x, y, fine) = scale_to_frame_fit((1200, 900), TALL);
    let fit = [
        ("scale_x_percent", x),
        ("scale_y_percent", y),
        ("scale_fine_hundredths", fine),
    ];
    apart.tracks[1].clips[0].effects = vec![effect(1, "transform", &fit)];
    let [preview, _] = shown(&apart);
    let blue = (preview.rgba.as_chunks::<4>().0.iter()).any(|[r, g, b, _]| is_blue([*r, *g, *b]));
    assert!(blue, "the test sees a matte that slipped");
}

/// Off from the start, and on at the last frame.
fn off_until_the_end(mut clip: Clip) -> Clip {
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    clip.enabled_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes: vec![key(0, 0), key(8, 1)],
    }));
    clip
}

fn shaped_by_the_next(mut clip: Clip) -> Clip {
    clip.track_matte = Some(TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Luma,
        invert: false,
    });
    clip
}

/// Footage that is switched off takes no shape from the still above it, so the
/// still is on screen itself, and is shown whole like any other. Switched on,
/// the footage is cut out by it and nothing of the still is seen.
#[test]
fn a_still_above_hidden_footage_is_shown_whole() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    let footage = drawing(WIDE, &[([0, 0, 1920, 1080], "0x00b000")], true);
    let photo = drawing((1200, 900), &[([0, 0, 1200, 900], "0x1010e0")], false);
    let hidden = |mut clip: Clip| {
        clip.enabled = false;
        clip
    };
    for hide in [hidden, off_until_the_end] {
        let wide = project(vec![
            (hide(shaped_by_the_next(film(1))), Some(&footage)),
            (
                if hide(film(1)).enabled_curve.is_some() {
                    // The two are never on together.
                    let mut still = still(2, &[]);
                    still.source_range.end = TimeCode(8);
                    still
                } else {
                    still(2, &[])
                },
                Some(&photo),
            ),
        ]);
        let (tall, change) = made_tall(&wide);
        assert_eq!(change.checks.len(), 0);
        let still = (change.placed.iter()).find(|layer| layer.clip == ClipId(2));
        let still = still.expect("the still is listed");
        assert_eq!(still.size, [[1440, 1080], [1080, 810]], "whole in both");
        for (index, project) in [&wide, &tall].into_iter().enumerate() {
            for (frame, how) in shown(project).iter().zip(["preview", "export"]) {
                let announced = box_at(still.position[index], still.size[index]);
                is_near(extent(frame, is_blue), announced, how);
            }
        }
    }
}

/// A square shot keeps its size and shows one that turns tall, cut out by a
/// still that stays where it was. What the still cuts out is another part of
/// the shot then, so the matte is to check, and nothing says the still moved.
#[test]
fn a_matte_on_a_resized_shot_in_one_that_stays_is_to_check() {
    if fixture_gpu_or_skip().is_none() {
        return;
    }
    // The still lets through 533 to 711 of the wide shot's width. Cropped about
    // its middle for the tall one, that is 825 to 881.
    let footage = drawing(
        WIDE,
        &[
            ([0, 0, 1920, 1080], "0x1010e0"),
            ([500, 0, 240, 1080], "0x00b000"),
        ],
        true,
    );
    let cutout = drawing((1080, 1080), &[([300, 440, 100, 200], "white")], false);
    let mut document = project(vec![
        (film(1), Some(&footage)),
        (
            clip(
                2,
                ClipContent::Freeze(FreezeFrame {
                    source_frame: TimeCode::ZERO,
                }),
                BlendMode::Normal,
                Vec::new(),
            ),
            Some(&cutout),
        ),
    ]);
    let make = |composite, clips: Vec<u64>| Operation::MakeComposite {
        composite: CompositeId(composite),
        name: format!("Shot {composite}"),
        clips: clips.into_iter().map(ClipId).collect(),
    };
    make(1, vec![1])
        .apply(&mut document)
        .expect("the inner shot");
    let nested = &mut document.tracks[0].clips[0];
    *nested = shaped_by_the_next(nested.clone());
    let nested = nested.id;
    make(2, vec![nested.0, 2])
        .apply(&mut document)
        .expect("the outer shot");
    let outer = (document.composites.iter_mut()).find(|shot| shot.id == CompositeId(2));
    outer.expect("the outer shot").resolution = (1080, 1080);
    document.validate().expect("a valid project");

    let (tall, change) = made_tall(&document);
    let listed: Vec<_> = change.checks.iter().copied().collect();
    let slipped = (CompositeId(2), nested, FormatCheck::TrackMatte);
    assert_eq!(listed, [slipped]);
    assert!(change.placed.iter().all(|layer| layer.clip != ClipId(2)));
    let still = |document: &Document| {
        let held = document.every_clip().find(|clip| clip.id == ClipId(2));
        held.cloned().expect("the still is there")
    };
    assert_eq!(still(&tall), still(&document));

    let [before, _] = shown(&document);
    let [after, _] = shown(&tall);
    let count = |frame: &FrameTexture, passes: fn([u8; 3]) -> bool| {
        (frame.rgba.as_chunks::<4>().0.iter())
            .filter(|[r, g, b, _]| passes([*r, *g, *b]))
            .count()
    };
    assert!(count(&before, is_green) > 0 && count(&before, is_blue) == 0);
    assert!(
        count(&after, is_blue) > 0,
        "the still cuts out another part"
    );
}
