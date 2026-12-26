//! MO5: what a clip shaped by another track renders.
//!
//! Every frame of plain layers is compared with the CPU reference
//! (`mo2_twin`) within the tolerances the blend modes use: 1e-3 in linear
//! light, two codes on the monitor. Mattes inside composite shots are compared
//! with the same layers laid out flat, which those frames cover.

use kinewright_core::{
    AutomationCurve, BlendMode, Clip, ClipId, Document, Effect, ExportCancellation, ExportSettings,
    Keyframe, KeyframeInterpolation, MatteChannel, TimeCode, TitlePosition, TrackId, TrackMatte,
};

use crate::{
    compositor::{GpuContext, MonitorPurpose},
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, H, ORANGE, W, adjustment, assert_r27, blend3, document, effect, matched,
        opacity, px, solid, title_clip, with_transition, working as linear,
    },
    mo3_fixtures::{ONE_STEP, difference, grouped, shot_clip, working},
    perf_fixtures::{Workload, blend_heavy},
    render::{DecodeStrategy, FrameRenderer, FrameSizes, RenderScale, reader_demand},
    test_support::TempDirectory,
    timeline::visual_layers_at,
};

/// The colour of a pixel in the middle of the frame, clear of every edge.
const MIDDLE: (u32, u32) = (W / 2, H / 2 + 1);

fn renderer() -> Option<FrameRenderer> {
    fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture)
}

/// `clip`, taking its shape from the track with this ID.
fn shaped(mut clip: Clip, track: u64, channel: MatteChannel, invert: bool) -> Clip {
    clip.track_matte = Some(TrackMatte {
        track: TrackId(track),
        channel,
        invert,
    });
    clip
}

fn by_alpha(clip: Clip, track: u64) -> Clip {
    shaped(clip, track, MatteChannel::Alpha, false)
}

pub(crate) fn plate() -> Clip {
    solid(1, GREY, BlendMode::Normal, vec![])
}

fn picture(effects: Vec<Effect>) -> Clip {
    solid(2, ORANGE, BlendMode::Normal, effects)
}

/// A soft-edged ellipse of `rgb`.
fn ellipse(id: u64, rgb: [u8; 3]) -> Clip {
    let mask = [
        ("shape_token", 2),
        ("width_percent", 60),
        ("height_percent", 80),
        ("feather_percent", 20),
    ];
    solid(id, rgb, BlendMode::Normal, vec![effect(1, "mask", &mask)])
}

/// `parameter` going from one value to another over the nine frames.
pub(crate) fn moving(mut effect: Effect, parameter: &str, from: i64, to: i64) -> Effect {
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let curve = AutomationCurve {
        keyframes: vec![key(0, from), key(8, to)],
        motion: None,
    };
    effect.keyframes.insert(parameter.to_owned(), curve);
    effect
}

/// How bright a colour is on the monitor, from 0 to 1.
fn brightness(rgb: [u8; 3]) -> f32 {
    let [r, g, b] = linear(rgb).map(|light| 1.099 * light.powf(0.45) - 0.099);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn clip_mut(document: &mut Document, id: u64) -> &mut Clip {
    (document.tracks.iter_mut())
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.id == ClipId(id))
        .expect("the clip is on the timeline")
}

/// Alpha and luma, each way round, through a title's edges and a feather.
#[test]
fn mo5_a_matte_shapes_a_clip_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let matte_of = |title: bool| {
        if title {
            title_clip(3, TitlePosition::Center, vec![])
        } else {
            ellipse(3, BLUE)
        }
    };
    for title in [true, false] {
        for channel in MatteChannel::ALL {
            for invert in [false, true] {
                let label = format!("title={title} {channel:?} invert={invert}");
                let clips = vec![
                    plate(),
                    shaped(picture(vec![]), 3, channel, invert),
                    matte_of(title),
                ];
                let image = matched(&mut r, &document(clips), 4, &label);
                if title {
                    continue;
                }
                // The middle of the ellipse is whole and the corner is empty.
                let within = match channel {
                    MatteChannel::Alpha => 1.0,
                    MatteChannel::Luma => brightness(BLUE),
                };
                let (inside, outside) = if invert {
                    (1.0 - within, 1.0)
                } else {
                    (within, 0.0)
                };
                for ((x, y), kept) in [(MIDDLE, inside), ((1, 1), outside)] {
                    let expected = blend3(BlendMode::Normal, linear(ORANGE), linear(GREY), kept);
                    assert_r27(&px(&image, x, y), &expected, &label);
                }
            }
        }
    }
}

