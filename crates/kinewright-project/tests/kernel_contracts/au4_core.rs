//! AU4 clip envelopes and automation — core contract tests (AU4 §7 items A1 to
//! A8 plus the core halves of A13, A16 and A20).

use super::history_oracle::ApplyHistoryOracle;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossbeam_channel::Receiver;
use kinewright_core::{
    AssetId, AudioBus, AudioBusId, AudioMaster, AudioMix, AutomationCurve, BatchError, Clip,
    ClipId, ColorContext, Command, Document, ENVELOPE_DISPLAY_MIN_TENTH_DB, Effect, EffectId,
    Event, Keyframe, KeyframeInterpolation, MediaAsset, MediaCatalog, MediaEvent, MediaKind,
    MediaSourceFingerprint, OpError, Operation, ParamValue, Playback, Query, QueryResult, Rational,
    RelinkCandidate, TRACK_AUTOMATION_PARAMETERS, TimeCode, TimelineRevision, Track, TrackId,
    TrackKind, TrackMix, apply_batch, clamp_project_curve, envelope_coalesce_key,
    is_hold_only_parameter, qa_document, rebase_clip_curve, track_automation_coalesce_key,
};

fn fps() -> Rational {
    Rational::new(30, 1).unwrap()
}

fn asset(id: u64, name: &str, duration: i64, rate: Rational) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: std::path::PathBuf::from(format!("{name}.mp4")),
        name: name.to_owned(),
        duration: TimeCode(duration),
        fps: rate,
        kind: MediaKind::Video,
        resolution: Some((1_920, 1_080)),
        source_fingerprint: MediaSourceFingerprint::default(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// An empty 30 fps project with one video track and one 300-frame asset.
fn empty_document() -> Document {
    let mut doc = Document {
        investigator: None,
        imported_from: Vec::new(),
        motion_tracks: std::collections::BTreeMap::new(),
        composites: Vec::new(),
        opened: None,
        catalog: MediaCatalog::default(),
        audio_mix: AudioMix::default(),
        color_context: ColorContext::default(),
        lut_assets: Vec::new(),
        model_assets: Vec::new(),
        blender_scenes: Vec::new(),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        }],
        media_pool: Vec::new(),
        markers: Vec::new(),
        fps: fps(),
        resolution: (1_920, 1_080),
        duration: TimeCode::ZERO,
    };
    Operation::AddAsset {
        asset: asset(1, "asset-1", 300, fps()),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc
}

/// One 60-frame clip at the head of track 1.
fn document_with_one_clip() -> Document {
    let mut doc = empty_document();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(0),
        source: TimeCode(0)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc
}

