use kinewright_core::{
    Clip, ClipContent, Operation, TRANSITION_DESCRIPTORS, TimeCode, Transition, TransitionShading,
};

use super::{NextSelection, Timeline};

fn desired_transition(
    clip: &Clip,
    clip_duration: TimeCode,
    kind: u64,
    frames: u64,
) -> Result<Option<Transition>, String> {
    if kind == 0 {
        return Ok(None);
    }
    let index = usize::try_from(kind - 1).map_err(|_| "Unknown transition")?;
    let descriptor = TRANSITION_DESCRIPTORS
        .get(index)
        .ok_or("Unknown transition")?;
    let duration = i64::try_from(frames)
        .ok()
        .filter(|&value| value > 0)
        .map(TimeCode)
        .ok_or("Invalid transition duration")?;
    if duration > clip_duration {
        return Err("Transition exceeds clip duration".into());
    }
    if clip.content == ClipContent::Adjustment
        && matches!(descriptor.shading, TransitionShading::FadeFromColor { .. })
    {
        return Err("Transition not supported on adjustment clip".into());
    }
    Ok(Some(Transition {
        name: descriptor.name.into(),
        duration,
    }))
}

impl Timeline {
    pub fn transition(&self) -> Option<(u64, u64)> {
        let doc = self.editable().ok()?;
        let clip = super::video_clip(doc, self.selected?)?;
        let Some(transition) = &clip.transition_in else {
            return Some((0, 0));
        };
        let index = TRANSITION_DESCRIPTORS
            .iter()
            .position(|descriptor| descriptor.name == transition.name.as_ref())?;
        let frames = u64::try_from(transition.duration.0)
            .ok()
            .filter(|&value| value > 0)?;
        Some((index as u64 + 1, frames))
    }

