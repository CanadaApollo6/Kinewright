//! MO4: a clip that slows down, holds, runs backwards and speeds up shows the
//! frames its curve names, in the picture and in the finished file.
//!
//! The source counts: every frame carries its own number as ten bars, one for
//! each bit, so a wrong frame reads as a wrong number.

use std::fs;

use kinewright_core::{
    AssetId, AutomationCurve, BlendMode, Clip, ClipContent, ClipId, CompositeId,
    DeliveryEncodeDepth, DeliveryProfile, Document, ExportCancellation, FrameSampling, Keyframe,
    KeyframeInterpolation, LinearRgbaImage, MediaAsset, MediaKind, Operation, TimeCode, TimeRemap,
    Track, TrackId, TrackKind,
};

use crate::{
    decode::probe_path,
    export::export_document,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::clip,
    mo3_fixtures::{ONE_STEP, difference, grouped, shot_clip, working},
    render::{DecodeStrategy, FrameRenderer, FrameSizes, RenderScale, reader_demand},
    test_support::{GeneratedMedia, run_ffmpeg},
    timeline_audio_segments,
};

pub(crate) const SIZE: (u32, u32) = (320, 64);

/// How fast, in percent, and whether frames are mixed.
pub(crate) const BACKWARDS: [(i64, bool); 6] = [
    (100, false),
    (100, true),
    (200, false),
    (200, true),
    (350, false),
    (350, true),
];

/// `frames` numbered frames, a key frame every `gop`.
pub(crate) fn counting(size: (u32, u32), frames: i64, gop: u32) -> (GeneratedMedia, MediaAsset) {
    let (width, height) = size;
    let bar = width / 10;
    let source = format!("color=black:size={width}x{height}:rate=30");
    let bars = format!(
        "format=yuv420p,geq=lum='if(mod(floor(N/pow(2,floor(X/{bar}))),2),235,16)':cb=128:cr=128"
    );
    let args = format!(
        "-c:v libx264 -preset veryfast -crf 12 -pix_fmt yuv420p -color_primaries bt709 -color_trc bt709 \
         -colorspace bt709 -color_range tv \
         -x264-params colorprim=bt709:transfer=bt709:colormatrix=bt709:range=tv -g {gop}"
    );
    let count = frames.to_string();
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        &source,
        "-vf",
        &bars,
        "-frames:v",
        &count,
    ];
    arguments.extend(args.split(' '));
    let media = GeneratedMedia::ffmpeg("mo4-counting", &arguments, "mp4");
    let asset = probe_path(media.path(), AssetId(1)).expect("the counting source probes");
    assert_eq!(asset.duration, TimeCode(frames));
    (media, asset)
}

fn key(at: i64, value: i64, interpolation: KeyframeInterpolation) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn remap(keyframes: Vec<Keyframe>, duration: i64) -> TimeRemap {
    TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes,
            motion: None,
        },
        duration: TimeCode(duration),
        sampling: FrameSampling::Nearest,
    }
}

/// One clip playing `remap`, or the whole source at `speed` without one.
fn document(asset: &MediaAsset, speed: u32, remap: Option<TimeRemap>) -> Document {
    let clip = Clip {
        asset: asset.id,
        source_range: TimeCode(0)..asset.duration,
        ..clip(1, ClipContent::Media, BlendMode::Normal, Vec::new())
    };
    let mut document = Document {
        resolution: asset.resolution.expect("a picture"),
        duration: asset.duration,
        fps: asset.fps,
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }],
        media_pool: vec![asset.clone()],
        ..Document::default()
    };
    let clip = ClipId(1);
    let edit = match remap {
        Some(remap) => Operation::SetClipTimeRemap { clip, remap },
        None => Operation::SetClipSpeed {
            clip,
            speed_percent: speed,
        },
    };
    edit.apply(&mut document).expect("the speed applies");
    document.validate().expect("a valid document");
    document
}

/// The whole source played backwards at `speed` percent. One that mixes
/// frames starts half a frame early, so it mixes two all the way.
pub(crate) fn running_back(asset: &MediaAsset, speed: i64, blend: bool) -> Document {
    let first = (asset.duration.0 - 1) * 1_000 - if blend { 500 } else { 0 };
    let frames = first / (speed * 10);
    let line = [(0, first), (frames, first - frames * speed * 10)]
        .map(|(at, to)| key(at, to, KeyframeInterpolation::Linear));
    let mut back = remap(line.to_vec(), frames + 1);
    if blend {
        back.sampling = FrameSampling::Blend;
    }
    document(asset, 100, Some(back))
}