/// A see-through matte lets that much of the clip through, and its brightness
/// counts only as far as it is there.
#[test]
fn mo5_a_see_through_matte_lets_part_of_the_clip_through() {
    let Some(mut r) = renderer() else {
        return;
    };
    for (channel, kept) in [
        (MatteChannel::Alpha, 0.6),
        (MatteChannel::Luma, 0.6 * brightness(BLUE)),
    ] {
        let half = solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 60)]);
        let clips = vec![plate(), shaped(picture(vec![]), 3, channel, false), half];
        let image = matched(&mut r, &document(clips), 4, "a see-through matte");
        let expected = blend3(BlendMode::Normal, linear(ORANGE), linear(GREY), kept);
        assert_r27(&px(&image, 20, 20), &expected, &format!("{channel:?}"));
    }
}

/// The clip keeps its own blend mode, opacity, keys and transition under a
/// matte, and the matte its transform, keys and fade.
#[test]
fn mo5_a_matted_clip_blends_fades_and_moves_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let drifting = |blend| {
        let place = effect(2, "transform", &[("scale_percent", 100), ("x_percent", 0)]);
        let mut matte = ellipse(3, BLUE);
        matte.effects.push(moving(place, "x_percent", -40, 40));
        matte.blend_mode = blend;
        with_transition(matte, "crossfade", 6)
    };
    let fading = || moving(opacity(1, 100), "percent", 20, 100);
    for blend in BlendMode::ALL {
        let mut clip = picture(vec![fading()]);
        clip.blend_mode = blend;
        let clips = vec![plate(), by_alpha(clip, 3), drifting(BlendMode::Normal)];
        for at in [0, 4, 8] {
            matched(
                &mut r,
                &document(clips.clone()),
                at,
                &format!("{blend:?} at {at}"),
            );
        }
    }
    for transition in ["crossfade", "fade_from_white", "wipe_left", "push_left"] {
        let clip = with_transition(picture(vec![fading()]), transition, 9);
        let clips = vec![
            ellipse(1, GREY),
            by_alpha(clip, 3),
            drifting(BlendMode::Normal),
        ];
        for at in [2, 6] {
            matched(
                &mut r,
                &document(clips.clone()),
                at,
                &format!("{transition} at {at}"),
            );
        }
    }
    let grade = effect(1, "primary_correction", &[("exposure_milli_stops", -1_000)]);
    let look = by_alpha(adjustment(2, BlendMode::Normal, vec![grade]), 3);
    let graded = document(vec![plate(), look, ellipse(3, BLUE)]);
    let image = matched(&mut r, &graded, 4, "a matted adjustment");
    assert_r27(&px(&image, 1, 1), &linear(GREY), "outside the adjustment");
    let darker = linear(GREY).map(|value| value / 2.0);
    assert_r27(&px(&image, MIDDLE.0, MIDDLE.1), &darker, "inside it");

    // A matte is drawn alone, so it has nothing to blend with or to push.
    let frame = |r: &mut FrameRenderer, matte| {
        let clips = vec![plate(), by_alpha(picture(vec![]), 3), matte];
        working(r, &document(clips), 4)
    };
    let expected = frame(&mut r, drifting(BlendMode::Normal));
    assert_eq!(frame(&mut r, drifting(BlendMode::Multiply)), expected);
}

/// A matte may itself be shaped, and several clips may share one.
#[test]
fn mo5_mattes_follow_one_another_and_are_shared() {
    let Some(mut r) = renderer() else {
        return;
    };
    let half = |clip: Clip| {
        let mut clip = clip;
        clip.effects.push(opacity(9, 50));
        clip
    };
    let clips = vec![
        plate(),
        by_alpha(picture(vec![]), 3),
        shaped(
            half(solid(3, BLUE, BlendMode::Normal, vec![])),
            4,
            MatteChannel::Alpha,
            true,
        ),
        ellipse(4, GREY),
        shaped(
            half(solid(5, BLUE, BlendMode::Normal, vec![])),
            4,
            MatteChannel::Luma,
            false,
        ),
    ];
    let image = matched(&mut r, &document(clips), 4, "a chain and a shared matte");
    // Outside the ellipse the first is half there and the last is not.
    let expected = blend3(BlendMode::Normal, linear(ORANGE), linear(GREY), 0.5);
    assert_r27(&px(&image, 1, 1), &expected, "the corner");
    // Inside it is the other way round.
    let kept = 0.5 * brightness(GREY);
    let expected = blend3(BlendMode::Normal, linear(BLUE), linear(GREY), kept);
    assert_r27(&px(&image, MIDDLE.0, MIDDLE.1), &expected, "the middle");
}

