//! What an edit that moves the ends of a clip does to a title's moves.
//!
//! A cut hides a part of a title's entrance or exit, and both halves go on
//! showing what they showed. An edit that moves an end of a clip is no cut: the
//! entrance then starts with the clip again, or the exit ends with it. Every
//! operation that moves an end comes through here.
use super::{ClipContent, ClipId, Document, OpError, TimeCode, Title, find_clip};

/// A split or a broken-up shot keeps playing the original animation.
/// An insert or overwrite gives each new edge its own complete move.
#[derive(Clone, Copy)]
pub(crate) enum TitleEnds {
    Cut,
    Restart,
}

impl TitleEnds {
    pub(super) fn apply(
        self,
        title: &mut Title,
        before: TimeCode,
        after: TimeCode,
        whole: TimeCode,
    ) {
        match self {
            Self::Cut => title.cut_moves(before, after, whole),
            Self::Restart => title.renew_moves(
                before.0 > 0,
                after.0 > 0,
                TimeCode(whole.0 - before.0 - after.0),
            ),
        }
    }
}

/// Say that an edit moved the start or the end of a clip.
pub(super) fn moved(
    doc: &mut Document,
    clip_id: ClipId,
    start: bool,
    end: bool,
) -> Result<(), OpError> {
    let (track, index) = find_clip(doc, clip_id)?;
    let duration = doc.clip_duration(&doc.tracks[track].clips[index])?;
    if let ClipContent::Title(title) = &mut doc.tracks[track].clips[index].content {
        title.renew_moves(start, end, duration);
    }
    Ok(())
}
