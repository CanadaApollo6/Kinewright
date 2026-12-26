//! What the moves of a title that was cut do when an edit moves its ends.

use super::*;

/// A title at frames 4 to 36, cut on both sides from one of 40 frames.
const MIDDLE: ClipId = ClipId(2);
const RIGHT: ClipId = ClipId(3);

fn split(document: &mut Document, clip: ClipId, at: i64) {
    let at = TimeCode(at);
    apply(document, [Operation::SplitClip { clip, at }]);
}

fn cut_on_both_sides() -> Document {
    let mut document = fixture("abcdef", 40);
    split(&mut document, TITLE, 4);
    split(&mut document, MIDDLE, 36);
    assert_eq!(hidden(&document), [(4, 0, 36), (32, 4, 4), (4, 36, 0)]);
    document
}

/// The length of each title in order, and the frames of its moves that are
/// hidden at its start and at its end.
fn hidden(document: &Document) -> Vec<(i64, i64, i64)> {
    titles(document)
        .map(|(clip, title)| {
            let held = title.lettering.as_deref().unwrap();
            (length(clip), held.hidden_before.0, held.hidden_after.0)
        })
        .collect()
}

fn length(clip: &Clip) -> i64 {
    clip.source_range.end.0 - clip.source_range.start.0
}

fn range(from: i64, to: i64) -> std::ops::Range<TimeCode> {
    TimeCode(from)..TimeCode(to)
}

fn trim(clip: ClipId, from: i64, to: i64) -> Operation {
    let new_source = range(from, to);
    Operation::TrimClip { clip, new_source }
}

/// A move that starts or ends with its clip has every letter away there.
fn whole_moves_reach_their_ends(document: &Document) {
    for (clip, title) in titles(document) {
        let (held, length) = (title.lettering.as_deref().unwrap(), length(clip));
        if held.entrance.is_some() && held.hidden_before.0 == 0 {
            assert_eq!(opacities(title, 0, length), [0.0; 6]);
        }
        if held.exit.is_some() && held.hidden_after.0 == 0 {
            assert_eq!(opacities(title, length - 1, length), [0.0; 6]);
        }
    }
}

#[test]
fn a_trimmed_end_starts_or_ends_the_moves_again() {
    for (from, to, expected) in [
        (0, 32, (32, 4, 4)),
        (0, 26, (26, 4, 0)),
        (2, 32, (30, 0, 4)),
        (3, 31, (28, 0, 0)),
        (0, 48, (48, 4, 0)),
        // Too short for both moves with four frames hidden at the start.
        (0, 12, (12, 0, 0)),
    ] {
        let mut document = cut_on_both_sides();
        let start = document.clip(MIDDLE).unwrap().source_range.start.0;
        apply(&mut document, [Operation::DeleteClip { clip: RIGHT }]);
        apply(&mut document, [trim(MIDDLE, start + from, start + to)]);
        assert_eq!(hidden(&document)[1], expected, "{from}..{to}");
        whole_moves_reach_their_ends(&document);
    }
}

/// Both cases of the review: the rest of a cut title trimmed very short, and a
/// half that was sped up made longer.
#[test]
fn a_trim_after_a_cut_plays_like_an_uncut_title() {
    for (whole, at, clip, to, length) in [(40, 10, MIDDLE, 18, 8), (12, 6, TITLE, 30, 30)] {
        let mut document = fixture("abcdef", whole);
        split(&mut document, TITLE, at);
        if clip == TITLE {
            apply(&mut document, [Operation::DeleteClip { clip: MIDDLE }]);
        }
        let start = document.clip(clip).unwrap().source_range.start.0;
        apply(&mut document, [trim(clip, start, to)]);
        let of_that_length = fixture("abcdef", length);
        let trimmed = titles(&document).find(|(held, _)| held.id == clip).unwrap();
        assert_eq!(self::length(trimmed.0), length);
        if clip == MIDDLE {
            for at in 0..length {
                let expected = pieces(title(&of_that_length), at, length);
                assert_eq!(pieces(trimmed.1, at, length), expected, "frame {at}");
            }
        } else {
            assert_eq!(opacities(trimmed.1, length - 1, length), [0.0; 6]);
        }
    }
}