/// With nothing on the matte track the clip is gone, or whole when inverted,
/// to the bit. The track is a layer again as soon as nothing uses it.
#[test]
fn mo5_an_empty_matte_hides_the_clip_or_shows_it_whole() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut early = ellipse(3, BLUE);
    early.source_range = TimeCode(0)..TimeCode(4);
    let mut off = ellipse(3, BLUE);
    off.enabled = false;
    let grade = effect(1, "primary_correction", &[("exposure_milli_stops", -1_000)]);
    let grades = adjustment(3, BlendMode::Normal, vec![grade]);
    let without = document(vec![plate()]);
    let whole = document(vec![plate(), picture(vec![])]);
    for (label, matte) in [("over", early), ("off", off), ("an adjustment", grades)] {
        for channel in MatteChannel::ALL {
            for (invert, expected) in [(false, &without), (true, &whole)] {
                let clip = shaped(picture(vec![]), 3, channel, invert);
                let frame = document(vec![plate(), clip, matte.clone()]);
                assert_eq!(
                    working(&mut r, &frame, 6),
                    working(&mut r, expected, 6),
                    "{label} {channel:?} invert={invert}"
                );
                assert_eq!(
                    matched(&mut r, &frame, 6, label),
                    working(&mut r, expected, 6)
                );
            }
        }
    }

    // A push still moves what is below while nothing of the clip shows.
    let pushing = with_transition(picture(vec![]), "push_left", 9);
    let mut early = ellipse(3, BLUE);
    early.source_range = TimeCode(0)..TimeCode(1);
    let frame = document(vec![ellipse(1, GREY), by_alpha(pushing, 3), early]);
    let image = matched(&mut r, &frame, 4, "a push with an empty matte");
    assert_ne!(image, working(&mut r, &document(vec![ellipse(1, GREY)]), 4));
    assert!((image.pixels.chunks(4)).all(|pixel| (pixel[0] - pixel[2]).abs() < 1e-3));

    // The clip that used the track is off, or not on screen yet.
    let shown = document(vec![plate(), ellipse(3, BLUE)]);
    let mut disabled = by_alpha(picture(vec![]), 3);
    disabled.enabled = false;
    let mut later = by_alpha(picture(vec![]), 3);
    (later.source_range, later.timeline_start) = (TimeCode(0)..TimeCode(3), TimeCode(6));
    for user in [disabled, later] {
        let frame = document(vec![plate(), user, ellipse(3, BLUE)]);
        assert_eq!(working(&mut r, &frame, 4), working(&mut r, &shown, 4));
    }
}

/// Validation refuses a loop. A document that skipped it is an error and not a
/// stack overflow.
#[test]
fn mo5_a_loop_of_mattes_is_an_error() {
    let mut frame = document(vec![picture(vec![]), ellipse(3, BLUE), ellipse(4, GREY)]);
    for (track, matte) in [(0, 2), (1, 1), (2, 1)] {
        let clip = &mut frame.tracks[track].clips[0];
        *clip = by_alpha(clip.clone(), matte);
    }
    assert!(frame.validate().is_err());
    let error = visual_layers_at(&frame, TimeCode(4)).unwrap_err();
    assert!(error.to_string().contains("matte"), "{error}");
}