/// Three abutting 60-frame clips, so slide and roll have their neighbours.
fn document_with_three_clips() -> Document {
    let mut doc = empty_document();
    for index in 0..3 {
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(index * 60),
            source: TimeCode(index * 60)..TimeCode(index * 60 + 60),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    doc
}

fn linear(points: &[(i64, i64)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

fn shaped(points: &[(i64, i64, KeyframeInterpolation)]) -> AutomationCurve {
    AutomationCurve {
        motion: None,
        keyframes: points
            .iter()
            .map(|(at, value, interpolation)| Keyframe {
                at: TimeCode(*at),
                value: *value,
                interpolation: *interpolation,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

fn clip(doc: &Document, id: ClipId) -> &Clip {
    doc.tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.id == id)
        .expect("clip")
}

fn envelope(doc: &Document, id: ClipId) -> AutomationCurve {
    clip(doc, id)
        .audio_gain_curve
        .as_deref()
        .cloned()
        .expect("envelope")
}

/// The clip envelope read at an absolute **project** frame, which is what the
/// mix path hears.
fn envelope_at(doc: &Document, id: ClipId, project_frame: i64) -> i64 {
    let clip = clip(doc, id);
    let local = TimeCode(project_frame - clip.timeline_start.0);
    clip.audio_gain_curve
        .as_ref()
        .expect("envelope")
        .value_at(local)
        .expect("value")
}

fn set_envelope(doc: &mut Document, id: ClipId, curve: &AutomationCurve) {
    Operation::SetClipGainEnvelope {
        clip: id,
        curve: Some(curve.clone()),
    }
    .apply_with_history_oracle(doc)
    .unwrap();
}

fn set_track_curve(doc: &mut Document, track: TrackId, parameter: &str, curve: &AutomationCurve) {
    Operation::SetTrackAutomation {
        track,
        parameter: parameter.to_owned(),
        curve: Some(curve.clone()),
    }
    .apply_with_history_oracle(doc)
    .unwrap();
}

fn track_entry(doc: &Document, track: TrackId) -> Option<&TrackMix> {
    doc.audio_mix
        .tracks
        .iter()
        .find(|entry| entry.track == track)
}

fn keyed_effect(id: u64, name: &str, curve: &AutomationCurve) -> Effect {
    Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(id),
        name: "audio_eq".to_owned(),
        parameters: BTreeMap::new(),
        keyframes: BTreeMap::from([(name.to_owned(), curve.clone())]),
    }
}

/// AU4 §7 item A1.
#[test]
fn the_five_curve_fields_are_absent_by_default_and_round_trip_when_present() {
    let mut doc = document_with_one_clip();
    doc.audio_mix.tracks.push(TrackMix {
        track: TrackId(1),
        gain_tenth_db: -30,
        pan_percent: 0,
        mute: false,
        solo: false,
        gain_curve: None,
        pan_curve: None,
    });
    doc.audio_mix.buses.push(AudioBus {
        id: AudioBusId(1),
        name: "Dialogue".to_owned(),
        tracks: vec![TrackId(1)],
        gain_tenth_db: -20,
        effects: Vec::new(),
        ducking_sidechain_tracks: Vec::new(),
        gain_curve: None,
    });
    doc.audio_mix.master.gain_tenth_db = -10;
    doc.validate().unwrap();

    let json = serde_json::to_string(&doc).unwrap();
    for key in ["audio_gain_curve", "gain_curve", "pan_curve"] {
        assert!(
            !json.contains(key),
            "a curve-free document must not carry {key} on the wire"
        );
    }

    // A pre-AU4 JSON deserialises with all five `None`.
    let round_tripped: Document = serde_json::from_str(&json).unwrap();
    assert!(clip(&round_tripped, ClipId(1)).audio_gain_curve.is_none());
    let entry = track_entry(&round_tripped, TrackId(1)).unwrap();
    assert!(entry.gain_curve.is_none() && entry.pan_curve.is_none());
    assert!(round_tripped.audio_mix.buses[0].gain_curve.is_none());
    assert!(round_tripped.audio_mix.master.gain_curve.is_none());
    assert_eq!(round_tripped, doc);

    // A curve-bearing document round-trips exactly.
    let curve = linear(&[(0, 0), (30, -120)]);
    let mut curved = doc.clone();
    set_envelope(&mut curved, ClipId(1), &curve);
    set_track_curve(&mut curved, TrackId(1), "gain_tenth_db", &curve);
    set_track_curve(&mut curved, TrackId(1), "pan_percent", &linear(&[(0, -50)]));
    curved.audio_mix.buses[0].gain_curve = Some(curve.clone());
    curved.audio_mix.master.gain_curve = Some(curve.clone());
    curved.validate().unwrap();
    let json = serde_json::to_string(&curved).unwrap();
    assert_eq!(serde_json::from_str::<Document>(&json).unwrap(), curved);
}

struct CopyProbe<T>(std::marker::PhantomData<T>);

trait ProbeByClone {
    fn is_copy(&self) -> bool {
        false
    }
}

impl<T: Clone> ProbeByClone for CopyProbe<T> {}

impl<T: Copy> CopyProbe<T> {
    #[allow(clippy::unused_self)]
    fn is_copy(&self) -> bool {
        true
    }
}

/// Rule 5's four `const` claims, proven by calling each from a `const fn`.
/// A `const` *item* of a type with a destructor cannot be evaluated at all
/// once `TrackMix` owns a `Vec`, so this is the proof that survives the
/// `Copy` loss.
const fn probe_neutral(track: TrackId) -> TrackMix {
    TrackMix::neutral(track)
}
const fn probe_track_is_neutral(mix: &TrackMix) -> bool {
    mix.is_neutral()
}
const fn probe_master_is_neutral(master: &AudioMaster) -> bool {
    master.is_neutral()
}
const fn probe_mix_is_empty(mix: &AudioMix) -> bool {
    mix.is_empty()
}

/// AU4 §7 item A2.
#[test]
fn track_mix_is_clone_not_copy_and_a_curve_defeats_neutrality() {
    fn assert_clone_eq<T: Clone + PartialEq + Eq>() {}
    assert_clone_eq::<TrackMix>();
    assert!(
        !CopyProbe::<TrackMix>(std::marker::PhantomData).is_copy(),
        "TrackMix must lose Copy"
    );
    assert!(
        CopyProbe::<TimeCode>(std::marker::PhantomData).is_copy(),
        "the probe reports Copy when the bound holds"
    );

    // Rule 5: the four `const` claims survive; see the probes above.
    let neutral = probe_neutral(TrackId(7));
    assert!(probe_track_is_neutral(&neutral));
    assert!(neutral.gain_curve.is_none() && neutral.pan_curve.is_none());
    assert!(probe_master_is_neutral(&AudioMaster::default()));
    assert!(probe_mix_is_empty(&AudioMix::default()));

    let mut doc = document_with_one_clip();
    set_track_curve(&mut doc, TrackId(1), "pan_percent", &linear(&[(0, 40)]));
    let entry = track_entry(&doc, TrackId(1)).expect("the entry survives");
    assert_eq!(entry.gain_tenth_db, 0);
    assert_eq!(entry.pan_percent, 0);
    assert!(!entry.is_neutral());
    assert!(!doc.audio_mix.is_empty());
    let json = serde_json::to_string(&doc).unwrap();
    assert!(json.contains("pan_curve"));
    assert_eq!(serde_json::from_str::<Document>(&json).unwrap(), doc);
}

/// AU4 §7 item A3.
#[test]
fn resolution_the_display_bound_and_the_two_coalesce_keys_are_exact() {
    let mut doc = document_with_one_clip();
    Operation::SetClipAudio {
        clip: ClipId(1),
        gain_tenth_db: -60,
        fade_in_frames: TimeCode::ZERO,
        fade_out_frames: TimeCode::ZERO,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let curve = linear(&[(0, 0), (30, -300)]);
    set_envelope(&mut doc, ClipId(1), &curve);
    assert_eq!(clip(&doc, ClipId(1)).audio_gain_tenth_db, -60);
    assert_eq!(envelope_at(&doc, ClipId(1), 15), -150);
    assert_eq!(envelope_at(&doc, ClipId(1), 45), -300);

    let empty = AutomationCurve {
        motion: None,
        keyframes: Vec::new(),
    };
    assert_eq!(empty.value_at(TimeCode(5)), None);
    assert_eq!(empty.value_at(TimeCode(5)).unwrap_or(-60), -60);

    // Rule 30 and §5.1's display bound.
    assert_eq!(
        TRACK_AUTOMATION_PARAMETERS,
        ["gain_tenth_db", "pan_percent"]
    );
    assert_eq!(ENVELOPE_DISPLAY_MIN_TENTH_DB, -400);

    // Rule 35's two spellings.
    assert_eq!(envelope_coalesce_key(ClipId(4)), "envelope:4");
    assert_eq!(
        track_automation_coalesce_key(TrackId(2), "pan_percent"),
        "track_automation:2:pan_percent"
    );
    assert_eq!(
        track_automation_coalesce_key(TrackId(2), "gain_tenth_db"),
        "track_automation:2:gain_tenth_db"
    );

    for switch in ["bypass", "detector", "true_peak"] {
        assert!(is_hold_only_parameter("audio_compressor", switch));
    }
    for ride in TRACK_AUTOMATION_PARAMETERS {
        assert!(!is_hold_only_parameter("audio_compressor", ride));
        assert!(!is_hold_only_parameter("audio_eq", ride));
        assert!(!kinewright_core::is_static_audio_parameter(
            "audio_compressor",
            ride
        ));
        assert!(!kinewright_core::is_static_audio_parameter(
            "audio_gain",
            ride
        ));
    }
    assert!(kinewright_core::is_static_audio_parameter(
        "audio_compressor",
        "lookahead_milliseconds"
    ));
    let eased = shaped(&[
        (0, 0, KeyframeInterpolation::EaseInOut),
        (30, -200, KeyframeInterpolation::EaseIn),
        (45, -100, KeyframeInterpolation::Hold),
    ]);
    set_envelope(&mut doc, ClipId(1), &eased);
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &eased);
    doc.validate().unwrap();
}

/// AU4 §7 item A3: the display bound is a *display* bound.
#[test]
fn no_validation_path_reads_the_envelope_display_minimum() {
    let below = i64::from(ENVELOPE_DISPLAY_MIN_TENTH_DB) - 100;
    let curve = linear(&[(0, below), (30, -600)]);

    let mut doc = document_with_one_clip();
    set_envelope(&mut doc, ClipId(1), &curve);
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &curve);
    doc.audio_mix.master.gain_curve = Some(curve.clone());
    doc.audio_mix.buses.push(AudioBus {
        id: AudioBusId(1),
        name: "Music".to_owned(),
        tracks: vec![TrackId(1)],
        gain_tenth_db: 0,
        effects: Vec::new(),
        ducking_sidechain_tracks: Vec::new(),
        gain_curve: Some(curve.clone()),
    });
    doc.validate().unwrap();

    let outside = linear(&[(0, -601)]);
    assert!(matches!(
        Operation::SetClipGainEnvelope {
            clip: ClipId(1),
            curve: Some(outside),
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::ClipGainEnvelopeOutOfRange { value: -601, .. })
    ));
}

/// AU4 §7 item A5.
#[test]
fn set_track_mix_merges_the_stored_curves_and_never_drops_a_ride() {
    let mut doc = document_with_one_clip();
    let gain = linear(&[(0, -100), (30, -300)]);
    let pan = linear(&[(0, -50), (30, 50)]);
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &gain);
    set_track_curve(&mut doc, TrackId(1), "pan_percent", &pan);

    // Rule 32: one nudge of a fader keeps both rides byte-identical.
    Operation::SetTrackMix {
        track: TrackId(1),
        gain_tenth_db: -40,
        pan_percent: 10,
        mute: false,
        solo: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let entry = track_entry(&doc, TrackId(1)).expect("the entry survives a fader nudge");
    assert_eq!(entry.gain_tenth_db, -40);
    assert_eq!(entry.gain_curve.as_ref(), Some(&gain));
    assert_eq!(entry.pan_curve.as_ref(), Some(&pan));

    Operation::SetTrackMix {
        track: TrackId(1),
        gain_tenth_db: 0,
        pan_percent: 0,
        mute: false,
        solo: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let entry = track_entry(&doc, TrackId(1)).expect("a neutral set keeps the automated entry");
    assert_eq!(entry.gain_tenth_db, 0);
    assert_eq!(entry.gain_curve.as_ref(), Some(&gain));
    assert_eq!(entry.pan_curve.as_ref(), Some(&pan));
}

/// AU4 §7 item A5.
#[test]
fn set_track_automation_shares_the_track_mix_entry_lifecycle() {
    let pristine = document_with_one_clip();
    let pristine_json = serde_json::to_string(&pristine).unwrap();
    let mut doc = pristine.clone();

    // Rule 32a: an un-mixed track gets a **pushed** entry, re-sorted by track.
    Operation::AddTrack {
        track: Track {
            id: TrackId(4),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: false,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let curve = linear(&[(0, -100), (30, -300)]);
    set_track_curve(&mut doc, TrackId(4), "gain_tenth_db", &curve);
    set_track_curve(
        &mut doc,
        TrackId(1),
        "pan_percent",
        &linear(&[(0, -40), (30, 40)]),
    );
    assert_eq!(
        doc.audio_mix
            .tracks
            .iter()
            .map(|entry| entry.track)
            .collect::<Vec<_>>(),
        vec![TrackId(1), TrackId(4)],
        "the vector stays sorted by track"
    );

    let before = doc.clone();
    set_track_curve(&mut doc, TrackId(4), "gain_tenth_db", &curve);
    assert_eq!(doc, before);

    for (track, parameter) in [(TrackId(4), "gain_tenth_db"), (TrackId(1), "pan_percent")] {
        Operation::SetTrackAutomation {
            track,
            parameter: parameter.to_owned(),
            curve: None,
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    assert!(doc.audio_mix.tracks.is_empty());
    Operation::RemoveTrack { track: TrackId(4) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert_eq!(serde_json::to_string(&doc).unwrap(), pristine_json);

    Operation::SetTrackMix {
        track: TrackId(1),
        gain_tenth_db: -55,
        pan_percent: 0,
        mute: false,
        solo: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &curve);
    Operation::SetTrackAutomation {
        track: TrackId(1),
        parameter: "gain_tenth_db".to_owned(),
        curve: None,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let entry = track_entry(&doc, TrackId(1)).expect("an off-neutral scalar keeps the entry");
    assert_eq!(entry.gain_tenth_db, -55);
    assert!(entry.gain_curve.is_none());
}

/// AU4 §7 item A5.
#[test]
fn hand_edited_track_automation_is_rejected_during_document_validation() {
    let mut doc = document_with_one_clip();
    doc.audio_mix.tracks.push(TrackMix {
        track: TrackId(1),
        gain_tenth_db: 0,
        pan_percent: 0,
        mute: false,
        solo: false,
        gain_curve: None,
        // The project is 60 frames, so frame 60 is one past the last.
        pan_curve: Some(linear(&[(0, 0), (60, 50)])),
    });
    assert!(matches!(
        doc.validate(),
        Err(OpError::TrackAutomationKeyframeOutsideProject {
            at: TimeCode(60),
            duration: TimeCode(60),
            ..
        })
    ));

    let mut doc = document_with_one_clip();
    assert_eq!(
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "gain".to_owned(),
            curve: Some(AutomationCurve {
                motion: None,
                keyframes: Vec::new(),
            }),
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::UnknownTrackAutomationParameter {
            parameter: "gain".to_owned(),
        })
    );
}

/// AU4 §7 item A6.
#[test]
fn rebase_preserves_both_boundary_values_exactly_and_holds_exactly() {
    let curve = linear(&[(0, 0), (100, 1_000)]);
    let rebased = rebase_clip_curve(&curve, TimeCode(20), TimeCode(50));
    assert_eq!(rebased.value_at(TimeCode(0)), curve.value_at(TimeCode(20)));
    assert_eq!(rebased.value_at(TimeCode(49)), curve.value_at(TimeCode(69)));
    rebased.validate().unwrap();

    // A `Hold` segment is exact everywhere, not merely at the boundary.
    let held = shaped(&[
        (0, -200, KeyframeInterpolation::Hold),
        (40, -50, KeyframeInterpolation::Hold),
        (90, 0, KeyframeInterpolation::Linear),
    ]);
    let rebased = rebase_clip_curve(&held, TimeCode(10), TimeCode(60));
    for local in 0..60 {
        assert_eq!(
            rebased.value_at(TimeCode(local)),
            held.value_at(TimeCode(local + 10)),
            "a Hold segment is exact at local frame {local}"
        );
    }

    let rebased = rebase_clip_curve(&curve, TimeCode(0), TimeCode(50));
    for local in 0..50 {
        let before = curve.value_at(TimeCode(local)).unwrap();
        let after = rebased.value_at(TimeCode(local)).unwrap();
        assert!(
            (before - after).abs() <= 1,
            "linear frame {local}: {before} vs {after}"
        );
    }
}

/// AU4 §7 item A6: the printed counterexample.
#[test]
fn a_truncated_eased_segment_is_reshaped_and_the_move_is_printed() {
    let curve = shaped(&[
        (0, 0, KeyframeInterpolation::EaseInOut),
        (100, 1_000, KeyframeInterpolation::Linear),
    ]);
    let rebased = rebase_clip_curve(&curve, TimeCode::ZERO, TimeCode(50));

    // The boundary key is exact in both curves.
    assert_eq!(curve.value_at(TimeCode(49)), Some(485));
    assert_eq!(rebased.value_at(TimeCode(49)), Some(485));

    let before = curve.value_at(TimeCode(25)).unwrap();
    let after = rebased.value_at(TimeCode(25)).unwrap();
    println!(
        "AU4_EASED_RESHAPE frame=25 before={before} after={after} delta={}",
        after - before
    );
    assert_eq!(before, 156);
    assert_eq!(after, 250);
    assert_eq!(after - before, 94);
}

/// AU4 §7 item A6.
#[test]
fn rebase_inserts_nothing_when_lengthening_and_keeps_one_key_when_all_are_dropped() {
    let curve = linear(&[(10, -100), (20, -200)]);

    let longer = rebase_clip_curve(&curve, TimeCode::ZERO, TimeCode(400));
    assert_eq!(longer, curve);

    let after = rebase_clip_curve(&curve, TimeCode(100), TimeCode(30));
    assert_eq!(after.keyframes.len(), 1);
    assert_eq!(after.keyframes[0].at, TimeCode::ZERO);
    assert_eq!(after.keyframes[0].value, -200);
    after.validate().unwrap();

    let pulled_out = rebase_clip_curve(&curve, TimeCode(-15), TimeCode(60));
    assert_eq!(
        pulled_out
            .keyframes
            .iter()
            .map(|key| key.at.0)
            .collect::<Vec<_>>(),
        vec![25, 35]
    );
    for local in 0..25 {
        assert_eq!(pulled_out.value_at(TimeCode(local)), Some(-100));
    }

    let colliding = shaped(&[
        (10, -100, KeyframeInterpolation::EaseIn),
        (20, -200, KeyframeInterpolation::Linear),
        (40, -300, KeyframeInterpolation::Linear),
    ]);
    let rebased = rebase_clip_curve(&colliding, TimeCode(10), TimeCode(11));
    assert_eq!(rebased.keyframes[0].value, -100);
    assert_eq!(
        rebased.keyframes[0].interpolation,
        KeyframeInterpolation::EaseIn
    );
    rebased.validate().unwrap();
}

/// A project with two 60-frame clips, a track ride, a bus fader ride, a master
/// fader ride and a master `Effect.keyframes` curve, all keyed to frame 90.
fn automated_project() -> Document {
    let mut doc = empty_document();
    for index in 0..2 {
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(index * 60),
            source: TimeCode(index * 60)..TimeCode(index * 60 + 60),
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    set_envelope(&mut doc, ClipId(2), &linear(&[(0, 0), (59, -590)]));
    let ride = linear(&[(0, 0), (90, -240)]);
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &ride);
    Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AudioBusId(1),
            name: "Music".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: vec![keyed_effect(
                1,
                "low_gain_tenth_db",
                &linear(&[(0, 0), (90, 60)]),
            )],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: Some(ride.clone()),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::SetAudioMaster {
        master: AudioMaster {
            gain_tenth_db: 0,
            gain_curve: Some(ride.clone()),
            effects: vec![keyed_effect(
                1,
                "low_gain_tenth_db",
                &linear(&[(0, 0), (90, 60)]),
            )],
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.duration, TimeCode(120));
    doc
}

/// Every project-frame curve in the document, in a stable order.
fn project_curves(doc: &Document) -> Vec<AutomationCurve> {
    let mut curves = Vec::new();
    for entry in &doc.audio_mix.tracks {
        curves.extend(entry.gain_curve.clone());
        curves.extend(entry.pan_curve.clone());
    }
    for bus in &doc.audio_mix.buses {
        curves.extend(bus.gain_curve.clone());
        for effect in &bus.effects {
            curves.extend(effect.keyframes.values().cloned());
        }
    }
    curves.extend(doc.audio_mix.master.gain_curve.clone());
    for effect in &doc.audio_mix.master.effects {
        curves.extend(effect.keyframes.values().cloned());
    }
    curves
}

/// AU4 §7 item A7.
#[test]
fn shortening_the_project_clamps_every_project_frame_curve_instead_of_failing() {
    let shortenings: Vec<(&str, Operation, i64)> = vec![
        ("DeleteClip", Operation::DeleteClip { clip: ClipId(2) }, 60),
        (
            "TrimClip",
            Operation::TrimClip {
                clip: ClipId(2),
                new_source: TimeCode(60)..TimeCode(90),
            },
            90,
        ),
        (
            "RippleDeleteClip",
            Operation::RippleDeleteClip { clip: ClipId(2) },
            60,
        ),
        (
            "SetClipSpeed",
            Operation::SetClipSpeed {
                clip: ClipId(2),
                speed_percent: 200,
            },
            90,
        ),
    ];
    for (name, operation, expected) in shortenings {
        let before = automated_project();
        let audible: Vec<i64> = project_curves(&before)
            .iter()
            .map(|curve| curve.value_at(TimeCode(expected - 1)).unwrap())
            .collect();
        let mut doc = before.clone();
        operation
            .apply_with_history_oracle(&mut doc)
            .unwrap_or_else(|error| panic!("{name} must succeed, got {error}"));
        assert_eq!(doc.duration, TimeCode(expected), "{name}");
        let after = project_curves(&doc);
        assert_eq!(after.len(), audible.len(), "{name} keeps every curve");
        for (index, curve) in after.iter().enumerate() {
            curve.validate().unwrap();
            assert!(
                curve
                    .keyframes
                    .iter()
                    .all(|key| key.at < TimeCode(expected)),
                "{name} curve {index} still keys past the new duration"
            );
            assert_eq!(
                curve.value_at(TimeCode(expected - 1)).unwrap(),
                audible[index],
                "{name} changed the value audible at the new last frame of curve {index}"
            );
        }
    }
}

/// AU4 §7 item A7.
#[test]
fn deleting_the_only_clip_of_an_automated_project_succeeds_with_one_key_at_frame_zero() {
    let mut doc = empty_document();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(0),
        source: TimeCode(0)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let ride = linear(&[(0, -70), (30, -240)]);
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &ride);
    Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AudioBusId(1),
            name: "Music".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: Some(ride.clone()),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::SetAudioMaster {
        master: AudioMaster {
            gain_tenth_db: 0,
            gain_curve: Some(ride.clone()),
            effects: vec![keyed_effect(
                1,
                "low_gain_tenth_db",
                &linear(&[(0, 20), (30, 60)]),
            )],
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    Operation::DeleteClip { clip: ClipId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert_eq!(doc.duration, TimeCode::ZERO);
    let curves = project_curves(&doc);
    assert_eq!(curves.len(), 4);
    for curve in &curves {
        curve.validate().unwrap();
        assert_eq!(curve.keyframes.len(), 1, "reduced to one key");
        assert_eq!(curve.keyframes[0].at, TimeCode::ZERO);
    }
    // Each carries the value that was audible at frame 0.
    assert_eq!(curves[0].keyframes[0].value, -70);
    assert_eq!(curves[3].keyframes[0].value, 20);
    doc.validate().unwrap();
}

/// AU4 §7 item A7: rule 18's `duration < previous` guard is load-bearing.
#[test]
fn a_write_that_over_runs_an_unchanged_duration_is_still_rejected() {
    let base = automated_project();

    let mut doc = base.clone();
    Operation::MoveClip {
        clip: ClipId(1),
        to_track: TrackId(1),
        to: TimeCode(0),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc, base);

    // Three agent-authored writes past the end, on an unchanged duration.
    let outside = linear(&[(0, 0), (120, -100)]);
    let mut doc = automated_project();
    assert!(matches!(
        Operation::UpsertAudioBus {
            bus: AudioBus {
                id: AudioBusId(1),
                name: "Music".to_owned(),
                tracks: vec![TrackId(1)],
                gain_tenth_db: 0,
                effects: vec![keyed_effect(
                    1,
                    "low_gain_tenth_db",
                    &linear(&[(0, 0), (120, 60)])
                )],
                ducking_sidechain_tracks: Vec::new(),
                gain_curve: None,
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::AudioBusKeyframeOutsideProject { .. })
    ));
    assert!(matches!(
        Operation::SetAudioMaster {
            master: AudioMaster {
                gain_tenth_db: 0,
                gain_curve: None,
                effects: vec![keyed_effect(
                    1,
                    "low_gain_tenth_db",
                    &linear(&[(0, 0), (120, 60)])
                )],
            },
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::AudioMasterKeyframeOutsideProject { .. })
    ));
    assert!(matches!(
        Operation::SetTrackAutomation {
            track: TrackId(1),
            parameter: "gain_tenth_db".to_owned(),
            curve: Some(outside.clone()),
        }
        .apply_with_history_oracle(&mut doc),
        Err(OpError::TrackAutomationKeyframeOutsideProject {
            at: TimeCode(120),
            duration: TimeCode(120),
            ..
        })
    ));
    // The fader curves take the same relaxed bound and the same rejection.
    let mut hand_edited = automated_project();
    hand_edited.audio_mix.master.gain_curve = Some(outside.clone());
    assert!(matches!(
        hand_edited.validate(),
        Err(OpError::AudioMasterGainKeyframeOutsideProject {
            at: TimeCode(120),
            duration: TimeCode(120),
        })
    ));
    let mut hand_edited = automated_project();
    hand_edited.audio_mix.buses[0].gain_curve = Some(outside);
    assert!(matches!(
        hand_edited.validate(),
        Err(OpError::AudioBusGainKeyframeOutsideProject {
            at: TimeCode(120),
            duration: TimeCode(120),
            ..
        })
    ));
}

/// AU4 §7 item A7: `clamp_project_curve` on its own.
#[test]
fn clamp_project_curve_is_identity_inside_and_one_key_at_zero_on_an_empty_project() {
    let curve = linear(&[(0, 0), (30, -100), (59, -200)]);
    assert_eq!(clamp_project_curve(&curve, TimeCode(60)), curve);
    assert_eq!(clamp_project_curve(&curve, TimeCode(600)), curve);

    let clamped = clamp_project_curve(&curve, TimeCode(20));
    assert_eq!(
        clamped
            .keyframes
            .iter()
            .map(|key| key.at.0)
            .collect::<Vec<_>>(),
        vec![0, 19]
    );
    assert_eq!(clamped.value_at(TimeCode(19)), curve.value_at(TimeCode(19)));

    let empty_project = clamp_project_curve(&curve, TimeCode::ZERO);
    assert_eq!(empty_project.keyframes.len(), 1);
    assert_eq!(empty_project.keyframes[0].at, TimeCode::ZERO);
    assert_eq!(empty_project.keyframes[0].value, 0);
    assert_eq!(
        clamp_project_curve(&curve, TimeCode(-5)),
        empty_project,
        "a negative duration takes the same arm"
    );
}

/// A ramp keyed across a whole 60-frame clip, plus the same ramp on a colour
/// node so the two clip-local time bases are proven to move together.
fn clip_with_envelope_and_colour_curve() -> Document {
    let mut doc = document_with_one_clip();
    let ramp = linear(&[(0, 0), (59, -590)]);
    set_envelope(&mut doc, ClipId(1), &ramp);
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                ParamValue::Integer(0),
            )]),
            keyframes: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                linear(&[(0, 0), (59, 4_720)]),
            )]),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc
}

fn colour_curve(doc: &Document, id: ClipId) -> AutomationCurve {
    clip(doc, id).effects[0].keyframes["exposure_milli_stops"].clone()
}

fn colour_at(doc: &Document, id: ClipId, project_frame: i64) -> i64 {
    let clip = clip(doc, id);
    colour_curve(doc, id)
        .value_at(TimeCode(project_frame - clip.timeline_start.0))
        .expect("value")
}

/// AU4 §7 item A8: `MoveClip`, `SlipClip` and `ReplaceClip` leave the curve
/// alone.
#[test]
fn a_move_a_slip_and_a_replace_leave_the_clip_local_curves_verbatim() {
    let base = clip_with_envelope_and_colour_curve();

    // `MoveClip`: a clip-local curve rides along, byte-identical.
    let mut doc = base.clone();
    Operation::MoveClip {
        clip: ClipId(1),
        to_track: TrackId(1),
        to: TimeCode(90),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&base, ClipId(1)));
    assert_eq!(
        envelope_at(&doc, ClipId(1), 120),
        envelope_at(&base, ClipId(1), 30)
    );

    let mut doc = base.clone();
    Operation::SlipClip {
        clip: ClipId(1),
        new_source_in: TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&base, ClipId(1)));
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );

    let mut doc = base.clone();
    Operation::AddAsset {
        asset: asset(2, "asset-2", 300, fps()),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::ReplaceClip {
        clip: ClipId(1),
        asset: AssetId(2),
        source: TimeCode(100)..TimeCode(160),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&base, ClipId(1)));
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
}

/// AU4 §7 item A8: the split regression.
#[test]
fn a_split_no_longer_slides_the_right_halfs_clip_local_curves() {
    let base = clip_with_envelope_and_colour_curve();
    let mut doc = base.clone();
    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(20),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let right = ClipId(2);
    assert_eq!(clip(&doc, right).timeline_start, TimeCode(20));

    for project_frame in 0..60 {
        let id = if project_frame < 20 { ClipId(1) } else { right };
        assert_eq!(
            envelope_at(&doc, id, project_frame),
            envelope_at(&base, ClipId(1), project_frame),
            "envelope at project frame {project_frame}"
        );
        assert_eq!(
            colour_at(&doc, id, project_frame),
            colour_at(&base, ClipId(1), project_frame),
            "colour curve at project frame {project_frame}"
        );
    }
    // The right half's own keying starts at local 0, which is the bug fixed.
    assert_eq!(envelope(&doc, right).keyframes[0].at, TimeCode::ZERO);
    doc.validate().unwrap();
}

/// AU4 §7 item A8: both trim edges, and the reject → clamp change.
#[test]
fn both_trim_edges_preserve_the_boundary_value_and_no_longer_fail() {
    let base = clip_with_envelope_and_colour_curve();

    let mut doc = base.clone();
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(0)..TimeCode(20),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        envelope_at(&doc, ClipId(1), 19),
        envelope_at(&base, ClipId(1), 19)
    );
    assert_eq!(
        colour_at(&doc, ClipId(1), 19),
        colour_at(&base, ClipId(1), 19)
    );
    doc.validate().unwrap();

    // A left trim that trims *in*: `delta_local > 0`, and the head is exact.
    let mut doc = base.clone();
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(25)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(clip(&doc, ClipId(1)).timeline_start, TimeCode(25));
    assert_eq!(
        envelope_at(&doc, ClipId(1), 25),
        envelope_at(&base, ClipId(1), 25)
    );
    assert_eq!(
        envelope_at(&doc, ClipId(1), 59),
        envelope_at(&base, ClipId(1), 59)
    );

    // MO1 R13 supersedes the AU4 invariant for keep-outside owners: a
    // **written** over-running curve on a video/colour-node effect now passes
    // (ordered-only, no outside check), so GUI read-modify-write via
    // `SetEffectKeyframes` on trimmed clips works. Audio owners still refuse
    // (`bus_effect_curves_still_reject_negative_positions` in `au2_core`).
    let mut doc = base.clone();
    Operation::SetEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(1),
        name: "exposure_milli_stops".to_owned(),
        curve: linear(&[(0, 0), (60, 4_720)]),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
}

/// AU4 §7 item A8: a left slide and a left roll reach rule 13's negative
/// branch.
#[test]
fn a_slide_and_a_roll_rebase_only_the_neighbour_whose_slot_moved() {
    let mut base = document_with_three_clips();
    let ramp = linear(&[(0, 0), (59, -590)]);
    for id in [ClipId(1), ClipId(2), ClipId(3)] {
        set_envelope(&mut base, id, &ramp);
    }

    let mut doc = base.clone();
    Operation::SlideClip {
        clip: ClipId(2),
        to: TimeCode(45),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(envelope(&doc, ClipId(2)), ramp, "the middle is untouched");
    assert_eq!(
        envelope_at(&doc, ClipId(1), 44),
        envelope_at(&base, ClipId(1), 44)
    );
    let right = envelope(&doc, ClipId(3));
    assert_eq!(right.keyframes[0].at, TimeCode(15));
    for local in 0..15 {
        assert_eq!(right.value_at(TimeCode(local)), Some(0));
    }
    doc.validate().unwrap();

    // A **left** roll: the same negative branch on the right clip.
    let mut doc = base.clone();
    Operation::RollEdit {
        left_clip: ClipId(1),
        right_clip: ClipId(2),
        to: TimeCode(40),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        envelope_at(&doc, ClipId(1), 39),
        envelope_at(&base, ClipId(1), 39)
    );
    let right = envelope(&doc, ClipId(2));
    assert_eq!(right.keyframes[0].at, TimeCode(20));
    for local in 0..20 {
        assert_eq!(right.value_at(TimeCode(local)), Some(0));
    }

    // A **right** roll shortens the right clip's head: `delta_local > 0`.
    let mut doc = base.clone();
    Operation::RollEdit {
        left_clip: ClipId(1),
        right_clip: ClipId(2),
        to: TimeCode(75),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        envelope_at(&doc, ClipId(2), 75),
        envelope_at(&base, ClipId(2), 75)
    );
    assert_eq!(
        envelope_at(&doc, ClipId(1), 74),
        envelope_at(&base, ClipId(1), 74)
    );
}

/// AU4 §7 item A8: rule 25's destructive speed increase.
#[test]
fn a_speed_increase_drops_the_keys_past_the_new_duration_and_only_undo_restores_them() {
    let mut doc = document_with_one_clip();
    let ramp = linear(&[(0, 0), (30, -300), (59, -590)]);
    set_envelope(&mut doc, ClipId(1), &ramp);
    let before = doc.clone();

    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 200,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.duration, TimeCode(30));
    let halved = envelope(&doc, ClipId(1));
    assert_eq!(
        halved
            .keyframes
            .iter()
            .map(|key| key.at.0)
            .collect::<Vec<_>>(),
        vec![0, 29]
    );
    assert_eq!(halved.value_at(TimeCode(29)), ramp.value_at(TimeCode(29)));

    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 100,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.duration, TimeCode(60));
    assert_eq!(envelope(&doc, ClipId(1)), halved);
    assert_ne!(envelope(&doc, ClipId(1)), ramp);

    // Only undo — here, the snapshot the journal keeps — restores them.
    assert_eq!(envelope(&before, ClipId(1)), ramp);
}

/// AU4 §7 item A8: the two ripples.
#[test]
fn ripple_delete_and_ripple_insert_shift_track_automation_and_never_a_bus_curve() {
    let mut base = document_with_three_clips();
    // One key every ten frames across the whole 180-frame project.
    let ride = linear(&[(0, 0), (60, -100), (70, -200), (120, -300), (179, -400)]);
    set_track_curve(&mut base, TrackId(1), "gain_tenth_db", &ride);
    Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AudioBusId(1),
            name: "Music".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: Some(linear(&[(0, 0), (100, -50)])),
        },
    }
    .apply_with_history_oracle(&mut base)
    .unwrap();
    Operation::SetAudioMaster {
        master: AudioMaster {
            gain_tenth_db: 0,
            gain_curve: Some(linear(&[(0, 0), (100, -50)])),
            effects: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut base)
    .unwrap();

    // Ripple delete clip 2: `start = 60`, `ripple_point = 120`.
    let mut doc = base.clone();
    Operation::RippleDeleteClip { clip: ClipId(2) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    let after = track_entry(&doc, TrackId(1))
        .unwrap()
        .gain_curve
        .clone()
        .unwrap();
    assert_eq!(
        after
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect::<Vec<_>>(),
        vec![(0, 0), (59, -98), (60, -300), (119, -400)],
        "the start-1 boundary key, the dropped window, and the shifted ripple_point key"
    );
    assert_eq!(
        after.value_at(TimeCode(59)),
        ride.value_at(TimeCode(59)),
        "the audio before the cut is unchanged"
    );
    // Rule 24: no bus or master curve moves, byte-identical.
    assert_eq!(
        doc.audio_mix.buses[0].gain_curve,
        base.audio_mix.buses[0].gain_curve
    );
    assert_eq!(
        doc.audio_mix.master.gain_curve,
        base.audio_mix.master.gain_curve
    );

    let mut doc = base.clone();
    Operation::RippleInsertGap {
        track: TrackId(1),
        at: TimeCode(60),
        duration: TimeCode(15),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let after = track_entry(&doc, TrackId(1))
        .unwrap()
        .gain_curve
        .clone()
        .unwrap();
    assert_eq!(
        after
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect::<Vec<_>>(),
        vec![(0, 0), (75, -100), (85, -200), (135, -300), (194, -400)]
    );
    assert_eq!(after.keyframes.len(), ride.keyframes.len());
    assert_eq!(
        doc.audio_mix.buses[0].gain_curve,
        base.audio_mix.buses[0].gain_curve
    );
}

/// AU4 §7 item A8 (rule 20, AU4 §0 E3): a ripple delete whose window swallows
/// every key must not leave an empty curve, which `validate` rejects.
#[test]
fn a_ripple_delete_that_removes_every_key_keeps_one_constant() {
    let mut doc = document_with_three_clips();
    set_track_curve(
        &mut doc,
        TrackId(1),
        "gain_tenth_db",
        &linear(&[(0, -100), (30, -400), (59, -200)]),
    );
    Operation::RippleDeleteClip { clip: ClipId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    let after = track_entry(&doc, TrackId(1))
        .unwrap()
        .gain_curve
        .clone()
        .unwrap();
    after.validate().unwrap();
    assert_eq!(after.keyframes.len(), 1);
    assert_eq!(after.keyframes[0].at, TimeCode::ZERO);
    // What the material now at frame 0 was carrying before the cut.
    assert_eq!(after.keyframes[0].value, -200);
    doc.validate().unwrap();
}

/// AU4 §7 item A8 (rule 20, AU4 §0 E2): a ripple insert on a track that does
/// not carry the project's last clip must not fail because its automation
/// shifted past an unchanged project end.
#[test]
fn a_ripple_insert_that_does_not_lengthen_the_project_clamps_rather_than_failing() {
    let mut doc = document_with_three_clips();
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(0),
        source: TimeCode(0)..TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    for track in &mut doc.tracks {
        if track.id == TrackId(1) {
            track.sync_lock = false;
        }
    }
    assert_eq!(doc.duration, TimeCode(180));
    set_track_curve(
        &mut doc,
        TrackId(2),
        "gain_tenth_db",
        &linear(&[(0, 0), (179, -400)]),
    );

    Operation::RippleInsertGap {
        track: TrackId(2),
        at: TimeCode(0),
        duration: TimeCode(20),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.duration, TimeCode(180), "the project did not grow");
    let after = track_entry(&doc, TrackId(2))
        .unwrap()
        .gain_curve
        .clone()
        .unwrap();
    assert!(
        after.keyframes.iter().all(|key| key.at < TimeCode(180)),
        "the shifted keys are clamped into the unchanged project: {after:?}"
    );
    doc.validate().unwrap();
}

/// AU4 §7 item A8: delete, remove-track and remove-bus take the curve with the
/// owner.
#[test]
fn deleting_an_owner_takes_its_curve_with_it() {
    let mut doc = document_with_three_clips();
    set_envelope(&mut doc, ClipId(2), &linear(&[(0, 0), (30, -100)]));
    Operation::DeleteClip { clip: ClipId(2) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert!(
        doc.tracks
            .iter()
            .flat_map(|track| &track.clips)
            .all(|clip| clip.audio_gain_curve.is_none())
    );

    let mut doc = document_with_three_clips();
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &linear(&[(0, -100)]));
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: false,
            clips: Vec::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    set_track_curve(&mut doc, TrackId(2), "pan_percent", &linear(&[(0, 40)]));
    Operation::RemoveTrack { track: TrackId(2) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert!(track_entry(&doc, TrackId(2)).is_none());
    assert!(track_entry(&doc, TrackId(1)).is_some());

    Operation::UpsertAudioBus {
        bus: AudioBus {
            id: AudioBusId(1),
            name: "Music".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: 0,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: Some(linear(&[(0, -100)])),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::RemoveAudioBus { bus: AudioBusId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert!(doc.audio_mix.buses.is_empty());
}

/// AU4 §7 item A8: the fade clauses of rule 26.1.
#[test]
fn a_split_divides_the_audio_fades_and_a_short_trim_clamps_them() {
    let mut doc = document_with_one_clip();
    Operation::SetClipAudio {
        clip: ClipId(1),
        gain_tenth_db: 0,
        fade_in_frames: TimeCode(30),
        fade_out_frames: TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let mut split = doc.clone();
    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(20),
    }
    .apply_with_history_oracle(&mut split)
    .unwrap();
    let left = clip(&split, ClipId(1));
    let right = clip(&split, ClipId(2));
    assert_eq!(
        left.audio_fade_out_frames,
        TimeCode::ZERO,
        "cut side zeroed"
    );
    assert_eq!(
        right.audio_fade_in_frames,
        TimeCode::ZERO,
        "cut side zeroed"
    );
    // The left half is only 20 frames long, so its fade-in clamps to 20.
    assert_eq!(left.audio_fade_in_frames, TimeCode(20));
    assert_eq!(right.audio_fade_out_frames, TimeCode(30));
    split.validate().unwrap();

    let mut trimmed = doc.clone();
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(0)..TimeCode(40),
    }
    .apply_with_history_oracle(&mut trimmed)
    .unwrap();
    let clip = clip(&trimmed, ClipId(1));
    assert_eq!(clip.audio_fade_in_frames, TimeCode(30));
    assert_eq!(clip.audio_fade_out_frames, TimeCode(10));
    trimmed.validate().unwrap();

    // And *writing* a bad pair is still rejected.
    assert!(matches!(
        Operation::SetClipAudio {
            clip: ClipId(1),
            gain_tenth_db: 0,
            fade_in_frames: TimeCode(40),
            fade_out_frames: TimeCode(40),
        }
        .apply_with_history_oracle(&mut trimmed),
        Err(OpError::AudioFadesTooLong { .. })
    ));
}

/// AU4 §7 item A8: `RelinkAsset`.
#[test]
fn relinking_an_asset_keeps_every_bound_clips_curve_inside_its_duration() {
    let mut doc = clip_with_envelope_and_colour_curve();
    let before = doc.clone();
    let current = doc.asset(AssetId(1)).unwrap().clone();
    let fingerprint = MediaSourceFingerprint {
        content_sha256: Some("a".repeat(64)),
        byte_len: Some(4_096),
    };
    Operation::RelinkAsset {
        asset: AssetId(1),
        candidate: RelinkCandidate {
            path: std::path::PathBuf::from("relinked.mp4"),
            kind: current.kind,
            fps: current.fps,
            duration: current.duration,
            resolution: current.resolution,
            fingerprint,
        },
        allow_unverified_source: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        doc.asset(AssetId(1)).unwrap().path,
        std::path::PathBuf::from("relinked.mp4")
    );
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&before, ClipId(1)));
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&before, ClipId(1))
    );
    doc.validate().unwrap();
}

/// AU4 §7 item A13: every new serialized default is omitted, so a curve-free
/// document is byte-identical to a pre-AU4 one.
#[test]
fn a_curve_free_document_carries_no_new_key_and_a_curve_bearing_one_carries_one_key_per_curve() {
    let mut doc = automated_project();
    set_envelope(&mut doc, ClipId(1), &linear(&[(0, 0), (30, -100)]));
    set_track_curve(&mut doc, TrackId(1), "pan_percent", &linear(&[(0, 30)]));
    let json = serde_json::to_string(&doc).unwrap();
    // Clip 1's envelope set here plus clip 2's from `automated_project`.
    assert_eq!(json.matches("\"audio_gain_curve\"").count(), 2);
    assert_eq!(json.matches("\"pan_curve\"").count(), 1);
    // The track ride, the bus fader and the master fader.
    assert_eq!(json.matches("\"gain_curve\"").count(), 3);
}

#[derive(Default)]
struct CountingPlayback {
    documents: AtomicUsize,
}

impl Playback for CountingPlayback {
    fn set_document(&self, _doc: Arc<Document>) {
        self.documents.fetch_add(1, Ordering::SeqCst);
    }
    fn request_frame(&self, _t: TimeCode) {}
    fn frames(&self) -> Receiver<kinewright_core::PreviewFrame> {
        crossbeam_channel::unbounded().1
    }
    fn events(&self) -> Receiver<MediaEvent> {
        crossbeam_channel::unbounded().1
    }
    fn play(&self, _from: TimeCode) {}
    fn pause(&self) {}
    fn seek(&self, _to: TimeCode) {}
    fn position(&self) -> TimeCode {
        TimeCode::ZERO
    }
    fn output_peaks(&self) -> [f32; 2] {
        [0.0, 0.0]
    }
}

/// AU4 §7 item A16: `Playback::update_clip_shaping` is **defaulted**, so no
/// test double changes; the default is `set_document`.
#[test]
fn playback_update_clip_shaping_defaults_to_set_document_on_a_counting_double() {
    let playback = CountingPlayback::default();
    let doc = Arc::new(document_with_one_clip());
    assert_eq!(playback.documents.load(Ordering::SeqCst), 0);
    playback.update_clip_shaping(Arc::clone(&doc));
    assert_eq!(playback.documents.load(Ordering::SeqCst), 1);
    // Beside the existing defaulted `update_audio_mix`, which behaves the same.
    playback.update_audio_mix(doc);
    assert_eq!(playback.documents.load(Ordering::SeqCst), 2);
    // And the AU3 defaults are untouched.
    assert_eq!(playback.mix_peaks(), kinewright_core::MixPeaks::default());
}

/// AU4 §7 item A20: QC is unchanged.
#[test]
fn a_curve_bearing_document_produces_the_same_qa_issue_set_as_one_without() {
    let plain = automated_project();
    let mut curved = plain.clone();
    set_envelope(&mut curved, ClipId(1), &linear(&[(0, 0), (30, -600)]));
    set_envelope(&mut curved, ClipId(2), &linear(&[(0, -600), (30, 0)]));
    set_track_curve(
        &mut curved,
        TrackId(1),
        "pan_percent",
        &linear(&[(0, -100)]),
    );

    let codes = |doc: &Document| {
        qa_document(doc)
            .issues
            .iter()
            .map(|issue| (issue.code.clone(), issue.severity, issue.message.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(codes(&curved), codes(&plain));

    let mut retimed = plain.clone();
    Operation::SetClipSpeed {
        clip: ClipId(2),
        speed_percent: 200,
    }
    .apply_with_history_oracle(&mut retimed)
    .unwrap();
    let mut retimed_curved = retimed.clone();
    set_envelope(&mut retimed_curved, ClipId(2), &linear(&[(0, -200)]));
    assert_eq!(codes(&retimed_curved), codes(&retimed));
}

/// Assert that `keys` appear in the given order in `value`'s serialization.
///
/// `to_string` writes struct fields in declaration order; `to_value` sorts
/// them, so it cannot be used here.
fn assert_wire_order<T: serde::Serialize>(value: &T, keys: &[&str]) {
    let json = serde_json::to_string(value).unwrap();
    let mut previous = 0;
    for key in keys {
        let needle = format!("\"{key}\"");
        let at = json
            .find(&needle)
            .unwrap_or_else(|| panic!("{needle} is on the wire: {json}"));
        assert!(at >= previous, "{needle} is out of order in {json}");
        previous = at;
    }
}

/// AU4 §7 item A1 (rule 3): field order is wire order.
#[test]
fn each_new_field_sits_at_its_declared_wire_position() {
    let mut doc = document_with_one_clip();
    let curve = linear(&[(0, 0), (30, -100)]);
    set_envelope(&mut doc, ClipId(1), &curve);
    set_track_curve(&mut doc, TrackId(1), "gain_tenth_db", &curve);
    set_track_curve(&mut doc, TrackId(1), "pan_percent", &linear(&[(0, 20)]));
    Operation::SetClipAudio {
        clip: ClipId(1),
        gain_tenth_db: -20,
        fade_in_frames: TimeCode(5),
        fade_out_frames: TimeCode(6),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::SetTrackMix {
        track: TrackId(1),
        gain_tenth_db: -30,
        pan_percent: 10,
        mute: true,
        solo: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 50,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    doc.audio_mix.buses.push(AudioBus {
        id: AudioBusId(1),
        name: "Music".to_owned(),
        tracks: vec![TrackId(1)],
        gain_tenth_db: -15,
        effects: Vec::new(),
        ducking_sidechain_tracks: Vec::new(),
        gain_curve: Some(curve.clone()),
    });
    doc.audio_mix.master.gain_tenth_db = -5;
    doc.audio_mix.master.gain_curve = Some(curve);
    doc.validate().unwrap();

    assert_wire_order(
        clip(&doc, ClipId(1)),
        &[
            "audio_fade_in_frames",
            "audio_fade_out_frames",
            "audio_gain_curve",
            "speed_percent",
        ],
    );
    assert_wire_order(
        track_entry(&doc, TrackId(1)).unwrap(),
        &[
            "gain_tenth_db",
            "pan_percent",
            "gain_curve",
            "pan_curve",
            "mute",
        ],
    );
    assert_wire_order(&doc.audio_mix.buses[0], &["gain_tenth_db", "gain_curve"]);
    assert_wire_order(&doc.audio_mix.master, &["gain_tenth_db", "gain_curve"]);
}

/// MO1 R4: clip effects accept `enabled: false` statically and an
/// `enabled_curve` carrying 0..1 under every interpolation — non-`Hold`
/// kinds act as a step, so no hold-only refusal applies (unlike bus/master,
/// which always reject — see `au2_core`).
#[test]
fn clip_effects_accept_static_and_keyframed_enable() {
    let mut doc = document_with_one_clip();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: false,
            enabled_curve: None,
            id: EffectId(1),
            name: "brightness".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]),
            keyframes: BTreeMap::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(!clip(&doc, ClipId(1)).effects[0].enabled);
    // A `Linear` 0 → 1 ramp is accepted (step semantics, not refused).
    let mut doc = document_with_one_clip();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: Some(linear(&[(0, 0), (30, 1)])),
            id: EffectId(1),
            name: "brightness".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]),
            keyframes: BTreeMap::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(clip(&doc, ClipId(1)).effects[0].enabled_curve.is_some());
}

/// MO1 R4: `enabled_curve` values outside 0..1 are refused with the reused
/// `EffectParamOutOfRange` (no new variant — R30).
#[test]
fn enabled_curve_values_outside_zero_to_one_are_refused() {
    let mut doc = document_with_one_clip();
    let error = Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: Some(linear(&[(0, 0), (30, 2)])),
            id: EffectId(1),
            name: "brightness".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]),
            keyframes: BTreeMap::new(),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(
        error,
        OpError::EffectParamOutOfRange {
            effect: "brightness".to_owned(),
            name: "enabled".to_owned(),
            min: 0,
            max: 1,
            actual: 2,
        }
    );
}

/// MO1 R13: the `Effect.enabled_curve` sibling validates ordered-only —
/// negative positions (from a trim-in) and keys past the trimmed end pass,
/// while empty and unordered curves are still refused.
#[test]
fn enabled_curve_accepts_negative_and_outside_but_not_unordered() {
    for curve in [
        AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(-5),
                value: 1,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
        },
        linear(&[(0, 0), (60, 1)]),
        linear(&[(-30, 0), (90, 1)]),
    ] {
        let mut doc = document_with_one_clip();
        Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: Some(curve),
                id: EffectId(1),
                name: "brightness".to_owned(),
                parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]),
                keyframes: BTreeMap::new(),
            },
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    for curve in [
        AutomationCurve {
            motion: None,
            keyframes: vec![],
        },
        linear(&[(30, 0), (30, 1)]),
        linear(&[(20, 0), (10, 1)]),
    ] {
        let mut doc = document_with_one_clip();
        let error = Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: Some(curve),
                id: EffectId(1),
                name: "brightness".to_owned(),
                parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]),
                keyframes: BTreeMap::new(),
            },
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap_err();
        assert!(
            matches!(
                error,
                OpError::InvalidEffectAutomation { ref name, .. } if name == "enabled"
            ),
            "unexpected {error:?}"
        );
    }
}

