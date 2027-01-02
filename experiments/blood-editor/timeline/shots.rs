use std::{collections::BTreeSet, sync::Arc};

use kinewright_core::{
    Clip, ClipId, CompositeId, Document, MAIN_TIMELINE, Operation, Track, TrackKind, undo::History,
};

use super::{NextSelection, Timeline, editorial_markers, segments};
use crate::cut::{self, SelectedGroup};

pub(super) struct Shot {
    id: CompositeId,
    clip: ClipId,
}

fn shows(clip: &Clip, shot: CompositeId) -> bool {
    clip.content.composite() == Some(shot)
}

fn clips(doc: &Document) -> impl Iterator<Item = &Clip> {
    doc.tracks.iter().flat_map(|track| &track.clips)
}

fn placement(tracks: &[Track], shot: CompositeId, preferred: Option<ClipId>) -> Option<&Clip> {
    let mut matches = tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| shows(clip, shot));
    preferred
        .and_then(|id| matches.clone().find(|clip| clip.id == id))
        .or_else(|| matches.next())
}

impl Timeline {
    pub fn root_document(&self) -> &Arc<Document> {
        self.history.as_ref().map_or(&self.saved, History::document)
    }

    pub fn shot_depth(&self) -> usize {
        self.shots.len()
    }

    pub(super) fn shot_routes_audio(&self) -> bool {
        let root = self.root_document();
        let mut parent = root.timeline();
        for shot in &self.shots {
            let Some(opened) = placement(parent.tracks, shot.id, Some(shot.clip)) else {
                return false;
            };
            let routed = parent
                .tracks
                .iter()
                .filter(|track| track.kind == TrackKind::Audio)
                .flat_map(|track| &track.clips)
                .any(|clip| {
                    shows(clip, shot.id)
                        && clip.plays_in_real_time()
                        && (clip.id == opened.id
                            || (opened.link.is_some() && clip.link == opened.link))
                });
            if !routed {
                return false;
            }
            parent = root.composite_timeline(shot.id).expect("placed shot");
        }
        true
    }

    pub fn make_shot(&mut self) -> Result<(), String> {
        if self.selection.is_empty() {
            return Err("Select clips".into());
        }
        let composite = self
            .editable()?
            .next_composite_id()
            .map_err(|e| e.to_string())?;
        let make = Operation::MakeComposite {
            composite,
            name: format!("Shot {composite}"),
            clips: self.selection.iter().copied().collect(),
        };
        self.apply(vec![make], NextSelection::Keep)?;
        self.select_shot(composite, None);
        Ok(())
    }

    pub fn break_shot(&mut self) -> Result<(), String> {
        self.editable()?;
        let (clip, shot) = self.selected_shot()?;
        let before = self.document().clone();
        let mut shown = cut::link_group(&before, clip);
        shown.retain(|id| before.clip(*id).is_some_and(|clip| shows(clip, shot)));
        self.apply(
            vec![Operation::BreakComposite { clips: shown }],
            NextSelection::Clear,
        )?;
        let old: BTreeSet<_> = clips(&before).map(|clip| clip.id).collect();
        let copies: Vec<_> = clips(self.document())
            .map(|clip| clip.id)
            .filter(|id| !old.contains(id))
            .collect();
        if let Some(&primary) = copies.first() {
            self.set_selection(NextSelection::Set(SelectedGroup {
                primary,
                clips: copies.into_iter().collect(),
            }));
        }
        Ok(())
    }

    pub fn enter_shot(&mut self) -> Result<(), String> {
        let (clip, id) = self.selected_shot()?;
        self.shots.push(Shot { id, clip });
        self.show_timeline();
        self.set_selection(NextSelection::Clear);
        Ok(())
    }

    pub fn leave_shot(&mut self) -> Result<(), String> {
        let shot = self.shots.pop().ok_or("No open shot")?;
        self.show_timeline();
        self.select_shot(shot.id, Some(shot.clip));
        Ok(())
    }

    pub(super) fn follow_history(&mut self) {
        let root = self.root_document().clone();
        let open = self.document().timeline_id();
        let mut parent = MAIN_TIMELINE;
        let mut closed = None;
        self.shots.retain(|shot| {
            let placed = root
                .timelines()
                .filter(|timeline| timeline.id == parent)
                .flat_map(|timeline| timeline.tracks)
                .flat_map(|track| &track.clips)
                .any(|clip| shows(clip, shot.id));
            if placed {
                parent = shot.id;
            } else {
                closed.get_or_insert((shot.id, shot.clip));
            }
            placed
        });
        self.show_timeline();
        match closed {
            Some((shot, clip)) if self.document().timeline_id() != open => {
                self.select_shot(shot, Some(clip));
            }
            _ => self.sync_selection(),
        }
    }