/// Grouped with what shapes it, a clip looks as it did flat. A shot can be the
/// matte, and a clip showing a shot can take one.
#[test]
fn mo5_mattes_work_in_and_around_composite_shots() {
    let Some(mut r) = renderer() else {
        return;
    };
    for channel in MatteChannel::ALL {
        for invert in [false, true] {
            let clips = |second: Clip| {
                document(vec![
                    plate(),
                    shaped(second, 3, channel, invert),
                    ellipse(3, BLUE),
                    title_clip(4, TitlePosition::LowerThird, vec![]),
                ])
            };
            let flat = clips(picture(vec![opacity(2, 70)]));
            let expected = working(&mut r, &flat, 4);
            let inside = grouped(&flat, 1, &[2, 3]);
            let whole = grouped(&flat, 1, &[1, 2, 3, 4]);
            let nested = grouped(&inside, 2, &[1, shot_clip(&mut inside.clone(), 1).id.0, 4]);
            let source = grouped(&flat, 1, &[3]);
            // The clip on its own first, then the matte on the clip showing it.
            let mut plain = flat.clone();
            let matte = clip_mut(&mut plain, 2).track_matte.take();
            let mut outer = grouped(&plain, 1, &[2]);
            shot_clip(&mut outer, 1).track_matte = matte;
            outer.validate().expect("a shot clip takes a matte");
            for (label, shot) in [
                ("inside", &inside),
                ("whole", &whole),
                ("nested", &nested),
                ("a shot as the matte", &source),
                ("a matted shot", &outer),
            ] {
                let worst = difference(&working(&mut r, shot, 4), &expected);
                println!("MO5_SHOT {label};{channel:?};invert={invert};worst={worst:e}");
                assert!(
                    worst <= 2.0 * ONE_STEP,
                    "{label} {channel:?} {invert}: {worst}"
                );
            }
        }
    }
}

/// Real footage, a still, a title, a solid and an adjustment, as clips and as
/// mattes.
fn matted_footage(directory: &TempDirectory) -> (Document, FootageKeep) {
    let (plain, lut, media) = crate::preview::tests::c5_document(directory);
    let mut document = (*plain).clone();
    // Footage through title letters; a solid where the moving footage is dark;
    // a grade inside the still.
    for (clip, track, channel, invert) in [
        (3, 6, MatteChannel::Alpha, false),
        (5, 2, MatteChannel::Luma, true),
        (7, 4, MatteChannel::Alpha, false),
    ] {
        let clip = clip_mut(&mut document, clip);
        *clip = shaped(clip.clone(), track, channel, invert);
    }
    document.validate().expect("a valid document");
    (document, FootageKeep { lut, _media: media })
}

/// What the footage document needs while it renders.
struct FootageKeep {
    lut: std::sync::Arc<crate::LutLibrary>,
    _media: Vec<crate::test_support::GeneratedMedia>,
}

#[test]
fn mo5_footage_mattes_look_the_same_in_a_shot() {
    let Some(mut r) = renderer() else {
        return;
    };
    let directory = TempDirectory::new("mo5-footage");
    let (flat, keep) = matted_footage(&directory);
    r.set_lut_library(keep.lut.clone());
    let shot = grouped(&flat, 1, &[1, 2, 3, 4, 5, 6, 7]);
    let nested = grouped(&shot, 2, &[shot_clip(&mut shot.clone(), 1).id.0]);
    let mut plain = flat.clone();
    for clip in plain.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        clip.track_matte = None;
    }
    for at in [0, 3, 5, 8, 12, 23] {
        let expected = working(&mut r, &flat, at);
        assert!(difference(&expected, &working(&mut r, &plain, at)) > 0.1);
        for (label, shot) in [("shot", &shot), ("nested", &nested)] {
            let worst = difference(&working(&mut r, shot, at), &expected);
            println!("MO5_FOOTAGE shot={label};at={at};worst={worst:e}");
            assert!(worst <= ONE_STEP, "{label} at {at}: {worst}");
        }
    }
}

/// Playback decodes only what it is asked for, so footage used as a matte has
/// to be asked for like any other, and only while something uses it.
#[test]
fn mo5_playback_asks_the_readers_for_a_mattes_footage() {
    let _ = crate::initialize_ffmpeg();
    let directory = TempDirectory::new("mo5-demand");
    let (matted, _keep) = matted_footage(&directory);
    let mut plain = matted.clone();
    for clip in plain.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        clip.track_matte = None;
    }
    let scale = RenderScale::Proxy { max_width: 1_280 };
    let raster = scale.output_resolution(matted.resolution);
    let ask = |document: &Document, at: i64| {
        let mut sizes = FrameSizes::default();
        let demand = reader_demand(document, TimeCode(at), raster, scale, 6, &mut sizes)
            .expect("the readers can serve it");
        let mut wanted: Vec<_> = (demand.required.iter())
            .map(|(source, frame)| format!("{:?} {frame:?}", demand.sources[source].1))
            .collect();
        wanted.sort();
        wanted
    };
    // At 8 every clip is on screen; the still is not a stream.
    assert_eq!(ask(&matted, 8), ask(&plain, 8));
    assert!(ask(&matted, 8).len() >= 3, "{:?}", ask(&matted, 8));
}

