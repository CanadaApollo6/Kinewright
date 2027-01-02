//! MO3: what a composite shot plays.
//!
//! The rule under test: a shot sounds as its tracks would have on the
//! timeline. Flat and grouped mixes are subtracted, exported and played live
//! from several places, so a level, delay or cue error of any kind shows up.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use kinewright_core::{
    AssetId, AudioBus, AudioBusId, AudioMaster, AutomationCurve, BlendMode, Clip, ClipContent,
    ClipId, CompositeId, Document, ExportCancellation, ExportSettings, Keyframe,
    KeyframeInterpolation, MediaAsset, MediaError, MediaKind, Operation, Rational, TimeCode, Track,
    TrackId, TrackKind, TrackMix,
};

use crate::{
    audio::{AudioMixer, MixerSetup},
    clock::frame_to_samples,
    mo2_fixtures::{clip, effect},
    test_support::{GeneratedMedia, wav_f32},
    timeline::sound_segments,
};

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// Two float mixes of the same samples in a different order of addition.
const NULL: f32 = 1.0e-6;

fn fps(num: u32, den: u32) -> Rational {
    Rational::new(num, den).unwrap()
}

/// Four seconds of noise. A shifted, dropped or doubled copy never cancels.
fn noise(label: &str, mut seed: u32) -> GeneratedMedia {
    let samples: Vec<f32> = (0..RATE as usize * 4 * CHANNELS)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            #[allow(clippy::cast_precision_loss)]
            let unit = seed as f32 / u32::MAX as f32;
            (unit - 0.5) * 0.4
        })
        .collect();
    GeneratedMedia::from_bytes(label, "wav", &wav_f32(&samples, RATE, 2))
}

struct Fixture {
    _media: [GeneratedMedia; 3],
    document: Document,
}

fn sound(id: u64, asset: u64, source: std::ops::Range<i64>, at: i64) -> Clip {
    Clip {
        asset: AssetId(asset),
        source_range: TimeCode(source.start)..TimeCode(source.end),
        timeline_start: TimeCode(at),
        ..clip(id, ClipContent::Media, BlendMode::Normal, vec![])
    }
}

/// A picture track with sound of its own (clip 1), and two audio tracks: a
/// trimmed, faded clip and a later one (2, 3), and one with a gain curve (4).
fn fixture() -> Fixture {
    let _ = crate::initialize_ffmpeg();
    let media = [
        noise("mo3-voice", 0x1234_5678),
        noise("mo3-music", 0x9E37_79B9),
        noise("mo3-room", 0x0BAD_CAFE),
    ];
    let rate = fps(30, 1);
    let asset = |index: usize, kind, resolution| MediaAsset {
        remote_locator: None,
        id: AssetId(index as u64 + 1),
        path: media[index].path().to_path_buf(),
        name: format!("noise {index}"),
        duration: TimeCode(120),
        fps: rate,
        kind,
        resolution,
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    let track = |id, kind, clips| Track {
        id: TrackId(id),
        kind,
        name: None,
        sync_lock: true,
        clips,
    };
    let faded = Clip {
        audio_fade_in_frames: TimeCode(6),
        audio_fade_out_frames: TimeCode(9),
        audio_gain_tenth_db: -35,
        ..sound(2, 2, 7..47, 12)
    };
    let mut curved = sound(4, 3, 0..70, 10);
    curved.audio_gain_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes: [(0, -120), (30, 20), (69, -60)]
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .to_vec(),
    }));
    let document = Document {
        fps: rate,
        resolution: (64, 64),
        duration: TimeCode(80),
        media_pool: vec![
            asset(0, MediaKind::AudioVideo, Some((64, 64))),
            asset(1, MediaKind::Audio, None),
            asset(2, MediaKind::Audio, None),
        ],
        tracks: vec![
            track(1, TrackKind::Video, vec![sound(1, 1, 3..63, 10)]),
            track(2, TrackKind::Audio, vec![faded, sound(3, 2, 60..80, 55)]),
            track(3, TrackKind::Audio, vec![curved]),
        ],
        ..Document::default()
    };
    document.validate().expect("a valid document");
    Fixture {
        _media: media,
        document,
    }
}

