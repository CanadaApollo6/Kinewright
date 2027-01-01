use std::collections::BTreeSet;

use kinewright_core::{
    ClipId, CopiedClips, Document, OpError, Operation, ThreePointMode, TimeCode,
};

pub(super) struct Clipboard {
    pub clips: CopiedClips,
    primary: usize,
    offset: TimeCode,
}

pub(super) fn appends_at(doc: &Document, at: TimeCode) -> bool {
    at == doc.duration || (doc.duration > TimeCode::ZERO && at.0 == doc.duration.0 - 1)
}

impl Clipboard {
    pub fn copy(doc: &Document, selected: ClipId) -> Result<Self, String> {
        let clip = doc.clip(selected).ok_or("Missing clip")?;
        let mut ids = BTreeSet::new();
        let mut primary = 0;
        for member in doc.tracks.iter().flat_map(|track| &track.clips) {
            if member.id == selected {
                primary = ids.len();
            } else if clip.link.is_none() || member.link != clip.link {
                continue;
            }
            if member.sample_audio().is_some() {
                return Err("This recording needs sample editing".into());
            }
            ids.insert(member.id);
        }
        let clips = CopiedClips::copy(doc, &ids).map_err(|e| e.to_string())?;
        let offset = clip
            .timeline_start
            .checked_sub(clips.start())
            .ok_or("Invalid position")?;
        Ok(Self {
            clips,
            primary,
            offset,
        })
    }