#[test]
fn a_roll_and_a_slide_renew_the_ends_they_move() {
    let roll = |to| Operation::RollEdit {
        left_clip: TITLE,
        right_clip: MIDDLE,
        to: TimeCode(to),
    };
    let mut document = cut_on_both_sides();
    apply(&mut document, [roll(20)]);
    // The exit went with the cut at frame 4, and a roll does not bring it back.
    assert_eq!(hidden(&document), [(20, 0, 0), (16, 0, 0), (4, 36, 0)]);
    whole_moves_reach_their_ends(&document);

    let mut document = cut_on_both_sides();
    apply(&mut document, [roll(5)]);
    assert_eq!(hidden(&document), [(5, 0, 0), (31, 0, 4), (4, 36, 0)]);
    whole_moves_reach_their_ends(&document);

    let mut document = cut_on_both_sides();
    let to = TimeCode(3);
    let slide = Operation::SlideClip { clip: MIDDLE, to };
    apply(&mut document, [slide]);
    assert_eq!(hidden(&document), [(3, 0, 0), (32, 4, 4), (5, 0, 0)]);
    whole_moves_reach_their_ends(&document);
}

/// The middle title cut at frame 30, inside its exit, by everything that puts
/// something else there. A plain split keeps what the cut hid.
#[test]
fn an_insert_and_an_overwrite_renew_the_ends_they_make() {
    use ThreePointMode::{Insert, Overwrite};
    let mut document = cut_on_both_sides();
    add_a_shot_and_another_track(&mut document);
    let mut apart = document.clone();
    split(&mut apart, MIDDLE, 30);
    let middle = |document: &Document| -> Vec<_> {
        let near = |clip: &Clip| (4..46).contains(&clip.timeline_start.0);
        let all = titles(document).zip(hidden(document));
        let mut found: Vec<_> = all
            .filter(|((clip, _), _)| near(clip))
            .map(|((clip, _), hidden)| (clip.timeline_start.0, hidden))
            .collect();
        found.truncate(2);
        found
    };
    assert_eq!(middle(&apart), [(4, (26, 4, 10)), (30, (6, 30, 4))]);

    let marks = |mode| {
        (
            Some(TimeCode(0)),
            Some(TimeCode(3)),
            Some(TimeCode(30)),
            mode,
        )
    };
    let three_point = |mode| {
        let (source_in, source_out, timeline_in, mode) = marks(mode);
        Operation::ThreePointEdit {
            track: TrackId(1),
            asset: AssetId(1),
            source_in,
            source_out,
            timeline_in,
            timeline_out: None,
            mode,
        }
    };
    let patched = |mode| {
        let (source_in, source_out, timeline_in, mode) = marks(mode);
        Operation::PatchedThreePointEdit {
            asset: AssetId(1),
            source_in,
            source_out,
            timeline_in,
            timeline_out: None,
            mode,
            video_track: Some(TrackId(1)),
            audio_track: None,
        }
    };
    let paste = |mode| {
        let mut clip = document.clip(OTHER).unwrap().clone();
        clip.id = ClipId(90);
        clip.timeline_start = TimeCode(30);
        Operation::PasteClips {
            mode,
            clips: vec![PastedClip {
                track: TrackId(1),
                clip,
            }],
            remove: Vec::new(),
        }
    };
    let moved = Operation::OverwriteMove {
        moves: vec![ClipMove {
            clip: OTHER,
            to_track: TrackId(1),
            to: TimeCode(30),
        }],
    };
    for operation in [three_point(Insert), patched(Insert), paste(Insert)] {
        let mut after = document.clone();
        apply(&mut after, [operation.clone()]);
        let expected = [(4, (26, 4, 0)), (33, (6, 0, 0))];
        assert_eq!(middle(&after), expected, "{operation:?}");
        whole_moves_reach_their_ends(&after);
    }
    for operation in [
        three_point(Overwrite),
        patched(Overwrite),
        paste(Overwrite),
        moved,
    ] {
        let mut after = document.clone();
        apply(&mut after, [operation.clone()]);
        let expected = [(4, (26, 4, 0)), (33, (3, 0, 0))];
        assert_eq!(middle(&after), expected, "{operation:?}");
        whole_moves_reach_their_ends(&after);
    }
}

const OTHER: ClipId = ClipId(80);

/// Footage in the bin, and a solid of three frames on a second track.
fn add_a_shot_and_another_track(document: &mut Document) {
    document.media_pool.push(MediaAsset {
        id: AssetId(1),
        path: "source.mp4".into(),
        name: "source".into(),
        duration: TimeCode(60),
        fps: document.fps,
        kind: MediaKind::Video,
        resolution: Some(document.resolution),
        source_fingerprint: MediaSourceFingerprint::default(),
        remote_locator: None,
        color_description: ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    });
    let track = Track {
        id: TrackId(2),
        kind: TrackKind::Video,
        name: None,
        sync_lock: false,
        clips: Vec::new(),
    };
    let solid = Operation::AddSolidClip {
        track: TrackId(2),
        timeline_start: TimeCode(60),
        duration: TimeCode(3),
        color: SolidColor { r: 1, g: 2, b: 3 },
    };
    apply(document, [Operation::AddTrack { track }, solid]);
    document.tracks[1].clips[0].id = OTHER;
}

