//! MO3: composite shots in the edit kernel. Making, opening, editing, nesting,
//! placing and breaking them apart; every accepted edit also goes through the
//! history oracle, so undo, replay and capacity accounting are covered too.

use super::history_oracle::ApplyHistoryOracle;

use kinewright_core::{
    AssetId, AudioBus, AudioBusId, BlendMode, COMPOSITE_DEPTH_MAX, Clip, ClipContent, ClipId,
    CompositeId, Document, Effect, EffectId, MAIN_TIMELINE, MediaAsset, MediaKind,
    MediaSourceFingerprint, OpError, Operation, PanLaw, ParamValue, Rational, SolidColor, TimeCode,
    Title, Track, TrackId, TrackKind,
};
use std::collections::BTreeSet;

fn frame(value: i64) -> TimeCode {
    TimeCode(value)
}
fn fps(value: u32) -> Rational {
    Rational::new(value, 1).unwrap()
}
fn track(id: u64, kind: TrackKind) -> Track {
    Track {
        id: TrackId(id),
        kind,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    }
}
#[allow(
    clippy::needless_pass_by_value,
    reason = "every call builds the operation in place"
)]
fn apply(doc: &mut Document, operation: Operation) {
    operation
        .apply_with_history_oracle(doc)
        .unwrap_or_else(|error| panic!("{operation:?}: {error}"));
}
#[allow(
    clippy::needless_pass_by_value,
    reason = "every call builds the operation in place"
)]
fn refuse(doc: &Document, operation: Operation) -> OpError {
    let mut copy = doc.clone();
    let error = operation
        .apply_with_history_oracle(&mut copy)
        .expect_err("the edit must be refused");
    assert_eq!(copy, *doc, "a refused edit changes nothing");
    error
}
fn inside(shot: u64, operation: Operation) -> Operation {
    Operation::InComposite {
        composite: CompositeId(shot),
        operation: Box::new(operation),
    }
}
fn make(shot: u64, clips: &[u64]) -> Operation {
    Operation::MakeComposite {
        composite: CompositeId(shot),
        name: format!("Shot {shot}"),
        clips: clips.iter().copied().map(ClipId).collect(),
    }
}
fn place(shot: u64, on: u64, at: i64, length: i64) -> Operation {
    Operation::AddCompositeClip {
        track: TrackId(on),
        composite: CompositeId(shot),
        at: frame(at),
        source: frame(0)..frame(length),
    }
}
fn add(on: u64, at: i64, source: std::ops::Range<i64>) -> Operation {
    Operation::AddClip {
        track: TrackId(on),
        asset: AssetId(1),
        at: frame(at),
        source: frame(source.start)..frame(source.end),
    }
}
fn solid(on: u64, at: i64, length: i64) -> Operation {
    Operation::AddSolidClip {
        track: TrackId(on),
        timeline_start: frame(at),
        duration: frame(length),
        color: SolidColor { r: 9, g: 8, b: 7 },
    }
}

/// Video 1 and 2, audio 3 and 4, 30 fps. Clip 1 (0..100) and clip 2 (100..200)
/// on video 1, clip 3 (solid, 50..150) on video 2, clip 4 (0..100) on audio 3
/// linked to clip 1.
fn project() -> Document {
    let mut doc = Document {
        tracks: vec![
            track(1, TrackKind::Video),
            track(2, TrackKind::Video),
            track(3, TrackKind::Audio),
            track(4, TrackKind::Audio),
        ],
        fps: fps(30),
        ..Document::default()
    };
    apply(
        &mut doc,
        Operation::AddAsset {
            asset: MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "a.mp4".into(),
                name: "a".to_owned(),
                duration: frame(1_000),
                fps: fps(30),
                kind: MediaKind::AudioVideo,
                resolution: Some((1_920, 1_080)),
                source_fingerprint: MediaSourceFingerprint::default(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            },
        },
    );
    apply(&mut doc, add(1, 0, 0..100));
    apply(&mut doc, add(1, 100, 300..400));
    apply(&mut doc, solid(2, 50, 100));
    apply(&mut doc, add(3, 0, 0..100));
    apply(
        &mut doc,
        Operation::LinkClips {
            clips: vec![ClipId(1), ClipId(4)],
        },
    );
    doc
}