    fn show_timeline(&mut self) {
        self.view = self.shots.last().map(|shot| {
            let view = self.root_document().opened_at(shot.id);
            Arc::new(view.expect("placed shot"))
        });
        self.segments = segments(self.document());
        self.markers = editorial_markers(self.document())
            .map(|m| m.position)
            .collect();
    }

    pub fn selected_shot(&self) -> Result<(ClipId, CompositeId), String> {
        let doc = self.document();
        let (clip, shot) = self
            .selected
            .and_then(|id| Some((id, doc.clip(id)?.content.composite()?)))
            .ok_or("Select a shot")?;
        let group = cut::link_group(doc, clip);
        if self.selection.iter().any(|id| !group.contains(id)) {
            return Err("Select one shot".into());
        }
        Ok((clip, shot))
    }

    fn select_shot(&mut self, shot: CompositeId, preferred: Option<ClipId>) {
        let doc = self.document();
        let shown = placement(&doc.tracks, shot, preferred).map(|clip| clip.id);
        self.set_selection(shown.map_or(NextSelection::Clear, NextSelection::Single));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cut::{Edit, tests::linked},
        inspector::Field,
        timeline::{SpeedEdit, pending, tests::open},
    };
    use kinewright_core::{Command, MAIN_TIMELINE, TimeCode, TrackId};
    use kinewright_project::{bundle::BundleWriteAdmission, load_document};
    use std::path::Path;

    const OUTER: CompositeId = CompositeId(1);
    const INNER: CompositeId = CompositeId(2);

    fn timeline() -> Timeline {
        Timeline::new(BundleWriteAdmission::new_document(), linked().into())
    }

    fn open_shot(t: &mut Timeline) {
        t.select(1);
        t.make_shot().unwrap();
        t.enter_shot().unwrap();
    }

    fn at(t: &Timeline) -> (CompositeId, usize) {
        assert_eq!(t.root_document().timeline_id(), MAIN_TIMELINE);
        t.document().validate().unwrap();
        assert_eq!(t.segments.len(), clips(t.document()).count());
        (t.document().timeline_id(), t.shot_depth())
    }

    fn saved(path: &Path) -> Document {
        load_document(path).unwrap().0
    }

    fn refused(t: &mut Timeline, action: fn(&mut Timeline) -> Result<(), String>) -> String {
        let (root, here) = (t.root_document().clone(), at(t));
        let (selected, undo, redo) = (t.selected(), t.can_undo(), t.can_redo());
        let error = action(t).unwrap_err();
        assert_eq!((t.root_document(), at(t)), (&root, here));
        assert_eq!(
            (t.selected(), t.can_undo(), t.can_redo()),
            (selected, undo, redo)
        );
        error
    }