fn applied(document: &Document, operations: &[Operation]) -> Document {
    let mut edited = document.clone();
    for operation in operations {
        operation.apply(&mut edited).expect("the edit applies");
    }
    edited.validate().expect("a valid document");
    edited
}

fn grouped(document: &Document, id: u64, clips: &[u64]) -> Document {
    let make = Operation::MakeComposite {
        composite: CompositeId(id),
        name: format!("Shot {id}"),
        clips: clips.iter().copied().map(ClipId).collect(),
    };
    applied(document, &[make])
}

/// The clips showing shot `id` on this timeline.
fn shown(document: &Document, id: u64) -> Vec<ClipId> {
    (document.tracks.iter())
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.content == ClipContent::Composite(CompositeId(id)))
        .map(|clip| clip.id)
        .collect()
}

fn on_clips(document: &mut Document, ids: &[ClipId], edit: impl Fn(&mut Clip)) {
    (document.tracks.iter_mut())
        .flat_map(|track| &mut track.clips)
        .filter(|clip| ids.contains(&clip.id))
        .for_each(edit);
    document.duration = (document.tracks.iter())
        .flat_map(|track| &track.clips)
        .map(|clip| TimeCode(clip.timeline_start.0 + document.clip_duration(clip).unwrap().0))
        .max()
        .unwrap();
    document.validate().expect("a valid document");
}

fn exported(document: &Document) -> Vec<f32> {
    let settings = ExportSettings {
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
    crate::export::mix_audio(document, &settings).expect("the mix renders")
}

fn mixer(document: &Document, from: i64) -> AudioMixer {
    AudioMixer::open(document, TimeCode(from), RATE, 2, None).expect("the mixer opens")
}

fn played(document: &Document, from: i64) -> Vec<f32> {
    mixer(document, from).render_remaining().expect("it plays")
}

fn sample(document: &Document, at: i64) -> usize {
    let frames = frame_to_samples(TimeCode(at), RATE, document.fps);
    usize::try_from(frames).unwrap() * CHANNELS
}

fn worst(actual: &[f32], expected: &[f32]) -> f32 {
    assert_eq!(actual.len(), expected.len());
    (actual.iter().zip(expected))
        .map(|(actual, expected)| (actual - expected).abs())
        .fold(0.0, f32::max)
}

fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0, |peak, sample| peak.max(sample.abs()))
}

/// `actual` cancels against `expected`, exported and played from every cue.
fn assert_null(label: &str, actual: &Document, expected: &Document, cues: &[i64], limit: f32) {
    let flat = exported(expected);
    assert!(peak(&flat) > 0.05, "{label}: there is something to compare");
    let export = worst(&exported(actual), &flat);
    println!("MO3_SOUND {label};export={export:e}");
    assert!(export <= limit, "{label} exported: {export}");
    for &cue in cues {
        let live = worst(&played(actual, cue), &flat[sample(expected, cue)..]);
        println!("MO3_SOUND {label};cue={cue};live={live:e}");
        assert!(live <= limit, "{label} played from {cue}: {live}");
    }
}

fn mixed(track: u64, gain_tenth_db: i32, pan_percent: i32) -> TrackMix {
    TrackMix {
        gain_tenth_db,
        pan_percent,
        ..TrackMix::neutral(TrackId(track))
    }
}

/// Picture sound and both audio tracks, each at its own level: grouped whole,
/// in part and in shots within shots, they cancel against the flat mix.
#[test]
fn mo3_a_shot_sounds_as_its_tracks_did_flat() {
    let mut fixture = fixture();
    let flat = &mut fixture.document;
    flat.audio_mix.tracks = vec![mixed(2, -60, -30), mixed(3, 20, 45)];
    flat.validate().unwrap();

    let whole = grouped(flat, 1, &[1, 2, 3, 4]);
    assert_eq!(shown(&whole, 1).len(), 2, "picture and sound");
    let sound_only = grouped(flat, 1, &[2, 3, 4]);
    let part = grouped(flat, 1, &[1, 2]);
    let inner = shown(&part, 1);
    let nested = grouped(&part, 2, &[inner[0].0, inner[1].0, 3, 4]);
    let deeper: Vec<_> = shown(&nested, 2).iter().map(|clip| clip.0).collect();
    let deeper = grouped(&nested, 3, &deeper);
    for (label, shot) in [
        ("whole", &whole),
        ("sound only", &sound_only),
        ("part", &part),
        ("nested", &nested),
        ("three deep", &deeper),
    ] {
        assert_null(label, shot, flat, &[0, 10, 33, 71], NULL);
    }
}