/// MO1 R13: keep-outside effect curves (video/colour-node) validate
/// ordered-only — negative and past-the-end keys pass (trim survival),
/// while empty and unordered curves are still refused with the reused
/// `InvalidEffectAutomation`. Hold-only and value-range policies apply
/// exactly as today (pinned by the existing CC3/AU2 suites).
#[test]
fn keep_outside_effect_curves_accept_negative_and_outside_keys() {
    for keyframes in [
        BTreeMap::from([("percent".to_owned(), linear(&[(-20, -50), (10, 50)]))]),
        BTreeMap::from([("percent".to_owned(), linear(&[(0, 0), (60, 100)]))]),
        BTreeMap::from([("percent".to_owned(), linear(&[(-30, 0), (90, 100)]))]),
    ] {
        let mut doc = document_with_one_clip();
        Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "brightness".to_owned(),
                parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]),
                keyframes,
            },
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    }
    for keyframes in [
        BTreeMap::from([(
            "percent".to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![],
            },
        )]),
        BTreeMap::from([("percent".to_owned(), linear(&[(10, 0), (10, 50)]))]),
    ] {
        let mut doc = document_with_one_clip();
        let error = Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "brightness".to_owned(),
                parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]),
                keyframes,
            },
        }
        .apply_with_history_oracle(&mut doc)
        .unwrap_err();
        assert!(
            matches!(
                error,
                OpError::InvalidEffectAutomation { ref name, .. } if name == "percent"
            ),
            "unexpected {error:?}"
        );
    }
}

