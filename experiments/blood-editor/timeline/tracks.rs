use super::Timeline;
use kinewright_core::{Document, Operation, Track, TrackId, TrackKind};

pub(super) fn insert_track(
    doc: &Document,
    kind: TrackKind,
) -> Result<(TrackId, Vec<Operation>), String> {
    let id = doc.next_track_id().map_err(|e| e.to_string())?;
    let mut operations = vec![Operation::AddTrack {
        track: Track {
            id,
            kind,
            name: None,
            clips: Vec::new(),
            sync_lock: true,
        },
    }];
    if kind == TrackKind::Video {
        for audio in doc
            .tracks
            .iter()
            .rev()
            .take_while(|t| t.kind == TrackKind::Audio)
        {
            operations.push(Operation::SwapTracks {
                track: id,
                other: audio.id,
            });
        }
    }
    Ok((id, operations))
}

impl Timeline {
    pub fn track_info(&self, lane: usize, field: u64) -> u64 {
        let doc = self.document();
        let Some(track) = doc.tracks.get(lane) else {
            return 0;
        };
        match field {
            0 => track.id.0,
            1 => self.locked.contains(&track.id) as u64,
            2 => doc.track_mix(track.id).mute as u64,
            3 => doc.track_mix(track.id).solo as u64,
            4 => track.clips.len() as u64,
            _ => 0,
        }
    }

    pub fn toggle_lock(&mut self, lane: usize) -> Result<(), String> {
        let id = self.document().tracks.get(lane).ok_or("Missing track")?.id;
        if !self.locked.remove(&id) {
            self.locked.insert(id);
        }
        Ok(())
    }

    pub(super) fn check_locks(&self, after: &Document) -> Result<(), String> {
        for track in self.document().every_track() {
            if self.locked.contains(&track.id)
                && after.every_track().find(|other| other.id == track.id) != Some(track)
            {
                return Err("Track is locked".into());
            }
        }
        Ok(())
    }

    pub fn add_track(&mut self, kind: TrackKind) -> Result<(), String> {
        let (_, operations) = insert_track(self.editable()?, kind)?;
        self.apply(operations, super::NextSelection::Keep)
    }

    pub fn edit_track(&mut self, lane: usize, action: u64) -> Result<(), String> {
        let doc = self.editable()?;
        let current = doc.tracks.get(lane).ok_or("Missing track")?;
        let track = current.id;
        let op = match action {
            1 | 2 => {
                let mix = doc.track_mix(track);
                Operation::SetTrackMix {
                    track,
                    gain_tenth_db: mix.gain_tenth_db,
                    pan_percent: mix.pan_percent,
                    mute: mix.mute ^ (action == 1),
                    solo: mix.solo ^ (action == 2),
                }
            }
            3 | 4 => {
                let same_kind = |other: &&Track| other.kind == current.kind;
                let other = if (action == 3) == (current.kind == TrackKind::Video) {
                    doc.tracks[lane + 1..].iter().find(same_kind)
                } else {
                    doc.tracks[..lane].iter().rev().find(same_kind)
                }
                .ok_or("No neighbouring track")?;
                Operation::SwapTracks {
                    track,
                    other: other.id,
                }
            }
            5 => {
                if !current.clips.is_empty() || doc.tracks.len() == 1 {
                    return Err("Only empty, spare tracks can be removed".into());
                }
                Operation::RemoveTrack { track }
            }
            _ => return Err("Unknown track action".into()),
        };
        self.apply(vec![op], super::NextSelection::Keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::{Edit, tests::linked};
    use kinewright_core::{Command, TimeCode};
    use kinewright_project::bundle::BundleWriteAdmission;

    #[test]
    fn a_locked_partner_refuses_the_whole_edit_and_keeps_redo() {
        let mut t = Timeline::new(BundleWriteAdmission::new_document(), linked().into());
        t.select(1);
        t.edit(Edit::Move, TimeCode(20)).unwrap();
        t.execute(Command::Undo).unwrap();
        t.toggle_lock(1).unwrap();
        assert!(
            t.edit(Edit::Move, TimeCode(15))
                .unwrap_err()
                .contains("locked")
        );
        assert!(t.delete(false).is_err());
        assert!(!t.dirty());
        assert!(t.can_redo());
        assert_eq!(t.selected(), 1);
        t.execute(Command::Redo).unwrap();
        assert!(t.segments.iter().all(|c| c.start == 20));
    }

    #[test]
    fn track_order_preserves_mix_selection_and_locks_by_identity() {
        let mut t = Timeline::new(BundleWriteAdmission::new_document(), linked().into());
        let audio = t.document().tracks[1].id;
        t.select(2);
        t.toggle_lock(1).unwrap();
        t.edit_track(1, 1).unwrap();
        t.add_track(TrackKind::Video).unwrap();
        assert_eq!(t.document().tracks[2].id, audio);
        assert!(t.document().track_mix(audio).mute);
        assert!(t.edit_track(2, 3).is_err());
        t.edit_track(0, 3).unwrap();
        assert!(t.document().tracks[0].clips.is_empty());
        t.add_track(TrackKind::Audio).unwrap();
        t.edit_track(2, 4).unwrap();
        assert_eq!(t.track_info(3, 1), 1);
        assert_eq!(t.track_info(3, 2), 1);
        assert_eq!(t.inspected(), Some(t.document().tracks[3].clips[0].id));
        assert!(t.edit_track(1, 5).is_err());
        t.edit_track(0, 5).unwrap();
        t.execute(Command::Undo).unwrap();
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document().tracks[2].id, audio);
        t.edit_track(2, 1).unwrap();
        t.edit_track(2, 2).unwrap();
        assert!(t.document().track_audible(audio));
        assert!(!t.document().track_audible(t.document().tracks[0].id));
    }
}