    #[test]
    fn a_shot_takes_linked_sound_and_breaks_into_selected_copies_in_single_steps() {
        let mut t = timeline();
        let original = t.document().clone();
        t.select(2);
        t.make_shot().unwrap();
        assert_eq!(at(&t), (MAIN_TIMELINE, 0));
        let placed = |t: &Timeline| -> Vec<_> {
            (t.segments.iter().enumerate())
                .map(|(i, s)| {
                    assert!(t.is_selected(i as u64 + 1));
                    (s.start, s.duration, s.lane, s.name.clone())
                })
                .collect()
        };
        let named = |name: &str| [0, 1].map(|lane| (10, 60, lane, name.to_owned()));
        assert_eq!(placed(&t), named("Shot 1"));
        let made = t.document().clone();
        t.break_shot().unwrap();
        assert_eq!(placed(&t), named("shot"));
        assert_eq!(t.selected(), 1);
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &made);
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &original);
        assert!(!t.can_undo() && !t.dirty());
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &made);
    }

    #[test]
    fn edits_inside_a_shot_save_and_reopen_from_the_main_timeline() {
        let (_dir, mut t) = open(&linked());
        open_shot(&mut t);
        assert_eq!(at(&t), (OUTER, 1));
        assert_eq!(t.selected(), 0);
        t.select(1);
        let clip = t.inspected().unwrap();
        let moved = t.preview(Field::X, 710, -619, TimeCode(0)).unwrap();
        t.adjust(Field::X, 710, -619, TimeCode(0)).unwrap();
        assert_eq!(t.document(), &moved);
        t.edit(Edit::TrimOut, TimeCode(20)).unwrap();
        assert!(t.segments.iter().all(|s| (s.start, s.duration) == (0, 20)));
        t.add_marker(TimeCode(5)).unwrap();
        assert_eq!(t.markers, [TimeCode(5)]);
        t.save().unwrap();
        assert!(!t.dirty());
        assert_eq!(at(&t), (OUTER, 1));
        let inside = t.document().clone();
        let path = t.path().unwrap().to_owned();
        assert_eq!(&saved(&path), t.root_document().as_ref());

        t.leave_shot().unwrap();
        assert_eq!(at(&t), (MAIN_TIMELINE, 0));
        assert!(t.markers.is_empty() && !t.dirty());
        assert!(t.segments.iter().all(|s| s.duration == 60));
        let mut reopened = Timeline::open(&path).unwrap();
        reopened.select(1);
        reopened.enter_shot().unwrap();
        assert_eq!(reopened.document(), &inside);
        assert_eq!(
            crate::inspector::read(&inside, clip, Field::X, TimeCode(0)),
            Some(710)
        );
        assert!(!reopened.dirty() && !reopened.can_undo());

        let copy = path.with_file_name("Copy.kinewright");
        reopened.save_as(&copy).unwrap();
        assert_eq!(saved(&copy), saved(&path));
        assert_eq!(at(&reopened), (OUTER, 1));
    }

    #[test]
    fn recovery_inside_a_shot_keeps_the_whole_project() {
        let (dir, mut t) = open(&linked());
        let state = dir.path().join("state");
        open_shot(&mut t);
        assert!(t.autosave(&state).unwrap());
        t.leave_shot().unwrap();
        assert!(!t.autosave(&state).unwrap());
        t.enter_shot().unwrap();
        t.select(1);
        t.edit(Edit::Split, TimeCode(30)).unwrap();
        assert!(t.autosave(&state).unwrap());
        let edited = t.root_document().clone();
        let path = t.path().unwrap().to_owned();
        drop(t);
        let mut found = pending(&state, Some(&path)).unwrap();
        let restored = found.remove(0).restore().unwrap();
        assert_eq!(at(&restored), (MAIN_TIMELINE, 0));
        assert_eq!(restored.document(), &edited);
        assert!(restored.dirty());
    }

    #[test]
    fn leaving_goes_back_one_level_and_selects_the_clip_that_was_entered() {
        let mut t = timeline();
        t.select(1);
        t.make_shot().unwrap();
        t.copy().unwrap();
        t.paste(TimeCode(100)).unwrap();
        t.enter_shot().unwrap();
        open_shot(&mut t);
        assert_eq!(at(&t), (INNER, 2));
        let root = t.root_document().clone();
        t.execute(Command::Undo).unwrap();
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.root_document(), &root);
        t.select(1);
        t.enter_shot().unwrap();
        t.leave_shot().unwrap();
        assert_eq!(at(&t), (OUTER, 1));
        assert_eq!(t.segments[t.selected() - 1].name, "Shot 2");
        t.leave_shot().unwrap();
        assert_eq!(at(&t), (MAIN_TIMELINE, 0));
        assert_eq!(t.segments[t.selected() - 1].start, 100);
        assert_eq!(refused(&mut t, Timeline::leave_shot), "No open shot");
        assert_eq!(t.root_document(), &root);
    }

    #[test]
    fn undo_closes_each_shot_it_removes_and_redo_never_opens_one() {
        let mut t = timeline();
        open_shot(&mut t);
        open_shot(&mut t);
        t.select(1);
        t.edit(Edit::Move, TimeCode(5)).unwrap();
        let root = t.root_document().clone();
        for place in [(INNER, 2), (OUTER, 1), (MAIN_TIMELINE, 0)] {
            t.execute(Command::Undo).unwrap();
            assert_eq!(at(&t), place);
        }
        assert!(!t.dirty() && !t.can_undo());
        for _ in 0..3 {
            t.execute(Command::Redo).unwrap();
            assert_eq!(at(&t), (MAIN_TIMELINE, 0));
        }
        assert_eq!(t.root_document(), &root);
    }

    #[test]
    fn history_from_another_timeline_keeps_an_open_shot_only_while_it_is_placed() {
        let mut t = timeline();
        t.select(1);
        t.make_shot().unwrap();
        t.make_shot().unwrap();
        t.enter_shot().unwrap();
        t.select(1);
        t.enter_shot().unwrap();
        assert_eq!(at(&t), (OUTER, 2));
        t.select(2);
        let (inside, selected) = (t.document().tracks.clone(), t.selected());
        t.execute(Command::Undo).unwrap();
        assert_eq!(at(&t), (OUTER, 1));
        assert_eq!((&t.document().tracks, t.selected()), (&inside, selected));
        t.leave_shot().unwrap();
        t.break_shot().unwrap();
        t.execute(Command::Undo).unwrap();
        t.select(1);
        t.enter_shot().unwrap();
        t.execute(Command::Redo).unwrap();
        assert!(t.root_document().has_composite(OUTER));
        assert_eq!(at(&t), (MAIN_TIMELINE, 0));
    }

    #[test]
    fn refused_shots_change_nothing_and_keep_redo() {
        let mut t = timeline();
        assert_eq!(refused(&mut t, Timeline::make_shot), "Select clips");
        t.select(1);
        assert_eq!(refused(&mut t, Timeline::enter_shot), "Select a shot");
        assert_eq!(refused(&mut t, Timeline::break_shot), "Select a shot");
        t.edit(Edit::Move, TimeCode(20)).unwrap();
        t.execute(Command::Undo).unwrap();
        t.toggle_lock(1).unwrap();
        assert_eq!(refused(&mut t, Timeline::make_shot), "Track is locked");
        t.toggle_lock(1).unwrap();
        t.make_shot().unwrap();
        let placed = t.document().clone();
        t.toggle_lock(1).unwrap();
        assert_eq!(refused(&mut t, Timeline::break_shot), "Track is locked");
        t.toggle_lock(1).unwrap();
        t.copy().unwrap();
        t.enter_shot().unwrap();
        assert!(refused(&mut t, |t| t.paste(TimeCode(60))).contains("contain itself"));
        t.leave_shot().unwrap();
        t.paste(TimeCode(100)).unwrap();
        t.select_all();
        assert_eq!(refused(&mut t, Timeline::enter_shot), "Select one shot");
        assert_eq!(refused(&mut t, Timeline::break_shot), "Select one shot");
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &placed);
        t.select(1);
        t.change_speed(SpeedEdit::Constant(50)).unwrap();
        assert!(refused(&mut t, Timeline::break_shot).contains("speed"));
    }

    #[test]
    fn locks_follow_tracks_across_shots() {
        let mut t = timeline();
        let outer = TrackId(t.track_info(0, 0));
        open_shot(&mut t);
        let inner = TrackId(t.track_info(0, 0));
        assert_ne!(outer, inner);
        t.toggle_lock(0).unwrap();
        t.select(1);
        assert_eq!(
            refused(&mut t, |t| t.edit(Edit::Move, TimeCode(5))),
            "Track is locked"
        );
        t.leave_shot().unwrap();
        assert_eq!(t.track_info(0, 1), 0);
        t.edit(Edit::Move, TimeCode(20)).unwrap();
        t.execute(Command::Undo).unwrap();
        let resize = |t: &mut Timeline| {
            let format = Operation::SetProjectFormat {
                resolution: (1080, 1920),
                fps: t.document().fps,
                keep_shapes: true,
            };
            t.apply(vec![format], NextSelection::Keep)
        };
        assert_eq!(refused(&mut t, resize), "Track is locked");
        t.enter_shot().unwrap();
        assert_eq!(t.track_info(0, 1), 1);
        t.toggle_lock(0).unwrap();
        resize(&mut t).unwrap();
        assert_eq!(t.root_document().resolution, (1080, 1920));
        assert_eq!(at(&t), (OUTER, 1));
    }

    #[test]
    fn clips_copied_inside_a_shot_paste_outside_it() {
        let mut t = timeline();
        open_shot(&mut t);
        t.select(1);
        t.copy().unwrap();
        t.leave_shot().unwrap();
        t.paste(TimeCode(100)).unwrap();
        assert_eq!(t.segments.len(), 4);
        assert_eq!(t.segments[t.selected() - 1].name, "shot");
        assert_eq!(t.segments[t.selected() - 1].start, 100);
        t.enter_shot().unwrap_err();
        assert_eq!(at(&t), (MAIN_TIMELINE, 0));
    }
}
