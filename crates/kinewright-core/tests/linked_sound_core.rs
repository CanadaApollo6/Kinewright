//! Where the sound of a recording is heard once its picture and its sound are
//! on clips of their own.
//!
//! A clip on a video track plays the sound of its media, so placing a
//! recording as two clips would play it twice, about 6 dB too loud. Linking
//! the two leaves the video clip with the picture only.

use kinewright_core::*;

const PICTURE: ClipId = ClipId(1);
const SOUND: ClipId = ClipId(2);
const V1: TrackId = TrackId(1);
const A1: TrackId = TrackId(2);

fn asset(id: u64) -> MediaAsset {
    MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: format!("/media/{id}.mov").into(),
        name: format!("recording {id}"),
        duration: TimeCode(1_000),
        fps: Rational::new(30, 1).unwrap(),
        kind: MediaKind::AudioVideo,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    }
}

/// Two recordings in the bin, one video track and one audio track.
fn empty() -> Document {
    let mut document = Document {
        fps: Rational::new(30, 1).unwrap(),
        resolution: (1920, 1080),
        media_pool: vec![asset(1), asset(2)],
        ..Document::default()
    };
    for (id, kind) in [(V1, TrackKind::Video), (A1, TrackKind::Audio)] {
        let track = Track {
            id,
            kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        };
        apply(&mut document, Operation::AddTrack { track });
    }
    document
}

fn place(track: TrackId, asset: u64, at: i64) -> Operation {
    Operation::AddClip {
        track,
        asset: AssetId(asset),
        at: TimeCode(at),
        source: TimeCode(0)..TimeCode(60),
    }
}

fn link() -> Operation {
    Operation::LinkClips {
        clips: vec![PICTURE, SOUND],
    }
}

/// The first recording, placed the way the media bin places it.
fn placed() -> Document {
    let mut document = empty();
    for operation in [place(V1, 1, 0), place(A1, 1, 0), link()] {
        apply(&mut document, operation);
    }
    document
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "every caller builds the edit in place"
)]
fn apply(document: &mut Document, operation: Operation) {
    operation.apply(document).expect("the edit applies");
    document.validate().expect("the project stays valid");
}

/// The clips on this timeline that are heard.
fn heard(document: &Document) -> Vec<ClipId> {
    (document.tracks.iter())
        .flat_map(|track| &track.clips)
        .filter(|clip| document.clip_plays_media(clip))
        .map(|clip| clip.id)
        .collect()
}

#[test]
fn linking_a_recordings_picture_and_sound_leaves_one_of_them_audible() {
    let mut document = empty();
    apply(&mut document, place(V1, 1, 0));
    assert_eq!(heard(&document), [PICTURE], "alone, it plays its own sound");
    apply(&mut document, place(A1, 1, 0));
    apply(&mut document, link());
    assert_eq!(heard(&document), [SOUND]);
}

/// Making the sound start early, or replacing it, begins with unlinking or
/// deleting it. Neither may bring a second copy back on the video track.
#[test]
fn the_picture_stays_silent_once_its_sound_was_on_its_own_clip() {
    let mut unlinked = placed();
    apply(
        &mut unlinked,
        Operation::UnlinkClips {
            clips: vec![PICTURE, SOUND],
        },
    );
    assert_eq!(heard(&unlinked), [SOUND]);
    apply(&mut unlinked, Operation::DeleteClip { clip: SOUND });
    assert_eq!(heard(&unlinked), []);
}

/// A song under a picture is not the picture's sound.
#[test]
fn linking_other_sound_keeps_the_pictures_own() {
    let mut document = empty();
    for operation in [place(V1, 1, 0), place(A1, 2, 0), link()] {
        apply(&mut document, operation);
    }
    assert_eq!(heard(&document), [PICTURE, SOUND]);
}