/// A recording placed as a linked picture and sound is heard once: as loud as
/// its sound alone, before and after the two are unlinked and in a shot.
#[test]
fn a_linked_picture_and_sound_play_as_loud_as_the_sound_alone() {
    let mut fixture = fixture();
    let alone = &mut fixture.document;
    let recording = sound(1, 1, 3..63, 10);
    alone.tracks[0].clips.clear();
    alone.tracks[1].clips = vec![recording.clone()];
    alone.tracks[2].clips.clear();
    on_clips(alone, &[], |_| {});

    let mut pair = alone.clone();
    let picture = Clip {
        id: ClipId(2),
        ..recording
    };
    pair.tracks[0].clips = vec![picture];
    let doubled = worst(&exported(&pair), &exported(alone));
    assert!(doubled > 0.05, "unlinked by hand, both play: {doubled}");

    let ids = vec![ClipId(1), ClipId(2)];
    let linked = applied(&pair, &[Operation::LinkClips { clips: ids.clone() }]);
    let unlinked = applied(&linked, &[Operation::UnlinkClips { clips: ids }]);
    let shot = grouped(&linked, 1, &[1, 2]);
    for (label, document) in [
        ("linked", &linked),
        ("unlinked", &unlinked),
        ("in a shot", &shot),
    ] {
        assert_null(label, document, alone, &[0, 33], NULL);
    }
}

fn bus(id: u64, tracks: &[u64], keys: &[u64], effects: Vec<kinewright_core::Effect>) -> AudioBus {
    AudioBus {
        id: AudioBusId(id),
        name: format!("Bus {id}"),
        tracks: tracks.iter().copied().map(TrackId).collect(),
        gain_tenth_db: -20,
        effects,
        ducking_sidechain_tracks: keys.iter().copied().map(TrackId).collect(),
        gain_curve: None,
    }
}

/// Effects that remember what came before, with a look ahead of their own.
fn chains(document: &mut Document, music: u64, voice: u64) {
    document.audio_mix.buses = vec![
        bus(
            1,
            &[music],
            &[voice],
            vec![
                effect(1, "audio_ducking", &[("threshold_tenth_db", -400)]),
                effect(2, "audio_parametric_eq", &[("low_shelf_gain_tenth_db", 60)]),
            ],
        ),
        bus(
            2,
            &[voice],
            &[],
            vec![effect(
                3,
                "audio_compressor",
                &[("threshold_tenth_db", -300), ("lookahead_milliseconds", 5)],
            )],
        ),
    ];
    document.audio_mix.master = AudioMaster {
        gain_tenth_db: 30,
        effects: vec![effect(
            4,
            "audio_true_peak_limiter",
            &[("ceiling_tenth_db", -120), ("lookahead_milliseconds", 5)],
        )],
        gain_curve: None,
    };
    document.validate().expect("a valid mix");
}