/// MO1 R5/R13/R18: the `Clip.enabled_curve` sibling validates ordered-only
/// with no outside check — negative and past-the-end keys pass — and values
/// 0..1 exactly as the R4 sibling. (A4b correction: the A3a any-value reading
/// contradicted R5's "(values 0..1...)" and R18's "Values 0..1", which both
/// bind; the ≥ 1 test still resolves every value at read time.) Empty and
/// unordered curves reuse `InvalidEffectAutomation` verbatim per R30, with the
/// clip identifier in the `effect` field; range violations reuse
/// `EffectParamOutOfRange` the same way.
#[test]
fn clip_enabled_curve_accepts_any_position_and_zero_to_one_values() {
    for curve in [
        linear(&[(-30, 0), (90, 1)]),
        linear(&[(0, 1), (9, 0)]),
        AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(-5),
                value: 1,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
        },
    ] {
        let mut doc = document_with_one_clip();
        doc.tracks[0].clips[0].enabled_curve = Some(Box::new(curve));
        doc.validate().unwrap();
    }
    for (curve, reason) in [
        (
            AutomationCurve {
                motion: None,
                keyframes: vec![],
            },
            "automation curve must contain at least one keyframe",
        ),
        (
            linear(&[(10, 0), (10, 1)]),
            "automation keyframes must be strictly ordered by frame",
        ),
    ] {
        let mut doc = document_with_one_clip();
        doc.tracks[0].clips[0].enabled_curve = Some(Box::new(curve));
        assert_eq!(
            doc.validate().unwrap_err(),
            OpError::InvalidEffectAutomation {
                effect: "clip 1".to_owned(),
                name: "enabled".to_owned(),
                reason: reason.to_owned(),
            }
        );
    }
    for value in [-3, 2, 7] {
        let mut doc = document_with_one_clip();
        doc.tracks[0].clips[0].enabled_curve = Some(Box::new(linear(&[(0, value)])));
        assert_eq!(
            doc.validate().unwrap_err(),
            OpError::EffectParamOutOfRange {
                effect: "clip 1".to_owned(),
                name: "enabled".to_owned(),
                min: 0,
                max: 1,
                actual: value,
            }
        );
    }
}

