use std::collections::BTreeSet;

use kinewright_core::{
    AssetId, Clip, ClipId, CopiedClips, Document, OpError, Operation, SyncGroupId, ThreePointMode,
    TimeCode,
};

use crate::cut;

pub(super) struct Clipboard {
    pub clips: CopiedClips,
    primary: usize,
    offset: TimeCode,
    camera_offsets: Vec<(SyncGroupId, AssetId, TimeCode)>,
}

fn camera_offsets<'a>(
    doc: &'a Document,
    mut clips: Vec<&'a Clip>,
) -> Vec<(SyncGroupId, AssetId, TimeCode)> {
    if doc.catalog.sync_groups.is_empty() {
        return Vec::new();
    }
    let mut shots = BTreeSet::new();
    let mut assets = BTreeSet::new();
    while let Some(clip) = clips.pop() {
        if clip.content.is_media() {
            assets.insert(clip.asset);
        } else if let Some(id) = clip.content.pictured_shot()
            && shots.insert(id)
            && let Some(shot) = doc.composite_timeline(id)
        {
            clips.extend(shot.tracks.iter().flat_map(|track| &track.clips));
        }
    }
    let mut offsets = Vec::new();
    for group in &doc.catalog.sync_groups {
        for member in &group.members {
            if assets.contains(&member.asset) {
                offsets.push((group.id, member.asset, member.offset));
            }
        }
    }
    offsets
}

pub(super) fn appends_at(doc: &Document, at: TimeCode) -> bool {
    at == doc.duration || (doc.duration > TimeCode::ZERO && at.0 == doc.duration.0 - 1)
}

impl Clipboard {
    pub fn copy(
        doc: &Document,
        selected: ClipId,
        selection: &BTreeSet<ClipId>,
    ) -> Result<Self, String> {
        let members = cut::expand_selection(doc, selected, selection)?;
        let primary = members
            .iter()
            .position(|(_, member)| member.id == selected)
            .ok_or("Missing clip")?;
        let ids: BTreeSet<_> = members.iter().map(|(_, member)| member.id).collect();
        let clips = CopiedClips::copy(doc, &ids).map_err(|e| e.to_string())?;
        let offset = if cut::is_single_unit(doc, selected, &members) {
            doc.clip(selected)
                .ok_or("Missing clip")?
                .timeline_start
                .checked_sub(clips.start())
                .ok_or("Invalid position")?
        } else {
            TimeCode::ZERO
        };
        Ok(Self {
            clips,
            primary,
            offset,
            camera_offsets: camera_offsets(doc, members.iter().map(|&(_, clip)| clip).collect()),
        })
    }

