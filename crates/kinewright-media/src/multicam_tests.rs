//! From generated recordings to rendered cuts: sync by sound, put the set on
//! the timeline, switch ten times, and read the frame numbers off the picture.

use kinewright_core::{
    AngleChange, AssetId, Document, ExportCancellation, FrameRounding, MediaAsset, MediaError,
    MediaKind, Operation, Rational, SoundMatch, SyncGroup, SyncGroupId, SyncGroupMember, TimeCode,
    TrackKind, angles_at, apply_batch, map_frames_with_rounding, place_synced_set,
    plan_angle_switch,
};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    multicam_fixtures::{COUNTER_SIZE, Event, Recorder, camera, counter, sound},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    sound_match::match_recordings,
    test_support::GeneratedMedia,
};

struct Take {
    name: &'static str,
    recorder: Recorder,
    fps: Rational,
    media: GeneratedMedia,
}

fn rate(numerator: u32, denominator: u32) -> Rational {
    Rational::new(numerator, denominator).unwrap()
}

fn probed(take: &Take, id: u64) -> MediaAsset {
    let mut asset = crate::decode::probe_path(take.media.path(), AssetId(id)).unwrap();
    asset.name = take.name.to_owned();
    asset
}

/// A recorder that runs throughout and three cameras: one starts first, one
/// starts late and stops early, and each has its own frame rate.
fn takes(event: &Event) -> Vec<Take> {
    let take = |name, recorder: Recorder, fps, shade| Take {
        name,
        media: camera(name, event, &recorder, fps, shade),
        recorder,
        fps,
    };
    let recorder = Recorder::new(2.0, 40.0);
    vec![
        Take {
            name: "recorder",
            media: sound("recorder", event, &recorder),
            recorder,
            fps: rate(30, 1),
        },
        take(
            "wide",
            Recorder::new(1.31, 41.0).far(0.012).noisy(0.01),
            rate(30, 1),
            60,
        ),
        take(
            "close",
            Recorder::new(6.777, 24.0).quiet(0.2),
            rate(25, 1),
            120,
        ),
        take(
            "guest",
            Recorder::new(0.42, 39.0).noisy(0.02),
            rate(60, 1),
            190,
        ),
    ]
}

fn sync(takes: &[Take], assets: &[MediaAsset], project: Rational) -> SyncGroup {
    let cancellation = ExportCancellation::default();
    let found = match_recordings(&assets[0], &assets[1..], &cancellation).unwrap();
    let mut members = vec![SyncGroupMember {
        asset: assets[0].id,
        offset: TimeCode::ZERO,
        angle_name: takes[0].name.into(),
    }];
    for ((take, asset), found) in takes[1..].iter().zip(&assets[1..]).zip(found) {
        let SoundMatch::Matched(offset) = found else {
            panic!("{}: {found:?}", take.name);
        };
        let truth = take.recorder.start - takes[0].recorder.start;
        #[allow(clippy::cast_precision_loss, reason = "a few seconds")]
        let error = offset.offset_microseconds as f64 / 1_000.0 - truth * 1_000.0;
        println!(
            "{:<6} true offset {truth:+.3} s, measured error {error:+.1} ms, {} frames, \
             {}% clear of the next best, {} ms shared, drift {} us",
            take.name,
            offset.frames(project),
            offset.confidence_basis_points / 100,
            offset.overlap_milliseconds,
            offset.drift_microseconds,
        );
        assert!(
            (error + take.recorder.delay * 1_000.0).abs() < 8.0,
            "{}: {error} ms",
            take.name
        );
        members.push(SyncGroupMember {
            asset: asset.id,
            offset: offset.frames(project),
            angle_name: take.name.into(),
        });
    }
    SyncGroup {
        id: SyncGroupId(1),
        name: "Event".into(),
        members,
    }
}

fn project(takes: &[Take]) -> Document {
    let fps = rate(30, 1);
    let assets: Vec<_> = (1..)
        .zip(takes)
        .map(|(id, take)| probed(take, id))
        .collect();
    let group = sync(takes, &assets, fps);
    let mut document = Document {
        fps,
        resolution: COUNTER_SIZE,
        media_pool: assets,
        ..Document::default()
    };
    Operation::UpsertSyncGroup { sync_group: group }
        .apply(&mut document)
        .unwrap();
    let operations = place_synced_set(
        &document,
        SyncGroupId(1),
        AssetId(2),
        AssetId(1),
        TimeCode::ZERO,
    )
    .unwrap();
    apply_batch(&mut document, &operations).unwrap();
    document
}