/// The shot's own buses and master run inside it exactly as they would have
/// on the timeline: same settling, same delay, wherever playback starts.
#[test]
fn mo3_a_shots_own_effects_sound_as_they_would_on_the_timeline() {
    let fixture = fixture();
    let sound_only = applied(
        &fixture.document,
        &[Operation::DeleteClip { clip: ClipId(1) }],
    );
    let shot = grouped(&sound_only, 1, &[2, 3, 4]);
    let mut flat = sound_only;
    chains(&mut flat, 2, 3);
    let mut inside = shot.opened_at(CompositeId(1)).unwrap();
    let [music, voice] = [inside.tracks[0].id.0, inside.tracks[1].id.0];
    chains(&mut inside, music, voice);
    let shot = inside.opened_at(CompositeId(0)).unwrap();
    // The ducked bus only settles to within a float step of its envelope.
    assert_null("chains", &shot, &flat, &[0, 11, 40, 70], 2.0e-6);

    // Trimmed at both ends and moved, it plays the same stretch.
    let mut trimmed = shot.clone();
    let ids = shown(&trimmed, 1);
    on_clips(&mut trimmed, &ids, |clip| {
        clip.source_range = TimeCode(9)..TimeCode(50);
        clip.timeline_start = TimeCode(25);
    });
    let whole = exported(&shot);
    let stretch = &whole[sample(&shot, 10 + 9)..sample(&shot, 10 + 50)];
    let part = exported(&trimmed);
    assert!(peak(&part[..sample(&shot, 25)]) == 0.0, "silent before it");
    let export = worst(&part[sample(&shot, 25)..sample(&shot, 25 + 41)], stretch);
    println!("MO3_SOUND trimmed;export={export:e}");
    assert!(export <= 2.0e-6, "{export}");
}

/// Voice on the picture track ducks music on an audio track inside a shot.
/// The two leave the shot through different clips and still belong together.
#[test]
fn mo3_picture_sound_still_ducks_music_inside_a_shot() {
    let fixture = fixture();
    let shot = grouped(&fixture.document, 1, &[1, 2, 3, 4]);
    let mut inside = shot.opened_at(CompositeId(1)).unwrap();
    let [voice, music] = [inside.tracks[0].id.0, inside.tracks[1].id.0];
    let duck = |music, voice| {
        let effects = vec![effect(1, "audio_ducking", &[("threshold_tenth_db", -400)])];
        vec![bus(1, &[music], &[voice], effects)]
    };
    inside.audio_mix.buses = duck(music, voice);
    let shot = inside.opened_at(CompositeId(0)).unwrap();
    let mut flat = fixture.document.clone();
    flat.audio_mix.buses = duck(2, 1);
    let undecked = worst(&exported(&flat), &exported(&fixture.document));
    assert!(undecked > 0.01, "the bus does something: {undecked}");
    assert_null("ducking", &shot, &flat, &[0, 37], 2.0e-6);
}

/// The clip's own gain and fades, and its track, apply over the shot.
#[test]
fn mo3_a_shot_clip_fades_and_mutes_like_a_clip() {
    let fixture = fixture();
    let flat = grouped(&fixture.document, 1, &[2, 3, 4]);
    let whole = exported(&flat);
    let ids = shown(&flat, 1);
    let edited = |edit: &dyn Fn(&mut Clip)| {
        let mut document = flat.clone();
        on_clips(&mut document, &ids, edit);
        document
    };
    let turned_down = exported(&edited(&|clip| {
        clip.audio_gain_tenth_db = -200;
        clip.audio_fade_in_frames = TimeCode(10);
    }));
    let picture = exported(&applied(
        &fixture.document,
        &[2, 3, 4].map(|id| Operation::DeleteClip { clip: ClipId(id) }),
    ));
    // Past the fade, everything but the picture's sound is at a tenth.
    let from = sample(&flat, 21);
    let expected: Vec<f32> = (whole[from..].iter())
        .zip(picture[from..].iter().chain(std::iter::repeat(&0.0)))
        .map(|(whole, picture)| picture + (whole - picture) * 0.1)
        .collect();
    let off = worst(&turned_down[from..], &expected);
    println!("MO3_SOUND gain;{off:e}");
    assert!(off <= NULL * 2.0, "{off}");

    let silent = |label: &str, document: &Document| {
        let mix = exported(document);
        let both = mix.len().min(picture.len());
        let left = worst(&mix[..both], &picture[..both]).max(peak(&mix[both..]));
        assert!(
            left <= NULL,
            "{label} leaves only the picture's sound: {left}"
        );
        let live = played(document, 0);
        assert!(worst(&live, &mix) <= NULL, "{label} live");
    };
    silent("disabled", &edited(&|clip| clip.enabled = false));
    silent("retimed", &edited(&|clip| clip.speed_percent = 200));
    let mut muted = flat.clone();
    let track = (muted.tracks.iter())
        .find(|track| track.clips.iter().any(|clip| ids.contains(&clip.id)))
        .unwrap()
        .id;
    muted.audio_mix.tracks = vec![TrackMix {
        mute: true,
        ..TrackMix::neutral(track)
    }];
    silent("muted", &muted);
}

