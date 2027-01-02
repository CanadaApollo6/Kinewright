use std::{collections::BTreeMap, sync::Arc};

use kinewright_core::{
    AssetId, ClipId, CompositeId, Document, ExportCancellation, MediaKind, Operation, SpeedLine,
    TrackKind,
};

use super::*;
use crate::{
    audio::{
        AudioMixer,
        interruption_tests::{Lease, counted},
    },
    owned_io::{ManifestFonts, PlaybackInputs},
    test_support::{GeneratedMedia, single_clip_document, wav_f32},
    timeline_audio_segments,
};

const LEFT: f64 = 440.0;
const RIGHT: f64 = 1_250.0;

fn recording() -> GeneratedMedia {
    crate::initialize_ffmpeg().unwrap();
    let frames = 48_000 * 6;
    let stereo: Vec<_> = (tone(LEFT, 0.5, RATE, frames).into_iter())
        .zip(tone(RIGHT, 0.25, RATE, frames))
        .flat_map(|(left, right)| [left, right])
        .collect();
    GeneratedMedia::from_bytes("stretch", "wav", &wav_f32(&stereo, RATE, 2))
}

fn at_speed(media: &GeneratedMedia, percent: u32) -> Document {
    let asset = crate::decode::probe_path(media.path(), AssetId(1)).unwrap();
    assert_eq!(asset.kind, MediaKind::Audio);
    let mut document = single_clip_document(asset);
    document.tracks[0].kind = TrackKind::Audio;
    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: percent,
    }
    .apply(&mut document)
    .unwrap();
    document.validate().unwrap();
    document
}

fn played(document: &Document, from: i64, rate: u32) -> Vec<f32> {
    AudioMixer::open(document, TimeCode(from), rate, 2, None)
        .unwrap()
        .render_remaining()
        .unwrap()
}

fn exported(document: &Document) -> Vec<f32> {
    let settings = kinewright_core::ExportSettings {
        fps: document.fps,
        resolution: (64, 64),
        delivery_color: kinewright_core::ColorContext::sdr_rec709().delivery,
        video_codec: "libx264".to_owned(),
        audio_codec: "aac".to_owned(),
        video_bitrate: 1_000_000,
        audio_bitrate: 128_000,
        loudness_normalization: None,
        cancellation: ExportCancellation::default(),
    };
    crate::export::mix_audio(document, &settings).unwrap()
}

fn samples(document: &Document, frame: i64, rate: u32) -> usize {
    2 * usize::try_from(frame_to_samples(TimeCode(frame), rate, document.fps)).unwrap()
}

fn assert_tones(heard: &[f32], what: &str) {
    for (channel, own, other, amplitude) in [(0, LEFT, RIGHT, 0.5), (1, RIGHT, LEFT, 0.25)] {
        let heard = side(heard, channel);
        let kept = level(&heard, own) / amplitude;
        assert!((kept - 1.0).abs() < 0.06, "{what}: {kept} of {own} Hz");
        assert!(
            level(&heard, other) / amplitude < 0.03,
            "{what}: {other} Hz"
        );
    }
}

#[test]
fn playback_and_export_hear_the_same_stretched_stereo_from_any_seek() {
    let media = recording();
    for percent in [50, 200, 1_000] {
        let document = at_speed(&media, percent);
        let whole = played(&document, 0, RATE);
        assert_eq!(whole.len(), samples(&document, document.duration.0, RATE));
        assert!(whole == exported(&document), "{percent}%");
        assert_tones(&whole, &format!("{percent}%"));
        for from in [1, document.duration.0 / 3, document.duration.0 - 2] {
            let tail = played(&document, from, RATE);
            let same = tail == whole[samples(&document, from, RATE)..];
            assert!(same, "{percent}% from {from}");
        }
        let mut mixer = AudioMixer::open(&document, TimeCode::ZERO, RATE, 2, None).unwrap();
        let mut small = Vec::new();
        for size in [1, 37, 511, 960, 4_096].into_iter().cycle() {
            let Some(chunk) = mixer.mix_next(size).unwrap() else {
                break;
            };
            small.extend(chunk);
        }
        assert!(small == whole, "{percent}% in other chunks");
    }
}