/// The source frame a clip shows, worked out here from its stored numbers.
fn expected_frame(document: &Document, at: i64) -> (AssetId, i64) {
    let clip = document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .find(|clip| {
            let end = clip.timeline_start.0 + document.clip_duration(clip).unwrap().0;
            (clip.timeline_start.0..end).contains(&at)
        })
        .expect("a picture");
    let asset = document.asset(clip.asset).unwrap();
    let into = map_frames_with_rounding(
        TimeCode(at - clip.timeline_start.0),
        document.fps,
        asset.fps,
        FrameRounding::Floor,
    )
    .unwrap();
    (clip.asset, clip.source_range.start.0 + into.0)
}

#[test]
fn synced_cameras_show_the_right_frame_after_ten_switches() {
    let event = Event::talk(7, 45.0);
    let takes = takes(&event);
    let mut document = project(&takes);
    let sounds = document.tracks[1].clone();
    assert_eq!(sounds.kind, TrackKind::Audio);

    let late = angles_at(&document, TimeCode(100)).unwrap();
    assert_eq!(late.angles[1].name, "close");
    assert_eq!(late.angles[1].source_at, None, "it has not started yet");
    assert!(plan_angle_switch(&document, TimeCode(100), 2, AngleChange::CutHere).is_err());

    for (at, number) in [
        (47, 3),
        (190, 2),
        (263, 1),
        (331, 3),
        (412, 2),
        (500, 1),
        (587, 2),
        (640, 3),
        (733, 2),
        (801, 1),
    ] {
        let plan =
            plan_angle_switch(&document, TimeCode(at), number, AngleChange::CutHere).unwrap();
        apply_batch(&mut document, &plan.operations).unwrap();
    }
    assert_eq!(document.tracks[1], sounds, "the sound was never touched");

    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let first_picture = document.tracks[0].clips[0].timeline_start.0;
    let mut seen = 0;
    let mut worst = 0.0_f64;
    for clip in document.tracks[0].clips.clone() {
        let start = clip.timeline_start.0;
        let length = document.clip_duration(&clip).unwrap().0;
        for at in [start, start + 1, start + length / 2, start + length - 1] {
            let frame = renderer
                .render(
                    &document,
                    TimeCode(at),
                    COUNTER_SIZE,
                    RenderScale::FullResolution,
                    DecodeStrategy::Seek,
                )
                .unwrap();
            let shown = i64::from(counter(frame.width, frame.height, &frame.rgba));
            let (asset, expected) = expected_frame(&document, at);
            assert_eq!(shown, expected, "clip {} at {at}", clip.id);
            // And against the event itself, from when each recorder started.
            let take = &takes[usize::try_from(asset.0).unwrap() - 1];
            let rate = f64::from(take.fps.numerator()) / f64::from(take.fps.denominator());
            #[allow(clippy::cast_precision_loss, reason = "a short timeline")]
            let moment = (at - sound_start(&document)) as f64 / 30.0 + takes[0].recorder.start;
            #[allow(clippy::cast_precision_loss, reason = "a short recording")]
            let error = (shown as f64 + 0.5) / rate - (moment + 0.5 / 30.0 - take.recorder.start);
            worst = worst.max(error.abs());
            seen += 1;
        }
    }
    println!(
        "{seen} rendered frames from {} shots, first picture at {first_picture}; \
         worst distance from the true moment {:.1} ms",
        document.tracks[0].clips.len(),
        worst * 1_000.0
    );
    assert!(worst < 0.06, "{worst}");
}

fn sound_start(document: &Document) -> i64 {
    document.tracks[1].clips[0].timeline_start.0
}

#[test]
fn unrelated_and_drifting_cameras_are_refused_from_their_files() {
    let event = Event::talk(8, 40.0);
    let recorder = Recorder::new(0.0, 36.0);
    let reference = Take {
        name: "recorder",
        media: sound("refusal-reference", &event, &recorder),
        recorder,
        fps: rate(30, 1),
    };
    let elsewhere = Recorder::new(0.0, 30.0);
    let fast = Recorder::new(1.0, 34.0).clock(1.004);
    let others = [
        Take {
            name: "another event",
            media: camera(
                "elsewhere",
                &Event::talk(99, 40.0),
                &elsewhere,
                rate(24, 1),
                90,
            ),
            recorder: elsewhere,
            fps: rate(24, 1),
        },
        Take {
            name: "a fast clock",
            media: camera("fast", &event, &fast, rate(30, 1), 90),
            recorder: fast,
            fps: rate(30, 1),
        },
    ];
    let assets: Vec<_> = (2..)
        .zip(&others)
        .map(|(id, take)| probed(take, id))
        .collect();
    let found = match_recordings(
        &probed(&reference, 1),
        &assets,
        &ExportCancellation::default(),
    )
    .unwrap();
    for (take, found) in others.iter().zip(&found) {
        println!("{:<14} {found:?}: {:?}", take.name, found.refusal());
    }
    assert_eq!(found[0], SoundMatch::Unclear);
    assert!(matches!(found[1], SoundMatch::Drifts(_)), "{:?}", found[1]);
}