/// The curve of the test film, and the frame each of its frames must show,
/// worked out by hand.
///
/// Real time to frame 30, half speed to 60, a hold on source frame 45 to 75,
/// backwards at real time to 105, then an even slow down from double speed to a
/// stop over 40 frames, where the position is `15 + 2t - t²/40`.
fn film() -> (TimeRemap, Vec<i64>) {
    use KeyframeInterpolation::{Bezier, Hold, Linear};
    let slowing = Bezier {
        x1: 85,
        y1: 170,
        x2: 170,
        y2: 255,
    };
    let curve = vec![
        key(0, 0, Linear),
        key(30, 30_000, Linear),
        key(60, 45_000, Hold),
        key(75, 45_000, Linear),
        key(105, 15_000, slowing),
        key(145, 55_000, Linear),
    ];
    let shown = (0..150_i64)
        .map(|at| match at {
            0..30 => at,
            30..60 => 30 + (at - 30) / 2,
            60..75 => 45,
            75..105 => 45 - (at - 75),
            105..145 => 15 + (80 * (at - 105) - (at - 105).pow(2)) / 40,
            _ => 55,
        })
        .collect();
    (remap(curve, 150), shown)
}

/// The number in a frame's bars, given each pixel's brightness.
fn number(width: u32, height: u32, bright: impl Fn(usize) -> bool) -> i64 {
    let bar = width / 10;
    (0..10)
        .filter(|bit| bright((height / 2 * width + bit * bar + bar / 2) as usize))
        .map(|bit| 1_i64 << bit)
        .sum()
}

fn counted(image: &LinearRgbaImage) -> i64 {
    number(image.width, image.height, |at| image.pixels[at * 4] > 0.2)
}

/// Every frame of the finished file, read back by `FFmpeg`.
fn exported(document: &Document, label: &str) -> Option<Vec<i64>> {
    let gpu = fixture_gpu_or_skip()?;
    let directory = crate::test_support::TempDirectory::new(label);
    let (out, raw) = (directory.path("out.mp4"), directory.path("out.gray"));
    let settings = DeliveryProfile::SourceMaster.export_settings(
        document,
        DeliveryEncodeDepth::Eight,
        ExportCancellation::default(),
    );
    let (progress, _keep) = crossbeam_channel::unbounded();
    export_document(document, &out, &settings, &progress, gpu).expect("the film exports");
    let path = out.to_string_lossy().into_owned();
    run_ffmpeg(&["-i", &path, "-f", "rawvideo", "-pix_fmt", "gray"], &raw);
    let (width, height) = document.resolution;
    let frames = fs::read(&raw).expect("the decoded frames");
    let frames = frames.chunks((width * height) as usize);
    Some(
        frames
            .map(|frame| number(width, height, |at| frame[at] > 128))
            .collect(),
    )
}

fn seen(renderer: &mut FrameRenderer, document: &Document) -> Vec<i64> {
    (0..document.duration.0)
        .map(|at| counted(&working(renderer, document, at)))
        .collect()
}