/// Where every clip sits, ignoring ids: track position, start, content, range.
fn layout(doc: &Document) -> Vec<(usize, TimeCode, ClipContent, std::ops::Range<TimeCode>)> {
    doc.tracks
        .iter()
        .filter(|track| !track.clips.is_empty())
        .enumerate()
        .flat_map(|(index, track)| {
            track.clips.iter().map(move |clip| {
                (
                    index,
                    clip.timeline_start,
                    clip.content.clone(),
                    clip.source_range.clone(),
                )
            })
        })
        .collect()
}

fn shot_clip(doc: &Document, kind: TrackKind) -> &Clip {
    doc.tracks
        .iter()
        .filter(|track| track.kind == kind)
        .flat_map(|track| &track.clips)
        .find(|clip| clip.content.composite().is_some())
        .expect("a clip showing a shot")
}

#[test]
fn a_selection_moves_into_a_shot_and_the_shot_takes_its_place() {
    let mut doc = project();
    let before = doc.clone();
    apply(&mut doc, make(1, &[2, 3]));

    let shot = doc.composite(CompositeId(1)).unwrap();
    assert_eq!(shot.name, "Shot 1");
    assert_eq!((shot.fps, shot.resolution), (doc.fps, doc.resolution));
    // The selection ran 50..200, so everything inside starts 50 earlier.
    assert_eq!(shot.duration, frame(150));
    let clips: Vec<_> = shot
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| (clip.id, clip.timeline_start))
        .collect();
    assert_eq!(clips, [(ClipId(2), frame(50)), (ClipId(3), frame(0))]);
    let old: BTreeSet<_> = before.tracks.iter().map(|track| track.id).collect();
    assert!(shot.tracks.iter().all(|track| !old.contains(&track.id)));

    let shown = shot_clip(&doc, TrackKind::Video);
    assert_eq!(shown.timeline_start, frame(50));
    assert_eq!(shown.source_range, frame(0)..frame(150));
    // Video 1 still holds clip 1 until frame 100, so the shot is on video 2.
    assert_eq!(doc.tracks[1].clips[0].id, shown.id);
    assert_eq!(doc.duration, before.duration);
    assert!(shown.link.is_none(), "a silent selection has no sound clip");
}

#[test]
fn picture_and_sound_move_together_and_stay_linked() {
    let mut doc = project();
    apply(&mut doc, make(1, &[1, 4]));
    let video = shot_clip(&doc, TrackKind::Video);
    let audio = shot_clip(&doc, TrackKind::Audio);
    assert!(video.link.is_some());
    assert_eq!(video.link, audio.link);
    let shot = doc.composite(CompositeId(1)).unwrap();
    let links: BTreeSet<_> = shot
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| clip.link)
        .collect();
    assert_eq!(links.len(), 1, "the pair inside is still a pair");
    assert_ne!(links.first().copied().flatten(), video.link);
}

#[test]
fn a_link_group_never_spans_two_timelines() {
    let mut doc = project();
    apply(&mut doc, make(1, &[1]));
    assert!(doc.every_clip().all(|clip| clip.link.is_none()));
}

#[test]
fn opening_a_shot_and_closing_it_changes_nothing() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    apply(&mut doc, make(2, &[1, 4]));
    let open = doc.opened_at(CompositeId(1)).unwrap();
    assert_eq!(open.timeline_id(), CompositeId(1));
    assert_eq!(open.duration, frame(150));
    assert_eq!(open.media_pool, doc.media_pool);
    open.validate().expect("an open shot is a valid document");
    assert_eq!(open.composite_name(CompositeId(1)), Some("Shot 1"));
    assert_eq!(open.opened_at(MAIN_TIMELINE).unwrap(), doc);
    let other = open.opened_at(CompositeId(2)).unwrap();
    assert_eq!(other, doc.opened_at(CompositeId(2)).unwrap());
    assert!(doc.opened_at(CompositeId(9)).is_none());
}