#[test]
fn a_source_edit_plays_only_the_sound_it_was_asked_for() {
    let patched = |video_track, audio_track| {
        let mut document = empty();
        apply(
            &mut document,
            Operation::PatchedThreePointEdit {
                asset: AssetId(1),
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(60)),
                timeline_in: Some(TimeCode(0)),
                timeline_out: None,
                mode: ThreePointMode::Overwrite,
                video_track,
                audio_track,
            },
        );
        (heard(&document).len(), document)
    };
    let (sounds, both) = patched(Some(V1), Some(A1));
    assert_eq!(sounds, 1);
    assert_eq!(heard(&both), [both.tracks[1].clips[0].id]);
    assert_eq!(patched(Some(V1), None).0, 0, "picture only");
    assert_eq!(patched(None, Some(A1)).0, 1, "sound only");
}

/// Turning a silent clip up would do nothing, so it says where to do it.
#[test]
fn sound_edits_on_a_picture_only_clip_are_refused() {
    let document = placed();
    let edits = |clip| {
        [
            Operation::SetClipAudio {
                clip,
                gain_tenth_db: -30,
                fade_in_frames: TimeCode(0),
                fade_out_frames: TimeCode(0),
            },
            Operation::SetClipGainEnvelope {
                clip,
                curve: Some(AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode(0),
                        value: -30,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                }),
            },
        ]
    };
    for edit in edits(PICTURE) {
        assert_eq!(
            edit.apply(&mut document.clone()),
            Err(OpError::PictureOnlyClipHasNoAudio(PICTURE))
        );
    }
    for edit in edits(SOUND) {
        apply(&mut document.clone(), edit);
    }
}

/// On an audio track there is no picture, so the clip is its sound again.
#[test]
fn a_picture_only_clip_moved_to_an_audio_track_is_heard() {
    let mut document = placed();
    let moved = Operation::MoveClip {
        clip: PICTURE,
        to_track: A1,
        to: TimeCode(200),
    };
    apply(
        &mut document,
        Operation::UnlinkClips {
            clips: vec![PICTURE, SOUND],
        },
    );
    apply(&mut document, moved);
    assert_eq!(heard(&document), [SOUND, PICTURE]);
}

/// Cutting the pair, and taking it in and out of a composite shot, keeps every
/// piece on its own side.
#[test]
fn pieces_and_copies_of_a_picture_only_clip_stay_silent() {
    let mut document = placed();
    apply(
        &mut document,
        Operation::SplitClip {
            clip: PICTURE,
            at: TimeCode(20),
        },
    );
    let silent = |document: &Document, timeline: &str| {
        for track in &document.tracks {
            for clip in track.clips.iter().filter(|clip| clip.content.is_media()) {
                assert_eq!(
                    document.clip_plays_media(clip),
                    track.kind == TrackKind::Audio,
                    "{timeline}: {clip:?}"
                );
            }
        }
    };
    silent(&document, "split");

    let shot = CompositeId(1);
    let clips = document.every_clip().map(|clip| clip.id).collect();
    apply(
        &mut document,
        Operation::MakeComposite {
            composite: shot,
            name: "shot".to_owned(),
            clips,
        },
    );
    silent(&document.opened_at(shot).unwrap(), "inside a shot");
    let clips = (document.tracks.iter())
        .flat_map(|track| track.clips.iter().map(|clip| clip.id))
        .collect();
    apply(&mut document, Operation::BreakComposite { clips });
    silent(&document, "broken apart");
}

/// Only a clip that is there for its picture says so in a saved project.
#[test]
fn a_saved_project_names_picture_only_clips_and_no_others() {
    let document = placed();
    let saved = serde_json::to_value(&document).unwrap();
    let clip = |track: usize| &saved["tracks"][track]["clips"][0];
    assert_eq!(clip(0)["picture_only"], true);
    assert!(clip(1).get("picture_only").is_none());
    assert_eq!(serde_json::from_value::<Document>(saved).unwrap(), document);
}

#[test]
fn replacement_that_matches_a_linked_partner_plays_once() {
    for (clip, asset) in [(PICTURE, AssetId(2)), (SOUND, AssetId(1))] {
        for fit in [false, true] {
            let mut document = empty();
            for operation in [place(V1, 1, 0), place(A1, 2, 0), link()] {
                apply(&mut document, operation);
            }
            assert_eq!(heard(&document), [PICTURE, SOUND]);
            let source = TimeCode(0)..TimeCode(60);
            let replace = if fit {
                Operation::FitToFill {
                    clip,
                    asset,
                    source,
                }
            } else {
                Operation::ReplaceClip {
                    clip,
                    asset,
                    source,
                }
            };
            apply(&mut document, replace);
            assert_eq!(heard(&document), [SOUND]);
            apply(&mut document, Operation::UnlinkClips { clips: vec![SOUND] });
            assert_eq!(heard(&document), [SOUND]);
        }
    }
}

