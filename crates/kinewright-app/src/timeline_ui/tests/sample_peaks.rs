use std::time::{Duration, Instant};

use super::*;
use crate::{
    app::in1_tests::{in1_harness_with_engine, in1_shutdown},
    studio::tests::Retire,
};
use kinewright_core::AudioEdit;
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, TempDirectory},
};

fn offscreen(doc: Document, root: &TempDirectory, retire: &mut Retire) -> KinewrightApp {
    let engine = FfmpegMediaEngine::new_with_paced_test_audio(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.path("engine"),
    )
    .unwrap();
    let (app, engine) = in1_harness_with_engine(doc, Arc::new(engine));
    retire.arm(&engine);
    app
}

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
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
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

#[test]
fn studio_peaks_require_the_current_grant_and_never_consult_the_owner_on_paint() {
    use kinewright_core::MediaSourceOrigin;
    use kinewright_media::owned_io::ReadAuthority;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fixtures = crate::studio::tests::fixtures();
    let context = &fixtures.contexts[0];
    let root = TempDirectory::new("timeline-certified-peaks");
    let mut retire = Retire::default();
    let mut app = offscreen(context.document.clone(), &root, &mut retire);
    let asset = &context.document.media_pool[0];
    assert_ne!(
        asset.source_fingerprint,
        kinewright_media::source_fingerprint(&asset.path).unwrap()
    );
    let origin = MediaSourceOrigin::new_project();
    let checks = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let checked = Arc::clone(&checks);
    let paint = std::thread::current().id();
    let authority = ReadAuthority::new(
        origin.legacy_media().unwrap(),
        "Timeline".into(),
        Arc::new(move || {
            let thread = usize::from(std::thread::current().id() != paint);
            checked[thread].fetch_add(1, Ordering::Relaxed);
            Ok(())
        }),
    );
    let inputs = context
        .playback_inputs()
        .unwrap()
        .with_document(Arc::clone(&app.focused().document))
        .unwrap()
        .with_read_authority(authority)
        .unwrap();
    app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
    checks[0].store(0, Ordering::Relaxed);
    let ctx = egui::Context::default();
    let analysis = app.focused().analysis();
    let request =
        |app: &mut KinewrightApp| app.sample_peaks(&ctx, analysis.as_ref(), asset, 24_000);
    assert!(request(&mut app).is_none());
    drop(std::mem::take(&mut app.media_workers));
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    let peaks = request(&mut app).expect("read the certified source despite the replaced locator");
    assert!(checks[1].load(Ordering::Relaxed) > 0);
    assert!(Arc::ptr_eq(&peaks, &request(&mut app).unwrap()));
    assert_eq!(checks[0].load(Ordering::Relaxed), 0);
    origin.revoke_legacy_media();
    assert!(request(&mut app).is_none());
    in1_shutdown(&mut app);
}

#[test]
fn invalidation_discards_a_late_read_and_a_new_read_keeps_the_partial_last_frame() {
    use kinewright_core::SampleAudio;
    use kinewright_media::test_support::wav_f32;
    let mut pcm = vec![0.0; 2 * 288_003];
    pcm[2 * 288_002 + 1] = -0.75;
    let file = GeneratedMedia::from_bytes("timeline-tail", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut doc = linked_fixture();
    doc.tracks.remove(0);
    doc.tracks[0].clips[0].link = None;
    let asset = &mut doc.media_pool[0];
    asset.kind = MediaKind::Audio;
    asset.resolution = None;
    asset.path = file.path().to_owned();
    asset.source_fingerprint = kinewright_media::source_fingerprint(file.path()).unwrap();
    asset.duration = TimeCode(181);
    let asset = asset.clone();
    let root = TempDirectory::new("timeline-tail-peaks");
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    let ctx = egui::Context::default();
    let analysis = app.focused().analysis();
    let request =
        |app: &mut KinewrightApp| app.sample_peaks(&ctx, analysis.as_ref(), &asset, 288_003);
    assert!(request(&mut app).is_none());
    drop(std::mem::take(&mut app.media_workers));
    app.visual_cache.block_path(&asset.path);
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    assert!(request(&mut app).is_none());
    assert!(!app.visual_cache.has_pending());
    app.visual_cache.invalidate_and_unblock_path(&asset.path);
    assert!(request(&mut app).is_none());
    drop(std::mem::take(&mut app.media_workers));
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    let peaks = request(&mut app).unwrap();
    let audio = SampleAudio {
        at: 0,
        source: 288_000..288_003,
        decoded_frames: 288_003,
        settings: None,
    };
    assert_eq!(peaks.peak(&audio, 288_000..288_002).unwrap().minimum, 0);
    assert!(peaks.peak(&audio, 288_002..288_003).unwrap().minimum < -24000);
    in1_shutdown(&mut app);
}