/// An edit that leaves an end alone says nothing about it, and undo brings a
/// cut title back as it was.
#[test]
fn undo_brings_back_what_a_cut_hid() {
    let before = cut_on_both_sides();
    let mut history =
        History::new(before.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    for edit in [trim(MIDDLE, 8, 30), trim(MIDDLE, 4, 36)] {
        history.execute(Command::Do(edit)).unwrap();
        history.execute(Command::Undo).unwrap();
        assert_eq!(*history.document().as_ref(), before);
    }
    let mut same = before.clone();
    apply(&mut same, [trim(MIDDLE, 4, 36)]);
    assert_eq!(same, before);
}

#[test]
fn covering_a_whole_move_restarts_it_at_the_new_edge() {
    let mut document = fixture("abcdef", 40);
    add_a_shot_and_another_track(&mut document);
    // A plain split hides all of the 14-frame exit on the left and
    // entrance on the right. An edit that makes new ends must retain both.
    let mut trimmed = document.clone();
    apply(&mut trimmed, [trim(TITLE, 0, 20)]);
    let expected = titles(&trimmed).next().unwrap().1;
    for (mode, at, pieces) in [
        (ThreePointMode::Insert, 20, 2),
        (ThreePointMode::Overwrite, 20, 1),
        (ThreePointMode::Overwrite, 0, 1),
    ] {
        let mut after = document.clone();
        let edit = Operation::ThreePointEdit {
            track: TrackId(1),
            asset: AssetId(1),
            source_in: Some(TimeCode::ZERO),
            source_out: Some(TimeCode(20)),
            timeline_in: Some(TimeCode(at)),
            timeline_out: None,
            mode,
        };
        apply(&mut after, [edit]);
        let found: Vec<_> = titles(&after).map(|(_, title)| title).collect();
        assert_eq!(found, vec![expected; pieces], "{mode:?} at {at}");
        whole_moves_reach_their_ends(&after);
    }
}

#[test]
fn setting_a_move_on_a_short_piece_plays_it_whole() {
    let mut cut = cut_on_both_sides();
    for (clip, animation) in [
        (TITLE, TitleAnimation::Entrance(Some(rise()))),
        (RIGHT, TitleAnimation::Exit(Some(rise()))),
    ] {
        let mut fresh = plain("abcdef", 4);
        apply(&mut fresh, [animate(animation.clone())]);
        apply(&mut cut, [Operation::SetTitleAnimation { clip, animation }]);
        let part = cut.clip(clip).unwrap().content.title().unwrap();
        for at in 0..4 {
            assert_eq!(
                pieces(part, at, 4),
                pieces(title(&fresh), at, 4),
                "{clip:?} at {at}"
            );
        }
    }
    assert_eq!(hidden(&cut), [(4, 0, 0), (32, 4, 4), (4, 0, 0)]);
}

#[test]
fn replacing_a_move_leaves_the_other_cut_only_if_both_moves_fit() {
    let mut longer = rise();
    longer.length_frames = 32;
    for (animation, expected) in [
        (TitleAnimation::Entrance(Some(rise())), (32, 0, 4)),
        (TitleAnimation::Exit(Some(rise())), (32, 4, 0)),
        (TitleAnimation::Entrance(Some(longer)), (32, 0, 0)),
        (TitleAnimation::Exit(Some(longer)), (32, 0, 0)),
    ] {
        let mut cut = cut_on_both_sides();
        apply(
            &mut cut,
            [Operation::SetTitleAnimation {
                clip: MIDDLE,
                animation,
            }],
        );
        assert_eq!(hidden(&cut)[1], expected);
        let middle = cut.clip(MIDDLE).unwrap().content.title().unwrap();
        assert!((0..32).any(|at| pieces(middle, at, 32).is_none()));
    }
}

#[test]
fn clearing_an_absent_move_keeps_the_opposite_moves_clock() {
    let mut cut = fixture("abcdef", 40);
    apply(
        &mut cut,
        [animate(TitleAnimation::LetterSpacing(Some(spacing(&[
            (0, 0),
            (39, 100),
        ]))))],
    );
    split(&mut cut, TITLE, 4);
    split(&mut cut, MIDDLE, 36);
    for (clip, animation) in [
        (TITLE, TitleAnimation::Exit(None)),
        (RIGHT, TitleAnimation::Entrance(None)),
    ] {
        let before = cut.clip(clip).unwrap().content.title().unwrap().clone();
        apply(&mut cut, [Operation::SetTitleAnimation { clip, animation }]);
        let after = cut.clip(clip).unwrap().content.title().unwrap();
        for at in 0..4 {
            assert_eq!(
                pieces(after, at, 4),
                pieces(&before, at, 4),
                "{clip:?} at {at}"
            );
        }
        assert_eq!(&before, after);
    }
}
