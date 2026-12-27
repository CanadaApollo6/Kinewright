use std::cmp::Reverse;

use kinewright_core::{AUDIO_EDIT_RATE, Clip, ClipId, Document, TimeCode, frames_covering_samples};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Edge {
    Start,
    End,
    Sample(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EditPoint {
    clip: ClipId,
    edge: Edge,
}

impl EditPoint {
    pub(super) const fn sample(clip: ClipId, at: u64) -> Self {
        Self {
            clip,
            edge: Edge::Sample(at),
        }
    }

    pub(crate) fn nearest(doc: &Document, at: TimeCode, selected: Option<ClipId>) -> Option<Self> {
        interior_edges(doc)
            .min_by_key(|&(point, edit)| (edit.0.abs_diff(at.0), edit, point.rank(selected)))
            .map(|(point, _)| point)
    }

    pub(crate) fn adjacent(self, doc: &Document, forward: bool) -> Option<Self> {
        let from = self.position(doc)?;
        let edges = interior_edges(doc);
        let order = |point: Self| point.rank(Some(self.clip));
        let next = if forward {
            edges
                .filter(|&(_, edit)| edit > from)
                .min_by_key(|&(point, edit)| (edit, order(point)))
        } else {
            edges
                .filter(|&(_, edit)| edit < from)
                .min_by_key(|&(point, edit)| (Reverse(edit), order(point)))
        };
        next.map(|(point, _)| point)
    }

    pub(crate) fn position(self, doc: &Document) -> Option<TimeCode> {
        let edit = edge_time(doc, doc.clip(self.clip)?, self.edge)?;
        (matches!(self.edge, Edge::Sample(_)) || is_interior(doc, edit)).then_some(edit)
    }

    fn rank(self, preferred: Option<ClipId>) -> (bool, Edge, ClipId) {
        (Some(self.clip) != preferred, self.edge, self.clip)
    }
}

pub(crate) fn adjacent_edit(
    document: &Document,
    from: TimeCode,
    forward: bool,
) -> Option<TimeCode> {
    let edits = edges(document).map(|(_, edit)| edit);
    if forward {
        edits.filter(|edit| *edit > from).min()
    } else {
        edits.filter(|edit| *edit < from).max()
    }
}

fn edge_time(doc: &Document, clip: &Clip, edge: Edge) -> Option<TimeCode> {
    match edge {
        Edge::Start => Some(clip.timeline_start),
        Edge::Sample(at) => {
            let range = clip.sample_audio()?.project().ok()?;
            if !(range.start..=range.end).contains(&at) {
                return None;
            }
            let sample = at.min(range.end - 1);
            Some(frames_covering_samples(&(sample..sample + 1), AUDIO_EDIT_RATE, doc.fps).start)
        }
        Edge::End => doc
            .clip_duration(clip)
            .ok()
            .and_then(|duration| clip.timeline_start.checked_add(duration)),
    }
}

fn is_interior(doc: &Document, edit: TimeCode) -> bool {
    TimeCode::ZERO < edit && edit < doc.duration
}

fn edges(doc: &Document) -> impl Iterator<Item = (EditPoint, TimeCode)> + '_ {
    doc.tracks
        .iter()
        .flat_map(|track| &track.clips)
        .flat_map(move |clip| {
            [Edge::Start, Edge::End]
                .into_iter()
                .filter_map(move |edge| {
                    let point = EditPoint {
                        clip: clip.id,
                        edge,
                    };
                    edge_time(doc, clip, edge).map(|edit| (point, edit))
                })
        })
}

fn interior_edges(doc: &Document) -> impl Iterator<Item = (EditPoint, TimeCode)> + '_ {
    edges(doc).filter(move |&(_, edit)| is_interior(doc, edit))
}

#[cfg(test)]
mod tests {
    use kinewright_core::{ClipContent, SolidColor, Track, TrackId, TrackKind};

    use super::*;

    const V1: usize = 0;
    const A1: usize = 1;