fn drop_at(clip: u64, to_track: TrackId, to: i64) -> ClipMove {
    ClipMove {
        clip: ClipId(clip),
        to_track,
        to: TimeCode(to),
    }
}

#[test]
fn overwritten_picture_and_sound_keep_a_separate_link_at_each_end() {
    let mut document = placed();
    for track in [V1, A1] {
        apply(
            &mut document,
            Operation::AddClip {
                track,
                asset: AssetId(2),
                at: TimeCode(120),
                source: TimeCode(0)..TimeCode(200),
            },
        );
    }
    apply(
        &mut document,
        Operation::LinkClips {
            clips: vec![ClipId(3), ClipId(4)],
        },
    );
    apply(
        &mut document,
        Operation::OverwriteMove {
            moves: vec![drop_at(1, V1, 180), drop_at(2, A1, 180)],
        },
    );
    let picture = &document.tracks[0].clips;
    let sound = &document.tracks[1].clips;
    assert_eq!((picture.len(), sound.len()), (3, 3));
    let mut links = std::collections::BTreeSet::new();
    for (video, audio) in picture.iter().zip(sound) {
        assert_eq!(video.timeline_start, audio.timeline_start);
        assert_eq!(video.source_range, audio.source_range);
        assert_eq!(video.link, audio.link);
        assert!(links.insert(video.link.unwrap()));
        assert!(video.picture_only);
        assert!(document.clip_plays_media(audio));
    }
}

#[test]
fn separated_destinations_preserve_the_material_between_them() {
    let mut document = empty();
    apply(&mut document, place(V1, 1, 0));
    apply(&mut document, place(V1, 1, 90));
    apply(
        &mut document,
        Operation::AddClip {
            track: V1,
            asset: AssetId(2),
            at: TimeCode(180),
            source: TimeCode(0)..TimeCode(240),
        },
    );
    document.tracks[0].clips[2].transition_in = Some(Transition {
        name: "crossfade".into(),
        duration: TimeCode(30),
    });
    document.validate().unwrap();
    apply(
        &mut document,
        Operation::OverwriteMove {
            moves: vec![drop_at(1, V1, 190), drop_at(2, V1, 280)],
        },
    );
    let remaining: Vec<_> = document.tracks[0]
        .clips
        .iter()
        .filter(|c| c.asset == AssetId(2))
        .map(|c| {
            (
                c.timeline_start.0,
                c.source_range.start.0..c.source_range.end.0,
            )
        })
        .collect();
    assert_eq!(remaining, [(180, 0..10), (250, 70..100), (340, 160..240)]);
    assert_eq!(
        document.tracks[0].clips[0]
            .transition_in
            .as_ref()
            .unwrap()
            .duration,
        TimeCode(10)
    );
}

#[test]
fn invalid_drop_rolls_back_every_cut() {
    let mut document = placed();
    apply(&mut document, place(V1, 2, 90));
    let before = document.clone();
    for moves in [
        vec![drop_at(1, V1, 100), drop_at(2, V1, 100)],
        vec![drop_at(1, V1, 100), drop_at(1, V1, 200)],
        vec![drop_at(1, V1, 100), drop_at(2, TrackId(999), 200)],
    ] {
        assert!(
            Operation::OverwriteMove { moves }
                .apply(&mut document)
                .is_err()
        );
        assert_eq!(document, before);
    }
}

#[test]
fn invalid_picture_only_flag_cannot_silence_an_audio_track_on_load() {
    let mut document = placed();
    document.tracks[1].clips[0].picture_only = true;
    assert!(matches!(
        document.validate(),
        Err(OpError::InvalidPictureOnlyClip(SOUND))
    ));
}