    pub fn set_transition(&mut self, kind: u64, frames: u64) -> Result<(), String> {
        let doc = self.editable()?;
        let clip = super::video_clip(doc, self.selected.ok_or("Select a clip")?)
            .ok_or("Select a video clip")?;
        let clip_duration = doc.clip_duration(clip).map_err(|e| e.to_string())?;
        let desired = desired_transition(clip, clip_duration, kind, frames)?;
        if clip.transition_in.as_ref() == desired.as_ref() {
            return Ok(());
        }
        let mut operations = Vec::new();
        if clip.transition_in.is_some() {
            operations.push(Operation::RemoveTransition { clip: clip.id });
        }
        if let Some(transition) = desired {
            operations.push(Operation::AddTransition {
                clip: clip.id,
                transition,
            });
        }
        self.apply(operations, NextSelection::Keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::tests::linked;
    use kinewright_core::{
        ClipId, Command, Document, LinkId, LutAsset, LutAssetId, LutAssetKind, LutAssetSource,
        Marker, MarkerId, Track, TrackId, TrackKind, WorkingSpace,
    };
    use kinewright_project::bundle::BundleWriteAdmission;

    fn timeline(doc: Document) -> Timeline {
        doc.validate().unwrap();
        Timeline::new(BundleWriteAdmission::new_document(), doc.into())
    }

    fn finishing_sequence() -> Document {
        let mut doc = linked();
        let mut second = doc.tracks[0].clips[0].clone();
        second.id = ClipId(3);
        second.link = None;
        second.timeline_start = TimeCode(70);
        doc.tracks[0].clips.push(second);
        doc.duration = TimeCode(130);
        doc.markers.push(Marker {
            id: MarkerId(1),
            position: TimeCode(25),
            label: "Cue".into(),
            color_token: 0,
        });
        doc.tracks[0].clips[0].audio_gain_tenth_db = 0;
        doc.tracks[1].clips[0].audio_gain_tenth_db = -30;
        doc.tracks[0].clips[0].link = Some(LinkId(1));
        doc
    }

    #[test]
    fn transition_name_index_mapping_matches_core_descriptors() {
        let panel = [
            "crossfade",
            "fade_from_black",
            "fade_from_white",
            "push_left",
            "push_right",
            "push_up",
            "push_down",
            "slide_left",
            "slide_right",
            "slide_up",
            "slide_down",
            "wipe_left",
            "wipe_right",
            "wipe_up",
            "wipe_down",
        ];
        let mut t = timeline(linked());
        t.select(1);
        for (index, name) in panel.into_iter().enumerate() {
            let kind = index as u64 + 1;
            let frames = kind + 2;
            t.set_transition(kind, frames).unwrap();
            assert_eq!(t.transition(), Some((kind, frames)));
            let clip = t.document().clip(ClipId(1)).unwrap();
            let applied = clip.transition_in.as_ref().unwrap();
            assert_eq!(applied.name.as_ref(), name);
            assert_eq!(applied.duration, TimeCode(frames as i64));
            assert!(
                t.document()
                    .clip(ClipId(2))
                    .unwrap()
                    .transition_in
                    .is_none()
            );
            t.document().validate().unwrap();
        }
    }

    #[test]
    fn author_replace_resize_and_remove_group_undo_and_preserve_other_data() {
        let original = finishing_sequence();
        let mut t = timeline(original.clone());
        t.select(1);
        assert_eq!(t.selected(), 1);
        assert_eq!(t.transition(), Some((0, 0)));
        t.set_transition(0, 0).unwrap();
        assert!(!t.dirty() && !t.can_undo());

        t.set_transition(1, 10).unwrap();
        let authored = t.document().clone();
        authored.validate().unwrap();
        assert_eq!(t.transition(), Some((1, 10)));
        assert_eq!(t.selected(), 1);
        assert!(t.is_selected(1) && t.is_selected(3));
        assert_eq!(authored.markers, original.markers);
        assert_eq!(authored.tracks[1], original.tracks[1]);
        assert_eq!(authored.tracks[0].clips[1], original.tracks[0].clips[1]);
        assert_eq!(
            authored.tracks[0].clips[0].source_range,
            original.tracks[0].clips[0].source_range
        );
        assert_eq!(
            authored.tracks[0].clips[0].link,
            original.tracks[0].clips[0].link
        );

        t.set_transition(1, 10).unwrap();
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document().as_ref(), &original);
        assert!(!t.can_undo() && t.can_redo());
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &authored);

        t.set_transition(1, 18).unwrap();
        let resized = t.document().clone();
        assert_eq!(t.transition(), Some((1, 18)));
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &authored);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &resized);

        t.set_transition(12, 12).unwrap();
        let replaced = t.document().clone();
        replaced.validate().unwrap();
        assert_eq!(t.transition(), Some((12, 12)));
        assert_eq!(
            replaced
                .clip(ClipId(1))
                .unwrap()
                .transition_in
                .as_ref()
                .unwrap()
                .name
                .as_ref(),
            "wipe_left"
        );
        assert_eq!(t.selected(), 1);
        assert!(t.is_selected(1) && t.is_selected(3));
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &resized);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &replaced);

        t.set_transition(0, 7).unwrap();
        let removed = t.document().clone();
        assert_eq!(t.transition(), Some((0, 0)));
        assert_eq!(removed.as_ref(), &original);
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &replaced);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &removed);
        t.set_transition(0, 0).unwrap();
        assert!(t.can_undo() && !t.can_redo());
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document(), &replaced);
        t.set_transition(12, 12).unwrap();
        assert!(t.can_redo());
    }

    #[test]
    fn audio_missing_and_uneditable_selections_refuse_edits() {
        let mut doc = finishing_sequence();
        let ramp = Transition {
            name: "crossfade".into(),
            duration: TimeCode(5),
        };
        doc.tracks[1].clips[0].transition_in = Some(ramp.clone());
        let mut t = timeline(doc);
        assert_eq!(t.transition(), None);
        assert!(t.set_transition(1, 10).is_err());
        assert!(t.set_transition(0, 0).is_err());
        assert!(!t.dirty() && !t.can_undo());

        t.select(3);
        assert_eq!(t.transition(), None);
        assert!(t.set_transition(1, 10).is_err());
        assert!(
            t.document()
                .clip(ClipId(1))
                .unwrap()
                .transition_in
                .is_none()
        );
        assert_eq!(
            t.document().clip(ClipId(2)).unwrap().transition_in,
            Some(ramp)
        );
        assert_eq!(t.segments[2].transition, 0);
        assert!(!t.dirty() && !t.can_undo());

        t.select(1);
        t.toggle_selection(2);
        assert_eq!(t.transition(), Some((0, 0)));
        t.set_transition(1, 6).unwrap();
        assert!(
            t.document()
                .clip(ClipId(3))
                .unwrap()
                .transition_in
                .is_some()
        );
        assert!(
            t.document()
                .clip(ClipId(1))
                .unwrap()
                .transition_in
                .is_none()
        );

        t.toggle_selection(3);
        t.toggle_selection(3);
        assert_eq!(t.transition(), None);
        assert!(t.set_transition(2, 6).is_err());

        let mut external = linked();
        external.lut_assets.push(LutAsset {
            id: LutAssetId(1),
            sha256: "a".repeat(64),
            title: "Look".into(),
            kind: LutAssetKind::Cube3d,
            size: 33,
            byte_len: 100,
            domain_min_millionths: [0; 3],
            domain_max_millionths: [1_000_000; 3],
            source: LutAssetSource::Builtin {
                name: "look".into(),
            },
            authored_space: WorkingSpace::Sdr709,
        });
        let mut blocked = timeline(external);
        blocked.select(1);
        assert_eq!(blocked.transition(), None);
        assert!(blocked.set_transition(1, 10).is_err());
        assert!(blocked.set_transition(0, 0).is_err());
        assert!(!blocked.can_undo());
    }

    #[test]
    fn locked_track_refuses_changes_and_preserves_redo() {
        let mut t = timeline(linked());
        t.select(1);
        t.set_transition(1, 10).unwrap();
        let applied = t.document().clone();
        t.execute(Command::Undo).unwrap();

        t.toggle_lock(0).unwrap();
        assert_eq!(t.transition(), Some((0, 0)));
        assert!(t.set_transition(2, 10).unwrap_err().contains("locked"));
        assert!(!t.dirty() && !t.can_undo() && t.can_redo());

        t.toggle_lock(0).unwrap();
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &applied);

        t.toggle_lock(0).unwrap();
        assert_eq!(t.transition(), Some((1, 10)));
        for (kind, frames) in [(1, 15), (4, 10), (0, 0)] {
            assert!(
                t.set_transition(kind, frames)
                    .unwrap_err()
                    .contains("locked")
            );
        }
        assert_eq!(t.document(), &applied);

        t.toggle_lock(0).unwrap();
        t.toggle_lock(1).unwrap();
        t.set_transition(4, 10).unwrap();
        assert_eq!(t.transition(), Some((4, 10)));
        assert!(
            t.document()
                .clip(ClipId(2))
                .unwrap()
                .transition_in
                .is_none()
        );
    }

    #[test]
    fn invalid_inputs_and_adjustment_restrictions_refuse_without_mutating() {
        let mut t = timeline(linked());
        t.select(1);
        t.set_transition(1, 60).unwrap();
        let full = t.document().clone();
        assert_eq!(t.transition(), Some((1, 60)));
        t.execute(Command::Undo).unwrap();
        let before = t.document().clone();

        for (kind, frames) in [
            (16, 10),
            (u64::MAX, 10),
            (1, 0),
            (1, 61),
            (1, i64::MAX as u64 + 1),
            (1, u64::MAX),
        ] {
            assert!(t.set_transition(kind, frames).is_err());
            assert_eq!(t.document(), &before);
            assert_eq!(t.selected(), 1);
            assert!(!t.dirty() && !t.can_undo() && t.can_redo());
        }
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &full);

        let mut adjustment = linked();
        adjustment.tracks.push(Track {
            id: TrackId(3),
            name: None,
            kind: TrackKind::Video,
            sync_lock: true,
            clips: vec![Clip::showing(
                ClipId(3),
                ClipContent::Adjustment,
                TimeCode(0)..TimeCode(60),
                TimeCode(10),
            )],
        });
        let mut adj = timeline(adjustment);
        adj.select(3);
        adj.set_transition(1, 12).unwrap();
        let crossfaded = adj.document().clone();
        assert_eq!(adj.transition(), Some((1, 12)));
        for kind in [2, 3] {
            assert!(adj.set_transition(kind, 12).is_err());
            assert_eq!(adj.document(), &crossfaded);
        }
    }
}