#[test]
fn another_device_rate_and_a_shot_keep_the_pitch() {
    let media = recording();
    let mut document = at_speed(&media, 50);
    let heard = played(&document, 0, 44_100);
    assert!(level_at_rate(&side(&heard, 0), LEFT, 44_100) > 0.47);
    let tail = played(&document, 7, 44_100);
    assert_eq!(tail, heard[samples(&document, 7, 44_100)..]);

    let flat = exported(&document);
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shot".into(),
        clips: vec![ClipId(1)],
    }
    .apply(&mut document)
    .unwrap();
    assert_eq!(exported(&document), flat);
    assert_eq!(played(&document, 0, RATE), flat);
}

#[test]
fn trims_gain_and_mutes_apply_in_project_time() {
    let media = recording();
    let plain = at_speed(&media, 200);
    let whole = exported(&plain);
    let length = plain.duration.0;

    let mut quiet = plain.clone();
    let clip = &mut quiet.tracks[0].clips[0];
    clip.audio_gain_tenth_db = -60;
    clip.audio_fade_in_frames = TimeCode(length / 3);
    let heard = exported(&quiet);
    let gain = 10.0_f32.powf(-0.3);
    let steady = samples(&plain, length / 3 + 1, RATE);
    for (heard, whole) in heard[steady..].iter().zip(&whole[steady..]) {
        assert!((heard - whole * gain).abs() < 1e-6);
    }
    assert!(rms(&heard[..4_800]) < 0.1 * rms(&whole[..4_800]));
    assert_eq!(played(&quiet, 0, RATE), heard);

    let mut muted = plain.clone();
    muted.tracks[0].clips[0].picture_only = true;
    assert!(exported(&muted).iter().all(|sample| *sample == 0.0));

    let mut split = plain.clone();
    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(length / 2),
    }
    .apply(&mut split)
    .unwrap();
    assert_eq!(split.tracks[0].clips.len(), 2);
    let heard = exported(&split);
    assert_tones(&heard, "split");
    let steepest = |samples: &[f32]| {
        (side(samples, 0).windows(2))
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f32::max)
    };
    let (split, whole) = (steepest(&heard), steepest(&whole));
    assert!(split < 1.2 * whole, "{split} against {whole}");
}

#[test]
fn a_changed_speed_is_not_taken_for_a_gain_edit() {
    let media = recording();
    let document = at_speed(&media, 200);
    let mut mixer = AudioMixer::open(&document, TimeCode::ZERO, RATE, 2, None).unwrap();
    mixer.next_chunk().unwrap();
    let mut louder = document.clone();
    louder.tracks[0].clips[0].audio_gain_tenth_db = 30;
    assert!(mixer.update_clip_shaping(louder.timeline()));

    let curved = |bend| {
        let end = document.duration.0;
        let points = [(0, 0), (end / 2, bend), (end, end)];
        let Speed::Curve { remap, .. } = curve(&points, KeyframeInterpolation::Linear).speed else {
            unreachable!()
        };
        let mut document = document.clone();
        let clip = &mut document.tracks[0].clips[0];
        clip.source_range = remap.source_range(None).unwrap();
        clip.time_remap = Some(remap);
        clip.speed_percent = 100;
        document
    };
    let (slow, fast) = (curved(5), curved(20));
    let mut mixer = AudioMixer::open(&slow, TimeCode::ZERO, RATE, 2, None).unwrap();
    assert!(mixer.update_clip_shaping(slow.timeline()));
    assert!(!mixer.update_clip_shaping(fast.timeline()));
}

#[test]
fn a_segment_names_the_source_it_passes() {
    let media = recording();
    let document = at_speed(&media, 200);
    let asset = document.media_pool[0].duration;
    let whole = timeline_audio_segments(&document, TimeCode::ZERO..document.duration).unwrap();
    assert_eq!(whole[0].source, TimeCode::ZERO..asset);
    let part = timeline_audio_segments(&document, TimeCode(10)..TimeCode(20)).unwrap();
    assert_eq!(part[0].source, TimeCode(20)..TimeCode(40));
    let slow = at_speed(&media, 50);
    let part = timeline_audio_segments(&slow, TimeCode(11)..TimeCode(21)).unwrap();
    assert_eq!(part[0].source, TimeCode(5)..TimeCode(11));
    let reverse = curved(&media, |line| line.reverse().unwrap());
    let part = timeline_audio_segments(&reverse, TimeCode(10)..TimeCode(20)).unwrap();
    assert_eq!(
        part[0].source,
        TimeCode(asset.0 - 20)..TimeCode(asset.0 - 10)
    );
}