/// A file can give every packet the same time, and then the decoder never sees
/// the end it was given.
#[test]
fn a_file_that_plays_past_its_stated_end_is_heard_up_to_it() {
    let media = GeneratedMedia::ffmpeg(
        "sync-repeated-times",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=8",
            "-af",
            "asetpts=0",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let recording = |duration| MediaAsset {
        remote_locator: None,
        id: AssetId(1),
        path: media.path().to_path_buf(),
        name: "recording".into(),
        duration: TimeCode(duration),
        fps: rate(30, 1),
        kind: MediaKind::Audio,
        resolution: None,
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    let cancellation = ExportCancellation::default();
    // Two seconds are too few to match. All eight would not be.
    let short = recording(60);
    let found = match_recordings(&short, std::slice::from_ref(&short), &cancellation).unwrap();
    assert_eq!(found, [SoundMatch::TooShort]);
    let long = recording(6 * 3_600 * 30);
    let found = match_recordings(&long, std::slice::from_ref(&short), &cancellation).unwrap();
    assert_eq!(found, [SoundMatch::TooLong]);
}

/// On a slow drive, opening a long recording can take a while.
#[test]
fn a_match_stops_while_a_recording_is_being_opened() {
    use crate::decode::interrupt_seam::{Mode, arm, disarm, interrupts, poke, wait_entered};
    use std::time::Duration;

    let media = GeneratedMedia::ffmpeg(
        "multicam-stop-opening",
        &["-f", "lavfi", "-i", "sine=sample_rate=48000", "-t", "5"],
        "wav",
    );
    let recording = crate::decode::probe_path(media.path(), AssetId(1)).unwrap();
    let cancellation = ExportCancellation::default();
    arm(media.path(), Mode::Interruptible);
    let (entered, found) = std::thread::scope(|scope| {
        let others = std::slice::from_ref(&recording);
        let matching = scope.spawn(|| match_recordings(&recording, others, &cancellation));
        let entered = wait_entered(media.path(), Duration::from_secs(20));
        cancellation.cancel();
        poke();
        (entered, matching.join().unwrap())
    });
    let ended = interrupts(media.path());
    disarm(media.path());
    assert!(entered, "opening can be stopped");
    assert!(ended > 0, "the open is what ended");
    assert_eq!(found.unwrap_err(), MediaError::Cancelled);
}

#[test]
fn a_cancelled_reader_opens_no_recording() {
    let open = |cancellation: &ExportCancellation| {
        let path = std::path::Path::new("no-such-recording.wav");
        crate::audio::AudioDecoder::open_cancellable(path, 8_000, 1, 0..100, None, cancellation)
            .err()
    };
    let cancellation = ExportCancellation::default();
    assert!(matches!(open(&cancellation), Some(MediaError::Backend(_))));
    cancellation.cancel();
    assert_eq!(open(&cancellation), Some(MediaError::Cancelled));
}

/// The recording is not there, so opening it first would end another way.
#[test]
fn a_cancelled_match_opens_no_recording() {
    let gone = [MediaAsset {
        remote_locator: None,
        id: AssetId(1),
        path: "no-such-recording.wav".into(),
        name: "recording".into(),
        duration: TimeCode(300),
        fps: rate(30, 1),
        kind: MediaKind::Audio,
        resolution: None,
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }];
    let cancellation = ExportCancellation::default();
    let missing = match_recordings(&gone[0], &gone, &cancellation).unwrap_err();
    assert!(!matches!(missing, MediaError::Cancelled), "{missing}");
    cancellation.cancel();
    let stopped = match_recordings(&gone[0], &gone, &cancellation).unwrap_err();
    assert!(matches!(stopped, MediaError::Cancelled), "{stopped}");
}
