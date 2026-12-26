//! Edits that take a followed clip away, on every way the editor has.

use std::collections::BTreeSet;

use kinewright_core::{
    AssetId, ColorDescription, CopiedClips, MAIN_TIMELINE, MediaAsset, MediaKind,
    MediaSourceFingerprint, ThreePointMode,
};

use super::*;

const NAME: ClipId = ClipId(3);
const TAKE: AssetId = AssetId(1);

fn delete(clip: ClipId) -> Operation {
    Operation::DeleteClip { clip }
}

fn split(clip: ClipId, at: i64) -> Operation {
    Operation::SplitClip {
        clip,
        at: TimeCode(at),
    }
}

/// A camera take with sound, in the media pool of `document`.
pub(super) fn with_take(document: &mut Document) {
    let asset = MediaAsset {
        id: TAKE,
        path: "take.mov".into(),
        remote_locator: None,
        name: "take".to_owned(),
        duration: TimeCode(4_000),
        fps: document.fps,
        kind: MediaKind::AudioVideo,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint::unknown(),
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    (Operation::AddAsset { asset }).apply(document).unwrap();
}

fn overwrite(track: u64, at: i64, frames: i64) -> Operation {
    Operation::ThreePointEdit {
        track: TrackId(track),
        asset: TAKE,
        source_in: Some(TimeCode(0)),
        source_out: Some(TimeCode(frames)),
        timeline_in: Some(TimeCode(at)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
    }
}

fn after(document: &Document, operations: &[Operation]) -> Document {
    let mut after = document.clone();
    apply_batch(&mut after, operations).unwrap();
    after
}

/// The hand and the title follow the arm. A second solid lies further on.
fn followed() -> Document {
    let edits = [
        solid(1, 200, 50),
        follow(HAND, Some(ARM), None),
        follow(NAME, Some(ARM), None),
    ];
    after(&document(), &edits)
}

#[test]
fn ripple_deleting_several_clips_lets_their_layers_go() {
    let document = followed();
    let second = document.tracks[0].clips[1].id;
    let longer = after(
        &document,
        &[Operation::TrimClip {
            clip: ARM,
            new_source: TimeCode(0)..TimeCode(60),
        }],
    );
    // A parent with an unrelated clip, and a parent with a longer layer of its
    // own that closes the time for both.
    for (document, chosen) in [(document, [ARM, second]), (longer, [ARM, HAND])] {
        let before = seen(&document, NAME, 40);
        let mut project = Project::on(document.clone());
        let session = project.app.focused_mut();
        session.position = TimeCode(40);
        session.set_selection(crate::selection::Selection::one(chosen[0]).clicked(
            &document,
            chosen[1],
            crate::selection::Pick::Toggle,
        ));
        project.app.delete_selected_clips(true);
        project.settle();
        let left = project.document();
        for clip in chosen {
            assert!(left.clip(clip).is_none(), "{clip}: {}", project.app.status);
        }
        assert_eq!(parent(&left, NAME), None);
        let start = left.clip(NAME).unwrap().timeline_start.0;
        for (now, then) in seen(&left, NAME, 40 + start).into_iter().zip(before) {
            assert_near(now, then, 0.01);
        }
        project.app.undo();
        project.settle();
        assert_eq!(project.document().tracks, document.tracks);
    }
}

#[test]
fn covering_both_parts_of_a_cut_parent_lets_its_layers_go() {
    let mut document = after(&followed(), &[split(ARM, 50)]);
    with_take(&mut document);
    let patched = Operation::PatchedThreePointEdit {
        asset: TAKE,
        source_in: Some(TimeCode(0)),
        source_out: Some(TimeCode(100)),
        timeline_in: Some(TimeCode(0)),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
        video_track: Some(TrackId(1)),
        audio_track: None,
    };
    let other = document.tracks[0].clips[2].id;
    let copied = CopiedClips::copy(&document, &BTreeSet::from([other])).unwrap();
    let over = (copied.paste(&document, TimeCode(500), ThreePointMode::Overwrite)).unwrap();
    let mut pasted = over.operations;
    let Some(Operation::PasteClips { remove, .. }) = pasted.last_mut() else {
        panic!("{pasted:?}")
    };
    remove.extend([ARM, document.tracks[0].clips[1].id]);
    for edits in [vec![overwrite(1, 0, 100)], vec![patched], pasted] {
        let planned = letting_go(&document, TimeCode(7), edits.clone());
        let left = after(&document, &planned);
        assert!(left.clip(ARM).is_none(), "{edits:?}");
        for clip in [HAND, NAME] {
            assert_eq!(parent(&left, clip), None);
            for (now, then) in (seen(&left, clip, 7).into_iter()).zip(seen(&document, clip, 7)) {
                assert_near(now, then, 0.01);
            }
        }
    }
}

/// A person who drags a followed clip among the sound is told why it cannot go
/// there. Nobody asked for its layers to be let go.
#[test]
fn a_followed_clip_is_not_moved_to_an_audio_track() {
    let mut document = document();
    with_take(&mut document);
    let sound = Operation::AddTrack {
        track: Track {
            id: TrackId(9),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    };
    let document = after(
        &document,
        &[sound, overwrite(1, 200, 50), solid(2, 200, 50)],
    );
    let [take, layer] = [0, 1].map(|track: usize| document.tracks[track].clips[1].id);
    let document = after(&document, &[follow(layer, Some(take), None)]);
    let to_sound = Operation::MoveClip {
        clip: take,
        to_track: TrackId(9),
        to: TimeCode(200),
    };
    let edit = vec![to_sound.clone()];
    assert_eq!(letting_go(&document, TimeCode(210), edit.clone()), edit);
    let mut project = Project::on(document.clone());
    project.app.send_operation(to_sound);
    project.settle();
    assert_eq!(project.document().tracks, document.tracks);
}

#[test]
fn the_notice_names_the_track_of_a_parent_inside_a_shot() {
    const SHOT: kinewright_core::CompositeId = kinewright_core::CompositeId(1);
    let before = after(
        &followed(),
        &[Operation::MakeComposite {
            composite: SHOT,
            name: "sky".to_owned(),
            clips: vec![ARM, HAND, NAME],
        }],
    );
    assert!(
        before.clip(ARM).is_none(),
        "only the shot is on the timeline"
    );
    let free = [
        follow(HAND, None, None).inside(SHOT),
        follow(NAME, None, None).inside(SHOT),
        delete(ARM).inside(SHOT),
    ];
    let left = after(&before, &free);
    let shot = before.composite(SHOT).unwrap();
    let (index, track) = (shot.tracks.iter().enumerate())
        .find(|(_, track)| track.clips.iter().any(|clip| clip.id == ARM))
        .unwrap();
    let lane = lane_caption(track, index).0;
    assert_eq!(
        notice(&before, &left),
        Some(format!("2 layers no longer follow {lane} \u{b7} Solid"))
    );
    assert_ne!(SHOT, MAIN_TIMELINE);
}

/// The CPU time of this thread, which other work on the computer does not add
/// to. The system brings the count up to date when the thread gives way.
fn cpu_ns() -> u64 {
    std::thread::yield_now();
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
    stat.split_whitespace().next().unwrap().parse().unwrap()
}

/// What `work` costs, done over and over until the count is large enough to
/// trust.
fn cost(work: impl Fn()) -> u64 {
    let mut runs = 1;
    loop {
        let from = cpu_ns();
        (0..runs).for_each(|_| work());
        let spent = cpu_ns() - from;
        if spent > 40_000_000 {
            return spent / runs;
        }
        runs *= 2;
    }
}

/// `many` parents in a row on one track, each with a layer above it.
fn many_pairs(many: u64) -> Document {
    let mut document = after(&Document::default(), &[lane(1, None), lane(2, None)]);
    with_take(&mut document);
    for track in [1, 2] {
        let row: Vec<_> = (0..many)
            .map(|index| solid(track, i64::try_from(index).unwrap(), 1))
            .collect();
        apply_batch(&mut document, &row).unwrap();
    }
    for clip in &mut document.tracks[1].clips {
        clip.parent = Some(Box::new(ParentLink {
            clip: Some(ClipId(clip.id.0 - many)),
            ..ParentLink::default()
        }));
    }
    document.validate().unwrap();
    document
}

#[test]
fn an_edit_is_tried_once_for_the_layers_it_lets_go() {
    let mut project = Project::on(followed());
    TRIED.set(0);
    project.app.send_operation(delete(ARM));
    assert_eq!(TRIED.get(), 1);
    project.settle();
    assert_eq!(parent(&project.document(), HAND), None);
}

/// Four times as many followed clips take about four times as long, not
/// sixteen.
#[test]
fn many_parents_are_let_go_and_listed_in_linear_time() {
    let sizes = [250, 1_000].map(many_pairs);
    let ratio = |work: &dyn Fn(&Document)| {
        let [few, many] = [&sizes[0], &sizes[1]].map(|document| cost(|| work(document)));
        let shares = [few, many].map(|ns| ns.to_string().parse::<f64>().unwrap());
        shares[1] / shares[0]
    };
    let cleared = ratio(&|document| {
        let frames = i64::try_from(document.tracks[0].clips.len()).unwrap();
        let planned = letting_go(document, TimeCode(0), vec![overwrite(1, 0, frames)]);
        assert_eq!(planned.len(), document.tracks[0].clips.len() + 1);
    });
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let listed = ratio(&|document| {
        let clip = &document.tracks[1].clips[0];
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut chosen = None;
            choices(ui, &PlacedClips::on(document.timeline()), clip, &mut chosen);
        });
        let _ = crate::mixer_ui::take_strip_rects();
    });
    assert!(cleared < 9.0, "letting go: {cleared:.1} times");
    assert!(listed < 9.0, "the choices: {listed:.1} times");
}