/// One matte costs one more half-float picture the size of the frame, however
/// many clips use it. A frame without one takes no extra pass or memory.
#[test]
fn mo5_a_matte_costs_one_picture_and_no_matte_costs_nothing() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let peak = |clips: Vec<Clip>| {
        let gpu = gpu.test_ledger_view();
        let mut r = FrameRenderer::legacy_fixture(gpu.clone());
        working(&mut r, &document(clips), 4);
        (gpu.ledger().peak_bytes(), r.accumulator_copies())
    };
    let top = |matte: bool| {
        let clip = solid(4, BLUE, BlendMode::Normal, vec![opacity(1, 50)]);
        if matte { by_alpha(clip, 3) } else { clip }
    };
    let plain = peak(vec![plate(), picture(vec![]), ellipse(3, BLUE), top(false)]);
    let one = peak(vec![
        plate(),
        by_alpha(picture(vec![]), 3),
        ellipse(3, BLUE),
        top(false),
    ]);
    let shared = peak(vec![
        plate(),
        by_alpha(picture(vec![]), 3),
        ellipse(3, BLUE),
        top(true),
    ]);
    let raster = u64::from(W) * u64::from(H) * 8;
    println!("MO5_MEMORY plain={plain:?} one={one:?} shared={shared:?} raster={raster}");
    // The matte's track is no longer a layer that needs a validity flag.
    let flags = (plain.0 + raster) - one.0;
    assert!(flags <= 1_024, "one matte: {flags} from one picture");
    assert_eq!((plain.1, one.1), (0, 0), "no copies of the picture below");
    assert_eq!(shared, one, "two clips share it");
}

/// The exported pixels are the previewed ones, before and after the encoder.
#[test]
fn mo5_a_matted_frame_exports_as_it_previews() {
    let Some(mut r) = renderer() else {
        return;
    };
    let clips = vec![
        plate(),
        shaped(
            with_transition(picture(vec![]), "crossfade", 6),
            3,
            MatteChannel::Luma,
            true,
        ),
        ellipse(3, BLUE),
    ];
    let mut document = document(clips);
    document.fps = kinewright_core::Rational::new(10, 1).expect("a frame rate");
    exports_as_it_previews(&mut r, &grouped(&document, 1, &[2, 3]), 0, 12);
}

/// Every frame, before and after the encoder. A file keeps colour at half the
/// size, so along hard edges a pixel may have the colour of one within `reach`.
/// It may be off by `most` from that. The document has no sound.
pub(crate) fn exports_as_it_previews(
    r: &mut FrameRenderer,
    document: &Document,
    reach: usize,
    most: u8,
) {
    let (scale, strategy) = (RenderScale::FullResolution, DecodeStrategy::Seek);
    let mut previews = Vec::new();
    for at in 0..document.duration.0 {
        let preview = r
            .render(document, TimeCode(at), document.resolution, scale, strategy)
            .expect("the preview renders");
        let delivery = r
            .render_delivery(document, TimeCode(at), document.resolution, scale, strategy)
            .expect("the delivery renders");
        let codes = delivery.rgba64le.as_chunks::<2>().0.iter();
        for (code, seen) in codes
            .map(|bytes| u16::from_le_bytes(*bytes))
            .zip(&*preview.rgba)
        {
            let seen = i32::from(*seen) << 8;
            assert!(
                (i32::from(code) - seen).abs() <= 256,
                "at {at}: {code} vs {seen}"
            );
        }
        previews.push(preview);
    }

    let directory = TempDirectory::new("export-as-previewed");
    let out = directory.path("film.mp4");
    let settings = ExportSettings {
        fps: document.fps,
        resolution: document.resolution,
        delivery_color: kinewright_core::ColorContext::sdr_rec709().delivery,
        video_codec: "libx264".to_owned(),
        audio_codec: "aac".to_owned(),
        video_bitrate: 4_000_000,
        audio_bitrate: 128_000,
        loudness_normalization: None,
        cancellation: ExportCancellation::default(),
    };
    let (progress, _) = crossbeam_channel::unbounded();
    let gpu = fixture_gpu_or_skip().expect("a GPU");
    crate::export::export_document(document, &out, &settings, &progress, gpu)
        .expect("the export runs");
    let asset = crate::decode::probe_path(&out, kinewright_core::AssetId(1)).expect("it probes");
    let mut film = solid(1, GREY, BlendMode::Normal, vec![]);
    film.content = kinewright_core::ClipContent::Media;
    film.asset = asset.id;
    let mut decoded = Document {
        fps: document.fps,
        ..crate::mo2_fixtures::document(vec![plate()])
    };
    decoded.tracks[0].clips = vec![film];
    decoded.media_pool = vec![asset];
    decoded.validate().expect("the export plays on a timeline");
    for (at, preview) in (0..).zip(&previews) {
        let film = r
            .render(&decoded, TimeCode(at), document.resolution, scale, strategy)
            .expect("the export decodes");
        let codes = || {
            film.rgba
                .iter()
                .zip(&*preview.rgba)
                .map(|(a, e)| a.abs_diff(*e))
        };
        let [width, height] = [preview.width, preview.height].map(|side| side as usize);
        let near = |index: usize| {
            let (x, y, channel) = (index / 4 % width, index / 4 / width, index % 4);
            (y.saturating_sub(reach)..(y + reach + 1).min(height))
                .flat_map(move |y| {
                    (x.saturating_sub(reach)..(x + reach + 1).min(width))
                        .map(move |x| (y * width + x) * 4 + channel)
                })
                .map(|at| preview.rgba[at])
        };
        let off = |(index, got): (usize, u8)| {
            let (low, high) =
                near(index).fold((u8::MAX, 0), |(low, high), it| (low.min(it), high.max(it)));
            low.saturating_sub(got).max(got.saturating_sub(high))
        };
        let worst = (film.rgba.iter().copied().enumerate())
            .map(off)
            .max()
            .unwrap_or(0);
        let total: u64 = codes().map(u64::from).sum();
        println!("MO5_EXPORT at={at};worst={worst};total={total}");
        assert!(worst <= most, "frame {at} is off by {worst}");
        assert!(
            total <= film.rgba.len() as u64,
            "frame {at} is off by {total} in all"
        );
    }
}