// ============================================================================
// MO1 Part A3b — R11/R12 owner-split survival. Keep-outside owners (video and
// colour-node effect curves, `Effect.enabled_curve`, `Clip.enabled_curve`)
// shift by `-delta_local`, drop nothing, insert nothing; audio owners keep
// AU4 §2.4 verbatim. One contract test per R12 row: keep-outside byte-exact,
// audio AU4-verbatim.
// ============================================================================

fn clip_mut(doc: &mut Document, id: ClipId) -> &mut Clip {
    doc.tracks
        .iter_mut()
        .flat_map(|track| &mut track.clips)
        .find(|clip| clip.id == id)
        .expect("clip")
}

fn key_positions(curve: &AutomationCurve) -> Vec<(i64, i64)> {
    curve
        .keyframes
        .iter()
        .map(|key| (key.at.0, key.value))
        .collect()
}

/// A hold toggle over the 60-frame fixture clip: on for 0..=30, off after.
fn hold_toggle() -> AutomationCurve {
    shaped(&[
        (0, 1, KeyframeInterpolation::Hold),
        (30, 1, KeyframeInterpolation::Hold),
        (31, 0, KeyframeInterpolation::Hold),
        (59, 0, KeyframeInterpolation::Hold),
    ])
}

fn effect_toggle(doc: &Document, id: ClipId) -> AutomationCurve {
    clip(doc, id).effects[0]
        .enabled_curve
        .clone()
        .expect("effect toggle")
}

fn clip_toggle(doc: &Document, id: ClipId) -> AutomationCurve {
    *clip(doc, id).enabled_curve.clone().expect("clip toggle")
}

/// The A1 fixture plus both R11 sibling curves (hand-edit paths — no op
/// writes them until A4's R16/R18 — validated ordered-only per R13).
fn siblinged() -> Document {
    let mut doc = clip_with_envelope_and_colour_curve();
    clip_mut(&mut doc, ClipId(1)).effects[0].enabled_curve = Some(hold_toggle());
    clip_mut(&mut doc, ClipId(1)).enabled_curve = Some(Box::new(hold_toggle()));
    doc.validate().unwrap();
    doc
}

/// R12 `TrimClip` row: shift-only; trimming in then out restores every
/// keep-outside curve byte-identically (the slice's headline gate).
#[test]
fn trim_shifts_keep_outside_keys_and_round_trips_byte_identical() {
    let base = siblinged();

    let mut doc = base.clone();
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(25)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(clip(&doc, ClipId(1)).timeline_start, TimeCode(25));
    // `delta_local` +25: every keep-outside key moves −25, values and shape
    // untouched — including the negative head key R13 legalises.
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(-25, 0), (34, 4_720)]
    );
    assert_eq!(
        key_positions(&effect_toggle(&doc, ClipId(1))),
        vec![(-25, 1), (5, 1), (6, 0), (34, 0)]
    );
    assert_eq!(
        key_positions(&clip_toggle(&doc, ClipId(1))),
        vec![(-25, 1), (5, 1), (6, 0), (34, 0)]
    );
    // Audio half: AU4 drop+seam preserves the project-frame value.
    for project_frame in 25..60 {
        assert_eq!(
            envelope_at(&doc, ClipId(1), project_frame),
            envelope_at(&base, ClipId(1), project_frame),
            "envelope at project frame {project_frame}"
        );
    }
    doc.validate().unwrap();

    // Trim back out: `delta_local` −25 restores the bytes exactly.
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(0)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&base, ClipId(1))
    );
    assert_eq!(clip_toggle(&doc, ClipId(1)), clip_toggle(&base, ClipId(1)));
    doc.validate().unwrap();
}

