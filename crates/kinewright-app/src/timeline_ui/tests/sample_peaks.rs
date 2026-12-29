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

fn full_peaks(
    app: &mut KinewrightApp,
    ctx: &egui::Context,
    analysis: &dyn Analysis,
    asset: &MediaAsset,
    frames: u64,
) -> Option<Arc<crate::visual_cache::SamplePeaks>> {
    let audio = kinewright_core::SampleAudio {
        at: 0,
        source: 0..frames,
        decoded_frames: frames,
        settings: None,
    };
    app.sample_peaks(ctx, analysis, asset, &audio)
        .map(|view| view.main)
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

fn recording_document(file: &GeneratedMedia) -> Document {
    let mut doc = linked_fixture();
    let asset = &mut doc.media_pool[0];
    asset.path = file.path().to_owned();
    asset.source_fingerprint = kinewright_media::source_fingerprint(file.path()).unwrap();
    asset.duration = TimeCode(30);
    asset.resolution = Some((32, 32));
    doc
}

#[test]
fn linked_recording_shows_the_filmstrip_only_on_the_picture_track() {
    let root = TempDirectory::new("timeline-linked-recording");
    let file = recording("0");
    let mut doc = recording_document(&file);
    doc.tracks[0].clips[0].picture_only = true;
    doc.tracks[1].clips[0].audio_gain_curve = Some(Box::new(envelope_curve(&[(15, 120)])));
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let deadline = Instant::now() + Duration::from_secs(30);
    let _ = crate::mixer_ui::take_strip_rects();
    let (output, rects) = loop {
        let analysis = app.focused().analysis();
        app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
        let output = ctx.run_ui(egui::RawInput::default(), |ui| app.timeline(ui));
        let rects = crate::mixer_ui::take_strip_rects();
        if !app.visual_cache.has_pending() {
            break (output, rects);
        }
        assert!(Instant::now() < deadline, "waiting for recording artwork");
        std::thread::sleep(Duration::from_millis(10));
    };
    in1_shutdown(&mut app);
    let clip_rect = |id| {
        rects
            .iter()
            .find(|(key, _)| key == &format!("timeline_clip:{id}"))
            .unwrap()
            .1
    };
    let has_picture = |clip: egui::Rect| {
        output.shapes.iter().any(|item| {
            matches!(&item.shape, egui::Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default()
                && clip.contains(mesh.calc_bounds().center()))
        })
    };
    let sound = clip_rect(2);
    assert!(
        has_picture(clip_rect(1)),
        "missing picture on the video track"
    );
    assert!(!has_picture(sound), "filmstrip repeated on the sound track");
    let peaks = output.shapes.iter().filter(|item| {
        matches!(&item.shape, egui::Shape::LineSegment {points: [a,b], ..}
            if sound.contains(*a) && sound.contains(*b) && (a.x - b.x).abs() < 0.1 && b.y - a.y > sound.height() * 0.25)
    }).count();
    assert!(peaks > 4, "missing waveform on the sound track");
    let top = sound.top() + MEDIA_LABEL_HEIGHT + space::ONE;
    assert!(
        output.shapes.iter().any(|item| {
            matches!(&item.shape, egui::Shape::Circle(key)
                if (key.center.x - sound.center().x).abs() < 1.0 && (key.center.y - top).abs() < 0.5)
        }),
        "the +12 dB key should sit at the top of the waveform, y = {top}"
    );
}

fn painted_onsets(delay: &str, frames: u64, edits: &[AudioEdit]) -> (f32, f32) {
    let root = TempDirectory::new("timeline-sample-peaks");
    let file = recording(delay);
    let mut doc = recording_document(&file);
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
            let band = envelope_band_rect(rect(id), MediaKind::Audio).unwrap();
            out.shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::LineSegment {
                        points: [a, b],
                        stroke,
                    } if [color::TEXT_PRIMARY, SOUND.ink].contains(&stroke.color)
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
    let request = |app: &mut KinewrightApp| full_peaks(app, &ctx, analysis.as_ref(), asset, 24_000);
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
        |app: &mut KinewrightApp| full_peaks(app, &ctx, analysis.as_ref(), &asset, 288_003);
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

fn sample_document(files: &[GeneratedMedia], frames: u64) -> Document {
    let mut doc = linked_fixture();
    let mut asset = doc.media_pool.pop().unwrap();
    asset.kind = MediaKind::Audio;
    asset.resolution = None;
    asset.duration = TimeCode(i64::try_from(frames.div_ceil(1600)).unwrap());
    doc.tracks.remove(0);
    doc.tracks[0].clips.clear();
    doc.duration = TimeCode::ZERO;
    for (index, file) in files.iter().enumerate() {
        let index = u64::try_from(index).unwrap();
        asset.id = AssetId(index + 1);
        asset.path = file.path().to_owned();
        asset.source_fingerprint = kinewright_media::source_fingerprint(file.path()).unwrap();
        doc.media_pool.push(asset.clone());
        Operation::AddSampleAudio {
            track: doc.tracks[0].id,
            asset: asset.id,
            at: index * frames,
            source: 0..frames,
            decoded_frames: frames,
        }
        .apply(&mut doc)
        .unwrap();
    }
    doc.validate().unwrap();
    doc
}

fn painted_clicks(
    app: &mut KinewrightApp,
    ctx: &egui::Context,
    clip: &Clip,
    zoom: f32,
    viewport: std::ops::Range<f32>,
) -> Vec<(f32, bool, bool)> {
    let doc = Arc::clone(&app.focused().document);
    let analysis = app.focused().analysis();
    let duration = doc.clip_duration(clip).unwrap();
    let width = f32::from(u16::try_from(duration.0).unwrap()) * zoom;
    let rect = egui::Rect::from_min_size(
        egui::pos2(50., 50.),
        egui::vec2(width.max(MINIMUM_CLIP_WIDTH), 64.),
    );
    let bounds = egui::Rect::from_x_y_ranges(
        rect.left() + viewport.start..=rect.left() + viewport.end,
        rect.y_range(),
    );
    let out = ctx.run_ui(egui::RawInput::default(), |ui| {
        paint_clip(
            &ui.painter().with_clip_rect(bounds),
            TrackKind::Audio,
            app,
            analysis.as_ref(),
            &doc.media_pool[0],
            clip,
            rect,
            false,
            false,
            false,
            zoom,
            duration,
            doc.fps,
        );
    });
    let band = envelope_band_rect(rect, MediaKind::Audio).unwrap();
    out.shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::LineSegment {
                points: [a, b],
                stroke,
            } if stroke.color == SOUND.ink && b.y - a.y > band.height() * 0.25 => {
                assert!(bounds.contains(*a) && bounds.contains(*b));
                Some((
                    a.x - rect.left(),
                    a.y < band.center().y - 1.,
                    b.y > band.center().y + 1.,
                ))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn first_and_last_click_paint_at_both_zooms_after_subframe_cuts_and_slip() {
    use kinewright_media::test_support::wav_f32;
    let mut pcm = vec![0.0; 2 * 48_000];
    pcm[..2 * 48].fill(0.75);
    pcm[2 * 48_000 - 1] = -0.75;
    pcm[2 * 16_014] = -0.75;
    pcm[2 * 16_015] = 0.75;
    pcm[2 * 31_984 + 1] = -0.75;
    pcm[2 * 31_985] = 0.75;
    let file = GeneratedMedia::from_bytes("timeline-clicks", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut doc = sample_document(std::slice::from_ref(&file), 48_000);
    let full = doc.tracks[0].clips[0].clone();
    for edit in [
        AudioEdit::Trim { source: 15..15_985 },
        AudioEdit::Slip {
            source_start: 16_015,
        },
    ] {
        Operation::EditSampleAudio {
            clip: full.id,
            edit,
        }
        .apply(&mut doc)
        .unwrap();
    }
    let cut = doc.tracks[0].clips[0].clone();
    let root = TempDirectory::new("timeline-clicks");
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    let ctx = egui::Context::default();
    let _ = painted_clicks(&mut app, &ctx, &full, 20., 0.0..600.);
    drop(std::mem::take(&mut app.media_workers));
    let analysis = app.focused().analysis();
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    for (clip, frames) in [(&full, 30.), (&cut, 10.)] {
        for zoom in [20., 6.] {
            let end = frames * zoom;
            let left = painted_clicks(&mut app, &ctx, clip, zoom, 0.0..5.);
            let right = painted_clicks(&mut app, &ctx, clip, zoom, end - 5.0..end);
            assert!(
                matches!(left.as_slice(), [(x,true,false)] if *x <= 2.)
                    && matches!(right.as_slice(), [(x,false,true)] if *x >= end - 3.),
                "zoom {zoom}, {frames} frames, first {left:?}, last {right:?}"
            );
        }
    }
    assert_eq!(
        painted_clicks(&mut app, &ctx, &cut, 20., 0.0..0.75).len(),
        1
    );
    assert_eq!(
        painted_clicks(&mut app, &ctx, &cut, 20., 199.5..200.).len(),
        1
    );
    assert!(painted_clicks(&mut app, &ctx, &cut, 20., 0.75..199.5).is_empty());
    assert!(painted_clicks(&mut app, &ctx, &cut, 20., 3.25..196.5).is_empty());
    in1_shutdown(&mut app);
}

#[test]
fn thirty_three_visible_recordings_paint_and_stay_cached_across_passes() {
    use kinewright_media::test_support::wav_f32;
    let files: Vec<_> = (0..33)
        .map(|i| {
            let mut pcm = vec![0.0; 2 * 1600];
            pcm[2 * (800 + i)] = 0.75;
            GeneratedMedia::from_bytes("timeline-many", "wav", &wav_f32(&pcm, 48_000, 2))
        })
        .collect();
    let doc = sample_document(&files, 1600);
    let root = TempDirectory::new("timeline-many");
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    app.focused_mut().timeline_zoom_target = 20.;
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    for pass in 0..files.len() + 3 {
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
        if pass >= files.len() {
            let bands = crate::mixer_ui::take_strip_rects()
                .into_iter()
                .filter(|(key, _)| key.starts_with("timeline_clip:"))
                .filter_map(|(_, rect)| envelope_band_rect(rect, MediaKind::Audio))
                .collect::<Vec<_>>();
            assert_eq!(bands.len(), files.len());
            let painted = bands
                .iter()
                .filter(|band| {
                    out.shapes.iter().any(|shape| {
                        matches!(&shape.shape,
                            egui::Shape::LineSegment { points: [a,b], stroke }
                            if [color::TEXT_PRIMARY, SOUND.ink].contains(&stroke.color)
                                && band.contains(*a) && band.contains(*b)
                                && b.y - a.y > band.height() * 0.25
                        )
                    })
                })
                .count();
            assert_eq!(painted, files.len(), "paint pass {pass}");
            assert!(!app.visual_cache.has_pending(), "recordings read again");
        }
        drop(std::mem::take(&mut app.media_workers));
    }
    in1_shutdown(&mut app);
}

#[test]
fn studio_marker_edit_reuses_peaks_and_changed_recording_drops_them() {
    let fixtures = crate::studio::tests::fixtures();
    let context = &fixtures.contexts[0];
    let asset = &context.document.media_pool[0];
    let root = TempDirectory::new("timeline-studio-renewal");
    let mut retire = Retire::default();
    let mut app = offscreen(context.document.clone(), &root, &mut retire);
    let ctx = egui::Context::default();
    app.focused_mut().studio.manual_inputs = Some(context.playback_inputs().unwrap());
    let request = |app: &mut KinewrightApp, asset: &MediaAsset| {
        let analysis = app.focused().analysis();
        let hit = full_peaks(app, &ctx, analysis.as_ref(), asset, 24_000);
        drop(std::mem::take(&mut app.media_workers));
        app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
        hit.or_else(|| full_peaks(app, &ctx, analysis.as_ref(), asset, 24_000))
    };
    let before = request(&mut app, asset).unwrap();
    let mut edited = context.document.clone();
    Operation::AddMarker {
        marker: Marker {
            id: MarkerId(891),
            position: TimeCode::ZERO,
            label: "cue".into(),
            color_token: 0,
        },
    }
    .apply(&mut edited)
    .unwrap();
    let edited = Arc::new(edited);
    app.focused_mut().document = Arc::clone(&edited);
    app.focused_mut().studio.update_manual_document(edited);
    let renewed = request(&mut app, asset).unwrap();
    assert!(
        Arc::ptr_eq(&before, &renewed),
        "marker edit reread the recording"
    );
    let changed = &fixtures.contexts[1];
    app.focused_mut().document = Arc::new(changed.document.clone());
    app.focused_mut().studio.manual_inputs = Some(changed.playback_inputs().unwrap());
    let other = &changed.document.media_pool[0];
    assert_eq!(other.id, asset.id);
    assert_ne!(other.source_fingerprint, asset.source_fingerprint);
    assert!(request(&mut app, asset).is_none());
    let replacement = request(&mut app, other).unwrap();
    assert!(!Arc::ptr_eq(&before, &replacement));
    in1_shutdown(&mut app);
}

#[test]
fn invalidating_a_slow_legacy_read_does_not_stack_workers() {
    use kinewright_media::test_support::wav_f32;
    let file = GeneratedMedia::from_bytes("timeline-slow", "wav", &wav_f32(&[0.; 3200], 48_000, 2));
    let doc = sample_document(std::slice::from_ref(&file), 1600);
    let asset = doc.media_pool[0].clone();
    let root = TempDirectory::new("timeline-slow");
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    let ctx = egui::Context::default();
    let analysis = app.focused().analysis();
    let grant = app.focused().legacy_media().unwrap();
    let hold = grant.hold_work();
    let request = |app: &mut KinewrightApp| full_peaks(app, &ctx, analysis.as_ref(), &asset, 1600);
    assert!(request(&mut app).is_none());
    hold.wait(1);
    for _ in 0..5 {
        app.visual_cache.invalidate_path(&asset.path);
        assert!(request(&mut app).is_none());
    }
    let workers = app.media_workers.len();
    drop(hold);
    drop(std::mem::take(&mut app.media_workers));
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    assert_eq!(workers, 1, "only one recording may be in flight");
    assert_eq!(
        grant.locator_opens(),
        0,
        "cancelled jobs must skip the decoder"
    );
    assert!(request(&mut app).is_none());
    drop(std::mem::take(&mut app.media_workers));
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    assert!(request(&mut app).is_some());
    in1_shutdown(&mut app);
}

#[test]
fn coarsened_recording_paints_only_the_clicks_inside_the_cut() {
    use kinewright_media::test_support::wav_f32;
    const FRAMES: usize = 12_582_912;
    let mut head = [0_i16; 960];
    head[47] = -32_767;
    head[48..96].fill(28_000);
    head[847] = -28_000;
    head[848] = 32_767;
    let mut pcm = vec![0.; FRAMES];
    for (out, sample) in pcm.iter_mut().zip(head) {
        *out = f32::from(sample) / 32768.;
    }
    let file = GeneratedMedia::from_bytes("timeline-pressure", "wav", &wav_f32(&pcm, 48_000, 1));
    let frames = u64::try_from(FRAMES).unwrap();
    let mut doc = sample_document(std::slice::from_ref(&file), frames);
    let track = doc.tracks[0].id;
    let clip = doc.tracks[0].clips[0].id;
    for edit in [
        AudioEdit::Trim { source: 48..848 },
        AudioEdit::Move { track, at: 800 },
    ] {
        Operation::EditSampleAudio { clip, edit }
            .apply(&mut doc)
            .unwrap();
    }
    let clip = doc.tracks[0].clips[0].clone();
    let asset = doc.media_pool[0].clone();
    let root = TempDirectory::new("timeline-pressure");
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    let ctx = egui::Context::default();
    let analysis = app.focused().analysis();
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    app.visual_cache.pin_long_recordings(&asset, frames, &head);
    let _ = painted_clicks(&mut app, &ctx, &clip, 20., 0.0..20.);
    drop(std::mem::take(&mut app.media_workers));
    app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    let separate = [(10., true, false), (17., false, true)];
    let combined = [(3., true, true)];
    for (zoom, expected) in [
        (20., &separate[..]),
        (6., &combined[..]),
        (20., &separate[..]),
    ] {
        let clicks = painted_clicks(&mut app, &ctx, &clip, zoom, 0.0..zoom);
        assert_eq!(clicks, expected, "zoom {zoom}");
        assert!(!app.visual_cache.has_pending());
    }
    in1_shutdown(&mut app);
}

#[test]
fn long_split_and_slip_share_the_interior_and_read_only_the_missing_ends() {
    use kinewright_media::test_support::wav_f32;

    let mut pcm = vec![0.; 2 * 600_000];
    for (at, value) in [
        (0, -1.),
        (1, 0.75),
        (10, -1.),
        (11, 0.75),
        (300_001, 0.75),
        (300_002, -0.75),
        (300_011, -0.75),
        (300_012, 1.),
        (590_002, -0.75),
        (590_003, 1.),
    ] {
        pcm[2 * at] = value;
    }
    let file = GeneratedMedia::from_bytes("timeline-split", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut doc = sample_document(std::slice::from_ref(&file), 600_000);
    let clip = doc.tracks[0].clips[0].id;
    let edit = |doc: &mut Document, edit| {
        Operation::EditSampleAudio { clip, edit }
            .apply(doc)
            .unwrap();
    };
    edit(&mut doc, AudioEdit::Trim { source: 1..590_003 });
    let original = doc.tracks[0].clips[0].clone();
    edit(&mut doc, AudioEdit::Split { at: 300_002 });
    let left = doc.tracks[0].clips[0].clone();
    let right = doc.tracks[0].clips[1].clone();
    edit(&mut doc, AudioEdit::Slip { source_start: 11 });
    let slipped = doc.tracks[0].clips[0].clone();
    let asset = doc.media_pool[0].clone();
    let root = TempDirectory::new("timeline-split");
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    let ctx = egui::Context::default();
    let analysis = app.focused().analysis();
    let mut overview = None;
    for (clip, first_positive, last_positive, reads) in [
        (&original, true, false, 1),
        (&left, true, true, 1),
        (&right, false, false, 1),
        (&slipped, true, false, 2),
        (&slipped, true, false, 0),
    ] {
        let audio = clip.sample_audio().unwrap();
        let request =
            |app: &mut KinewrightApp| app.sample_peaks(&ctx, analysis.as_ref(), &asset, audio);
        for _ in 0..reads {
            let _ = request(&mut app);
            let _ = request(&mut app);
            assert_eq!(app.media_workers.len(), 1);
            drop(std::mem::take(&mut app.media_workers));
            app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
        }
        let view = request(&mut app).unwrap();
        assert!(!app.visual_cache.has_pending());
        assert!(Arc::ptr_eq(
            overview.get_or_insert_with(|| Arc::clone(&view.main)),
            &view.main
        ));
        for (at, positive) in [
            (audio.source.start, first_positive),
            (audio.source.end - 1, last_positive),
        ] {
            let peak = view.peak(audio, at..at + 1).unwrap();
            assert_eq!(
                (peak.maximum > 24_000, peak.minimum < -24_000),
                (positive, !positive),
                "sample {at}"
            );
        }
    }
    in1_shutdown(&mut app);
}

#[test]
fn a_trim_reads_its_opening_once_even_if_the_edge_reservation_merges_overview_peaks() {
    use kinewright_media::test_support::wav_f32;

    let mut pcm = vec![0.; 524_288 * 2];
    pcm[..8].copy_from_slice(&[-1., 1., 0.75, 0., 0., 0., 0., -0.5]);
    let file = GeneratedMedia::from_bytes("timeline-edge", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut doc = sample_document(std::slice::from_ref(&file), 524_288);
    let original = doc.tracks[0].clips[0].clone();
    Operation::EditSampleAudio {
        clip: original.id,
        edit: AudioEdit::Trim { source: 1..524_288 },
    }
    .apply(&mut doc)
    .unwrap();
    let trimmed = doc.tracks[0].clips[0].clone();
    let asset = doc.media_pool[0].clone();
    let root = TempDirectory::new("timeline-edge");
    let mut retire = Retire::default();
    let mut app = offscreen(doc, &root, &mut retire);
    let ctx = egui::Context::default();
    let analysis = app.focused().analysis();
    for clip in [&original, &trimmed] {
        let audio = clip.sample_audio().unwrap();
        let _ = app.sample_peaks(&ctx, analysis.as_ref(), &asset, audio);
        assert_eq!(app.media_workers.len(), 1);
        drop(std::mem::take(&mut app.media_workers));
        app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
    }
    let audio = trimmed.sample_audio().unwrap();
    let view = app
        .sample_peaks(&ctx, analysis.as_ref(), &asset, audio)
        .unwrap();
    assert!(
        app.media_workers.is_empty(),
        "opening read repeated after merge"
    );
    let inside = view.peak(audio, 1..4).unwrap();
    assert_eq!((inside.minimum, inside.maximum), (-16_384, 24_576));
    assert!(view.peak(audio, 0..1).is_none());
    in1_shutdown(&mut app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_renewal_waits_for_the_owner_off_paint_and_discards_a_refusal() {
        use kinewright_core::{MediaError, MediaSourceOrigin};
        use kinewright_media::owned_io::ReadAuthority;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let fixtures = crate::studio::tests::fixtures();
        let context = &fixtures.contexts[0];
        let asset = &context.document.media_pool[0];
        let root = TempDirectory::new("timeline-studio-check");
        let mut retire = Retire::default();
        let mut app = offscreen(context.document.clone(), &root, &mut retire);
        let ctx = egui::Context::default();
        let admitted = context.playback_inputs().unwrap();
        let weak = Arc::downgrade(&admitted);
        app.focused_mut().studio.manual_inputs = Some(admitted);
        let request = |app: &mut KinewrightApp| {
            full_peaks(app, &ctx, app.focused().analysis().as_ref(), asset, 24_000)
        };
        assert!(request(&mut app).is_none());
        drop(std::mem::take(&mut app.media_workers));
        let analysis = app.focused().analysis();
        app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
        let peaks = request(&mut app).unwrap();
        drop(analysis);

        let origin = MediaSourceOrigin::new_project();
        let (started, waiting) = crossbeam_channel::bounded(1);
        let (release, resume) = crossbeam_channel::bounded(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let checked = Arc::clone(&calls);
        let paint = std::thread::current().id();
        let authority = ReadAuthority::new(
            origin.legacy_media().unwrap(),
            "timeline-renewal".into(),
            Arc::new(move || {
                if std::thread::current().id() == paint {
                    checked.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                started.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(30)).unwrap();
                Err(MediaError::MediaAdmissionRequired)
            }),
        );
        let replacement = context
            .playback_inputs()
            .unwrap()
            .with_document(Arc::clone(&app.focused().document))
            .unwrap()
            .with_read_authority(authority)
            .unwrap();
        app.focused_mut().studio.manual_inputs = Some(Arc::new(replacement));
        assert!(weak.upgrade().is_none());
        calls.store(0, Ordering::Relaxed);
        assert!(request(&mut app).is_none());
        waiting.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(request(&mut app).is_none());
        release.send(()).unwrap();
        drop(std::mem::take(&mut app.media_workers));
        let analysis = app.focused().analysis();
        app.visual_cache.poll_scoped(&ctx, analysis.as_ref());
        assert!(request(&mut app).is_none());
        assert!(!app.visual_cache.has_pending());
        assert_eq!(Arc::strong_count(&peaks), 1);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        in1_shutdown(&mut app);
    }
}