    pub fn plan(
        &self,
        doc: &Document,
        at: TimeCode,
    ) -> Result<(Vec<Operation>, cut::SelectedGroup), String> {
        for &(id, asset, offset) in &self.camera_offsets {
            let member = doc
                .catalog
                .sync_groups
                .iter()
                .find(|group| group.id == id)
                .and_then(|group| group.members.iter().find(|m| m.asset == asset));
            if member.is_none_or(|m| m.offset != offset) {
                return Err("Camera sync has changed".into());
            }
        }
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
        let primary = *plan.clips.get(self.primary).ok_or("Missing pasted clip")?;
        let clips = plan.clips.into_iter().collect();
        Ok((plan.operations, cut::SelectedGroup { primary, clips }))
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
        let saved = path.with_file_name("Pasted.kinewright");
        timeline.save_as(&saved).unwrap();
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

    fn four_track_sparse() -> kinewright_core::Document {
        use kinewright_core::{TrackId, TrackKind};

        let mut doc = linked();
        for track in &mut doc.tracks {
            track.clips[0].source_range = TimeCode(100)..TimeCode(115);
            for (index, start, link) in [(1_u64, 40, 2_u64), (2, 70, 3)] {
                let mut clip = track.clips[0].clone();
                clip.id = ClipId(track.id.0 + index * 2);
                clip.link = Some(LinkId(link));
                clip.timeline_start = TimeCode(start);
                clip.source_range =
                    TimeCode(100 + index as i64 * 15)..TimeCode(115 + index as i64 * 15);
                track.clips.push(clip);
            }
        }
        let mut v2 = doc.tracks[0].clone();
        v2.id = TrackId(3);
        v2.kind = TrackKind::Video;
        v2.clips.truncate(1);
        v2.clips[0].id = ClipId(7);
        v2.clips[0].link = None;
        v2.clips[0].timeline_start = TimeCode(20);
        let mut a2 = doc.tracks[1].clone();
        a2.id = TrackId(4);
        a2.kind = TrackKind::Audio;
        a2.clips.truncate(1);
        a2.clips[0].id = ClipId(8);
        a2.clips[0].link = None;
        a2.clips[0].timeline_start = TimeCode(120);
        doc.tracks.insert(1, v2);
        doc.tracks.push(a2);
        doc.duration = TimeCode(150);
        doc.validate().unwrap();
        doc
    }

    #[test]
    fn sparse_multi_track_copy_and_paste_preserves_gaps_links_and_fits_around_unselected_clips() {
        let mut doc = four_track_sparse();
        let mut filler = doc.tracks[0].clips[0].clone();
        filler.id = ClipId(9);
        filler.link = None;
        filler.timeline_start = TimeCode(180);
        doc.tracks[0].clips.push(filler.clone());
        doc.duration = TimeCode(210);
        doc.validate().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Sparse.kinewright");
        fs::write(&path, serialize_project_document(&doc).unwrap()).unwrap();
        let source = BundleWriteAdmission::read(&path).unwrap();
        let loaded = source.legacy_document().unwrap();
        let mut timeline = Timeline::new(source, Arc::new(loaded));

        timeline.select(1);
        timeline.toggle_selection(3);
        timeline.toggle_selection(5);
        assert_eq!(timeline.selected(), 5);
        assert!(timeline.is_selected(1));
        assert!(!timeline.is_selected(2));
        assert!(timeline.is_selected(3));
        assert!(!timeline.is_selected(4));
        assert!(timeline.is_selected(5));
        assert!(timeline.is_selected(6));
        assert!(!timeline.is_selected(7));
        assert!(timeline.is_selected(8));
        assert!(!timeline.is_selected(9));

        timeline.copy().unwrap();
        assert!(!timeline.dirty() && !timeline.can_undo());

        assert_eq!(
            timeline.paste(TimeCode(155)).unwrap_err(),
            "Clips would overlap"
        );
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.can_undo());

        timeline.paste(TimeCode(150)).unwrap();
        let pasted = timeline.document().clone();
        pasted.validate().unwrap();

        let v1_clips: Vec<_> = pasted.tracks[0]
            .clips
            .iter()
            .map(|c| (c.timeline_start.0, c.link))
            .collect();
        assert_eq!(v1_clips.len(), 6);
        assert_eq!(v1_clips[3].0, 150);
        assert_eq!(v1_clips[4], (180, None));
        assert_eq!(v1_clips[5].0, 210);
        let copy_link_1 = v1_clips[3].1.unwrap();
        let copy_link_3 = v1_clips[5].1.unwrap();
        assert_ne!(copy_link_1, copy_link_3);
        assert_ne!(copy_link_1, LinkId(1));
        assert_ne!(copy_link_3, LinkId(3));

        assert_eq!(pasted.tracks[1].clips.len(), 2);
        assert_eq!(pasted.tracks[1].clips[1].timeline_start, TimeCode(160));
        assert_eq!(pasted.tracks[1].clips[1].link, None);

        assert_eq!(pasted.tracks[2].clips.len(), 5);
        assert_eq!(pasted.tracks[2].clips[3].timeline_start, TimeCode(150));
        assert_eq!(pasted.tracks[2].clips[3].link, Some(copy_link_1));
        assert_eq!(pasted.tracks[2].clips[4].timeline_start, TimeCode(210));
        assert_eq!(pasted.tracks[2].clips[4].link, Some(copy_link_3));

        assert_eq!(pasted.tracks[3], doc.tracks[3]);

        let selected_starts: Vec<_> = (1..=timeline.segments.len() as u64)
            .filter(|&i| timeline.is_selected(i))
            .map(|i| {
                let s = &timeline.segments[(i - 1) as usize];
                (s.lane, s.start)
            })
            .collect();
        assert_eq!(
            selected_starts,
            [(0, 150), (0, 210), (1, 160), (2, 150), (2, 210)]
        );
        let primary = &timeline.segments[timeline.selected() - 1];
        assert_eq!((primary.lane, primary.start), (1, 160));

        assert_eq!(
            timeline.edit(Edit::Move, TimeCode(170)).unwrap_err(),
            "Clips would overlap"
        );
        timeline.edit(Edit::Move, TimeCode(220)).unwrap();
        let jumped = timeline.document().clone();
        assert_eq!(jumped.tracks[0].clips[3].timeline_start, TimeCode(180));
        assert_eq!(jumped.tracks[0].clips[4].timeline_start, TimeCode(210));
        assert_eq!(jumped.tracks[0].clips[5].timeline_start, TimeCode(270));
        assert_eq!(jumped.tracks[1].clips[1].timeline_start, TimeCode(220));
        assert_eq!(jumped.tracks[2].clips[3].timeline_start, TimeCode(210));
        assert_eq!(jumped.tracks[2].clips[4].timeline_start, TimeCode(270));
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &pasted);