#[test]
fn an_edit_inside_shows_everywhere_the_shot_is_used() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    apply(&mut doc, place(1, 2, 400, 150));
    let main = doc.tracks.clone();
    let to_track = doc.composite(CompositeId(1)).unwrap().tracks[1].id;
    apply(
        &mut doc,
        inside(
            1,
            Operation::MoveClip {
                clip: ClipId(3),
                to_track,
                to: frame(500),
            },
        ),
    );
    assert_eq!(doc.tracks, main, "both uses keep their place and length");
    let shot = doc.composite(CompositeId(1)).unwrap();
    assert_eq!(shot.duration, frame(600));
    // The same edit on the open shot gives the same project.
    assert_eq!(
        doc.opened_at(CompositeId(1)).unwrap().duration,
        shot.duration
    );
}

#[test]
fn new_ids_are_unique_across_every_timeline() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    let shot_track = doc.composite(CompositeId(1)).unwrap().tracks[0].id;
    apply(&mut doc, inside(1, add(shot_track.0, 300, 0..50)));
    apply(&mut doc, add(1, 700, 0..50));
    apply(
        &mut doc,
        inside(
            1,
            Operation::SplitClip {
                clip: ClipId(2),
                at: frame(100),
            },
        ),
    );
    let ids: Vec<_> = doc.every_clip().map(|clip| clip.id).collect();
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());
    assert_eq!(
        refuse(
            &doc,
            Operation::AddTrack {
                track: track(shot_track.0, TrackKind::Video),
            },
        ),
        OpError::DuplicateTrack(shot_track)
    );
}

#[test]
fn a_shot_cannot_contain_itself_at_any_depth() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    let one = doc.composite(CompositeId(1)).unwrap().tracks[0].id.0;
    assert_eq!(
        refuse(&doc, inside(1, place(1, one, 900, 10))),
        OpError::CompositeContainsItself(CompositeId(1))
    );
    // Shot 2 shows shot 1; shot 1 may not then show shot 2.
    let shown = shot_clip(&doc, TrackKind::Video).id.0;
    apply(&mut doc, make(2, &[shown]));
    assert!(matches!(
        refuse(&doc, inside(1, place(2, one, 900, 10))),
        OpError::CompositeContainsItself(_)
    ));
    // The same refusal reaches an edit made on the open shot.
    let mut open = doc.opened_at(CompositeId(1)).unwrap();
    assert!(matches!(
        place(2, one, 900, 10).apply(&mut open),
        Err(OpError::CompositeContainsItself(_))
    ));
}

#[test]
fn nesting_stops_at_the_depth_limit() {
    let mut doc = project();
    apply(&mut doc, make(1, &[3]));
    for depth in 2..=COMPOSITE_DEPTH_MAX as u64 {
        let shown = shot_clip(&doc, TrackKind::Video).id.0;
        apply(&mut doc, make(depth, &[shown]));
    }
    let shown = shot_clip(&doc, TrackKind::Video).id.0;
    assert_eq!(
        refuse(&doc, make(99, &[shown])),
        OpError::CompositeTooDeep {
            limit: COMPOSITE_DEPTH_MAX
        }
    );
}

#[test]
fn a_shot_is_cut_trimmed_moved_slipped_and_retimed_like_media() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    let shown = shot_clip(&doc, TrackKind::Video).id;
    apply(
        &mut doc,
        Operation::SplitClip {
            clip: shown,
            at: frame(100),
        },
    );
    let halves: Vec<_> = doc.tracks[1]
        .clips
        .iter()
        .map(|clip| (clip.timeline_start.0, clip.source_range.clone()))
        .collect();
    assert_eq!(
        halves,
        [(50, frame(0)..frame(50)), (100, frame(50)..frame(150))]
    );
    let right = doc.tracks[1].clips[1].id;
    apply(
        &mut doc,
        Operation::RollEdit {
            left_clip: shown,
            right_clip: right,
            to: frame(80),
        },
    );
    assert_eq!(doc.clip(right).unwrap().source_range, frame(30)..frame(150));
    // A shot may run past its contents, where it shows nothing.
    apply(
        &mut doc,
        Operation::TrimClip {
            clip: right,
            new_source: frame(30)..frame(900),
        },
    );
    apply(
        &mut doc,
        Operation::SlipClip {
            clip: shown,
            new_source_in: frame(40),
        },
    );
    apply(
        &mut doc,
        Operation::SetClipSpeed {
            clip: shown,
            speed_percent: 200,
        },
    );
    assert_eq!(
        doc.clip_duration(doc.clip(shown).unwrap()).unwrap(),
        frame(15)
    );
    // Its sound sits on an audio track and takes a level and fades.
    apply(&mut doc, place(1, 4, 0, 150));
    let sound = shot_clip(&doc, TrackKind::Audio).id;
    apply(
        &mut doc,
        Operation::SetClipAudio {
            clip: sound,
            gain_tenth_db: -60,
            fade_in_frames: frame(5),
            fade_out_frames: frame(5),
        },
    );
}