/// R12 `SplitClip` row: both halves receive the full curve shifted to their
/// local origin — left `delta_local` zero, right the split offset.
#[test]
fn split_gives_both_halves_the_full_shifted_curve() {
    let base = siblinged();
    let mut doc = base.clone();
    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(20),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let right = ClipId(2);

    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&base, ClipId(1))
    );
    assert_eq!(clip_toggle(&doc, ClipId(1)), clip_toggle(&base, ClipId(1)));
    assert_eq!(
        key_positions(&colour_curve(&doc, right)),
        vec![(-20, 0), (39, 4_720)]
    );
    assert_eq!(
        key_positions(&effect_toggle(&doc, right)),
        vec![(-20, 1), (10, 1), (11, 0), (39, 0)]
    );
    assert_eq!(
        key_positions(&clip_toggle(&doc, right)),
        vec![(-20, 1), (10, 1), (11, 0), (39, 0)]
    );
    // Audio half: the AU4 seam preserves the project-frame value on both.
    for project_frame in 0..60 {
        let id = if project_frame < 20 { ClipId(1) } else { right };
        assert_eq!(
            envelope_at(&doc, id, project_frame),
            envelope_at(&base, ClipId(1), project_frame),
            "envelope at project frame {project_frame}"
        );
    }
    doc.validate().unwrap();
}

/// R12 `RollEdit` / `SlideClip` rows: shift-only on both touched clips with
/// their signed AU4 R34 deltas; the slid middle clip is never rebased.
#[test]
fn slide_and_roll_shift_only_the_right_neighbour() {
    let mut base = document_with_three_clips();
    for (index, id) in [ClipId(1), ClipId(2), ClipId(3)].iter().enumerate() {
        Operation::AddEffect {
            clip: *id,
            effect: Effect {
                enabled: true,
                enabled_curve: Some(hold_toggle()),
                id: EffectId(index as u64 + 1),
                name: "primary_correction".to_owned(),
                parameters: BTreeMap::from([(
                    "exposure_milli_stops".to_owned(),
                    ParamValue::Integer(0),
                )]),
                keyframes: BTreeMap::from([(
                    "exposure_milli_stops".to_owned(),
                    linear(&[(0, 0), (59, 4_720)]),
                )]),
            },
        }
        .apply_with_history_oracle(&mut base)
        .unwrap();
        clip_mut(&mut base, *id).enabled_curve = Some(Box::new(hold_toggle()));
    }
    base.validate().unwrap();

    // Slide the middle clip 60 → 45: left and middle keep-outside curves are
    // byte-identical, the right shifts by −(−15) = +15.
    let mut doc = base.clone();
    Operation::SlideClip {
        clip: ClipId(2),
        to: TimeCode(45),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    for id in [ClipId(1), ClipId(2)] {
        assert_eq!(colour_curve(&doc, id), colour_curve(&base, id));
        assert_eq!(effect_toggle(&doc, id), effect_toggle(&base, id));
        assert_eq!(clip_toggle(&doc, id), clip_toggle(&base, id));
    }
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(3))),
        vec![(15, 0), (74, 4_720)]
    );
    assert_eq!(
        key_positions(&effect_toggle(&doc, ClipId(3))),
        vec![(15, 1), (45, 1), (46, 0), (74, 0)]
    );
    doc.validate().unwrap();

    // A left roll to 40: the left clip is untouched, the right shifts +20.
    let mut doc = base.clone();
    Operation::RollEdit {
        left_clip: ClipId(1),
        right_clip: ClipId(2),
        to: TimeCode(40),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(2))),
        vec![(20, 0), (79, 4_720)]
    );
    assert_eq!(
        key_positions(&clip_toggle(&doc, ClipId(2))),
        vec![(20, 1), (50, 1), (51, 0), (79, 0)]
    );
    doc.validate().unwrap();

    // A right roll to 75: the right clip shifts −15, keys past the old head
    // included — nothing is dropped.
    let mut doc = base.clone();
    Operation::RollEdit {
        left_clip: ClipId(1),
        right_clip: ClipId(2),
        to: TimeCode(75),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(2))),
        vec![(-15, 0), (44, 4_720)]
    );
    assert_eq!(
        key_positions(&effect_toggle(&doc, ClipId(2))),
        vec![(-15, 1), (15, 1), (16, 0), (44, 0)]
    );
    doc.validate().unwrap();
}

/// R12 `SetClipSpeed` row: keep-outside curves are untouched (`delta_local`
/// zero plus no drop equals identity); the audio envelope keeps its AU4
/// destructive-on-increase behaviour.
#[test]
fn speed_change_leaves_keep_outside_curves_untouched() {
    let base = siblinged();

    let mut doc = base.clone();
    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 200,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.duration, TimeCode(30));
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&base, ClipId(1))
    );
    assert_eq!(clip_toggle(&doc, ClipId(1)), clip_toggle(&base, ClipId(1)));
    // Audio half: AU4 R42 — inside keys plus the new-duration seam.
    assert_eq!(
        key_positions(&envelope(&doc, ClipId(1))),
        vec![(0, 0), (29, -290)]
    );
    doc.validate().unwrap();

    // Slowing down lengthens: keep-outside identity, audio inserts nothing.
    let mut doc = base.clone();
    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 50,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(doc.duration, TimeCode(120));
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&base, ClipId(1)));
    doc.validate().unwrap();
}

/// R12 `RelinkAsset` row: shift-only with `delta_local` zero — identity for
/// every clip curve, keep-outside and audio alike.
#[test]
fn relink_keeps_every_clip_curve_byte_identical() {
    let mut doc = siblinged();
    let before = doc.clone();
    let current = doc.asset(AssetId(1)).unwrap().clone();
    Operation::RelinkAsset {
        asset: AssetId(1),
        candidate: RelinkCandidate {
            path: std::path::PathBuf::from("relinked.mp4"),
            kind: current.kind,
            fps: current.fps,
            duration: current.duration,
            resolution: current.resolution,
            fingerprint: MediaSourceFingerprint {
                content_sha256: Some("a".repeat(64)),
                byte_len: Some(4_096),
            },
        },
        allow_unverified_source: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&before, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&before, ClipId(1))
    );
    assert_eq!(
        clip_toggle(&doc, ClipId(1)),
        clip_toggle(&before, ClipId(1))
    );
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&before, ClipId(1)));
    doc.validate().unwrap();
}

/// R12 `ReplaceClip` / `FitToFill` rows: every clip curve kept verbatim, no
/// rebase — new footage under the old move.
#[test]
fn replace_and_fit_to_fill_keep_every_curve_verbatim() {
    let base = siblinged();

    let mut doc = base.clone();
    Operation::AddAsset {
        asset: asset(2, "asset-2", 300, fps()),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::ReplaceClip {
        clip: ClipId(1),
        asset: AssetId(2),
        source: TimeCode(100)..TimeCode(160),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&base, ClipId(1))
    );
    assert_eq!(clip_toggle(&doc, ClipId(1)), clip_toggle(&base, ClipId(1)));
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&base, ClipId(1)));
    doc.validate().unwrap();

    let mut doc = base.clone();
    Operation::AddAsset {
        asset: asset(2, "asset-2", 300, fps()),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::FitToFill {
        clip: ClipId(1),
        asset: AssetId(2),
        source: TimeCode(100)..TimeCode(160),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&base, ClipId(1))
    );
    assert_eq!(clip_toggle(&doc, ClipId(1)), clip_toggle(&base, ClipId(1)));
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&base, ClipId(1)));
    doc.validate().unwrap();
}

/// R12 `SlipClip` / `MoveClip` / `DeleteClip` rows: no curve rewrite — the
/// local origin is unchanged, or the clip (and its curves) is gone.
#[test]
fn move_slip_and_delete_leave_sibling_curves_alone() {
    let base = siblinged();

    let mut doc = base.clone();
    Operation::MoveClip {
        clip: ClipId(1),
        to_track: TrackId(1),
        to: TimeCode(90),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&base, ClipId(1))
    );
    assert_eq!(clip_toggle(&doc, ClipId(1)), clip_toggle(&base, ClipId(1)));
    assert_eq!(envelope(&doc, ClipId(1)), envelope(&base, ClipId(1)));

    let mut doc = base.clone();
    Operation::SlipClip {
        clip: ClipId(1),
        new_source_in: TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        colour_curve(&doc, ClipId(1)),
        colour_curve(&base, ClipId(1))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        effect_toggle(&base, ClipId(1))
    );
    assert_eq!(clip_toggle(&doc, ClipId(1)), clip_toggle(&base, ClipId(1)));

    let mut doc = base.clone();
    Operation::DeleteClip { clip: ClipId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert!(doc.tracks.iter().all(|track| track.clips.is_empty()));
    doc.validate().unwrap();
}

/// R12 ripple rows: clip-local curves are untouched (local origins move with
/// their clips); project-frame track curves keep the AU4 ripple helpers.
#[test]
fn ripples_move_track_curves_and_never_clip_curves() {
    let mut base = document_with_three_clips();
    let ride = linear(&[(0, 0), (60, -100), (70, -200), (120, -300), (179, -400)]);
    set_track_curve(&mut base, TrackId(1), "gain_tenth_db", &ride);
    Operation::AddEffect {
        clip: ClipId(2),
        effect: Effect {
            enabled: true,
            enabled_curve: Some(hold_toggle()),
            id: EffectId(1),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                ParamValue::Integer(0),
            )]),
            keyframes: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                linear(&[(0, 0), (59, 4_720)]),
            )]),
        },
    }
    .apply_with_history_oracle(&mut base)
    .unwrap();
    clip_mut(&mut base, ClipId(2)).enabled_curve = Some(Box::new(hold_toggle()));
    set_envelope(&mut base, ClipId(2), &linear(&[(0, 0), (59, -590)]));
    base.validate().unwrap();

    // Ripple delete clip 1: the survivor slides 60 → 0 with byte-identical
    // local curves; the track ride shifts per AU4 rule 22.
    let mut doc = base.clone();
    Operation::RippleDeleteClip { clip: ClipId(1) }
        .apply_with_history_oracle(&mut doc)
        .unwrap();
    assert_eq!(clip(&doc, ClipId(2)).timeline_start, TimeCode(0));
    assert_eq!(
        colour_curve(&doc, ClipId(2)),
        colour_curve(&base, ClipId(2))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(2)),
        effect_toggle(&base, ClipId(2))
    );
    assert_eq!(clip_toggle(&doc, ClipId(2)), clip_toggle(&base, ClipId(2)));
    assert_eq!(envelope(&doc, ClipId(2)), envelope(&base, ClipId(2)));
    assert_eq!(
        key_positions(
            &track_entry(&doc, TrackId(1))
                .unwrap()
                .gain_curve
                .clone()
                .unwrap()
        ),
        vec![(0, -100), (10, -200), (60, -300), (119, -400)]
    );
    doc.validate().unwrap();

    // Ripple insert at 60: clips at/after the point shift right, curves ride.
    let mut doc = base.clone();
    Operation::RippleInsertGap {
        track: TrackId(1),
        at: TimeCode(60),
        duration: TimeCode(15),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(clip(&doc, ClipId(2)).timeline_start, TimeCode(75));
    assert_eq!(
        colour_curve(&doc, ClipId(2)),
        colour_curve(&base, ClipId(2))
    );
    assert_eq!(
        effect_toggle(&doc, ClipId(2)),
        effect_toggle(&base, ClipId(2))
    );
    assert_eq!(clip_toggle(&doc, ClipId(2)), clip_toggle(&base, ClipId(2)));
    assert_eq!(envelope(&doc, ClipId(2)), envelope(&base, ClipId(2)));
    assert_eq!(
        key_positions(
            &track_entry(&doc, TrackId(1))
                .unwrap()
                .gain_curve
                .clone()
                .unwrap()
        ),
        vec![(0, 0), (75, -100), (85, -200), (135, -300), (194, -400)]
    );
    doc.validate().unwrap();
}

/// §10 gate 1 (contract half): an eased scale push-in trimmed +20 at the head
/// and back resolves byte-identically on keep-outside owners. (The lavapipe
/// frame pins belong to the render part, not the core model.)
#[test]
fn push_in_survives_trim_in_then_out() {
    let mut doc = document_with_one_clip();
    let push_in = AutomationCurve {
        motion: None,
        keyframes: vec![
            Keyframe {
                at: TimeCode(10),
                value: 100,
                interpolation: KeyframeInterpolation::EaseInOut,
                tangent_in: 0,
                tangent_out: 0,
            },
            Keyframe {
                at: TimeCode(50),
                value: 120,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        ],
    };
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(2),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
            keyframes: BTreeMap::from([("scale_percent".to_owned(), push_in.clone())]),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let scale = |doc: &Document| clip(doc, ClipId(1)).effects[0].keyframes["scale_percent"].clone();

    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(20)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        key_positions(&scale(&doc)),
        vec![(-10, 100), (30, 120)],
        "the eased segment shifts, it is never reshaped"
    );
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(0)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(scale(&doc), push_in);
    for local in 0..60 {
        assert_eq!(
            scale(&doc).value_at(TimeCode(local)),
            push_in.value_at(TimeCode(local)),
            "resolved scale at local {local}"
        );
    }
    doc.validate().unwrap();
}