#[test]
fn mo4_a_film_that_ramps_holds_and_reverses_exports_the_expected_frames() {
    let (_media, asset) = counting(SIZE, 120, 60);
    let (curve, expected) = film();
    let film = document(&asset, 100, Some(curve));
    let Some(frames) = exported(&film, "mo4-film") else {
        return;
    };
    assert_eq!(frames, expected);
    // Two cuts, one on the hold and one while it runs backwards.
    let mut cut = film.clone();
    for (clip, at) in [(1, 66), (2, 90)] {
        let (clip, at) = (ClipId(clip), TimeCode(at));
        (Operation::SplitClip { clip, at }.apply(&mut cut)).expect("the clip splits");
    }
    assert_eq!(exported(&cut, "mo4-cut"), Some(expected.clone()));
    // The same film as a shot, trimmed by its first 40 frames.
    let mut shot = grouped(&film, 1, &[1]);
    let clip = shot_clip(&mut shot, 1).id;
    let new_source = TimeCode(40)..TimeCode(150);
    (Operation::TrimClip { clip, new_source }.apply(&mut shot)).expect("the shot trims");
    // A trim leaves the timeline empty where the shot began.
    let held = (0..40)
        .map(|_| 0)
        .chain(expected[40..].iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(exported(&shot, "mo4-shot"), Some(held));
}

#[test]
fn mo4_the_preview_shows_the_exports_frames() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let (_media, asset) = counting(SIZE, 120, 60);
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let (curve, expected) = film();
    let film = document(&asset, 100, Some(curve.clone()));
    assert_eq!(seen(&mut renderer, &film), expected);

    // A shot playing in real time, itself ramped by the same curve.
    let mut shot = grouped(&document(&asset, 100, None), 1, &[1]);
    let clip = shot_clip(&mut shot, 1).id;
    let ramp = Operation::SetClipTimeRemap { clip, remap: curve };
    ramp.apply(&mut shot).expect("the shot ramps");
    assert_eq!(shot.composites[0].id, CompositeId(1));
    assert_eq!(seen(&mut renderer, &shot), expected);
}

/// The path a remapped clip takes changes no pixel: a straight line at double
/// speed is the constant speed, bit for bit.
#[test]
fn mo4_a_straight_curve_renders_as_the_constant_speed_does() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let (_media, asset) = counting(SIZE, 60, 30);
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let constant = document(&asset, 200, None);
    let line = [(0, 0), (30, 60_000)].map(|(at, to)| key(at, to, KeyframeInterpolation::Linear));
    let ramped = document(&asset, 100, Some(remap(line.to_vec(), 30)));
    assert_eq!(constant.duration, ramped.duration);
    for at in 0..30 {
        let expected = working(&mut renderer, &constant, at);
        assert!(
            working(&mut renderer, &ramped, at) == expected,
            "frame {at}"
        );
    }
}

/// The reference mixes two whole frames in linear light on the CPU.
#[test]
fn mo4_blending_mixes_two_frames_in_linear_light() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let (_media, asset) = counting(SIZE, 60, 30);
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let line = [(0, 0), (120, 30_000)].map(|(at, to)| key(at, to, KeyframeInterpolation::Linear));
    let mut slow = remap(line.to_vec(), 120);
    slow.sampling = FrameSampling::Blend;
    let blended = document(&asset, 100, Some(slow));
    let plain = document(&asset, 100, None);
    let mut mixed = 0;
    for at in 0..48 {
        let (frame, part) = (at / 4, at % 4);
        let mut expected = working(&mut renderer, &plain, frame);
        if part > 0 {
            let next = working(&mut renderer, &plain, frame + 1);
            #[allow(clippy::cast_precision_loss, reason = "a quarter, half or three")]
            let amount = part as f32 / 4.0;
            for (a, b) in expected.pixels.iter_mut().zip(&next.pixels) {
                *a += (b - *a) * amount;
            }
            mixed += 1;
        }
        let actual = working(&mut renderer, &blended, at);
        let off = difference(&actual, &expected);
        assert!(off <= ONE_STEP, "frame {at} is off by {off}");
    }
    assert_eq!(mixed, 36);
}

/// Playback has no other way to get a frame than to ask the readers for it.
#[test]
fn mo4_a_blending_clip_asks_the_readers_for_both_frames() {
    let _ = crate::initialize_ffmpeg();
    let (_media, asset) = counting(SIZE, 60, 30);
    let line = [(0, 59_000), (118, 0)].map(|(at, to)| key(at, to, KeyframeInterpolation::Linear));
    let mut slow = remap(line.to_vec(), 118);
    slow.sampling = FrameSampling::Blend;
    let backwards = document(&asset, 100, Some(slow));
    let scale = RenderScale::FullResolution;
    let mut sizes = FrameSizes::default();
    let mut ask = |at| {
        let demand = reader_demand(&backwards, TimeCode(at), SIZE, scale, 30, &mut sizes)
            .expect("the readers can serve it");
        let times: Vec<_> = demand.required.iter().map(|(_, time)| *time).collect();
        let (_, ahead) = demand.sources.values().next().expect("one source");
        (times, ahead.clone())
    };
    assert_eq!(ask(0).0, [59]);
    assert_eq!(ask(1).0, [58, 59]);
    // Backwards, the lookahead ends on a whole run of eight.
    let lowest: Vec<_> = (40..60).map(|at| *ask(at).1.last().unwrap()).collect();
    assert!(lowest.iter().all(|time| time % 8 == 0), "{lowest:?}");
}

