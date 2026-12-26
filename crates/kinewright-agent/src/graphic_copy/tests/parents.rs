use kinewright_core::{ParentLink, ParentOffset};

use super::*;

/// The name follows the bar, turned a little by hand when the link was made, and
/// the role follows the name.
fn linked() -> Document {
    let mut document = project();
    let turn = Operation::AddEffect {
        clip: BAR,
        effect: effect(20, "transform", "rotation_centidegrees", &[(0, 1_500)]),
    };
    for (operation, keep_at) in [(PERSON, BAR), (ROLE, PERSON)]
        .into_iter()
        .zip([Some(TimeCode(5)), None])
    {
        let (clip, parent) = operation;
        if clip == PERSON {
            turn.clone().inside(CARD).apply(&mut document).unwrap();
        }
        Operation::SetClipParent {
            clip,
            parent: Some(parent),
            keep_at,
            offset: None,
        }
        .inside(CARD)
        .apply(&mut document)
        .unwrap();
    }
    document
}

fn links(document: &Document, shot: CompositeId) -> Vec<(ClipId, ParentLink)> {
    (document.composite(shot).unwrap().tracks.iter())
        .flat_map(|track| &track.clips)
        .filter_map(|clip| Some((clip.id, *clip.parent.as_deref()?)))
        .collect()
}

/// The layers of a copy follow each other, not the layers of the original, and
/// sit on them in the same way.
#[test]
fn the_layers_of_a_copy_follow_its_own_layers() {
    let document = linked();
    let first = copy(&document, "First", &[title_text(PERSON, "Bo")]).unwrap();
    let once = applied(&document, &first);
    let original = links(&once, CARD);
    assert_ne!(original[0].1.offset, ParentOffset::NONE);
    let copied = links(&once, first.composite);
    assert_eq!(copied.len(), 2);
    let own: Vec<_> = (once.composite(first.composite).unwrap().tracks.iter())
        .flat_map(|track| &track.clips)
        .map(|clip| clip.id)
        .collect();
    for ((clip, link), (_, old)) in copied.iter().zip(&original) {
        assert_eq!(link.offset, old.offset);
        assert!(own.contains(clip) && own.contains(&link.clip.unwrap()));
        assert_ne!(link.clip, old.clip);
    }
    assert_eq!(
        copied[1].1.clip,
        Some(copied[0].0),
        "the role follows the name"
    );
    assert_eq!(once.composite(CARD), document.composite(CARD));
}