    fn clip(id: u64, start: i64, end: i64) -> Clip {
        Clip::showing(
            ClipId(id),
            ClipContent::Solid(SolidColor::default()),
            TimeCode::ZERO..TimeCode(end - start),
            TimeCode(start),
        )
    }

    fn track(id: u64, kind: TrackKind, clips: Vec<Clip>) -> Track {
        Track {
            id: TrackId(id),
            kind,
            name: None,
            sync_lock: true,
            clips,
        }
    }

    fn document(video: Vec<Clip>, audio: Vec<Clip>) -> Document {
        let mut doc = Document {
            tracks: vec![
                track(1, TrackKind::Video, video),
                track(2, TrackKind::Audio, audio),
            ],
            ..Document::default()
        };
        refresh_duration(&mut doc);
        doc
    }

    fn refresh_duration(doc: &mut Document) {
        doc.duration = doc
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .map(|clip| clip.timeline_start.0 + doc.clip_duration(clip).unwrap().0)
            .max()
            .map_or(TimeCode::ZERO, TimeCode);
    }

    fn place(doc: &mut Document, lane: usize, index: usize, start: i64, end: i64) {
        let id = doc.tracks[lane].clips[index].id;
        doc.tracks[lane].clips[index] = clip(id.0, start, end);
        refresh_duration(doc);
    }

    fn at(frame: i64) -> TimeCode {
        TimeCode(frame)
    }

    fn split_cut() -> Document {
        document(
            vec![clip(1, 0, 100), clip(2, 100, 200), clip(3, 260, 400)],
            vec![clip(11, 0, 110), clip(12, 110, 200), clip(13, 260, 400)],
        )
    }

    fn nearest_position(doc: &Document, frame: i64, selected: Option<u64>) -> Option<TimeCode> {
        EditPoint::nearest(doc, at(frame), selected.map(ClipId))?.position(doc)
    }

    #[test]
    fn nearest_finds_closest_edit_across_tracks_and_inside_gaps() {
        let doc = split_cut();
        assert_eq!(nearest_position(&doc, 104, None), Some(at(100)));
        assert_eq!(nearest_position(&doc, 106, None), Some(at(110)));
        assert_eq!(nearest_position(&doc, 215, None), Some(at(200)));
        assert_eq!(nearest_position(&doc, 245, None), Some(at(260)));
        assert_eq!(nearest_position(&doc, -50, None), Some(at(100)));
        assert_eq!(nearest_position(&doc, 9_000, None), Some(at(260)));
    }

    #[test]
    fn nearest_breaks_ties_earlier_then_selected_then_start_edge() {
        let doc = split_cut();
        assert_eq!(nearest_position(&doc, 105, None), Some(at(100)));
        assert_eq!(nearest_position(&doc, 230, Some(3)), Some(at(200)));

        let unselected = EditPoint::nearest(&doc, at(100), None).unwrap();
        let unrelated = EditPoint::nearest(&doc, at(100), Some(ClipId(12))).unwrap();
        let outgoing = EditPoint::nearest(&doc, at(100), Some(ClipId(1))).unwrap();
        let incoming = EditPoint::nearest(&doc, at(100), Some(ClipId(2))).unwrap();
        assert_eq!(unselected, incoming);
        assert_eq!(unrelated, incoming);
        assert_ne!(outgoing, incoming);

        let mut trimmed = doc;
        place(&mut trimmed, V1, 0, 0, 90);
        assert_eq!(outgoing.position(&trimmed), Some(at(90)));
        assert_eq!(incoming.position(&trimmed), Some(at(100)));
    }

    #[test]
    fn sequence_start_and_end_are_never_edit_points() {
        let single = document(vec![clip(1, 0, 100)], Vec::new());
        assert_eq!(EditPoint::nearest(&single, at(0), None), None);
        assert_eq!(EditPoint::nearest(&single, at(100), None), None);
        assert_eq!(EditPoint::nearest(&Document::default(), at(0), None), None);

        let staggered = document(vec![clip(1, 40, 100)], vec![clip(11, 0, 60)]);
        assert_eq!(nearest_position(&staggered, 0, None), Some(at(40)));
        assert_eq!(nearest_position(&staggered, 100, None), Some(at(60)));
    }

