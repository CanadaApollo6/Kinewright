use std::time::{Duration, Instant};

use super::*;
use crate::app::in1_tests::{in1_harness_with_engine, in1_shutdown};
use kinewright_core::AudioEdit;
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, TempDirectory},
};

fn recording(delay: &str) -> GeneratedMedia {
    GeneratedMedia::ffmpeg(
        "timeline-sample-peaks",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:s=32x32:r=30:d=1",
            "-itsoffset",
            delay,
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.75*sin(2*PI*2000*t):s=48000:n=960:d=0.5",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    )
}

fn painted_onsets(delay: &str, frames: u64, edits: &[AudioEdit]) -> (f32, f32) {
    let root = TempDirectory::new("timeline-sample-peaks");
    let file = recording(delay);
    let mut doc = linked_fixture();
    let asset = &mut doc.media_pool[0];
    asset.path = file.path().to_owned();
    asset.source_fingerprint = kinewright_media::source_fingerprint(file.path()).unwrap();
    asset.duration = TimeCode(30);
    asset.resolution = Some((32, 32));
    for track in &mut doc.tracks {
        track.kind = TrackKind::Audio;
        track.clips[0].link = None;
    }
    let mut clip = ClipId(2);
    for edit in std::iter::once(AudioEdit::Convert {
        decoded_frames: frames,
    })
    .chain(edits.iter().cloned())
    {
        Operation::EditSampleAudio { clip, edit }
            .apply(&mut doc)
            .unwrap();
        clip = doc.tracks[1].clips.last().unwrap().id;
    }
    doc.validate().unwrap();
    let mut retire = crate::studio::tests::Retire::default();
    let engine = FfmpegMediaEngine::new_with_paced_test_audio(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.path("engine"),
    )
    .unwrap();
    let (mut app, engine) = in1_harness_with_engine(doc, Arc::new(engine));
    retire.arm(&engine);
    app.focused_mut().timeline_zoom_target = 20.0;
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let deadline = Instant::now() + Duration::from_secs(30);
    let onsets = loop {
        let analysis = app.focused().analysis();
        app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
        let _ = crate::mixer_ui::take_strip_rects();
        let out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200., 640.),
                )),
                ..Default::default()
            },
            |ui| app.timeline(ui),
        );
        let rects = crate::mixer_ui::take_strip_rects();
        let rect = |id: ClipId| {
            rects
                .iter()
                .find(|(key, _)| key == &format!("timeline_clip:{}", id.0))
                .unwrap()
                .1
        };
        let origin = rect(ClipId(1)).left();
        let onset = |id| {
            let band = envelope_band_rect(rect(id), MediaKind::AudioVideo).unwrap();
            out.shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::LineSegment {
                        points: [a, b],
                        stroke,
                    } if [color::TEXT_PRIMARY, color::TEXT_PRIMARY_64].contains(&stroke.color)
                        && band.contains(*a)
                        && band.contains(*b)
                        && b.y - a.y > band.height() * 0.4 =>
                    {
                        Some(a.x - origin)
                    }
                    _ => None,
                })
                .min_by(f32::total_cmp)
        };
        if let (Some(legacy), Some(samples)) = (onset(ClipId(1)), onset(clip)) {
            break (legacy, samples);
        }
        assert!(
            Instant::now() < deadline,
            "missing waveform on the timeline: {:?}, {:?}",
            onset(ClipId(1)),
            onset(clip)
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    in1_shutdown(&mut app);
    onsets
}

#[test]
fn converted_recording_keeps_the_delay_to_picture_only_on_the_sample_track() {
    let (legacy, samples) = painted_onsets("0.2", 33_600, &[]);
    assert!(legacy < 4., "frame clip changed at {legacy}");
    assert!(
        (samples - 120.).abs() <= 2.,
        "200 ms at 600 px/s, first peak at {samples}"
    );
}

#[test]
fn ordinary_recording_starts_immediately_on_both_tracks() {
    let (legacy, samples) = painted_onsets("0", 24_000, &[]);
    assert!(
        legacy < 4. && samples < 4.,
        "frame {legacy}, sample {samples}"
    );
}

#[test]
fn split_trim_and_slip_keep_subframe_source_and_timeline_positions() {
    let (_, samples) = painted_onsets(
        "0.2",
        33_600,
        &[
            AudioEdit::Split { at: 2_400 },
            AudioEdit::Trim {
                source: 3_600..24_000,
            },
            AudioEdit::Slip {
                source_start: 5_600,
            },
        ],
    );
    // Sound starts at timeline sample 3600 + (9600 - 5600) = 7600.
    assert!((samples - 95.).abs() <= 2., "first peak at {samples}");
}