#[test]
fn a_shot_in_use_cannot_be_removed() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    let remove = Operation::RemoveComposite {
        composite: CompositeId(1),
    };
    assert_eq!(
        refuse(&doc, remove.clone()),
        OpError::CompositeInUse(CompositeId(1))
    );
    let clip = shot_clip(&doc, TrackKind::Video).id;
    apply(&mut doc, Operation::DeleteClip { clip });
    assert!(doc.composite(CompositeId(1)).is_some(), "unused but kept");
    apply(&mut doc, remove);
    assert!(doc.composites.is_empty());
}

#[test]
fn an_empty_shot_can_be_added_filled_and_placed_in_one_batch() {
    let mut doc = project();
    let batch = [
        Operation::AddComposite {
            composite: CompositeId(7),
            name: "Titles".to_owned(),
        },
        inside(
            7,
            Operation::AddTrack {
                track: track(50, TrackKind::Video),
            },
        ),
        inside(
            7,
            Operation::AddTitle {
                track: TrackId(50),
                at: frame(0),
                duration: frame(60),
                title: Title {
                    text: "Hello".into(),
                    ..Title::default()
                },
            },
        ),
        place(7, 2, 300, 60),
    ];
    kinewright_core::apply_batch(&mut doc, &batch).unwrap();
    assert_eq!(doc.composite(CompositeId(7)).unwrap().duration, frame(60));
    assert_eq!(doc.duration, frame(360));
    apply(
        &mut doc,
        Operation::RenameComposite {
            composite: CompositeId(7),
            name: "Opening titles".to_owned(),
        },
    );
    assert_eq!(doc.composite_name(CompositeId(7)), Some("Opening titles"));
}

#[test]
fn malformed_shot_edits_are_refused() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    for (operation, expected) in [
        (make(1, &[1]), OpError::DuplicateComposite(CompositeId(1))),
        (make(0, &[1]), OpError::DuplicateComposite(CompositeId(0))),
        (make(2, &[]), OpError::TooFewLinkedClips { minimum: 1 }),
        (make(2, &[77]), OpError::MissingClip(ClipId(77))),
        (
            place(5, 1, 900, 10),
            OpError::MissingComposite(CompositeId(5)),
        ),
        (
            inside(5, solid(1, 0, 1)),
            OpError::MissingComposite(CompositeId(5)),
        ),
        (
            inside(0, solid(1, 900, 1)),
            OpError::MissingComposite(CompositeId(0)),
        ),
        (
            inside(1, inside(1, solid(1, 0, 1))),
            OpError::NestedInComposite,
        ),
        // Clip 2 is in the shot now, so the main timeline does not have it.
        (
            Operation::DeleteClip { clip: ClipId(2) },
            OpError::MissingClip(ClipId(2)),
        ),
        (
            Operation::BreakComposite {
                clips: vec![ClipId(1)],
            },
            OpError::NotACompositeClip(ClipId(1)),
        ),
        (
            Operation::RenameComposite {
                composite: CompositeId(1),
                name: "  ".to_owned(),
            },
            OpError::InvalidCompositeName(CompositeId(1)),
        ),
    ] {
        assert_eq!(refuse(&doc, operation), expected);
    }
}

#[test]
fn breaking_a_shot_apart_restores_the_flat_timeline() {
    let mut doc = project();
    let flat = layout(&doc);
    apply(&mut doc, make(1, &[1, 2, 3, 4]));
    assert_eq!(doc.tracks.iter().flat_map(|track| &track.clips).count(), 2);
    let clips = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| clip.id)
        .collect();
    apply(&mut doc, Operation::BreakComposite { clips });
    assert_eq!(layout(&doc), flat);
    assert!(doc.composite(CompositeId(1)).is_some(), "the shot is kept");
    let linked: BTreeSet<_> = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter_map(|clip| clip.link)
        .collect();
    assert_eq!(linked.len(), 1);
    let outside = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.link.is_some())
        .count();
    assert_eq!(outside, 2, "the copied pair is linked to each other only");
}