/// §10 gate 2 (contract half): an eased move split mid-flight plays across
/// the cut — both halves hold the full shifted key count.
#[test]
fn split_copies_keys_to_both_halves() {
    let mut doc = document_with_one_clip();
    let flight = AutomationCurve {
        motion: None,
        keyframes: vec![
            Keyframe {
                at: TimeCode(10),
                value: 100,
                interpolation: KeyframeInterpolation::EaseInOut,
                tangent_in: 0,
                tangent_out: 0,
            },
            Keyframe {
                at: TimeCode(50),
                value: 120,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        ],
    };
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(2),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
            keyframes: BTreeMap::from([("scale_percent".to_owned(), flight.clone())]),
        },
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    Operation::SplitClip {
        clip: ClipId(1),
        at: TimeCode(30),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let left = clip(&doc, ClipId(1)).effects[0].keyframes["scale_percent"].clone();
    let right = clip(&doc, ClipId(2)).effects[0].keyframes["scale_percent"].clone();
    assert_eq!(left.keyframes.len(), 2);
    assert_eq!(right.keyframes.len(), 2);
    assert_eq!(left, flight);
    assert_eq!(key_positions(&right), vec![(-20, 100), (20, 120)]);
    for local in 0..30 {
        assert_eq!(
            left.value_at(TimeCode(local)),
            flight.value_at(TimeCode(local)),
            "left plays its own span at {local}"
        );
        assert_eq!(
            right.value_at(TimeCode(local)),
            flight.value_at(TimeCode(local + 30)),
            "right continues the flight at {local}"
        );
    }
    doc.validate().unwrap();
}

// ============================================================================
// MO1 Part A4a — R15/R16 single-key operations on effect curves.
// ============================================================================

fn key(at: i64, value: i64) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    }
}

fn upsert(doc: &mut Document, name: &str, keyframe: Keyframe) -> Result<(), OpError> {
    Operation::UpsertEffectKeyframe {
        clip: ClipId(1),
        effect: EffectId(1),
        name: name.to_owned(),
        key: keyframe,
    }
    .apply_with_history_oracle(doc)
}

fn remove_key(doc: &mut Document, name: &str, at: i64) -> Result<(), OpError> {
    Operation::RemoveEffectKeyframe {
        clip: ClipId(1),
        effect: EffectId(1),
        name: name.to_owned(),
        at: TimeCode(at),
    }
    .apply_with_history_oracle(doc)
}

/// R15: insert keeps order, re-upsert at the same frame replaces, and the
/// operation is naturally idempotent.
#[test]
fn upsert_inserts_replaces_and_keeps_order() {
    let mut doc = clip_with_envelope_and_colour_curve();
    upsert(&mut doc, "exposure_milli_stops", key(30, 2_000)).unwrap();
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(0, 0), (30, 2_000), (59, 4_720)]
    );
    upsert(&mut doc, "exposure_milli_stops", key(30, 2_500)).unwrap();
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(0, 0), (30, 2_500), (59, 4_720)]
    );
    let once = doc.clone();
    upsert(&mut doc, "exposure_milli_stops", key(30, 2_500)).unwrap();
    assert_eq!(doc, once, "re-applying the same key changes nothing");
    doc.validate().unwrap();
}

/// R15: the whole-curve chain runs per key — descriptor range, owner-class
/// structural check (negative `at` legal on keep-outside), and names.
#[test]
fn upsert_validates_range_owner_class_and_names() {
    let mut doc = clip_with_envelope_and_colour_curve();
    let before = doc.clone();
    let error = upsert(&mut doc, "exposure_milli_stops", key(10, 5_001)).unwrap_err();
    assert_eq!(
        error,
        OpError::EffectParamOutOfRange {
            effect: "primary_correction".to_owned(),
            name: "exposure_milli_stops".to_owned(),
            min: -5_000,
            max: 5_000,
            actual: 5_001,
        }
    );
    assert_eq!(doc, before, "a rejected upsert changes nothing");

    // Keep-outside owners validate ordered-only: the trimmed head key passes.
    upsert(&mut doc, "exposure_milli_stops", key(-20, 100)).unwrap();
    assert_eq!(key_positions(&colour_curve(&doc, ClipId(1)))[0], (-20, 100));
    doc.validate().unwrap();

    let error = upsert(&mut doc, "no_such_param", key(0, 0)).unwrap_err();
    assert_eq!(
        error,
        OpError::UnknownEffectParam {
            effect: "primary_correction".to_owned(),
            name: "no_such_param".to_owned(),
        }
    );
    let error = Operation::UpsertEffectKeyframe {
        clip: ClipId(1),
        effect: EffectId(9),
        name: "exposure_milli_stops".to_owned(),
        key: key(0, 0),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(
        error,
        OpError::MissingEffect {
            clip: ClipId(1),
            effect: EffectId(9),
        }
    );
    let error = Operation::UpsertEffectKeyframe {
        clip: ClipId(9),
        effect: EffectId(1),
        name: "exposure_milli_stops".to_owned(),
        key: key(0, 0),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(error, OpError::MissingClip(ClipId(9)));
}

/// R15: `"enabled"` routes to the R4 sibling — values 0..1, any
/// interpolation, created on first upsert.
#[test]
fn upsert_routes_enabled_to_the_sibling() {
    let mut doc = clip_with_envelope_and_colour_curve();
    assert!(clip(&doc, ClipId(1)).effects[0].enabled_curve.is_none());
    upsert(&mut doc, "enabled", key(10, 1)).unwrap();
    upsert(
        &mut doc,
        "enabled",
        Keyframe {
            interpolation: KeyframeInterpolation::Hold,
            ..key(40, 0)
        },
    )
    .unwrap();
    assert_eq!(
        key_positions(&effect_toggle(&doc, ClipId(1))),
        vec![(10, 1), (40, 0)]
    );
    let before = doc.clone();
    let error = upsert(&mut doc, "enabled", key(20, 2)).unwrap_err();
    assert_eq!(
        error,
        OpError::EffectParamOutOfRange {
            effect: "primary_correction".to_owned(),
            name: "enabled".to_owned(),
            min: 0,
            max: 1,
            actual: 2,
        }
    );
    assert_eq!(doc, before);
    doc.validate().unwrap();
}

/// R16: remove deletes, and a missing key — or a missing curve — is success
/// with no change, while unknown names still fail.
#[test]
fn remove_deletes_and_missing_is_a_noop() {
    let mut doc = clip_with_envelope_and_colour_curve();
    upsert(&mut doc, "exposure_milli_stops", key(30, 2_000)).unwrap();
    remove_key(&mut doc, "exposure_milli_stops", 30).unwrap();
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(0, 0), (59, 4_720)]
    );
    let before = doc.clone();
    remove_key(&mut doc, "exposure_milli_stops", 30).unwrap();
    assert_eq!(doc, before, "removing a missing key changes nothing");
    remove_key(&mut doc, "enabled", 0).unwrap();
    assert_eq!(doc, before, "removing from a missing curve changes nothing");
    let error = remove_key(&mut doc, "no_such_param", 0).unwrap_err();
    assert_eq!(
        error,
        OpError::UnknownEffectParam {
            effect: "primary_correction".to_owned(),
            name: "no_such_param".to_owned(),
        }
    );
    doc.validate().unwrap();
}

/// R16 + S8: removing the last key writes its value into the static
/// parameter, then clears the curve; the sibling writes the static flag.
#[test]
fn remove_last_key_writes_the_static() {
    let mut doc = clip_with_envelope_and_colour_curve();
    remove_key(&mut doc, "exposure_milli_stops", 0).unwrap();
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(59, 4_720)]
    );
    remove_key(&mut doc, "exposure_milli_stops", 59).unwrap();
    let effect = &clip(&doc, ClipId(1)).effects[0];
    assert!(!effect.keyframes.contains_key("exposure_milli_stops"));
    assert_eq!(
        effect.parameters["exposure_milli_stops"],
        ParamValue::Integer(4_720)
    );

    // The sibling: last key off writes `enabled = false` and clears.
    upsert(&mut doc, "enabled", key(10, 0)).unwrap();
    remove_key(&mut doc, "enabled", 10).unwrap();
    let effect = &clip(&doc, ClipId(1)).effects[0];
    assert!(!effect.enabled);
    assert!(effect.enabled_curve.is_none());
    doc.validate().unwrap();
}

// ============================================================================
// MO1 Part A4b — R17/R18 enable toggles and clip enable curve, plus the R4
// whole-curve "enabled" routing.
// ============================================================================

