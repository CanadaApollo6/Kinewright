use kinewright_core::{MatteChannel, TrackMatte};

use super::*;

/// The bar slides in through the letters of the title above it.
fn shaped() -> Document {
    let mut document = project();
    Operation::SetClipTrackMatte {
        clip: BAR,
        matte: Some(TrackMatte {
            track: TrackId(3),
            channel: MatteChannel::Luma,
            invert: true,
        }),
    }
    .inside(CARD)
    .apply(&mut document)
    .unwrap();
    document
}

/// The one matte in a shot, and the title track it should name there.
fn matte_and_words(document: &Document, shot: CompositeId) -> (TrackMatte, TrackId) {
    let tracks = &document.composite(shot).unwrap().tracks;
    let mut mattes = (tracks.iter())
        .flat_map(|track| &track.clips)
        .filter_map(|clip| clip.track_matte);
    let matte = mattes.next().unwrap();
    assert_eq!(mattes.next(), None);
    let words = (tracks.iter())
        .find(|track| track.name.as_deref() == Some("Words"))
        .unwrap();
    (matte, words.id)
}

#[test]
fn a_copy_and_its_copy_are_shaped_by_their_own_tracks() {
    let document = shaped();
    let first = copy(&document, "First", &[title_text(PERSON, "Bo")]).unwrap();
    let once = applied(&document, &first);
    let second = plan(
        &once,
        first.composite,
        "Second",
        TimeCode(200),
        None,
        &[],
        None,
    )
    .unwrap();
    let twice = applied(&once, &second);
    twice.validate().unwrap();
    let (original, words) = matte_and_words(&twice, CARD);
    assert_eq!(original.track, words);
    for shot in [first.composite, second.composite] {
        let (matte, words) = matte_and_words(&twice, shot);
        assert_ne!(words, original.track);
        assert_eq!(
            matte,
            TrackMatte {
                track: words,
                ..original
            }
        );
    }
    assert_eq!(twice.composite(CARD), document.composite(CARD));
}

#[test]
fn a_graphic_is_not_put_on_a_track_that_shapes_a_clip_then() {
    let mut document = project();
    apply_batch(
        &mut document,
        &[
            lane(20, TrackKind::Video, "Shape"),
            solid(1, 0, 150, TEAL),
            solid(20, 0, 50, TEAL),
        ],
    )
    .unwrap();
    let below = document.tracks[0].clips[0].id;
    Operation::SetClipTrackMatte {
        clip: below,
        matte: Some(TrackMatte {
            track: TrackId(20),
            channel: MatteChannel::Alpha,
            invert: true,
        }),
    }
    .apply(&mut document)
    .unwrap();

    let graphic = kinewright_core::BuiltInGraphic::TitleCard;
    let card = |at, track| plan_built_in(&document, graphic, "Placed", at, track, &[], None);
    let copied = |at, track| plan(&document, CARD, "Copy", at, track, &[], None);
    // Nothing is on the top track from frame 50 on, but it shapes the clip
    // below up to frame 150.
    for frame in [50, 100, 149] {
        let at = TimeCode(frame);
        for placed in [card(at, None).unwrap(), copied(at, None).unwrap()] {
            assert!(placed.creates_track, "frame {frame}");
            let after = applied(&document, &placed);
            let top = after.tracks.last().unwrap();
            assert_eq!((top.id, top.clips[0].id), (placed.track, placed.clip));
        }
    }
    // A person who names the track wants the graphic to shape the clip.
    let (at, top) = (TimeCode(100), TrackId(20));
    for placed in [
        card(at, Some(top)).unwrap(),
        copied(at, Some(top)).unwrap(),
        card(TimeCode(150), None).unwrap(),
        copied(TimeCode(150), None).unwrap(),
    ] {
        assert_eq!((placed.track, placed.creates_track), (top, false));
    }
}