    pub fn plan(&self, doc: &Document, at: TimeCode) -> Result<(Vec<Operation>, ClipId), String> {
        let start = if appends_at(doc, at) {
            doc.duration
        } else {
            at.checked_sub(self.offset).ok_or("Invalid position")?
        };
        let first = doc.next_clip_id().map_err(|e| e.to_string())?;
        if first.0.checked_add(self.clips.len() as u64).is_none() {
            return Err(OpError::ClipIdExhausted.to_string());
        }
        let plan = self
            .clips
            .paste(doc, start, ThreePointMode::Overwrite)
            .map_err(|e| e.to_string())?;
        if !plan.overlaps(doc).map_err(|e| e.to_string())?.is_empty() {
            return Err("Clips would overlap".into());
        }
        let selected = *plan.clips.get(self.primary).ok_or("Missing pasted clip")?;
        Ok((plan.operations, selected))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use kinewright_core::{AudioEdit, ClipId, Command, LinkId, Operation, TimeCode};
    use kinewright_project::{
        bundle::BundleWriteAdmission, load_document, serialize_project_document,
    };

    use crate::{
        cut::{Edit, tests::linked},
        timeline::Timeline,
    };

    #[test]
    fn paste_appends_a_linked_snapshot_as_one_edit_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Rush.kinewright");
        let original = serialize_project_document(&linked()).unwrap();
        fs::write(&path, &original).unwrap();
        let source = BundleWriteAdmission::read(&path).unwrap();
        let document = source.legacy_document().unwrap();
        let mut timeline = Timeline::new(source, Arc::new(document));
        timeline.select(2);
        timeline.copy().unwrap();
        assert_eq!(timeline.selected(), 2);
        assert!(!timeline.dirty() && !timeline.can_undo());
        timeline.edit(Edit::TrimOut, TimeCode(30)).unwrap();
        timeline.select(0);
        let trimmed = timeline.document().clone();
        timeline.paste(TimeCode(29)).unwrap();
        assert_eq!(timeline.selected(), 4);
        let pasted = timeline.document().clone();
        pasted.validate().unwrap();
        assert_eq!(pasted.duration, TimeCode(90));
        let link = pasted.tracks[0].clips[1].link.unwrap();
        for track in &pasted.tracks {
            let [source, copy] = track.clips.as_slice() else {
                panic!()
            };
            assert_eq!(source.source_range, TimeCode(100)..TimeCode(110));
            assert_eq!(copy.source_range, TimeCode(100)..TimeCode(130));
            assert_eq!(copy.timeline_start, TimeCode(30));
            assert!(trimmed.clip(copy.id).is_none());
            assert_ne!(source.link, Some(link));
            assert_eq!(copy.link, Some(link));
        }
        assert!(timeline.dirty());
        let saved = timeline.save_copy().unwrap();
        assert_eq!(load_document(&saved).unwrap().0, *pasted);
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!timeline.dirty());
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &trimmed);
        assert_eq!(timeline.selected(), 0);
        assert!(timeline.dirty() && timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &pasted);
        assert!(!timeline.dirty());
    }

    #[test]
    fn paste_keeps_offsets_and_refuses_a_collision_on_only_the_partner_track() {
        let mut doc = linked();
        doc.tracks[0].clips[0].id = ClipId(9);
        let audio = &mut doc.tracks[1].clips;
        audio[0].timeline_start = TimeCode(5);
        let mut other = audio[0].clone();
        other.id = ClipId(3);
        other.link = None;
        other.timeline_start = TimeCode(130);
        audio.push(other);
        doc.duration = TimeCode(190);
        doc.validate().unwrap();
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
        assert!(timeline.paste(TimeCode(70)).is_err());
        timeline.select(1);
        timeline.copy().unwrap();
        for at in [0, 76, i64::MAX] {
            assert!(timeline.paste(TimeCode(at)).is_err());
            assert_eq!(timeline.document().as_ref(), &doc);
            assert_eq!(timeline.selected(), 1);
            assert!(!timeline.dirty() && !timeline.can_undo());
        }
        timeline.select(0);
        assert!(timeline.copy().is_err());
        timeline.paste(TimeCode(70)).unwrap();
        assert_eq!(timeline.selected(), 2);
        let pasted = timeline.document().clone();
        assert_eq!(pasted.tracks[0].clips[1].timeline_start, TimeCode(70));
        assert_eq!(pasted.tracks[1].clips[1].timeline_start, TimeCode(65));
        assert_eq!(pasted.tracks[1].clips[2], doc.tracks[1].clips[1]);
        assert!(timeline.paste(TimeCode(70)).is_err());
        assert!(timeline.dirty());
        assert_eq!(timeline.document(), &pasted);
        timeline.execute(Command::Undo).unwrap();
        assert!(!timeline.dirty() && !timeline.can_undo());
        timeline.select(1);
        timeline.copy().unwrap();
        assert!(timeline.paste(TimeCode(76)).is_err());
        assert!(timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &pasted);
        timeline.paste(pasted.duration).unwrap();
        let appended = timeline.document();
        assert_eq!(appended.tracks[1].clips[3].timeline_start, TimeCode(190));
        assert_eq!(appended.tracks[0].clips[2].timeline_start, TimeCode(195));
    }

    #[test]
    fn repeated_pastes_of_an_unlinked_clip_leave_other_tracks_alone() {
        let mut doc = linked();
        for track in &mut doc.tracks {
            track.clips[0].link = None;
        }
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
        timeline.select(2);
        timeline.copy().unwrap();
        for at in [69, 129] {
            timeline.paste(TimeCode(at)).unwrap();
        }
        let pasted = timeline.document();
        pasted.validate().unwrap();
        assert_eq!(pasted.tracks[0], doc.tracks[0]);
        let clips = &pasted.tracks[1].clips;
        assert_eq!(clips.len(), 3);
        assert_eq!(clips[1].timeline_start, TimeCode(70));
        assert_eq!(clips[2].timeline_start, TimeCode(130));
        assert_ne!(clips[1].id, clips[2].id);
        assert!(clips.iter().all(|c| c.link.is_none()));
        assert_eq!(timeline.selected(), 4);
    }

    #[test]
    fn cutting_the_only_pair_and_pasting_into_empty_tracks_keeps_sync() {
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(linked()));
        timeline.select(2);
        timeline.cut().unwrap();
        assert!(timeline.segments.is_empty());
        assert!(timeline.paste(TimeCode(-1)).is_err());
        timeline.paste(TimeCode::ZERO).unwrap();
        let cut = timeline.document();
        assert_eq!(cut.tracks[0].clips[0].timeline_start, TimeCode::ZERO);
        assert_eq!(cut.tracks[1].clips[0].timeline_start, TimeCode::ZERO);
        assert_eq!(cut.duration, TimeCode(60));
        assert_eq!(timeline.selected(), 2);
        cut.validate().unwrap();
    }

    #[test]
    fn a_refused_cut_keeps_the_previous_pair_on_the_clipboard() {
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(linked()));
        timeline.select(1);
        timeline.edit(Edit::Split, TimeCode(30)).unwrap();
        timeline.cut().unwrap();
        assert_eq!(timeline.selected(), 0);
        assert_eq!(timeline.document().duration, TimeCode(30));
        timeline.select(1);
        timeline.edit(Edit::Split, TimeCode(20)).unwrap();
        let clips = timeline
            .document()
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter().map(|clip| clip.id))
            .collect();
        timeline
            .execute(Command::Do(Operation::LinkClips { clips }))
            .unwrap();
        timeline.select(1);
        assert_eq!(
            timeline.cut().unwrap_err(),
            "Multiple linked clips on one track"
        );
        timeline.execute(Command::Undo).unwrap();
        timeline.execute(Command::Undo).unwrap();
        timeline.paste(TimeCode(29)).unwrap();
        assert_eq!(timeline.document().duration, TimeCode(70));
        for track in &timeline.document().tracks {
            assert_eq!(track.clips.len(), 2);
            assert_eq!(track.clips[1].timeline_start, TimeCode(30));
        }
        timeline.execute(Command::Undo).unwrap();
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().duration, TimeCode(70));
    }

    #[test]
    fn copy_refuses_a_linked_recording_that_needs_sample_edits() {
        let mut doc = linked();
        Operation::EditSampleAudio {
            clip: doc.tracks[1].clips[0].id,
            edit: AudioEdit::Convert {
                decoded_frames: 320_000,
            },
        }
        .apply(&mut doc)
        .unwrap();
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
        timeline.select(1);
        assert!(timeline.copy().is_err());
        assert!(timeline.paste(TimeCode(69)).is_err());
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.dirty() && !timeline.can_undo());
    }

    #[test]
    fn pasted_ids_must_fit_the_whole_group() {
        let mut clips = linked();
        clips.tracks[1].clips[0].id = ClipId(u64::MAX - 1);
        let mut links = linked();
        for track in &mut links.tracks {
            track.clips[0].link = Some(LinkId(u64::MAX));
        }
        for doc in [clips, links] {
            doc.validate().unwrap();
            let mut timeline =
                Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
            timeline.select(1);
            timeline.copy().unwrap();
            assert!(timeline.paste(TimeCode(69)).is_err());
            assert_eq!(timeline.document().as_ref(), &doc);
            assert!(!timeline.dirty() && !timeline.can_undo());
        }
    }
}