#[test]
fn breaking_a_trimmed_shot_keeps_only_what_it_showed() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    let shown = shot_clip(&doc, TrackKind::Video).id;
    apply(
        &mut doc,
        Operation::TrimClip {
            clip: shown,
            new_source: frame(60)..frame(90),
        },
    );
    apply(&mut doc, Operation::BreakComposite { clips: vec![shown] });
    // Shown at 110..140: media from its frame 10, and the solid over it.
    let placed: Vec<_> = layout(&doc)
        .into_iter()
        .filter(|(_, at, ..)| *at == frame(110))
        .map(|(_, _, content, source)| (content.is_media(), source))
        .collect();
    assert_eq!(placed.len(), 2);
    assert_eq!(placed[0], (true, frame(310)..frame(340)));
    assert!(!placed[1].0);
}

#[test]
fn breaking_apart_refuses_to_drop_what_was_done_to_the_shot() {
    let mut doc = project();
    apply(&mut doc, make(1, &[2, 3]));
    let shown = shot_clip(&doc, TrackKind::Video).id;
    let break_it = Operation::BreakComposite { clips: vec![shown] };
    for change in [
        Operation::SetClipBlendMode {
            clip: shown,
            blend_mode: BlendMode::Screen,
        },
        Operation::SetClipSpeed {
            clip: shown,
            speed_percent: 50,
        },
        Operation::SetClipEnabled {
            clip: shown,
            enabled: false,
        },
    ] {
        let mut changed = doc.clone();
        apply(&mut changed, change);
        assert!(matches!(
            refuse(&changed, break_it.clone()),
            OpError::CompositeNotBreakable { .. }
        ));
    }
}

fn gain(on: u64, gain_tenth_db: i32, pan_percent: i32, solo: bool) -> Operation {
    Operation::SetTrackMix {
        track: TrackId(on),
        gain_tenth_db,
        pan_percent,
        mute: false,
        solo,
    }
}

/// `project` with clip 5 (0..100) on audio 4 as well.
fn two_sounds() -> Document {
    let mut doc = project();
    apply(&mut doc, add(4, 0, 500..600));
    doc
}

#[test]
fn sound_mixed_one_way_keeps_its_track() {
    let mut doc = two_sounds();
    apply(&mut doc, gain(3, -60, 0, false));
    apply(&mut doc, gain(4, -60, 0, false));
    let mix = doc.audio_mix.clone();
    apply(&mut doc, make(1, &[4, 5]));
    assert_eq!(doc.audio_mix, mix);
    assert_eq!(
        doc.tracks[2].clips[0].id,
        shot_clip(&doc, TrackKind::Audio).id
    );
    let shot = doc.composite(CompositeId(1)).unwrap();
    assert!(shot.audio_mix.is_empty(), "the level is applied once");
}

#[test]
fn sound_mixed_differently_takes_its_mix_inside() {
    let mut doc = two_sounds();
    apply(&mut doc, gain(3, -60, 0, true));
    apply(&mut doc, gain(4, 30, 25, false));
    apply(
        &mut doc,
        Operation::UpsertAudioBus {
            bus: AudioBus {
                id: AudioBusId(1),
                name: "Voice".to_owned(),
                tracks: vec![TrackId(3)],
                gain_tenth_db: 20,
                gain_curve: None,
                effects: Vec::new(),
                ducking_sidechain_tracks: Vec::new(),
            },
        },
    );
    apply(&mut doc, make(1, &[4, 5]));
    let shot = doc.composite(CompositeId(1)).unwrap();
    let levels: Vec<_> = shot
        .audio_mix
        .tracks
        .iter()
        .map(|mix| (mix.gain_tenth_db, mix.pan_percent, mix.solo))
        .collect();
    assert_eq!(levels, [(-60, 0, true), (30, 25, false)]);
    assert_eq!(shot.audio_mix.buses.len(), 1);
    assert_eq!(shot.audio_mix.buses[0].tracks, [shot.tracks[0].id]);
    let shown = shot_clip(&doc, TrackKind::Audio).id;
    let outer = doc
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|clip| clip.id == shown))
        .unwrap()
        .id;
    let mix = doc.track_mix(outer);
    assert_eq!((mix.gain_tenth_db, mix.pan_percent, mix.solo), (0, 0, true));
    assert_eq!(doc.audio_mix.buses[0].tracks, [TrackId(3)]);
}