#[test]
fn mo4_a_changing_speed_is_silent() {
    let audible = |document: &Document| {
        !(timeline_audio_segments(document, TimeCode(0)..document.duration).unwrap()).is_empty()
    };
    let (_media, mut asset) = counting(SIZE, 10, 10);
    asset.kind = MediaKind::AudioVideo;
    assert!(audible(&document(&asset, 100, None)));
    let line = [(0, 0), (10, 10_000)].map(|(at, to)| key(at, to, KeyframeInterpolation::Linear));
    let ramped = document(&asset, 100, Some(remap(line.to_vec(), 10)));
    // The `blood-audio` feature stretches it instead.
    assert_eq!(
        audible(&ramped),
        cfg!(feature = "blood-audio"),
        "even where the curve is at real time"
    );
}

/// Frame `at` as an export renders it.
fn exporting(renderer: &mut FrameRenderer, document: &Document, at: i64) -> LinearRgbaImage {
    let image = renderer.render_working(
        document,
        TimeCode(at),
        document.resolution,
        RenderScale::FullResolution,
        DecodeStrategy::Sequential,
    );
    image.expect("the frame renders")
}

/// One seek for each frame would decode the whole group of frames every time.
#[test]
fn mo4_an_export_running_backwards_seeks_once_for_a_run_of_frames() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let (_media, asset) = counting(SIZE, 240, 240);
    let mut reference = FrameRenderer::legacy_fixture(gpu.clone());
    for (speed, blend) in BACKWARDS {
        let backwards = running_back(&asset, speed, blend);
        let mut renderer = FrameRenderer::legacy_export_fixture(gpu.clone());
        for at in 0..backwards.duration.0 {
            let image = exporting(&mut renderer, &backwards, at);
            if !blend {
                assert_eq!(
                    counted(&image),
                    239 - at * speed / 100 - i64::from(at * speed % 100 > 0)
                );
            }
            assert!(
                image == working(&mut reference, &backwards, at),
                "-{speed}% {blend}: frame {at}"
            );
        }
        let (seeks, shown) = (renderer.video_seek_count(), backwards.duration.0);
        println!("MO4_EXPORT_SEEKS -{speed}% blend={blend} frames={shown} seeks={seeks}");
        assert!(
            seeks <= 6,
            "-{speed}% {blend}: {seeks} seeks for {shown} frames"
        );
    }
}

/// The run a clip keeps is memory like the frames that are ready to show.
#[test]
fn mo4_a_backward_run_stays_within_the_cache_budget() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let (_media, asset) = counting(SIZE, 240, 240);
    let shown = (SIZE.0 * SIZE.1 * 8) as usize;
    for (speed, blend) in BACKWARDS {
        let backwards = running_back(&asset, speed, blend);
        let mut renderer = FrameRenderer::legacy_export_fixture(gpu.clone());
        // Room for what is on screen and about ten decoded frames.
        let budget = shown * 4;
        renderer.set_cache_budget(budget);
        let mut most = 0;
        for at in 0..backwards.duration.0 {
            let _ = exporting(&mut renderer, &backwards, at);
            most = most.max(renderer.held_bytes());
        }
        assert!(most <= budget, "-{speed}% {blend}: {most} of {budget}");
        assert!(most > shown * 2, "-{speed}% {blend}: it keeps a run");
        let (seeks, frames) = (renderer.video_seek_count(), backwards.duration.0);
        assert!(
            seeks.cast_signed() * 2 <= frames + 4,
            "-{speed}% {blend}: {seeks} seeks for {frames} frames"
        );
    }
}

pub(crate) fn alternating_cuts() -> ([GeneratedMedia; 2], Document) {
    let size = (384, 216);
    let (first, a) = counting(size, 240, 240);
    let (second, mut b) = counting(size, 240, 240);
    b.id = AssetId(2);
    let mut cuts = document(&a, 100, None);
    cuts.media_pool.push(b);
    cuts.duration = TimeCode(48);
    cuts.tracks[0].clips = (0..cuts.duration.0)
        .map(|at| {
            let frame = 239 - at / 2;
            Clip {
                asset: cuts.media_pool[usize::from(at % 2 != 0)].id,
                timeline_start: TimeCode(at),
                source_range: TimeCode(frame)..TimeCode(frame + 1),
                ..clip(
                    at.cast_unsigned() + 1,
                    ClipContent::Media,
                    BlendMode::Normal,
                    Vec::new(),
                )
            }
        })
        .collect();
    cuts.validate().expect("valid cuts");
    ([first, second], cuts)
}