    #[test]
    fn adjacent_steps_once_per_time_without_wrapping() {
        let doc = split_cut();
        let walk = |from: EditPoint, forward: bool| -> Vec<TimeCode> {
            std::iter::successors(Some(from), |point| point.adjacent(&doc, forward))
                .take(10)
                .map(|point| point.position(&doc).unwrap())
                .collect()
        };
        let first = EditPoint::nearest(&doc, at(100), None).unwrap();
        let last = EditPoint::nearest(&doc, at(260), None).unwrap();
        assert_eq!(walk(first, true), [at(100), at(110), at(200), at(260)]);
        assert_eq!(walk(last, false), [at(260), at(200), at(110), at(100)]);
    }

    #[test]
    fn adjacent_stays_on_the_same_clip_when_it_has_an_edge_there() {
        let doc = split_cut();
        let audio_cut = EditPoint::nearest(&doc, at(110), Some(ClipId(12))).unwrap();
        let next = audio_cut.adjacent(&doc, true).unwrap();
        assert_eq!(next.position(&doc), Some(at(200)));

        let mut trimmed = doc;
        place(&mut trimmed, V1, 1, 100, 190);
        assert_eq!(next.position(&trimmed), Some(at(200)));
    }

    #[test]
    fn edit_point_follows_its_edge_through_roll_slide_and_undo() {
        let original = split_cut();
        let point = EditPoint::nearest(&original, at(100), Some(ClipId(2))).unwrap();

        let mut edited = original.clone();
        place(&mut edited, V1, 0, 0, 120);
        place(&mut edited, V1, 1, 120, 200);
        assert_eq!(point.position(&edited), Some(at(120)));
        assert_eq!(
            point
                .adjacent(&edited, false)
                .and_then(|previous| previous.position(&edited)),
            Some(at(110))
        );

        place(&mut edited, V1, 0, 0, 140);
        place(&mut edited, V1, 1, 140, 220);
        place(&mut edited, V1, 2, 220, 400);
        assert_eq!(point.position(&edited), Some(at(140)));

        assert_eq!(point.position(&original), Some(at(100)));
    }

    #[test]
    fn edit_point_is_lost_when_its_clip_goes_or_its_edge_leaves_the_interior() {
        let doc = split_cut();
        let start = EditPoint::nearest(&doc, at(260), Some(ClipId(3))).unwrap();
        let end = EditPoint::nearest(&doc, at(200), Some(ClipId(12))).unwrap();

        let mut removed = doc.clone();
        removed.tracks[V1].clips.truncate(2);
        assert_eq!(start.position(&removed), None);
        assert_eq!(start.adjacent(&removed, true), None);
        assert_eq!(start.adjacent(&removed, false), None);

        let mut to_start = doc.clone();
        to_start.tracks[V1].clips = vec![clip(3, 0, 100), clip(2, 100, 200)];
        refresh_duration(&mut to_start);
        assert_eq!(start.position(&to_start), None);

        let mut to_end = doc;
        to_end.tracks[V1].clips.truncate(2);
        to_end.tracks[A1].clips.truncate(2);
        refresh_duration(&mut to_end);
        assert_eq!(end.position(&to_end), None);
    }

    #[test]
    fn adjacent_edit_includes_sequence_boundaries() {
        let doc = split_cut();
        assert_eq!(adjacent_edit(&doc, at(50), false), Some(at(0)));
        assert_eq!(adjacent_edit(&doc, at(100), true), Some(at(110)));
        assert_eq!(adjacent_edit(&doc, at(110), false), Some(at(100)));
        assert_eq!(adjacent_edit(&doc, at(300), true), Some(at(400)));
        assert_eq!(adjacent_edit(&doc, at(400), true), None);
        assert_eq!(adjacent_edit(&doc, at(0), false), None);
    }
}
