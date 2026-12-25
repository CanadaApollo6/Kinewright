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