#[test]
fn mo4_alternating_reverse_sources_share_the_cache_budget() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let (_media, cuts) = alternating_cuts();
    // One tenth of each 4K dimension, with the same budget per pixel.
    let budget = crate::render::FRAME_CACHE_BYTE_BUDGET / 100;
    let mut renderer = FrameRenderer::legacy_export_fixture(gpu);
    renderer.set_cache_budget(budget);
    for at in 0..cuts.duration.0 {
        assert_eq!(counted(&exporting(&mut renderer, &cuts, at)), 239 - at / 2);
        let held = renderer.held_bytes();
        assert!(held <= budget, "frame {at} holds {held} of {budget} bytes");
    }
    let seeks = renderer.video_seek_count();
    println!("MO4_EXPORT_ALTERNATING_SEEKS {seeks}");
    assert!(seeks <= 24, "{seeks} seeks for 48 frames");
}

/// Two clips can run backwards through the same part of one file.
#[test]
fn mo4_two_clips_running_backwards_keep_a_run_each() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let (_media, asset) = counting(SIZE, 240, 240);
    let mut both = running_back(&asset, 100, false);
    let mut above = both.tracks[0].clone();
    above.id = TrackId(2);
    above.clips[0].id = ClipId(2);
    above.clips[0].blend_mode = BlendMode::Add;
    let later = above.clips[0].time_remap.as_ref().expect("a curve");
    let later = later.trimmed(TimeCode(10), TimeCode(230));
    let range = later.source_range(Some(asset.duration)).expect("it plays");
    above.clips[0].time_remap = Some(Box::new(later));
    above.clips[0].source_range = range;
    both.tracks.push(above);
    both.validate().expect("a valid document");
    let mut renderer = FrameRenderer::legacy_export_fixture(gpu.clone());
    let mut reference = FrameRenderer::legacy_fixture(gpu);
    for at in 0..both.duration.0 {
        assert!(
            exporting(&mut renderer, &both, at) == working(&mut reference, &both, at),
            "frame {at}"
        );
    }
    let seeks = renderer.video_seek_count();
    assert!(seeks <= 14, "{seeks} seeks for two clips");
}

/// How long a finished file takes, forwards and backwards.
#[test]
#[ignore = "MO4 perf lane: cargo test --release -p kinewright-media --lib mo4_backwards -- --ignored --nocapture"]
fn mo4_backwards_exports_are_timed() {
    let gpu = crate::GpuContext::headless(false).expect("an adapter");
    let directory = crate::test_support::TempDirectory::new("mo4-timed");
    for (size, frames) in [((1_920, 1_080), 480), ((3_840, 2_160), 240)] {
        let (_media, asset) = counting(size, frames, 240);
        let timed = |label: &str, document: &Document| {
            let settings = DeliveryProfile::SourceMaster.export_settings(
                document,
                DeliveryEncodeDepth::Eight,
                ExportCancellation::default(),
            );
            let out = directory.path("out.mp4");
            let (progress, _keep) = crossbeam_channel::unbounded();
            // The first is warmed up by its own run, and the best counts.
            let took = (0..3)
                .map(|_| {
                    let started = std::time::Instant::now();
                    export_document(document, &out, &settings, &progress, gpu.clone())
                        .expect("it exports");
                    started.elapsed()
                })
                .min()
                .expect("three runs");
            println!(
                "MO4_EXPORT {size:?} {label} frames={} took={took:.2?}",
                document.duration.0
            );
            took
        };
        let forwards = timed("forwards", &document(&asset, 100, None));
        for (speed, blend) in [(100, false), (100, true)] {
            let label = if blend {
                "backwards, mixed"
            } else {
                "backwards"
            };
            let backwards = timed(label, &running_back(&asset, speed, blend));
            assert!(
                backwards < forwards * 4,
                "{backwards:?} against {forwards:?}"
            );
        }
    }
}