#[test]
fn a_centred_level_is_not_taken_twice_under_constant_power_panning() {
    let mut doc = two_sounds();
    apply(
        &mut doc,
        Operation::SetPanLaw {
            law: PanLaw::ConstantPower,
        },
    );
    apply(&mut doc, gain(3, -60, 0, false));
    let mut panned = doc.clone();
    apply(&mut doc, make(1, &[4, 5]));
    let shot = doc.composite(CompositeId(1)).unwrap();
    assert_eq!(shot.audio_mix.pan_law, PanLaw::Balance);

    apply(&mut panned, gain(4, 0, 50, false));
    apply(&mut panned, make(1, &[4, 5]));
    let shot = panned.composite(CompositeId(1)).unwrap();
    assert_eq!(shot.audio_mix.pan_law, PanLaw::ConstantPower);
    let restored = panned
        .audio_mix
        .tracks
        .iter()
        .filter(|mix| mix.gain_tenth_db == 30)
        .count();
    assert_eq!(restored, 1);
}

#[test]
fn breaking_apart_carries_track_levels_out() {
    let mut doc = two_sounds();
    apply(&mut doc, gain(3, -60, 0, false));
    apply(&mut doc, make(1, &[4, 5]));
    let shown = shot_clip(&doc, TrackKind::Audio).id;
    apply(&mut doc, Operation::BreakComposite { clips: vec![shown] });
    let mut levels: Vec<_> = doc
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio && !track.clips.is_empty())
        .map(|track| doc.track_mix(track.id).gain_tenth_db)
        .collect();
    levels.sort_unstable();
    assert_eq!(levels, [-60, 0]);
}

#[test]
fn a_look_used_inside_a_shot_cannot_be_removed() {
    let mut doc = project();
    let look = super::cc4_core::imported_asset(1);
    apply(
        &mut doc,
        Operation::AddLutAsset {
            asset: look.clone(),
        },
    );
    apply(
        &mut doc,
        Operation::AddEffect {
            clip: ClipId(2),
            effect: Effect {
                id: EffectId(1),
                name: "creative_look".to_owned(),
                parameters: [("lut_asset_id".to_owned(), ParamValue::Integer(1))].into(),
                keyframes: std::collections::BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            },
        },
    );
    apply(&mut doc, make(1, &[2]));
    assert!(matches!(
        refuse(&doc, Operation::RemoveLutAsset { lut_asset: look.id }),
        OpError::LutAssetInUse { .. }
    ));
}

#[test]
fn media_inside_a_shown_shot_counts_as_used() {
    let mut doc = project();
    apply(&mut doc, make(1, &[1, 2, 4]));
    assert_eq!(doc.timeline_referenced_media_assets().len(), 1);
    let clips: Vec<_> = doc
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.content.composite().is_some())
        .map(|clip| clip.id)
        .collect();
    for clip in clips {
        apply(&mut doc, Operation::DeleteClip { clip });
    }
    assert!(
        doc.timeline_referenced_media_assets().is_empty(),
        "a shot nothing shows needs no media"
    );
}

#[test]
fn projects_store_shots_and_older_projects_are_unchanged() {
    let mut doc = project();
    assert!(!serde_json::to_string(&doc).unwrap().contains("composites"));
    apply(&mut doc, make(1, &[2, 3]));
    let value = serde_json::to_value(&doc).unwrap();
    assert!(value.get("opened").is_none());
    kinewright_core::document_support_fields(&value).expect("every stored field is known");
    assert_eq!(serde_json::from_value::<Document>(value).unwrap(), doc);

    let edit = inside(1, solid(9, 0, 5));
    let value = serde_json::to_value(&edit).unwrap();
    kinewright_core::operation_support_fields(&value).expect("the inner edit is checked too");
    assert_eq!(serde_json::from_value::<Operation>(value).unwrap(), edit);
    let mut unknown = serde_json::to_value(inside(1, solid(9, 0, 5))).unwrap();
    unknown["InComposite"]["operation"]["AddSolidClip"]["surprise"] = 1.into();
    assert!(kinewright_core::operation_support_fields(&unknown).is_err());
}