/// Time and memory for one matte at 1920x1080, over the same layers without
/// it. Alternating the two keeps a slow spell from falling on one of them.
#[test]
#[ignore = "MO5 perf lane: cargo test --release -p kinewright-media --lib mo5_one_matte_plays -- --ignored --nocapture"]
fn mo5_one_matte_plays_nearly_as_smoothly() {
    let Workload(plain, _media) = blend_heavy(60);
    // The picture-in-picture, shaped by the adjustment's track turned solid.
    let shape = ellipse(90, BLUE);
    let build = |matte: bool| {
        let mut document = plain.clone();
        let adjustment = clip_mut(&mut document, 3);
        adjustment.content = shape.content.clone();
        adjustment.effects.clone_from(&shape.effects);
        let track = document.tracks[3].id.0;
        if matte {
            let clip = clip_mut(&mut document, 2);
            *clip = by_alpha(clip.clone(), track);
        }
        document.validate().expect("a valid document");
        document
    };
    let documents = [build(false), build(true)];
    let software = std::env::var("MO5_SOFTWARE").is_ok();
    let (full, warm, timed) = (RenderScale::FullResolution, 10, 60);
    let mut means = [0.0; 2];
    for round in 0..2 {
        for (index, document) in documents.iter().enumerate() {
            let gpu = GpuContext::headless(software).expect("an adapter");
            let mut r = FrameRenderer::legacy_fixture(gpu.clone());
            r.set_cache_budget(1 << 30);
            let mut spent = std::time::Duration::ZERO;
            for frame in 0..warm + timed {
                let at = TimeCode(i64::from(frame) % document.duration.0);
                let playback = (full, DecodeStrategy::Sequential);
                let purpose = MonitorPurpose::LiveMonitor;
                let (output, composite) = r
                    .render_timed(document, at, document.resolution, playback, purpose)
                    .expect("the frame renders");
                assert_eq!((output.width, output.height), (1_920, 1_080));
                if frame >= warm {
                    spent += composite;
                }
            }
            let mean = spent.as_secs_f64() * 1_000.0 / f64::from(timed);
            println!(
                "MO5_PERF round={round} matte={index} mean_ms={mean:.2} peak_bytes={}",
                gpu.ledger().peak_bytes()
            );
            means[index] += mean / 2.0;
        }
    }
    let (_, adapter, _) = GpuContext::headless(software)
        .expect("an adapter")
        .observed_adapter();
    println!("MO5_PERF adapter={adapter} means_ms={means:.2?}");
    // One more pass at the size of the frame.
    assert!(means[1] <= means[0] * 1.5, "one matte: {means:.2?}");
}