        timeline.save().unwrap();
        let saved = timeline.path().unwrap().to_owned();
        assert_eq!(load_document(&saved).unwrap().0, *pasted);

        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert_eq!(timeline.selected(), 0);
        assert!((1..=timeline.segments.len() as u64).all(|i| !timeline.is_selected(i)));

        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &pasted);
    }

    #[test]
    fn multi_clip_cut_and_paste_preserves_staggered_offsets_and_undo() {
        let mut doc = four_track_sparse();
        doc.tracks[2].clips[0].timeline_start = TimeCode(5);
        doc.validate().unwrap();
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
        timeline.select(1);
        timeline.toggle_selection(3);
        timeline.toggle_selection(4);
        timeline.toggle_selection(8);
        timeline.cut().unwrap();
        assert_eq!(timeline.selected(), 0);
        assert_eq!(timeline.segments.len(), 2);
        assert!(timeline.can_undo());

        let after_cut = timeline.document().clone();
        timeline.paste(TimeCode(100)).unwrap();
        let pasted = timeline.document().clone();
        pasted.validate().unwrap();
        assert_eq!(pasted.tracks[2].clips[1].timeline_start, TimeCode(100));
        assert_eq!(pasted.tracks[0].clips[1].timeline_start, TimeCode(105));
        assert_eq!(pasted.tracks[1].clips[0].timeline_start, TimeCode(115));
        assert_eq!(pasted.tracks[0].clips[2].timeline_start, TimeCode(165));
        assert_eq!(pasted.tracks[2].clips[2].timeline_start, TimeCode(165));
        assert_eq!(pasted.tracks[3].clips[0].timeline_start, TimeCode(215));
        assert_eq!(
            pasted.tracks[0].clips[1].link,
            pasted.tracks[2].clips[1].link
        );
        assert_eq!(
            pasted.tracks[0].clips[2].link,
            pasted.tracks[2].clips[2].link
        );
        assert_ne!(
            pasted.tracks[0].clips[1].link,
            pasted.tracks[0].clips[2].link
        );

        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &after_cut);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
    }

    #[test]
    fn multi_clip_cut_all_pastes_at_zero_and_refused_multi_cut_keeps_clipboard() {
        let mut doc = four_track_sparse();
        doc.tracks[2].clips[0].timeline_start = TimeCode(5);
        doc.validate().unwrap();
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
        timeline.select_all();
        timeline.cut().unwrap();
        assert!(timeline.segments.is_empty());
        assert_eq!(timeline.document().duration, TimeCode::ZERO);

        timeline.paste(TimeCode::ZERO).unwrap();
        let zeroed = timeline.document().clone();
        zeroed.validate().unwrap();
        assert_eq!(zeroed.tracks[2].clips[0].timeline_start, TimeCode::ZERO);
        assert_eq!(zeroed.tracks[0].clips[0].timeline_start, TimeCode(5));
        assert_eq!(zeroed.tracks[3].clips[0].timeline_start, TimeCode(115));

        timeline.execute(Command::Undo).unwrap();
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);

        Operation::EditSampleAudio {
            clip: ClipId(8),
            edit: AudioEdit::Convert {
                decoded_frames: 320_000,
            },
        }
        .apply_to_unpublished(&mut doc)
        .unwrap();
        let mut guarded = Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
        guarded.select(1);
        guarded.copy().unwrap();
        guarded.toggle_selection(8);
        assert_eq!(
            guarded.cut().unwrap_err(),
            "This recording needs sample editing"
        );
        assert_eq!(guarded.document().as_ref(), &doc);
        assert!(guarded.is_selected(1) && guarded.is_selected(8));
        guarded.paste(TimeCode(150)).unwrap();
        assert_eq!(guarded.document().tracks[0].clips.len(), 4);
        assert_eq!(guarded.document().tracks[2].clips.len(), 4);
        assert_eq!(guarded.document().tracks[3].clips.len(), 1);
    }

    #[test]
    fn multi_link_paste_checks_link_id_headroom_for_every_group() {
        let mut doc = four_track_sparse();
        for index in [0, 2] {
            let track = &mut doc.tracks[index];
            track.clips[0].link = Some(LinkId(u64::MAX - 2));
            track.clips[1].link = Some(LinkId(u64::MAX - 1));
            track.clips[2].link = None;
        }
        doc.validate().unwrap();
        let mut timeline = Timeline::new(BundleWriteAdmission::default(), Arc::new(doc.clone()));
        timeline.select(1);
        timeline.toggle_selection(2);
        timeline.copy().unwrap();
        assert!(timeline.paste(TimeCode(150)).is_err());
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.dirty() && !timeline.can_undo());
    }
}