#[test]
fn playback_goes_on_after_an_interrupted_read() {
    let media = recording();
    let document = at_speed(&media, 200);
    let lease = Lease::default();
    let source = lease.source(media.path());
    counted(media.path(), &source);
    let inputs = PlaybackInputs::admit(
        Arc::new(document.clone()),
        BTreeMap::from([(AssetId(1), source)]),
        Arc::new(crate::LutLibrary::default()),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap();
    let play = || {
        let mut mixer =
            AudioMixer::open_with_inputs(&document, TimeCode::ZERO, RATE, 2, None, Some(&inputs))?;
        let mut heard = Vec::new();
        loop {
            match mixer.next_chunk() {
                Ok(Some(chunk)) => heard.extend(chunk),
                Ok(None) => return Ok::<_, MediaError>(heard),
                Err(MediaError::MediaReadTemporarilyUnavailable) => {}
                Err(error) => return Err(error),
            }
        }
    };
    let whole = play().unwrap();
    assert!(rms(&whole) > 0.2);
    let mut cached =
        AudioMixer::open_with_inputs(&document, TimeCode::ZERO, RATE, 2, None, Some(&inputs))
            .unwrap();
    let first = cached.next_chunk().unwrap().unwrap();
    lease.go_away(0, 1);
    assert!(matches!(
        cached.next_chunk(),
        Err(MediaError::MediaReadTemporarilyUnavailable)
    ));
    assert!(lease.was_missed());
    let resumed = cached.next_chunk().unwrap().unwrap();
    assert_eq!(resumed, whole[first.len()..first.len() + resumed.len()]);
    drop(cached);

    let mut missed = 0;
    for before in (0..).step_by(61) {
        lease.go_away(before, 2);
        let heard = play();
        if !lease.was_missed() {
            break;
        }
        missed += 1;
        assert!(heard.unwrap() == whole, "interrupted after {before}");
    }
    assert!(missed > 5, "{missed}");
}

fn curved(media: &GeneratedMedia, edit: impl Fn(&mut SpeedLine)) -> Document {
    let mut document = at_speed(media, 100);
    let mut line = SpeedLine::of(&document, &document.tracks[0].clips[0]).unwrap();
    edit(&mut line);
    Operation::SetClipTimeRemap {
        clip: ClipId(1),
        remap: line.remap(),
    }
    .apply(&mut document)
    .unwrap();
    document.validate().unwrap();
    document
}

#[test]
fn a_reversed_clip_plays_its_recording_backwards() {
    let media = recording();
    let forward = exported(&at_speed(&media, 100));
    let reversed = curved(&media, |line| line.reverse().unwrap());
    let heard = exported(&reversed);
    assert_eq!(heard.len(), forward.len());
    let turned = forward.as_chunks::<2>().0.iter().rev();
    let worst = (heard.as_chunks::<2>().0.iter().zip(turned))
        .flat_map(|(a, b)| [(a[0] - b[0]).abs(), (a[1] - b[1]).abs()])
        .fold(0.0, f32::max);
    assert!(worst < 1e-5, "{worst}");
    let from = reversed.duration.0 / 2;
    let tail = played(&reversed, from, RATE);
    assert_eq!(tail, heard[samples(&reversed, from, RATE)..]);
}

#[test]
fn compressed_sound_plays_through_a_hold_and_after_a_seek() {
    let media = recording();
    let input = media.path().to_str().unwrap();
    let arguments = ["-i", input, "-c:a", "aac", "-b:a", "256k"];
    let media = GeneratedMedia::ffmpeg("stretch", &arguments, "m4a");
    for percent in [50, 200] {
        let document = at_speed(&media, percent);
        let whole = played(&document, 0, RATE);
        assert_tones(&whole, &format!("AAC at {percent}%"));
        let from = document.duration.0 * 2 / 3;
        let tail = played(&document, from, RATE);
        let worst = (tail.iter().zip(&whole[samples(&document, from, RATE)..]))
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(worst < 1e-3, "{percent}%: {worst}");
    }
    let (at, hold) = (TimeCode(60), 45);
    let document = curved(&media, |line| assert!(line.freeze(at, hold)));
    let heard = exported(&document);
    let place = |frame| samples(&document, frame, RATE);
    assert_tones(&heard[..place(at.0 - 2)], "before the hold");
    let silence = &heard[place(at.0 + 2)..place(at.0 + hold - 2)];
    assert!(silence.iter().all(|sample| *sample == 0.0));
    assert_tones(&heard[place(at.0 + hold + 2)..], "after the hold");
}