/// R17: both toggles write their static flag, and missing owners fail.
#[test]
fn effect_and_clip_toggles_write_the_static_flags() {
    let mut doc = clip_with_envelope_and_colour_curve();
    assert!(clip(&doc, ClipId(1)).effects[0].enabled);
    assert!(clip(&doc, ClipId(1)).enabled);

    Operation::SetEffectEnabled {
        clip: ClipId(1),
        effect: EffectId(1),
        enabled: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(!clip(&doc, ClipId(1)).effects[0].enabled);
    Operation::SetClipEnabled {
        clip: ClipId(1),
        enabled: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(!clip(&doc, ClipId(1)).enabled);
    doc.validate().unwrap();

    let error = Operation::SetEffectEnabled {
        clip: ClipId(1),
        effect: EffectId(9),
        enabled: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(
        error,
        OpError::MissingEffect {
            clip: ClipId(1),
            effect: EffectId(9),
        }
    );
    let error = Operation::SetClipEnabled {
        clip: ClipId(9),
        enabled: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(error, OpError::MissingClip(ClipId(9)));
}

/// R17 skip half: op-written flags flow into the core reader — a disabled
/// effect evaluates to `enabled = false`, a disabled clip reads back
/// disabled at every frame, and re-enabling restores both.
#[test]
fn disabled_effects_and_clips_read_back_disabled() {
    let mut doc = clip_with_envelope_and_colour_curve();
    Operation::SetEffectEnabled {
        clip: ClipId(1),
        effect: EffectId(1),
        enabled: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::SetClipEnabled {
        clip: ClipId(1),
        enabled: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    let effect = &clip(&doc, ClipId(1)).effects[0];
    for local in [0, 30, 59] {
        assert!(!effect.is_enabled_at(TimeCode(local)));
    }
    assert!(!effect.evaluated_at(TimeCode(30)).enabled);
    let clip_ref = clip(&doc, ClipId(1));
    for local in [0, 30, 59] {
        assert!(!clip_ref.is_enabled_at(TimeCode(local)));
    }

    Operation::SetEffectEnabled {
        clip: ClipId(1),
        effect: EffectId(1),
        enabled: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::SetClipEnabled {
        clip: ClipId(1),
        enabled: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(clip(&doc, ClipId(1)).effects[0].is_enabled_at(TimeCode(30)));
    assert!(clip(&doc, ClipId(1)).is_enabled_at(TimeCode(30)));
    doc.validate().unwrap();
}

/// R17 linked batch: core stays per-clip, so a linked pair toggles via an
/// atomic batch of two `SetClipEnabled` — and a failing batch flips neither.
#[test]
fn linked_pair_toggles_via_an_atomic_batch() {
    let mut doc = document_with_three_clips();
    Operation::LinkClips {
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(clip(&doc, ClipId(1)).link, clip(&doc, ClipId(2)).link);

    apply_batch(
        &mut doc,
        &[
            Operation::SetClipEnabled {
                clip: ClipId(1),
                enabled: false,
            },
            Operation::SetClipEnabled {
                clip: ClipId(2),
                enabled: false,
            },
        ],
    )
    .unwrap();
    assert!(!clip(&doc, ClipId(1)).enabled);
    assert!(!clip(&doc, ClipId(2)).enabled);
    assert!(clip(&doc, ClipId(3)).enabled);

    // Atomicity: the second toggle names a missing clip, so the first is
    // rolled back with it.
    let before = doc.clone();
    let error = apply_batch(
        &mut doc,
        &[
            Operation::SetClipEnabled {
                clip: ClipId(3),
                enabled: false,
            },
            Operation::SetClipEnabled {
                clip: ClipId(9),
                enabled: false,
            },
        ],
    )
    .unwrap_err();
    assert_eq!(
        error,
        BatchError::OperationFailed {
            op_number: 2,
            error: OpError::MissingClip(ClipId(9)),
        }
    );
    assert_eq!(doc, before);
}

/// R4 uniform name: whole-curve operations address the sibling through
/// `"enabled"` exactly as R15/R16 — storage stays the sibling, never a
/// `keyframes` entry.
#[test]
fn set_and_clear_effect_keyframes_route_enabled_to_the_sibling() {
    let mut doc = clip_with_envelope_and_colour_curve();
    Operation::SetEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(1),
        name: "enabled".to_owned(),
        curve: hold_toggle(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        effect_toggle(&doc, ClipId(1)),
        hold_toggle(),
        "the whole curve parks on the sibling"
    );
    assert!(
        !clip(&doc, ClipId(1)).effects[0]
            .keyframes
            .contains_key("enabled"),
        "storage stays the sibling"
    );

    let before = doc.clone();
    let error = Operation::SetEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(1),
        name: "enabled".to_owned(),
        curve: linear(&[(0, 2)]),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(
        error,
        OpError::EffectParamOutOfRange {
            effect: "primary_correction".to_owned(),
            name: "enabled".to_owned(),
            min: 0,
            max: 1,
            actual: 2,
        }
    );
    assert_eq!(doc, before);

    Operation::ClearEffectKeyframes {
        clip: ClipId(1),
        effect: EffectId(1),
        name: "enabled".to_owned(),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(clip(&doc, ClipId(1)).effects[0].enabled_curve.is_none());
    doc.validate().unwrap();
}

/// R18: the op writes the curve (values 0..1, negatives legal), `None`
/// clears it, and the op-written curve survives a trim like any sibling.
#[test]
fn clip_enabled_curve_writes_clears_and_survives() {
    let mut doc = document_with_one_clip();
    Operation::SetClipEnabledCurve {
        clip: ClipId(1),
        curve: Some(hold_toggle()),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(clip_toggle(&doc, ClipId(1)), hold_toggle());

    let before = doc.clone();
    let error = Operation::SetClipEnabledCurve {
        clip: ClipId(1),
        curve: Some(linear(&[(0, 5)])),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(
        error,
        OpError::EffectParamOutOfRange {
            effect: "clip 1".to_owned(),
            name: "enabled".to_owned(),
            min: 0,
            max: 1,
            actual: 5,
        }
    );
    assert_eq!(doc, before);

    // Negatives are legal (ordered-only); the written curve then shifts.
    Operation::SetClipEnabledCurve {
        clip: ClipId(1),
        curve: Some(linear(&[(-10, 1), (30, 0)])),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::TrimClip {
        clip: ClipId(1),
        new_source: TimeCode(25)..TimeCode(60),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        key_positions(&clip_toggle(&doc, ClipId(1))),
        vec![(-35, 1), (5, 0)]
    );

    Operation::SetClipEnabledCurve {
        clip: ClipId(1),
        curve: None,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert!(clip(&doc, ClipId(1)).enabled_curve.is_none());
    doc.validate().unwrap();
}

// ============================================================================
// MO1 Part A4c — R19 copy/paste attributes (incl. §10 gate 8).
// ============================================================================

fn primary_effect(id: u64, exposure: AutomationCurve, enabled: bool) -> Effect {
    Effect {
        enabled,
        enabled_curve: Some(hold_toggle()),
        id: EffectId(id),
        name: "primary_correction".to_owned(),
        parameters: BTreeMap::from([("exposure_milli_stops".to_owned(), ParamValue::Integer(0))]),
        keyframes: BTreeMap::from([("exposure_milli_stops".to_owned(), exposure)]),
    }
}

fn transform_effect(id: u64, scale: AutomationCurve) -> Effect {
    Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(id),
        name: "transform".to_owned(),
        parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
        keyframes: BTreeMap::from([("scale_percent".to_owned(), scale)]),
    }
}

/// §10 gate 8: cross-clip copy reproduces values, keys, and `enabled` — with
/// and without keyframes.
#[test]
fn copy_attributes_verbatim() {
    let mut doc = document_with_three_clips();
    let colour = linear(&[(0, 0), (59, 4_720)]);
    let scale = linear(&[(10, 100), (50, 120)]);
    Operation::AddEffect {
        clip: ClipId(1),
        effect: primary_effect(1, colour.clone(), false),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: transform_effect(2, scale.clone()),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    Operation::CopyClipAttributes {
        from_clip: ClipId(1),
        to_clip: ClipId(2),
        names: None,
        include_keyframes: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let target = &clip(&doc, ClipId(2)).effects;
    assert_eq!(target.len(), 2);
    assert_eq!(target[0].name, "primary_correction");
    assert!(!target[0].enabled);
    assert_eq!(
        target[0].keyframes["exposure_milli_stops"], colour,
        "keys ride along"
    );
    assert_eq!(
        target[0].enabled_curve.clone().unwrap(),
        hold_toggle(),
        "the sibling rides along"
    );
    assert_eq!(target[1].name, "transform");
    assert_eq!(target[1].keyframes["scale_percent"], scale);
    doc.validate().unwrap();

    // Without keyframes: values and `enabled` copy, curves stay the target's.
    let mut doc = document_with_three_clips();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: primary_effect(1, colour.clone(), false),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddEffect {
        clip: ClipId(2),
        effect: primary_effect(7, linear(&[(0, 1_000)]), true),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::CopyClipAttributes {
        from_clip: ClipId(1),
        to_clip: ClipId(2),
        names: None,
        include_keyframes: false,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let target = &clip(&doc, ClipId(2)).effects;
    assert_eq!(target.len(), 1);
    assert!(!target[0].enabled, "the flag copies without the keys");
    assert_eq!(
        key_positions(&target[0].keyframes["exposure_milli_stops"]),
        vec![(0, 1_000)],
        "the target keeps its own curve"
    );
    doc.validate().unwrap();
}

/// R19: a named subset matches by (name, occurrence) — the nth same-named
/// source effect targets the nth same-named target effect; extras append in
/// source order with fresh ids while replaced effects keep theirs.
#[test]
fn copy_subset_matches_by_name_and_occurrence() {
    let mut doc = document_with_three_clips();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: primary_effect(1, linear(&[(0, 100)]), true),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: transform_effect(2, linear(&[(0, 110)])),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: primary_effect(3, linear(&[(0, 300)]), false),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::AddEffect {
        clip: ClipId(2),
        effect: primary_effect(7, linear(&[(0, 700)]), true),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    Operation::CopyClipAttributes {
        from_clip: ClipId(1),
        to_clip: ClipId(2),
        names: Some(vec!["primary_correction".to_owned()]),
        include_keyframes: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    let target = &clip(&doc, ClipId(2)).effects;
    assert_eq!(target.len(), 2, "the out-of-scope transform never lands");
    assert_eq!(target[0].id, EffectId(7), "replacement keeps the target id");
    assert_eq!(
        key_positions(&target[0].keyframes["exposure_milli_stops"]),
        vec![(0, 100)],
        "first source primary wins the only slot"
    );
    assert_eq!(target[1].id, EffectId(8), "appends mint max-plus-one");
    assert_eq!(target[1].name, "primary_correction");
    assert!(!target[1].enabled);
    assert_eq!(
        key_positions(&target[1].keyframes["exposure_milli_stops"]),
        vec![(0, 300)],
        "the second occurrence appends after the existing effects"
    );
    doc.validate().unwrap();
}

/// R19: requested names absent on the source are skipped, while names
/// unknown to the registry fail before anything moves.
#[test]
fn copy_skips_names_absent_on_source_and_rejects_unknown() {
    let mut doc = document_with_three_clips();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: primary_effect(1, linear(&[(0, 100)]), true),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();

    Operation::CopyClipAttributes {
        from_clip: ClipId(1),
        to_clip: ClipId(2),
        names: Some(vec![
            "primary_correction".to_owned(),
            "transform".to_owned(),
        ]),
        include_keyframes: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(clip(&doc, ClipId(2)).effects.len(), 1);

    let before = doc.clone();
    let error = Operation::CopyClipAttributes {
        from_clip: ClipId(1),
        to_clip: ClipId(2),
        names: Some(vec!["no_such_effect".to_owned()]),
        include_keyframes: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap_err();
    assert_eq!(error, OpError::UnknownEffect("no_such_effect".to_owned()));
    assert_eq!(doc, before);
}

/// R19 + S2: copying onto a shorter clip is legal — keep-outside owners
/// carry no outside check, so past-the-end keys land verbatim.
#[test]
fn copy_onto_shorter_clips_is_legal() {
    let mut doc = document_with_three_clips();
    Operation::AddEffect {
        clip: ClipId(1),
        effect: primary_effect(1, linear(&[(0, 0), (59, 4_720)]), true),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    Operation::TrimClip {
        clip: ClipId(2),
        new_source: TimeCode(60)..TimeCode(80),
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        doc.clip_duration(clip(&doc, ClipId(2))).unwrap(),
        TimeCode(20)
    );

    Operation::CopyClipAttributes {
        from_clip: ClipId(1),
        to_clip: ClipId(2),
        names: None,
        include_keyframes: true,
    }
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(2))),
        vec![(0, 0), (59, 4_720)],
        "the 59-frame key lands past the 20-frame end, verbatim"
    );
    doc.validate().unwrap();
}

// ============================================================================
// MO1 Part A4d — §10 gates 7 (agent path) and 11 (sub-pixel contract half).
// ============================================================================

fn live_revision(core: &Core) -> TimelineRevision {
    let Event::QueryResult(QueryResult::Snapshot { revision, .. }) =
        core.request(Command::Query(Query::Snapshot)).unwrap()
    else {
        panic!("a snapshot query answers with a revisioned snapshot");
    };
    revision
}

fn gated_batch(core: &Core, operations: Vec<Operation>) -> std::sync::Arc<Document> {
    let Event::DocumentChanged { doc, .. } = core
        .request(Command::DoBatchIfRevision {
            expected: live_revision(core),
            operations,
        })
        .unwrap()
    else {
        panic!("a fresh-revision batch lands");
    };
    doc
}

/// §10 gate 7: upsert/replace/remove/what-is-read-back through the
/// revision-gated actor path — including key-move as one atomic batch and
/// last-key-to-static — with a stale revision refused.
#[test]
fn single_key_upsert_remove_round_trip() {
    let core = super::spawn_actor(clip_with_envelope_and_colour_curve()).unwrap();
    let upsert_at = |at: i64, value: i64| Operation::UpsertEffectKeyframe {
        clip: ClipId(1),
        effect: EffectId(1),
        name: "exposure_milli_stops".to_owned(),
        key: key(at, value),
    };
    let remove_at = |at: i64| Operation::RemoveEffectKeyframe {
        clip: ClipId(1),
        effect: EffectId(1),
        name: "exposure_milli_stops".to_owned(),
        at: TimeCode(at),
    };

    // Upsert, then replace: what is read back is what was sent.
    let doc = gated_batch(&core, vec![upsert_at(30, 2_000)]);
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(0, 0), (30, 2_000), (59, 4_720)]
    );
    let doc = gated_batch(&core, vec![upsert_at(30, 2_500)]);
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(0, 0), (30, 2_500), (59, 4_720)]
    );

    // Key-move as one atomic batch: remove + insert lands together.
    let doc = gated_batch(&core, vec![remove_at(30), upsert_at(40, 2_500)]);
    assert_eq!(
        key_positions(&colour_curve(&doc, ClipId(1))),
        vec![(0, 0), (40, 2_500), (59, 4_720)]
    );

    // Last-key-to-static through the same path: removing every key writes
    // the final value into the static parameter and clears the curve.
    let doc = gated_batch(&core, vec![remove_at(0), remove_at(59), remove_at(40)]);
    let effect = &clip(&doc, ClipId(1)).effects[0];
    assert!(!effect.keyframes.contains_key("exposure_milli_stops"));
    assert_eq!(
        effect.parameters["exposure_milli_stops"],
        ParamValue::Integer(2_500)
    );

    // A stale revision is refused without touching the document.
    let live = live_revision(&core);
    let event = core
        .request(Command::DoBatchIfRevision {
            expected: TimelineRevision(0),
            operations: vec![upsert_at(10, 1)],
        })
        .unwrap();
    assert_eq!(
        event,
        Event::RevisionConflict {
            expected: TimelineRevision(0),
            actual: live,
            token: None,
        }
    );
    assert_eq!(live_revision(&core), live);
}

// §10 gate 11 lives in the render part now (N3): the contract half runs
// through the real `params_for` fold in `kinewright-media`'s
// `push_in_step_sub_pixel` (this file's hand-rolled fold mirror is deleted),
// beside the lavapipe pixel-diff half.

use kinewright_project::operation_actor::Core;