/// A shot at another frame rate starts on the sample its clip does and plays
/// its own mix from there, and one that has run out is silent.
#[test]
fn mo3_a_shot_at_another_rate_plays_its_own_mix() {
    let fixture = fixture();
    let mut document = grouped(&fixture.document, 1, &[1, 2, 3, 4]);
    let inside = exported(&document.opened_at(CompositeId(1)).unwrap());
    document.fps = fps(30_000, 1_001);
    let ids = shown(&document, 1);
    on_clips(&mut document, &ids, |clip| {
        clip.timeline_start = TimeCode(17);
        clip.source_range = TimeCode(4)..TimeCode(100);
    });
    let mix = exported(&document);
    let start = sample(&document, 17);
    let from = 4 * 1_600 * CHANNELS;
    let length = inside.len() - from;
    let off = worst(&mix[start..start + length], &inside[from..]);
    println!("MO3_SOUND rate;{off:e}");
    assert!(off <= NULL, "{off}");
    assert!(peak(&mix[start + length..]) == 0.0, "silent past its end");
}

/// Mix and clip-level edits inside a shot reach a mixer that is already
/// running, and an edit that moves something asks for a new cue.
#[test]
fn mo3_edits_inside_a_shot_reach_a_running_mixer() {
    let fixture = fixture();
    let shot = grouped(&fixture.document, 1, &[1, 2, 3, 4]);
    let inside = |edit: &dyn Fn(&mut Document)| {
        let mut opened = shot.opened_at(CompositeId(1)).unwrap();
        edit(&mut opened);
        opened.validate().unwrap();
        opened.opened_at(CompositeId(0)).unwrap()
    };
    let start = |document: &Document| {
        let mut mixer = mixer(document, 0);
        for _ in 0..20 {
            mixer.next_chunk().unwrap().expect("still playing");
        }
        mixer
    };
    let rest = |mut mixer: AudioMixer| mixer.render_remaining().unwrap();

    let quieter = inside(&|shot| {
        shot.tracks[1].clips[0].audio_gain_tenth_db = -200;
        shot.tracks[2].clips[0].audio_gain_curve = None;
    });
    let mut running = start(&shot);
    assert!(running.update_clip_shaping(quieter.timeline()));
    let off = worst(&rest(running), &rest(start(&quieter)));
    assert!(off <= NULL, "clip levels: {off}");

    let remixed = inside(&|shot| {
        let id = shot.tracks[2].id.0;
        shot.audio_mix.tracks = vec![mixed(id, -120, 50)];
    });
    let mut running = start(&shot);
    running.update_audio_mix(remixed.timeline());
    // A level change glides for five milliseconds.
    let glide = 1_024 * CHANNELS;
    let off = worst(&rest(running)[glide..], &rest(start(&remixed))[glide..]);
    assert!(off <= NULL, "track levels: {off}");

    let moved = inside(&|shot| shot.tracks[1].clips[0].timeline_start = TimeCode(1));
    assert!(!start(&shot).update_clip_shaping(moved.timeline()));
}

/// A bus keeps the names of the tracks that keyed it after its ducking effect
/// is gone. Nothing listens to them then, so a recording missing from one must
/// not silence the rest of the shot.
#[test]
fn mo3_a_track_nothing_ducks_under_is_not_needed() {
    let Fixture { _media, document } = fixture();
    let mut flat = document.clone();
    flat.tracks[1].clips.clear();
    flat.tracks[2].clips.clear();
    flat.audio_mix.buses = vec![bus(1, &[1], &[2], vec![])];
    let mut shot = document.clone();
    shot.audio_mix.buses = vec![bus(1, &[1], &[2], vec![])];
    let mut shot = grouped(&shot, 1, &[1, 2, 3, 4]);
    let heard = shown(&shot, 1)[0];
    for track in &mut shot.tracks {
        track.clips.retain(|clip| clip.id == heard);
    }
    shot.media_pool[1].path = "/nowhere/gone.wav".into();
    assert_null("a missing key track", &shot, &flat, &[0, 25], NULL);
}

/// Winding a shot forward to a late cue can decode a great deal before the
/// first sample comes out, so cancelling an export has to reach it.
#[test]
fn mo3_cancelling_reaches_the_sound_inside_a_shot() {
    let Fixture { _media, document } = fixture();
    let shot = grouped(&document, 1, &[1, 2, 3, 4]);
    let shot = grouped(
        &shot,
        2,
        &shown(&shot, 1).iter().map(|id| id.0).collect::<Vec<_>>(),
    );
    let timeline = shot.timeline();
    let segments = sound_segments(timeline, TimeCode(0)..shot.duration).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut mixer = AudioMixer::for_shot(
        timeline,
        &segments[0],
        CompositeId(2),
        0..u64::from(RATE),
        MixerSetup {
            output_rate: RATE,
            output_channels: 2,
            inputs: None,
            cancel: Some(&cancel),
            processing_budget: crate::audio::ProcessingBudget::Prepaid,
            has_effects: false,
            live: None,
            depth: 0,
        },
    )
    .unwrap();
    // The first clip starts a third of a second in.
    let mut heard = 0.0_f32;
    while heard <= 0.0 {
        heard = peak(&mixer.mix_next(1_024).unwrap().expect("there is sound"));
    }
    cancel.store(true, Ordering::Release);
    assert!(matches!(mixer.mix_next(1_024), Err(MediaError::Cancelled)));
}

#[test]
fn sample_edits_move_linked_sound_one_sample_without_doubling_or_moving_picture() {
    use kinewright_core::AudioEdit;
    let mut fixture = fixture();
    let doc = &mut fixture.document;
    doc.tracks[0].clips = vec![sound(1, 1, 3..63, 10)];
    doc.tracks[1].clips = vec![sound(2, 1, 3..63, 10)];
    doc.tracks[2].clips.clear();
    on_clips(doc, &[], |_| {});
    let linked = applied(
        doc,
        &[Operation::LinkClips {
            clips: vec![ClipId(1), ClipId(2)],
        }],
    );
    let expected = {
        let mut single = linked.clone();
        single.tracks[0].clips.clear();
        single.tracks[1].clips[0].link = None;
        single.validate().unwrap();
        let mut samples = exported(&single);
        assert!(peak(&samples) > 0.05);
        samples.rotate_left(CHANNELS);
        samples
    };
    let edit = |edit| Operation::EditSampleAudio {
        clip: ClipId(2),
        edit,
    };
    let cut = applied(
        &linked,
        &[
            edit(AudioEdit::Convert {
                decoded_frames: u64::from(RATE) * 4,
            }),
            edit(AudioEdit::Move {
                track: TrackId(2),
                at: 15_999,
            }),
            edit(AudioEdit::Split { at: 32_003 }),
        ],
    );
    assert_eq!(cut.tracks[0], linked.tracks[0]);
    assert_eq!(cut.duration, linked.duration);
    let difference = worst(&exported(&cut), &expected);
    assert!(difference <= NULL, "linked export differs by {difference}");
    for cue in [0, 10, 20, 33] {
        let live = worst(&played(&cut, cue), &expected[sample(&cut, cue)..]);
        println!("linked sound from frame {cue}, export error {difference:e}, live error {live:e}");
        assert!(live <= NULL, "linked playback differs by {live}");
    }
}

#[test]
fn a_split_through_a_mixed_rate_shot_keeps_the_recording_in_place() {
    let mut fixture = fixture();
    let doc = &mut fixture.document;
    doc.tracks.retain(|track| track.id == TrackId(2));
    doc.tracks[0].clips = vec![sound(2, 2, 0..105, 0)];
    doc.duration = TimeCode(105);
    let mut shot = grouped(doc, 1, &[2]);
    shot.fps = fps(24, 1);
    shot.duration = TimeCode(84);
    shot.validate().unwrap();
    let clip = shown(&shot, 1)[0];
    let split = applied(
        &shot,
        &[Operation::SplitClip {
            clip,
            at: TimeCode(37),
        }],
    );
    assert_null("split shot", &split, &shot, &[0, 36, 37, 43], NULL);
}
