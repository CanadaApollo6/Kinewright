mod cameras;
mod files;
mod grade;
mod lettering;
mod matte;
mod pins;
mod recovery;
mod shots;
mod speed;
mod tracks;
mod transitions;

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use kinewright_core::{
    AssetId, Clip, ClipContent, ClipId, Command, Document, KeyframeInterpolation, MAIN_TIMELINE,
    MARKER_COLOR_TOKEN_COUNT, Marker, MarkerId, Operation, Rational, TimeCode,
    undo::{Error, History, RetentionPolicy, RoleBounds},
};
use kinewright_project::bundle::BundleWriteAdmission;

use crate::{
    clipboard::Clipboard,
    cut::{self, Edit, SelectedGroup},
    inspector::{self, CopiedKeys, Field},
};

pub(super) use cameras::member_offset;
pub(super) use recovery::{Pending, pending, recovery_directory};
pub(super) use speed::SpeedEdit;

pub(super) struct Segment {
    id: ClipId,
    pub start: u64,
    pub duration: u64,
    pub lane: u64,
    pub group: u64,
    pub transition: u64,
    pub name: String,
}

pub(crate) fn sync_rate(doc: &Document) -> Rational {
    doc.timelines()
        .find(|timeline| timeline.id == MAIN_TIMELINE)
        .map_or(doc.fps, |timeline| timeline.fps)
}

fn video_clip(document: &Document, id: ClipId) -> Option<&Clip> {
    document
        .tracks
        .iter()
        .filter(|track| track.kind == kinewright_core::TrackKind::Video)
        .flat_map(|track| &track.clips)
        .find(|clip| clip.id == id && clip.sample_audio().is_none())
}

fn segments(document: &Document) -> Vec<Segment> {
    let mut result = Vec::new();
    let mut groups = HashMap::new();
    for (lane, track) in document.tracks.iter().enumerate() {
        for clip in &track.clips {
            let name = match &clip.content {
                ClipContent::Title(title) => title.text.replace('\n', " "),
                ClipContent::Composite(id) => {
                    document.composite_name(*id).expect("validated shot").into()
                }
                ClipContent::Solid(_) => "Solid".into(),
                _ => document
                    .asset(clip.asset)
                    .map(|asset| asset.name.clone())
                    .unwrap_or_else(|| format!("Clip {}", clip.id.0)),
            };
            result.push(Segment {
                id: clip.id,
                start: clip.timeline_start.0 as u64,
                duration: document.clip_duration(clip).expect("validated clip").0 as u64,
                lane: lane as u64,
                transition: clip
                    .transition_in
                    .as_ref()
                    .filter(|_| track.kind == kinewright_core::TrackKind::Video)
                    .map_or(0, |t| t.duration.0 as u64),
                group: clip.link.map_or(0, |link| {
                    *groups.entry(link).or_insert(result.len() as u64 + 1)
                }),
                name,
            });
        }
    }
    result
}

fn editorial_markers(document: &Document) -> impl Iterator<Item = &Marker> {
    document
        .markers
        .iter()
        .filter(|m| !m.label.starts_with("__kinewright_"))
}

enum Copied {
    Clips(Clipboard),
    Keys(CopiedKeys),
}

enum NextSelection {
    Keep,
    Clear,
    Single(ClipId),
    Set(SelectedGroup),
}

pub(super) struct Timeline {
    source: BundleWriteAdmission,
    saved: Arc<Document>,
    history: Option<History>,
    view: Option<Arc<Document>>,
    shots: Vec<shots::Shot>,
    locked: std::collections::BTreeSet<kinewright_core::TrackId>,
    selected: Option<ClipId>,
    selection: BTreeSet<ClipId>,
    clipboard: Option<Copied>,
    recovery: Option<recovery::Snapshot>,
    pub segments: Vec<Segment>,
    pub markers: Vec<TimeCode>,
}

impl Timeline {
    pub fn new(source: BundleWriteAdmission, document: Arc<Document>) -> Self {
        Self {
            source,
            segments: segments(&document),
            markers: editorial_markers(&document).map(|m| m.position).collect(),
            saved: document,
            history: None,
            view: None,
            shots: Vec::new(),
            locked: Default::default(),
            selected: None,
            selection: BTreeSet::new(),
            clipboard: None,
            recovery: None,
        }
    }

    pub fn media_grant(&self) -> Result<kinewright_core::LegacyMediaGrant, String> {
        self.legacy_media()
            .ok_or_else(|| "Local media access refused".into())
    }

    pub fn document(&self) -> &Arc<Document> {
        self.view.as_ref().unwrap_or_else(|| self.root_document())
    }

    pub fn dirty(&self) -> bool {
        *self.root_document() != self.saved
    }

    pub fn can_undo(&self) -> bool {
        self.history.as_ref().is_some_and(|h| !h.undo().is_empty())
    }

    pub fn can_redo(&self) -> bool {
        self.history.as_ref().is_some_and(|h| !h.redo().is_empty())
    }

    fn segment_id(&self, index: u64) -> Option<ClipId> {
        index
            .checked_sub(1)
            .and_then(|i| self.segments.get(i as usize))
            .map(|s| s.id)
    }

    fn first_selected(&self) -> Option<ClipId> {
        self.segments
            .iter()
            .find(|segment| self.selection.contains(&segment.id))
            .map(|segment| segment.id)
    }

    fn select_single(&mut self, id: ClipId) {
        self.selection = cut::link_group(self.document(), id).into_iter().collect();
        self.selected = self.selection.contains(&id).then_some(id);
    }

    fn sync_selection(&mut self) {
        let doc = self.document().clone();
        let mut links = HashSet::new();
        self.selection.retain(|id| {
            let Some(clip) = doc.clip(*id) else {
                return false;
            };
            if let Some(link) = clip.link {
                links.insert(link);
            }
            true
        });
        if !links.is_empty() {
            for clip in doc.tracks.iter().flat_map(|track| &track.clips) {
                if clip.link.is_some_and(|link| links.contains(&link)) {
                    self.selection.insert(clip.id);
                }
            }
        }
        if self
            .selected
            .is_none_or(|primary| !self.selection.contains(&primary))
        {
            self.selected = self.first_selected();
        }
    }

    fn set_selection(&mut self, next: NextSelection) {
        match next {
            NextSelection::Keep => self.sync_selection(),
            NextSelection::Clear => {
                self.selected = None;
                self.selection.clear();
            }
            NextSelection::Single(id) => self.select_single(id),
            NextSelection::Set(SelectedGroup { primary, clips }) => {
                self.selected = Some(primary);
                self.selection = clips;
                self.sync_selection();
            }
        }
    }

    pub fn select(&mut self, index: u64) {
        match self.segment_id(index) {
            Some(id) => self.select_single(id),
            None => {
                self.selected = None;
                self.selection.clear();
            }
        }
    }

    pub fn toggle_selection(&mut self, index: u64) {
        let Some(id) = self.segment_id(index) else {
            return;
        };
        let group = cut::link_group(self.document(), id);
        if self.selection.contains(&id) {
            for member in group {
                self.selection.remove(&member);
            }
            if self
                .selected
                .is_some_and(|primary| !self.selection.contains(&primary))
            {
                self.selected = self.first_selected();
            }
        } else {
            self.selection.extend(group);
            self.selected = Some(id);
        }
    }

    pub fn select_all(&mut self) {
        self.selection = self.segments.iter().map(|segment| segment.id).collect();
        if self
            .selected
            .is_none_or(|primary| !self.selection.contains(&primary))
        {
            self.selected = self.segments.first().map(|segment| segment.id);
        }
    }

    pub fn is_selected(&self, index: u64) -> bool {
        self.segment_id(index)
            .is_some_and(|id| self.selection.contains(&id))
    }

    pub fn placed_end(&self) -> i64 {
        self.segments
            .iter()
            .find(|segment| Some(segment.id) == self.selected)
            .map_or(self.document().duration.0, |segment| {
                (segment.start + segment.duration) as i64
            })
    }

    pub fn selected(&self) -> usize {
        self.segments
            .iter()
            .position(|s| Some(s.id) == self.selected)
            .map_or(0, |i| i + 1)
    }

    pub fn can_adjust(&self) -> bool {
        self.editable().is_ok()
    }

    pub fn inspected(&self) -> Option<ClipId> {
        self.selected.filter(|_| self.editable().is_ok())
    }

    fn adjustment(
        &self,
        field: Field,
        value: i64,
        y: i64,
        at: TimeCode,
    ) -> Result<Vec<Operation>, String> {
        let id = self.selected.ok_or("Select a clip")?;
        inspector::plan(self.editable()?, id, field, value, y, at)
    }

    pub fn preview(
        &self,
        field: Field,
        value: i64,
        y: i64,
        at: TimeCode,
    ) -> Result<Arc<Document>, String> {
        self.preview_ops(self.adjustment(field, value, y, at)?)
    }

    pub fn preview_timing(
        &self,
        field: Field,
        at: TimeCode,
        timing: KeyframeInterpolation,
    ) -> Result<Arc<Document>, String> {
        let id = self.selected.ok_or("Select a clip")?;
        self.preview_ops(inspector::key_edit(
            self.editable()?,
            id,
            field,
            at,
            Some(timing),
        )?)
    }

    fn preview_ops(&self, operations: Vec<Operation>) -> Result<Arc<Document>, String> {
        let mut preview = self.document().clone();
        if !operations.is_empty() {
            kinewright_core::apply_batch(Arc::make_mut(&mut preview), &operations)
                .map_err(cut::batch_error)?;
        }
        self.check_locks(&preview)?;
        Ok(preview)
    }

    pub fn adjust(&mut self, field: Field, value: i64, y: i64, at: TimeCode) -> Result<(), String> {
        let operations = self.adjustment(field, value, y, at)?;
        if !operations.is_empty() {
            self.apply(operations, NextSelection::Keep)?;
        }
        Ok(())
    }

    pub fn set_envelope(&mut self, curve: kinewright_core::AutomationCurve) -> Result<(), String> {
        let clip = self.inspected().ok_or("Select a clip")?;
        let current = self.document().clip(clip).ok_or("Missing clip")?;
        if current.audio_gain_curve.as_deref() == Some(&curve) {
            return Ok(());
        }
        self.apply(
            vec![Operation::SetClipGainEnvelope {
                clip,
                curve: Some(curve),
            }],
            NextSelection::Keep,
        )
    }

    pub fn edit_key(
        &mut self,
        field: Field,
        at: TimeCode,
        timing: Option<KeyframeInterpolation>,
    ) -> Result<(), String> {
        let id = self.selected.ok_or("Select a clip")?;
        let operations = inspector::key_edit(self.editable()?, id, field, at, timing)?;
        if !operations.is_empty() {
            self.apply(operations, NextSelection::Keep)?;
        }
        Ok(())
    }

    pub fn move_keys(
        &mut self,
        field: Field,
        frames: &[TimeCode],
        delta: i64,
    ) -> Result<(), String> {
        let id = self.selected.ok_or("Select a clip")?;
        let operations = inspector::move_keys(self.editable()?, id, field, frames, delta)?;
        if !operations.is_empty() {
            self.apply(operations, NextSelection::Keep)?;
        }
        Ok(())
    }

    pub fn copy_keys(&mut self, field: Field, frames: &[TimeCode]) -> Result<(), String> {
        let id = self.selected.ok_or("Select a clip")?;
        let keys = inspector::copy_keys(self.editable()?, id, field, frames)?;
        self.clipboard = Some(Copied::Keys(keys));
        Ok(())
    }

    pub fn paste_keys(&mut self, field: Field, at: TimeCode) -> Result<(), String> {
        let id = self.selected.ok_or("Select a clip")?;
        let Some(Copied::Keys(copied)) = &self.clipboard else {
            return Err("No keyframes copied".into());
        };
        let operations = inspector::paste_keys(self.editable()?, id, field, at, copied)?;
        self.apply(operations, NextSelection::Keep)
    }

    pub fn copied_offset(&self, index: usize) -> Option<TimeCode> {
        match self.clipboard.as_ref()? {
            Copied::Keys(keys) => keys.offset(index),
            Copied::Clips(_) => None,
        }
    }

    fn editable(&self) -> Result<&Document, String> {
        let doc = self.document();
        if !doc.lut_assets.is_empty()
            || !doc.model_assets.is_empty()
            || !doc.blender_scenes.is_empty()
        {
            return Err("External project assets require the original editor".into());
        }
        Ok(doc)
    }

    fn snapshot(&self) -> Result<Clipboard, String> {
        let clip = self.selected.ok_or("Select a clip")?;
        Clipboard::copy(self.editable()?, clip, &self.selection)
    }

    pub fn copy(&mut self) -> Result<(), String> {
        self.clipboard = Some(Copied::Clips(self.snapshot()?));
        Ok(())
    }

    pub fn cut(&mut self) -> Result<(), String> {
        let copied = self.snapshot()?;
        self.delete(false)?;
        self.clipboard = Some(Copied::Clips(copied));
        Ok(())
    }

    pub fn slip(&mut self, delta: TimeCode) -> Result<(), String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let operations = cut::slip_selection(self.editable()?, clip, &self.selection, delta)?;
        self.apply(operations, NextSelection::Keep)
    }

    pub fn roll(&mut self, delta: TimeCode) -> Result<(), String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let operations = cut::roll_selection(self.editable()?, clip, &self.selection, delta)?;
        self.apply(operations, NextSelection::Keep)
    }

    pub fn append(&mut self, asset: AssetId) -> Result<(), String> {
        let (operations, selected) = crate::append::plan(self.editable()?, asset)?;
        self.apply(operations, NextSelection::Single(selected))
    }

    pub fn place(
        &mut self,
        asset: AssetId,
        marks: std::ops::Range<TimeCode>,
        at: TimeCode,
        targets: (u64, u64),
        mode: crate::placement::Mode,
    ) -> Result<(), String> {
        let doc = self.editable()?;
        let video = crate::source::route(doc, kinewright_core::TrackKind::Video, targets.0)?;
        let audio = crate::source::route(doc, kinewright_core::TrackKind::Audio, targets.1)?;
        let (operations, selected) =
            crate::placement::plan(doc, asset, marks, at, video, audio, mode)?;
        self.apply(operations, NextSelection::Single(selected))
    }

    pub fn paste(&mut self, at: TimeCode) -> Result<(), String> {
        let Some(Copied::Clips(clipboard)) = &self.clipboard else {
            return Err("Nothing copied".into());
        };
        let (operations, group) = clipboard.plan(self.editable()?, at)?;
        self.apply(operations, NextSelection::Set(group))
    }

    pub fn edit(&mut self, edit: Edit, at: TimeCode) -> Result<(), String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let planned = cut::plan_selection(self.editable()?, clip, &self.selection, at, edit)?;
        let next = match planned.selected {
            Some(group) => NextSelection::Set(group),
            None => NextSelection::Keep,
        };
        self.apply(planned.operations, next)
    }

    pub fn delete(&mut self, ripple: bool) -> Result<(), String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let operations = cut::delete_selection(self.editable()?, clip, &self.selection, ripple)?;
        self.apply(operations, NextSelection::Clear)
    }

    pub fn add_marker(&mut self, position: TimeCode) -> Result<(), String> {
        let doc = self.editable()?;
        if editorial_markers(doc).any(|m| m.position == position) {
            return Err("Marker already here".into());
        }
        let last = doc.markers.iter().map(|m| m.id.0).max().unwrap_or(0);
        let id = MarkerId(last.checked_add(1).ok_or("No marker IDs left")?);
        let marker = Marker {
            id,
            position,
            label: format!("Marker {id}"),
            color_token: (last % u64::from(MARKER_COLOR_TOKEN_COUNT)) as u8,
        };
        self.apply(vec![Operation::AddMarker { marker }], NextSelection::Keep)
    }

    pub fn remove_marker(&mut self, at: TimeCode) -> Result<(), String> {
        let marker = {
            let mut matches = editorial_markers(self.editable()?).filter(|m| m.position == at);
            let first = matches.next().ok_or("No marker here")?;
            if matches.next().is_some() {
                return Err("Multiple markers here".into());
            }
            first.id
        };
        self.apply(
            vec![Operation::RemoveMarker { marker }],
            NextSelection::Keep,
        )
    }

    fn apply(&mut self, operations: Vec<Operation>, next: NextSelection) -> Result<(), String> {
        if !self.locked.is_empty() {
            let mut after = self.document().as_ref().clone();
            kinewright_core::apply_batch(&mut after, &operations).map_err(cut::batch_error)?;
            self.check_locks(&after)?;
        }
        if self.history.is_none() {
            self.history = Some(
                History::new(
                    self.saved.clone(),
                    RetentionPolicy::Fold,
                    RoleBounds::ORDINARY,
                )
                .map_err(|e| e.to_string())?,
            );
        }
        let timeline = self.document().timeline_id();
        let operations = operations.into_iter().map(|op| op.inside(timeline));
        self.execute(Command::DoBatch(operations.collect()))?;
        self.set_selection(next);
        Ok(())
    }

    pub fn execute(&mut self, command: Command) -> Result<(), String> {
        let history = self.history.as_mut().ok_or("No edits")?;
        let before = history.document().clone();
        history.execute(command).map_err(|e| match e {
            Error::Batch(batch) => cut::batch_error(batch),
            _ => e.to_string(),
        })?;
        if let Some(Copied::Clips(copy)) = &self.clipboard
            && !copy.clips.same_after(&before, history.document(), None)
        {
            self.clipboard = None;
        }
        self.locked
            .retain(|id| history.document().every_track().any(|t| t.id == *id));
        self.follow_history();
        Ok(())
    }

    pub fn add_media(&mut self, mut operations: Vec<Operation>) -> Result<(), String> {
        let doc = self.editable()?;
        if self.needs_path()
            && let Some(format) = crate::ingest::first_video_format(doc, &operations)
        {
            operations.insert(0, format);
        }
        self.apply(operations, NextSelection::Keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{LinkId, TrackId};
    use kinewright_project::{load_document, serialize_project_document};
    use std::fs;

    pub(super) fn open(doc: &Document) -> (tempfile::TempDir, Timeline) {
        doc.validate().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Rush.kinewright");
        fs::write(&path, serialize_project_document(doc).unwrap()).unwrap();
        let timeline = Timeline::open(&path).unwrap();
        (dir, timeline)
    }

    #[test]
    fn a_gain_drag_retimes_and_changes_level_as_one_edit() {
        let doc = cut::tests::linked();
        let (_dir, mut timeline) = open(&doc);
        timeline.select(2);
        let clip = timeline.inspected().unwrap();
        let point = |t: &Timeline, from, to, value| {
            inspector::gain_point(t.document(), clip, TimeCode(from), TimeCode(to), value)
        };
        let first = point(&timeline, 20, 20, -37).unwrap();
        assert!(!timeline.can_undo());
        timeline.set_envelope(first).unwrap();
        timeline
            .edit_key(
                Field::Gain,
                TimeCode(20),
                Some(KeyframeInterpolation::EaseOut),
            )
            .unwrap();
        timeline.edit_key(Field::Gain, TimeCode(30), None).unwrap();
        let before = timeline.document().clone();
        assert!(point(&timeline, 20, 9, 0).is_err());
        assert!(point(&timeline, 20, 31, 0).is_err());
        assert!(point(&timeline, 26, 30, 0).is_err());
        assert!(point(&timeline, 9, 25, 0).is_err());
        assert!(point(&timeline, 20, 25, 121).is_err());
        let moved = point(&timeline, 20, 25, -153).unwrap();
        assert_eq!(
            moved.keyframes[0].interpolation,
            KeyframeInterpolation::EaseOut
        );
        assert_eq!(moved.keyframes[0].at, TimeCode(15));
        assert_eq!(moved.keyframes[0].value, -153);
        assert_eq!(moved.keyframes[1].value, -37);
        timeline.set_envelope(moved.clone()).unwrap();
        timeline.set_envelope(moved).unwrap();
        let after = timeline.document().clone();
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &before);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &after);
    }

    #[test]
    fn position_previews_leave_history_alone_and_releasing_commits_both_axes_once() {
        let doc = sequence();
        let (_dir, mut timeline) = open(&doc);
        timeline.select(1);
        let first = timeline.preview(Field::X, 710, -619, TimeCode(0)).unwrap();
        let last = timeline.preview(Field::X, -1350, 200, TimeCode(0)).unwrap();
        assert_ne!(first, last);
        assert!(!timeline.dirty() && !timeline.can_undo());
        timeline.adjust(Field::X, -1350, 200, TimeCode(0)).unwrap();
        assert_eq!(*timeline.document(), last);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.can_undo());
        assert_eq!(
            timeline.preview(Field::X, 710, -619, TimeCode(0)).unwrap(),
            first
        );
        timeline.adjust(Field::X, 0, 0, TimeCode(0)).unwrap();
        assert!(timeline.adjust(Field::X, 710, 10001, TimeCode(0)).is_err());
        assert_eq!(timeline.selected(), 1);
        assert!(!timeline.dirty());
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(*timeline.document(), last);
    }

    #[test]
    fn animation_survives_a_preview_undo_and_save_on_the_second_clip() {
        let (_dir, mut timeline) = open(&sequence());
        timeline.select(2);
        let id = timeline.inspected().unwrap();
        assert_eq!(
            timeline.document().clip(id).unwrap().timeline_start,
            TimeCode(70)
        );
        timeline
            .edit_key(Field::Opacity, TimeCode(70), None)
            .unwrap();
        let preview = timeline
            .preview(Field::Opacity, 20, 0, TimeCode(90))
            .unwrap();
        let halfway = |doc: &Document| inspector::read(doc, id, Field::Opacity, TimeCode(80));
        assert_eq!(halfway(&preview), Some(60));
        assert_eq!(halfway(timeline.document()), Some(100));
        timeline
            .adjust(Field::Opacity, 20, 0, TimeCode(90))
            .unwrap();
        assert_eq!(*timeline.document(), preview);
        timeline
            .edit_key(
                Field::Opacity,
                TimeCode(70),
                Some(KeyframeInterpolation::Hold),
            )
            .unwrap();
        assert_eq!(halfway(timeline.document()), Some(100));
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(*timeline.document(), preview);
        timeline.execute(Command::Redo).unwrap();
        timeline.save().unwrap();
        let saved = load_document(timeline.path().unwrap()).unwrap().0;
        assert_eq!(halfway(&saved), Some(100));
        let lane = inspector::keys(&saved, id, Field::Opacity, TimeCode(80)).unwrap();
        assert_eq!(lane.keys[1].at, TimeCode(20));
        assert_eq!(lane.keys[1].value, 20);
    }

    #[test]
    fn retiming_is_one_undo_step_and_preserves_the_segment_on_disk() {
        let (_dir, mut timeline) = open(&sequence());
        timeline.select(2);
        let id = timeline.inspected().unwrap();
        let field = Field::Opacity;
        let timing = KeyframeInterpolation::Bezier {
            x1: 91,
            y1: 12,
            x2: 170,
            y2: 200,
        };
        timeline.edit_key(field, TimeCode(70), None).unwrap();
        timeline.adjust(field, 0, 0, TimeCode(90)).unwrap();
        let before = timeline.document().clone();
        let preview = timeline
            .preview_timing(field, TimeCode(70), timing)
            .unwrap();
        assert_eq!(*timeline.document(), before);
        assert_ne!(before, preview);
        timeline
            .edit_key(field, TimeCode(70), Some(timing))
            .unwrap();
        let old = timeline.document().clone();
        assert_eq!(preview, old);
        timeline.move_keys(field, &[TimeCode(70)], 10).unwrap();
        let moved = timeline.document().clone();
        assert_ne!(old, moved);
        assert!(timeline.move_keys(field, &[TimeCode(80)], 10).is_err());
        timeline.move_keys(field, &[TimeCode(80)], 0).unwrap();
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(*timeline.document(), old);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(*timeline.document(), moved);
        timeline.save().unwrap();
        let saved = load_document(timeline.path().unwrap()).unwrap().0;
        assert_eq!(
            inspector::segment(&saved, id, field, TimeCode(85)),
            Some((TimeCode(80), TimeCode(90), timing))
        );
        for at in 0..=10 {
            assert_eq!(
                inspector::read(&saved, id, field, TimeCode(80 + at)),
                inspector::read(&old, id, field, TimeCode(70 + 2 * at))
            );
        }
    }

    fn lane(doc: &Document, id: ClipId) -> Vec<(i64, i64)> {
        let start = doc.clip(id).unwrap().timeline_start;
        let keys = inspector::keys(doc, id, Field::Opacity, start)
            .unwrap()
            .keys;
        keys.iter().map(|key| (key.at.0, key.value)).collect()
    }

    fn fading() -> (tempfile::TempDir, Timeline) {
        let (dir, mut timeline) = open(&sequence());
        timeline.select(1);
        let field = Field::Opacity;
        timeline.edit_key(field, TimeCode(10), None).unwrap();
        for (at, value) in [(20, 80), (40, 30)] {
            timeline.adjust(field, value, 0, TimeCode(at)).unwrap();
        }
        (dir, timeline)
    }

    #[test]
    fn a_sparse_group_moves_in_one_undo_step_and_a_blocked_move_changes_nothing() {
        let (_dir, mut timeline) = fading();
        let field = Field::Opacity;
        let id = timeline.inspected().unwrap();
        let before = timeline.document().clone();
        let group = [TimeCode(10), TimeCode(40)];
        timeline.move_keys(field, &group, 9).unwrap();
        let moved = timeline.document().clone();
        assert_eq!(lane(&moved, id), [(9, 100), (10, 80), (39, 30)]);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(*timeline.document(), before);
        for delta in [10, 11, 30, -1, i64::MIN, i64::MAX] {
            assert!(timeline.move_keys(field, &group, delta).is_err());
        }
        timeline.move_keys(field, &group, 0).unwrap();
        assert_eq!(*timeline.document(), before);
        assert!(timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert!(timeline.move_keys(field, &group, 1).is_err());
        assert_eq!(*timeline.document(), moved);
        timeline.save().unwrap();
        let saved = load_document(timeline.path().unwrap()).unwrap().0;
        assert_eq!(saved, *moved);
    }

    #[test]
    fn copied_keys_outlive_undo_and_their_source_and_paste_onto_a_later_clip() {
        let (_dir, mut timeline) = fading();
        let field = Field::Opacity;
        assert!(timeline.paste_keys(field, TimeCode(50)).is_err());
        assert_eq!(timeline.copied_offset(0), None);
        timeline
            .copy_keys(field, &[TimeCode(10), TimeCode(40)])
            .unwrap();
        for frames in [&[][..], &[TimeCode(11)]] {
            assert!(timeline.copy_keys(field, frames).is_err());
        }
        let offsets = |timeline: &Timeline| [0, 1, 2].map(|i| timeline.copied_offset(i));
        let expected = [Some(TimeCode(0)), Some(TimeCode(30)), None];
        assert_eq!(offsets(&timeline), expected);
        while timeline.can_undo() {
            timeline.execute(Command::Undo).unwrap();
        }
        timeline.select(1);
        timeline.delete(false).unwrap();
        timeline.select(1);
        let id = timeline.inspected().unwrap();
        let before = timeline.document().clone();
        assert_eq!(before.clip(id).unwrap().timeline_start, TimeCode(70));
        timeline.paste_keys(field, TimeCode(75)).unwrap();
        let pasted = timeline.document().clone();
        assert_eq!(lane(&pasted, id), [(5, 100), (35, 30)]);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(*timeline.document(), before);
        for (field, at) in [(field, 69), (field, 100), (field, 130), (Field::Scale, 75)] {
            assert!(timeline.paste_keys(field, TimeCode(at)).is_err());
        }
        assert_eq!(*timeline.document(), before);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(*timeline.document(), pasted);
        assert_eq!(offsets(&timeline), expected);
        assert!(timeline.paste_keys(field, TimeCode(110)).is_err());
        timeline.paste_keys(field, TimeCode(85)).unwrap();
        timeline.save().unwrap();
        let saved = load_document(timeline.path().unwrap()).unwrap().0;
        assert_eq!(saved, **timeline.document());
        assert_eq!(lane(&saved, id), [(5, 100), (15, 100), (35, 30), (45, 30)]);
        timeline.copy().unwrap();
        assert_eq!(timeline.copied_offset(0), None);
        assert!(timeline.paste_keys(field, TimeCode(90)).is_err());
    }

    #[test]
    fn pasting_onto_a_property_held_from_across_a_cut_starts_a_new_animation() {
        let (_dir, mut timeline) = fading();
        let field = Field::Opacity;
        timeline
            .copy_keys(field, &[TimeCode(20), TimeCode(40)])
            .unwrap();
        timeline.edit(Edit::Split, TimeCode(46)).unwrap();
        let right = timeline.inspected().unwrap();
        assert!(lane(timeline.document(), right).is_empty());
        timeline.paste_keys(field, TimeCode(48)).unwrap();
        assert_eq!(lane(timeline.document(), right), [(2, 80), (22, 30)]);
    }

    #[test]
    fn removing_the_last_visible_key_after_a_split_holds_its_value() {
        let (_dir, mut timeline) = open(&cut::tests::linked());
        timeline.select(1);
        let left = timeline.inspected().unwrap();
        timeline
            .edit_key(Field::Opacity, TimeCode(10), None)
            .unwrap();
        timeline.adjust(Field::Opacity, 0, 0, TimeCode(50)).unwrap();
        timeline.edit(Edit::Split, TimeCode(30)).unwrap();
        let split = timeline.document().clone();
        let opacity = |doc: &Document| inspector::read(doc, left, Field::Opacity, TimeCode(28));
        assert_eq!(opacity(&split), Some(55));
        timeline.select(1);
        timeline
            .edit_key(Field::Opacity, TimeCode(10), None)
            .unwrap();
        assert_eq!(opacity(timeline.document()), Some(100));
        assert!(
            timeline.document().clip(left).unwrap().effects[0]
                .keyframes
                .is_empty()
        );
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(*timeline.document(), split);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(opacity(timeline.document()), Some(100));
    }

    #[test]
    fn a_finished_zoom_on_the_other_side_of_a_cut_does_not_drive_new_edits() {
        let (_dir, mut timeline) = open(&cut::tests::linked());
        timeline.select(1);
        timeline.edit_key(Field::Scale, TimeCode(10), None).unwrap();
        timeline
            .adjust(Field::Scale, 20_000, 0, TimeCode(30))
            .unwrap();
        timeline.edit(Edit::Split, TimeCode(50)).unwrap();
        let right = timeline.inspected().unwrap();
        let split = timeline.document().clone();
        let scale = |doc: &Document| inspector::read(doc, right, Field::Scale, TimeCode(50));
        assert_eq!(scale(&split), Some(20_000));
        timeline
            .adjust(Field::Scale, 5_000, 0, TimeCode(60))
            .unwrap();
        assert_eq!(scale(timeline.document()), Some(5_000));
        assert!(
            timeline.document().clip(right).unwrap().effects[0]
                .keyframes
                .is_empty()
        );
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(*timeline.document(), split);
        timeline.edit_key(Field::Scale, TimeCode(60), None).unwrap();
        timeline
            .adjust(Field::Scale, 5_000, 0, TimeCode(60))
            .unwrap();
        assert_eq!(scale(timeline.document()), Some(5_000));
    }

    fn sequence() -> Document {
        let mut doc = cut::tests::linked();
        doc.tracks[1].sync_lock = false;
        let mut bed = doc.tracks[1].clone();
        bed.id = TrackId(3);
        bed.clips[0].id = ClipId(5);
        bed.clips[0].link = None;
        bed.clips[0].timeline_start = TimeCode(150);
        for track in &mut doc.tracks {
            let mut next = track.clips[0].clone();
            next.id = ClipId(next.id.0 + 2);
            next.link = Some(LinkId(2));
            next.timeline_start = TimeCode(70);
            track.clips.push(next);
        }
        doc.tracks.push(bed);
        doc.duration = TimeCode(210);
        doc.markers = [5, 45, 70, 155]
            .map(|at| Marker {
                id: MarkerId(at),
                position: TimeCode(at as i64),
                label: "Cue".into(),
                color_token: 0,
            })
            .into();
        doc
    }

    #[test]
    fn frame_slip_moves_linked_sources_only_and_undo_restores_both() {
        let mut doc = cut::tests::linked();
        let audio = &mut doc.tracks[1].clips[0];
        audio.timeline_start = TimeCode(6);
        audio.source_range = TimeCode(94)..TimeCode(124);
        let (_dir, mut timeline) = open(&doc);
        timeline.select(2);
        timeline.slip(TimeCode(-1)).unwrap();
        let mut expected = doc.clone();
        expected.tracks[0].clips[0].source_range = TimeCode(99)..TimeCode(129);
        expected.tracks[1].clips[0].source_range = TimeCode(93)..TimeCode(123);
        assert_eq!(timeline.selected(), 2);
        assert_eq!(timeline.document().as_ref(), &expected);
        timeline.save().unwrap();
        let saved = timeline.path().unwrap().to_owned();
        assert_eq!(load_document(&saved).unwrap().0, expected);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.can_undo());
    }

    fn adjoining() -> Document {
        let mut doc = sequence();
        doc.media_pool[0].fps = doc.fps;
        for track in &mut doc.tracks {
            for clip in &mut track.clips {
                clip.source_range = TimeCode(100)..TimeCode(160);
            }
        }
        doc
    }

    #[test]
    fn frame_roll_moves_both_cuts_and_keeps_the_outer_edges_and_links() {
        let mut doc = adjoining();
        doc.tracks[1].clips[0].timeline_start = TimeCode(6);
        doc.tracks[1].clips[1].timeline_start = TimeCode(66);
        let (_dir, mut timeline) = open(&doc);
        timeline.select(3);
        timeline.roll(TimeCode(1)).unwrap();
        let mut expected = doc.clone();
        for (track, at) in expected.tracks.iter_mut().zip([71, 67]) {
            track.clips[0].source_range.end = TimeCode(161);
            track.clips[1].timeline_start = TimeCode(at);
            track.clips[1].source_range.start = TimeCode(101);
        }
        assert_eq!(timeline.selected(), 3);
        assert_eq!(timeline.document().as_ref(), &expected);
        timeline.save().unwrap();
        let saved = timeline.path().unwrap().to_owned();
        assert_eq!(load_document(&saved).unwrap().0, expected);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.can_undo());
    }

    #[test]
    fn frame_edits_roll_back_when_only_audio_runs_out_of_source() {
        let mut doc = adjoining();
        doc.tracks[1].clips[0].source_range = TimeCode(140)..TimeCode(200);
        let (_dir, mut timeline) = open(&doc);
        timeline.select(1);
        timeline.roll(TimeCode(-1)).unwrap();
        let earlier = timeline.document().clone();
        timeline.execute(Command::Undo).unwrap();
        assert!(timeline.slip(TimeCode(1)).is_err());
        assert!(timeline.roll(TimeCode(1)).is_err());
        assert_eq!(timeline.document().as_ref(), &doc);
        assert_eq!(timeline.selected(), 1);
        assert!(!timeline.dirty() && !timeline.can_undo() && timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &earlier);
    }

    #[test]
    fn frame_roll_refuses_gaps_unpaired_links_and_inexact_cuts() {
        let mut gap = adjoining();
        gap.tracks[1].clips[1].timeline_start = TimeCode(71);
        let mut missing = adjoining();
        missing.tracks[1].clips[1].link = None;
        let mut extra = adjoining();
        extra.tracks[2].clips[0].link = Some(LinkId(2));
        let mut last_frame = adjoining();
        last_frame.tracks[1].clips[1].source_range.end = TimeCode(101);
        let mut transition = adjoining();
        transition.tracks[0].clips[1].transition_in = Some(kinewright_core::Transition {
            name: "wipe_left".into(),
            duration: TimeCode(60),
        });
        for doc in [gap, missing, extra, last_frame, transition, sequence()] {
            let (_dir, mut timeline) = open(&doc);
            timeline.select(1);
            assert!(timeline.roll(TimeCode(1)).is_err());
            assert_eq!(timeline.document().as_ref(), &doc);
            assert!(!timeline.can_undo());
        }
    }

    #[test]
    fn frame_edits_refuse_sample_audio_and_speed_curves_on_a_linked_partner() {
        let mut samples = adjoining();
        Operation::EditSampleAudio {
            clip: ClipId(2),
            edit: kinewright_core::AudioEdit::Convert {
                decoded_frames: 160_000,
            },
        }
        .apply_to_unpublished(&mut samples)
        .unwrap();
        let mut curve = adjoining();
        let line = kinewright_core::SpeedLine::of(&curve, &curve.tracks[1].clips[0]).unwrap();
        curve.tracks[1].clips[0].time_remap = Some(Box::new(line.remap()));
        for doc in [samples, curve] {
            let (_dir, mut timeline) = open(&doc);
            timeline.select(1);
            assert!(timeline.slip(TimeCode(1)).is_err());
            assert!(timeline.roll(TimeCode(1)).is_err());
            assert_eq!(timeline.document().as_ref(), &doc);
            assert!(!timeline.can_undo());
        }
    }

    #[test]
    fn frame_slip_refuses_duration_changes_and_mismatched_rates() {
        let mut doc = cut::tests::linked();
        doc.media_pool[0].fps = kinewright_core::Rational::new(24, 1).unwrap();
        for track in &mut doc.tracks {
            track.clips[0].source_range.end = TimeCode(129);
        }
        doc.duration = TimeCode(83);
        let mut rates = adjoining();
        rates.tracks[1].clips[0].speed_percent = 200;
        for doc in [doc, rates] {
            let (_dir, mut timeline) = open(&doc);
            timeline.select(1);
            assert!(timeline.slip(TimeCode(1)).is_err());
            assert_eq!(timeline.document().as_ref(), &doc);
            assert!(!timeline.can_undo());
        }
    }

    #[test]
    fn marker_edits_share_clip_history_and_keep_the_selection() {
        let (_dir, mut timeline) = open(&sequence());
        let original = timeline.document().clone();
        timeline.add_marker(TimeCode(35)).unwrap();
        assert_eq!(timeline.selected(), 0);
        timeline.save().unwrap();
        let marked = load_document(timeline.path().unwrap()).unwrap().0;
        assert_eq!(marked.markers[1].position, TimeCode(35));
        assert_eq!(marked.markers[1].id, MarkerId(156));
        timeline.select(3);
        timeline.remove_marker(TimeCode(35)).unwrap();
        assert_eq!(timeline.document(), &original);
        assert_eq!(timeline.selected(), 3);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &marked);
        assert!(!timeline.dirty());
        assert!(timeline.add_marker(TimeCode(35)).is_err());
        assert!(timeline.remove_marker(TimeCode(36)).is_err());
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &original);
        assert!(timeline.dirty());
        assert_eq!(timeline.selected(), 3);
    }

    #[test]
    fn editorial_markers_can_share_a_frame_with_tracking_metadata() {
        let mut doc = sequence();
        doc.markers[3].label = "__kinewright_reframe_subject_v1:track".into();
        let (_dir, mut timeline) = open(&doc);
        let at = TimeCode(155);
        assert!(!timeline.markers.contains(&at));
        assert!(timeline.remove_marker(at).is_err());
        timeline.add_marker(at).unwrap();
        assert_eq!(timeline.markers.last(), Some(&at));
        assert!(
            timeline
                .document()
                .markers
                .iter()
                .any(|m| m.id == MarkerId(156))
        );
        timeline.remove_marker(at).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(!timeline.markers.contains(&at));
    }

    #[test]
    fn a_ripple_can_stack_markers_and_removal_must_not_guess() {
        let mut doc = sequence();
        doc.markers[1].position = TimeCode(10);
        let (_dir, mut timeline) = open(&doc);
        timeline.select(3);
        timeline.delete(true).unwrap();
        let cut = timeline.document().clone();
        assert_eq!(cut.markers[1].position, TimeCode(10));
        assert_eq!(cut.markers[2].position, TimeCode(10));
        assert!(timeline.remove_marker(TimeCode(10)).is_err());
        assert_eq!(timeline.document(), &cut);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        timeline.remove_marker(TimeCode(10)).unwrap();
        assert_eq!(timeline.document().markers[1].position, TimeCode(70));
    }

    #[test]
    fn deleting_linked_sound_saves_the_gap_or_one_ripple_as_one_edit() {
        for (ripple, start, cues) in [(false, 70, [5, 45, 70, 155]), (true, 10, [5, 10, 45, 95])] {
            let (dir, mut timeline) = open(&sequence());
            let original = timeline.document().clone();
            let source = dir.path().join("Rush.kinewright");
            let bytes = fs::read(&source).unwrap();
            timeline.select(3);
            timeline.delete(ripple).unwrap();
            assert_eq!(timeline.selected(), 0);
            assert!(timeline.dirty() && timeline.can_undo());
            let saved = dir.path().join("Cut.kinewright");
            timeline.save_as(&saved).unwrap();
            let (cut, _, _) = load_document(&saved).unwrap();
            assert_eq!(&cut, timeline.document().as_ref());
            assert_eq!(fs::read(&source).unwrap(), bytes);
            assert_eq!(cut.tracks[2], original.tracks[2]);
            for (track, id) in cut.tracks.iter().zip([3, 4]) {
                let [clip] = track.clips.as_slice() else {
                    panic!()
                };
                assert_eq!(clip.id, ClipId(id));
                assert_eq!(clip.link, Some(LinkId(2)));
                assert_eq!(clip.timeline_start, TimeCode(start));
            }
            let markers: Vec<_> = cut.markers.iter().map(|m| m.position.0).collect();
            assert_eq!(markers, cues);
            assert!(!timeline.dirty());
            timeline.execute(Command::Undo).unwrap();
            assert_eq!(timeline.document(), &original);
            assert!(timeline.dirty() && !timeline.can_undo() && timeline.can_redo());
            assert_eq!(timeline.selected(), 0);
            timeline.select(3);
            timeline.execute(Command::Redo).unwrap();
            assert_eq!(timeline.document().as_ref(), &cut);
            assert_eq!(timeline.selected(), 0);
            assert!(!timeline.dirty() && !timeline.can_redo());
        }
    }

    #[test]
    fn deleting_an_unlinked_tail_shortens_the_timeline_and_keeps_other_tracks() {
        let (_dir, mut timeline) = open(&sequence());
        let original = timeline.document().clone();
        timeline.select(5);
        timeline.delete(false).unwrap();
        let cut = timeline.document();
        assert_eq!(cut.duration, TimeCode(130));
        assert_eq!(cut.tracks[..2], original.tracks[..2]);
        assert!(cut.tracks[2].clips.is_empty());
        assert_eq!(timeline.segments.len(), 4);
        assert_eq!(timeline.selected(), 0);
    }

    #[test]
    fn ripple_refuses_broken_links_or_overlap_without_losing_selection_or_redo() {
        let mut unequal = sequence();
        unequal.tracks[1].sync_lock = true;
        unequal.tracks[1].clips[0].source_range.end = TimeCode(129);
        let mut overlap = sequence();
        overlap.tracks[1].sync_lock = true;
        overlap.tracks[2].sync_lock = true;
        let mut earlier = overlap.tracks[2].clips[0].clone();
        earlier.id = ClipId(6);
        earlier.timeline_start = TimeCode(60);
        overlap.tracks[2].clips.insert(0, earlier);
        let mut across_cut = sequence();
        across_cut.tracks[1].sync_lock = true;
        across_cut.tracks[2].sync_lock = true;
        across_cut.tracks[2].clips[0].timeline_start = TimeCode(65);
        across_cut.tracks[2].clips[0].link = Some(LinkId(2));
        across_cut.duration = TimeCode(130);
        for doc in [sequence(), across_cut, unequal, overlap] {
            let (_dir, mut timeline) = open(&doc);
            let original = timeline.document().clone();
            timeline.select(1);
            timeline.delete(false).unwrap();
            let gap = timeline.document().clone();
            timeline.execute(Command::Undo).unwrap();
            timeline.select(1);
            assert!(timeline.delete(true).is_err());
            assert_eq!(timeline.document(), &original);
            assert_eq!(timeline.selected(), 1);
            assert!(!timeline.dirty() && !timeline.can_undo() && timeline.can_redo());
            timeline.save().unwrap();
            timeline.execute(Command::Redo).unwrap();
            assert_eq!(timeline.document(), &gap);
        }
    }

    #[test]
    fn first_import_keeps_source_metadata_outside_the_sequence_limits() {
        use kinewright_core::Rational;

        let doc = crate::ingest::project();
        let fast = Rational::new(300, 1).unwrap();
        let film = Rational::new(24, 1).unwrap();
        for (size, rate, expected) in [
            ((320, 180), fast, ((320, 180), doc.fps)),
            ((8193, 1080), film, (doc.resolution, film)),
            ((8193, 1080), fast, (doc.resolution, doc.fps)),
        ] {
            let mut timeline =
                Timeline::new(BundleWriteAdmission::new_document(), doc.clone().into());
            let mut asset = cut::tests::linked().media_pool.remove(0);
            asset.resolution = Some(size);
            asset.fps = rate;
            timeline
                .add_media(vec![Operation::AddAsset { asset }])
                .unwrap();
            let imported = timeline.document();
            assert_eq!((imported.resolution, imported.fps), expected);
            let source = &imported.media_pool[0];
            assert_eq!((source.resolution, source.fps), (Some(size), rate));
        }
    }

    #[test]
    fn the_first_video_sets_the_new_sequence_format_in_the_same_undo_step() {
        use kinewright_core::{MediaKind, Rational};

        let doc = crate::ingest::project();
        let mut timeline = Timeline::new(BundleWriteAdmission::new_document(), doc.clone().into());
        let mut shot = cut::tests::linked().media_pool.remove(0);
        let mut still = shot.clone();
        still.kind = MediaKind::Image;
        still.name = "Cover".into();
        still.path = "cover.png".into();
        still.resolution = Some((43, 65));
        still.duration = TimeCode(1);
        timeline
            .add_media(vec![Operation::AddAsset { asset: still }])
            .unwrap();
        let before = timeline.document().clone();
        assert_eq!(before.resolution, doc.resolution);
        let fps = Rational::new(24_000, 1001).unwrap();
        shot.id = AssetId(2);
        shot.fps = fps;
        shot.resolution = Some((639, 359));
        let video = Operation::AddAsset { asset: shot };
        timeline.add_media(vec![video.clone()]).unwrap();
        let after = timeline.document().clone();
        assert_eq!((after.resolution, after.fps), ((640, 360), fps));
        assert_eq!(after.media_pool.len(), 2);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &before);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &after);
        timeline.execute(Command::Undo).unwrap();
        timeline.append(AssetId(1)).unwrap();
        timeline.add_media(vec![video.clone()]).unwrap();
        assert_eq!(timeline.document().fps, doc.fps);
        assert_eq!(timeline.document().resolution, doc.resolution);
        let (_dir, mut reopened) = open(&before);
        reopened.add_media(vec![video]).unwrap();
        assert_eq!(reopened.document().fps, doc.fps);
        assert_eq!(reopened.document().resolution, doc.resolution);
    }

    #[test]
    fn the_first_save_uses_a_free_name_and_keeps_its_original_intact() {
        let dir = tempfile::tempdir().unwrap();
        let mut timeline = Timeline::new(
            BundleWriteAdmission::new_document(),
            cut::tests::linked().into(),
        );
        timeline.select(1);
        timeline.edit(Edit::Split, TimeCode(30)).unwrap();
        let path = dir.path().join("Day 1.kinewright");
        let old = dir.path().join("old.kinewright");
        fs::write(&old, b"leave alone").unwrap();
        assert!(timeline.save_as(&old).is_err());
        assert!(timeline.dirty() && timeline.needs_path());
        assert_eq!(fs::read(&old).unwrap(), b"leave alone");
        timeline.save_as(&path).unwrap();
        assert!(!timeline.needs_path() && !timeline.dirty());
        let first = fs::read(&path).unwrap();
        assert_eq!(load_document(&path).unwrap().0, **timeline.document());
        timeline.execute(Command::Undo).unwrap();
        assert!(timeline.dirty());
        let copy = dir.path().join("second.kinewright");
        timeline.save_as(&copy).unwrap();
        assert_eq!(load_document(&copy).unwrap().0, **timeline.document());
        assert_eq!(fs::read(&path).unwrap(), first);
        assert_eq!(timeline.path(), Some(copy.as_path()));
    }

    #[test]
    fn clearing_the_last_linked_edit_leaves_a_reusable_project() {
        let doc = cut::tests::linked();
        for ripple in [false, true] {
            let (_dir, mut timeline) = open(&doc);
            timeline.select(1);
            timeline.delete(ripple).unwrap();
            assert_eq!(timeline.document().duration, TimeCode::ZERO);
            assert_eq!(timeline.document().media_pool, doc.media_pool);
            assert!(timeline.segments.is_empty());
            assert_eq!(timeline.selected(), 0);
            timeline.save().unwrap();
            let path = timeline.path().unwrap().to_owned();
            assert_eq!(load_document(&path).unwrap().0, **timeline.document());
            timeline.execute(Command::Undo).unwrap();
            assert_eq!(**timeline.document(), doc);
            timeline.execute(Command::Redo).unwrap();
            timeline.append(doc.media_pool[0].id).unwrap();
            assert_eq!(timeline.segments.len(), 2);
        }
    }

    #[test]
    fn delete_refuses_ambiguous_links_and_missing_selection() {
        let mut ambiguous = sequence();
        ambiguous.tracks[0].clips[1].link = Some(LinkId(1));
        let (_dir, mut timeline) = open(&ambiguous);
        assert!(timeline.delete(false).is_err());
        timeline.select(1);
        for ripple in [false, true] {
            assert!(timeline.delete(ripple).is_err());
            assert_eq!(timeline.selected(), 1);
            assert!(!timeline.dirty() && !timeline.can_undo());
        }
    }

    #[test]
    fn save_as_changes_the_undo_checkpoint_without_changing_the_source() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let source = dir.path().join("Rush.kinewright");
        let original = fs::read(&source).unwrap();
        timeline.select(1);
        timeline.edit(Edit::Split, TimeCode(30)).unwrap();
        assert_eq!(timeline.selected(), 2);
        let groups = timeline
            .segments
            .iter()
            .map(|s| s.group)
            .collect::<Vec<_>>();
        assert_eq!(groups, [1, 2, 1, 2]);
        let new = dir.path().join("Split.kinewright");
        timeline.save_as(&new).unwrap();
        assert_eq!(load_document(&new).unwrap().0, **timeline.document());
        assert!(!timeline.dirty());
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.selected(), 0);
        assert_eq!(**timeline.document(), load_document(&source).unwrap().0);
        assert!(timeline.dirty() && timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert!(!timeline.dirty());
        timeline.select(2);
        timeline.edit(Edit::Move, TimeCode(40)).unwrap();
        timeline.save().unwrap();
        assert_eq!(load_document(&new).unwrap().0, **timeline.document());
        assert_eq!(fs::read(&source).unwrap(), original);
    }

    fn multi_pair_sequence() -> Document {
        let mut doc = cut::tests::linked();
        doc.media_pool[0].fps = doc.fps;
        for track in &mut doc.tracks {
            track.sync_lock = true;
            track.clips[0].source_range = TimeCode(100)..TimeCode(130);
            track.clips[0].timeline_start = TimeCode(10);
            for (offset, start, link) in [(1_u64, 40, 2_u64), (2, 70, 3), (3, 100, 4)] {
                let mut next = track.clips[0].clone();
                next.id = ClipId(track.id.0 + offset * 2);
                next.link = Some(LinkId(link));
                next.timeline_start = TimeCode(start);
                next.source_range =
                    TimeCode(100 + offset as i64 * 10)..TimeCode(130 + offset as i64 * 10);
                track.clips.push(next);
            }
        }
        let mut bed = doc.tracks[1].clone();
        bed.id = TrackId(3);
        bed.sync_lock = true;
        bed.clips.truncate(1);
        bed.clips[0].id = ClipId(9);
        bed.clips[0].link = None;
        bed.clips[0].timeline_start = TimeCode(10);
        bed.clips[0].source_range = TimeCode(50)..TimeCode(80);
        let mut tail = bed.clips[0].clone();
        tail.id = ClipId(10);
        tail.timeline_start = TimeCode(100);
        tail.source_range = TimeCode(80)..TimeCode(110);
        bed.clips.push(tail);
        doc.tracks.push(bed);
        doc.duration = TimeCode(130);
        doc.markers = [5, 25, 55, 115, 130]
            .map(|at| Marker {
                id: MarkerId(at),
                position: TimeCode(at as i64),
                label: "Cue".into(),
                color_token: 0,
            })
            .into();
        doc.validate().unwrap();
        doc
    }

    fn selected_indexes(timeline: &Timeline) -> Vec<u64> {
        (1..=timeline.segments.len() as u64)
            .filter(|&i| timeline.is_selected(i))
            .collect()
    }

    #[test]
    fn selection_api_expands_links_toggles_groups_and_survives_rebuilds() {
        let mut empty = cut::tests::linked();
        for track in &mut empty.tracks {
            track.clips.clear();
        }
        empty.duration = TimeCode::ZERO;
        let (_empty_dir, mut blank) = open(&empty);
        blank.select_all();
        assert_eq!(blank.selected(), 0);
        assert!(!blank.is_selected(0) && !blank.is_selected(1));

        let (_dir, mut timeline) = open(&sequence());
        assert_eq!(timeline.selected(), 0);
        assert!(!timeline.is_selected(0) && !timeline.is_selected(99));

        timeline.select(1);
        assert_eq!(timeline.selected(), 1);
        assert_eq!(selected_indexes(&timeline), [1, 3]);

        timeline.toggle_selection(0);
        timeline.toggle_selection(u64::MAX);
        assert_eq!(timeline.selected(), 1);
        assert_eq!(selected_indexes(&timeline), [1, 3]);

        timeline.toggle_selection(2);
        assert_eq!(timeline.selected(), 2);
        assert_eq!(selected_indexes(&timeline), [1, 2, 3, 4]);

        timeline.toggle_selection(3);
        assert_eq!(timeline.selected(), 2);
        assert_eq!(selected_indexes(&timeline), [2, 4]);

        timeline.toggle_selection(5);
        assert_eq!(timeline.selected(), 5);
        assert_eq!(selected_indexes(&timeline), [2, 4, 5]);

        timeline.toggle_selection(5);
        assert_eq!(timeline.selected(), 2);
        assert_eq!(selected_indexes(&timeline), [2, 4]);

        timeline.toggle_selection(4);
        assert_eq!(timeline.selected(), 0);
        assert!(selected_indexes(&timeline).is_empty());

        timeline.toggle_selection(5);
        assert_eq!(timeline.selected(), 5);
        assert_eq!(selected_indexes(&timeline), [5]);
        timeline.select_all();
        assert_eq!(timeline.selected(), 5);
        assert_eq!(selected_indexes(&timeline), [1, 2, 3, 4, 5]);

        timeline.select(0);
        assert_eq!(timeline.selected(), 0);
        assert!(selected_indexes(&timeline).is_empty());
        timeline.select_all();
        assert_eq!(timeline.selected(), 1);
        assert_eq!(selected_indexes(&timeline), [1, 2, 3, 4, 5]);

        timeline.select(2);
        timeline.edit(Edit::Move, TimeCode(220)).unwrap();
        timeline.select(1);
        timeline.toggle_selection(5);
        let v1_id = timeline.segments[0].id;
        let bed_id = timeline.segments[4].id;
        timeline.edit(Edit::Move, TimeCode(420)).unwrap();
        assert_eq!(timeline.segments[1].id, v1_id);
        assert_eq!(timeline.segments[4].id, bed_id);
        assert_eq!(timeline.selected(), 5);
        assert_eq!(selected_indexes(&timeline), [2, 4, 5]);

        timeline
            .execute(Command::Do(Operation::DeleteClip { clip: bed_id }))
            .unwrap();
        assert_eq!(timeline.selected(), 2);
        assert_eq!(selected_indexes(&timeline), [2, 4]);

        timeline.execute(Command::Undo).unwrap();
        timeline.select(5);
        assert_eq!(selected_indexes(&timeline), [5]);
        let pair_video = timeline.segments[0].id;
        timeline
            .execute(Command::Do(Operation::LinkClips {
                clips: vec![pair_video, bed_id],
            }))
            .unwrap();
        assert_eq!(selected_indexes(&timeline), [1, 5]);
    }

    #[test]
    fn multi_clip_move_and_nudge_preserve_offsets_jump_unselected_and_refuse_collisions_atomically()
    {
        let mut doc = multi_pair_sequence();
        doc.tracks[0].clips[0].source_range = TimeCode(100)..TimeCode(125);
        doc.tracks[1].clips[0].source_range = TimeCode(100)..TimeCode(125);
        doc.tracks[1].clips[0].timeline_start = TimeCode(5);
        doc.tracks[0].clips[2].source_range = TimeCode(120)..TimeCode(145);
        doc.tracks[1].clips[2].source_range = TimeCode(120)..TimeCode(145);
        doc.validate().unwrap();
        let (_dir, mut timeline) = open(&doc);

        timeline.select(1);
        timeline.toggle_selection(3);
        timeline.toggle_selection(9);
        assert_eq!(timeline.selected(), 9);
        assert_eq!(selected_indexes(&timeline), [1, 3, 5, 7, 9]);

        timeline.edit(Edit::Move, TimeCode(11)).unwrap();
        let nudged = timeline.document().clone();
        for (id, start) in [
            (ClipId(1), 11),
            (ClipId(2), 6),
            (ClipId(5), 71),
            (ClipId(6), 71),
            (ClipId(9), 11),
            (ClipId(3), 40),
            (ClipId(4), 40),
            (ClipId(7), 100),
            (ClipId(8), 100),
            (ClipId(10), 100),
        ] {
            assert_eq!(nudged.clip(id).unwrap().timeline_start, TimeCode(start));
        }

        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert_eq!(selected_indexes(&timeline), [1, 3, 5, 7, 9]);
        assert!(timeline.can_redo());

        assert_eq!(
            timeline.edit(Edit::Move, TimeCode(4)).unwrap_err(),
            "Invalid move"
        );
        assert_eq!(
            timeline.edit(Edit::Move, TimeCode(20)).unwrap_err(),
            "Clips would overlap"
        );
        assert_eq!(timeline.document().as_ref(), &doc);
        assert_eq!(timeline.selected(), 9);
        assert!(timeline.can_redo());

        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &nudged);

        timeline.select(1);
        timeline.toggle_selection(3);
        timeline.edit(Edit::Move, TimeCode(200)).unwrap();
        let jumped = timeline.document();
        assert_eq!(
            jumped.clip(ClipId(1)).unwrap().timeline_start,
            TimeCode(140)
        );
        assert_eq!(
            jumped.clip(ClipId(2)).unwrap().timeline_start,
            TimeCode(135)
        );
        assert_eq!(
            jumped.clip(ClipId(5)).unwrap().timeline_start,
            TimeCode(200)
        );
        assert_eq!(
            jumped.clip(ClipId(6)).unwrap().timeline_start,
            TimeCode(200)
        );
        assert_eq!(jumped.clip(ClipId(3)).unwrap().timeline_start, TimeCode(40));
        assert_eq!(
            jumped.clip(ClipId(7)).unwrap().timeline_start,
            TimeCode(100)
        );
        assert_eq!(timeline.segments[timeline.selected() - 1].start, 200);
        assert_eq!(selected_indexes(&timeline), [3, 4, 7, 8]);
    }

    #[test]
    fn multi_clip_lift_delete_removes_all_selected_in_one_undo_step() {
        let doc = multi_pair_sequence();
        let (_dir, mut timeline) = open(&doc);
        timeline.select(1);
        timeline.toggle_selection(3);
        timeline.toggle_selection(10);
        assert_eq!(selected_indexes(&timeline), [1, 3, 5, 7, 10]);

        timeline.delete(false).unwrap();
        assert_eq!(timeline.selected(), 0);
        assert!(selected_indexes(&timeline).is_empty());
        let after = timeline.document().clone();
        for removed in [ClipId(1), ClipId(2), ClipId(5), ClipId(6), ClipId(10)] {
            assert!(after.clip(removed).is_none());
        }
        for (kept, start) in [
            (ClipId(3), 40),
            (ClipId(4), 40),
            (ClipId(7), 100),
            (ClipId(8), 100),
            (ClipId(9), 10),
        ] {
            assert_eq!(after.clip(kept).unwrap().timeline_start, TimeCode(start));
        }
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &after);
    }

    #[test]
    fn multi_clip_ripple_delete_closes_adjacent_sparse_and_stacked_slots_as_one_edit() {
        let doc = multi_pair_sequence();
        let (_dir, mut timeline) = open(&doc);
        timeline.select(1);
        timeline.toggle_selection(3);
        timeline.toggle_selection(9);
        timeline.delete(true).unwrap();
        let sparse = timeline.document().clone();
        sparse.validate().unwrap();
        assert_eq!(timeline.selected(), 0);
        for (id, start) in [
            (ClipId(3), 10),
            (ClipId(4), 10),
            (ClipId(7), 40),
            (ClipId(8), 40),
            (ClipId(10), 40),
        ] {
            assert_eq!(sparse.clip(id).unwrap().timeline_start, TimeCode(start));
        }
        assert_eq!(sparse.duration, TimeCode(70));
        let cues: Vec<_> = sparse.markers.iter().map(|m| m.position.0).collect();
        assert_eq!(cues, [5, 25, 25, 55, 70]);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &sparse);

        let (_dir2, mut adjacent) = open(&doc);
        adjacent.select(1);
        adjacent.toggle_selection(2);
        adjacent.toggle_selection(9);
        adjacent.delete(true).unwrap();
        let after = adjacent.document().clone();
        for (id, start) in [
            (ClipId(5), 10),
            (ClipId(6), 10),
            (ClipId(7), 40),
            (ClipId(8), 40),
            (ClipId(10), 40),
        ] {
            assert_eq!(after.clip(id).unwrap().timeline_start, TimeCode(start));
        }
        assert_eq!(after.duration, TimeCode(70));
        adjacent.execute(Command::Undo).unwrap();
        assert_eq!(adjacent.document().as_ref(), &doc);

        let (_dir3, mut clear) = open(&doc);
        clear.select_all();
        clear.delete(true).unwrap();
        assert!(clear.segments.is_empty());
        assert_eq!(clear.document().duration, TimeCode::ZERO);
        clear.execute(Command::Undo).unwrap();
        assert_eq!(clear.document().as_ref(), &doc);
    }

    #[test]
    fn multi_clip_ripple_delete_handles_unlocked_track_order_and_refuses_ambiguous_cases() {
        let mut pair = sequence();
        for track in &mut pair.tracks[..2] {
            track.sync_lock = false;
            track.clips[1].link = None;
        }
        let (_dir, mut timeline) = open(&pair);
        timeline.select(1);
        timeline.delete(true).unwrap();
        assert_eq!(
            timeline.document().clip(ClipId(3)).unwrap().timeline_start,
            TimeCode(10)
        );
        assert_eq!(
            timeline.document().clip(ClipId(4)).unwrap().timeline_start,
            TimeCode(70)
        );

        let mut separated = multi_pair_sequence();
        for track in &mut separated.tracks[..2] {
            track.sync_lock = false;
            track.clips[1].link = None;
            track.clips.truncate(3);
        }
        for (first, second) in [(1, 3), (3, 1)] {
            let (_dir, mut timeline) = open(&separated);
            timeline.select(first);
            timeline.toggle_selection(second);
            assert_eq!(
                timeline.delete(true).unwrap_err(),
                "Cannot ripple delete across multiple unlocked tracks"
            );
            assert_eq!(timeline.document().as_ref(), &separated);
        }

        let mut unlinked = multi_pair_sequence();
        for track in &mut unlinked.tracks {
            for clip in &mut track.clips {
                clip.link = None;
            }
        }
        unlinked.tracks[1].sync_lock = false;
        unlinked.tracks[2].sync_lock = false;
        unlinked.validate().unwrap();
        for (first, second) in [(1, 5), (5, 1)] {
            let (_dir, mut timeline) = open(&unlinked);
            timeline.select(first);
            timeline.toggle_selection(second);
            timeline.delete(true).unwrap();
            assert_eq!(
                timeline.document().clip(ClipId(3)).unwrap().timeline_start,
                TimeCode(10)
            );
            assert_eq!(
                timeline.document().clip(ClipId(4)).unwrap().timeline_start,
                TimeCode(10)
            );
            assert_eq!(
                timeline.document().clip(ClipId(9)).unwrap().timeline_start,
                TimeCode(10)
            );
        }

        let (_dir, mut multi_unlocked) = open(&unlinked);
        multi_unlocked.select(5);
        multi_unlocked.toggle_selection(9);
        assert_eq!(
            multi_unlocked.delete(true).unwrap_err(),
            "Cannot ripple delete across multiple unlocked tracks"
        );
        assert_eq!(multi_unlocked.document().as_ref(), &unlinked);
        assert!(!multi_unlocked.can_undo());

        let mut overlapping = multi_pair_sequence();
        overlapping.tracks[2].clips[0].timeline_start = TimeCode(20);
        overlapping.validate().unwrap();
        let (_dir, mut overlap_timeline) = open(&overlapping);
        overlap_timeline.select(1);
        overlap_timeline.toggle_selection(9);
        assert_eq!(
            overlap_timeline.delete(true).unwrap_err(),
            "Selected clips overlap in time"
        );
        assert_eq!(overlap_timeline.document().as_ref(), &overlapping);
        assert_eq!(selected_indexes(&overlap_timeline), [1, 5, 9]);

        let mut blocked = multi_pair_sequence();
        blocked.tracks[2].clips[0].timeline_start = TimeCode(55);
        blocked.validate().unwrap();
        let (_dir, mut blocked_timeline) = open(&blocked);
        blocked_timeline.select(1);
        blocked_timeline.toggle_selection(3);
        assert_eq!(
            blocked_timeline.delete(true).unwrap_err(),
            "Clips would overlap"
        );
        assert_eq!(blocked_timeline.document().as_ref(), &blocked);
        assert!(!blocked_timeline.can_undo());
    }

    #[test]
    fn multi_clip_slip_and_split_are_atomic_and_single_undo_units() {
        let doc = multi_pair_sequence();
        let (_dir, mut timeline) = open(&doc);
        timeline.select(1);
        timeline.toggle_selection(3);
        timeline.toggle_selection(9);
        timeline.slip(TimeCode(5)).unwrap();
        let slipped = timeline.document().clone();
        for (id, expected) in [
            (ClipId(1), 105..135),
            (ClipId(2), 105..135),
            (ClipId(5), 125..155),
            (ClipId(6), 125..155),
            (ClipId(9), 55..85),
            (ClipId(3), 110..140),
        ] {
            assert_eq!(
                slipped.clip(id).unwrap().source_range,
                TimeCode(expected.start)..TimeCode(expected.end)
            );
        }
        assert_eq!(selected_indexes(&timeline), [1, 3, 5, 7, 9]);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(timeline.can_redo());

        assert!(timeline.slip(TimeCode(-51)).is_err());
        assert_eq!(timeline.document().as_ref(), &doc);
        assert!(timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert_eq!(timeline.document(), &slipped);

        timeline.edit(Edit::Split, TimeCode(25)).unwrap();
        let split = timeline.document().clone();
        split.validate().unwrap();
        assert_eq!(split.tracks[0].clips.len(), 5);
        assert_eq!(split.tracks[1].clips.len(), 5);
        assert_eq!(split.tracks[2].clips.len(), 3);
        assert_eq!(split.tracks[0].clips[1].timeline_start, TimeCode(25));
        assert_eq!(split.tracks[1].clips[1].timeline_start, TimeCode(25));
        assert_eq!(split.tracks[2].clips[1].timeline_start, TimeCode(25));
        assert_eq!(split.tracks[0].clips[1].link, split.tracks[1].clips[1].link);
        assert_ne!(split.tracks[0].clips[1].link, Some(LinkId(1)));
        assert_eq!(split.tracks[2].clips[1].link, None);
        assert_eq!(selected_indexes(&timeline), [2, 7, 12]);
        assert_eq!(timeline.selected(), 12);

        assert!(timeline.edit(Edit::Split, TimeCode(10)).is_err());
        assert_eq!(timeline.document(), &split);
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.document(), &slipped);
    }

    #[test]
    fn multi_clip_split_refuses_partial_cuts_on_staggered_links_or_unrepresentable_clips() {
        let mut staggered = multi_pair_sequence();
        staggered.tracks[1].clips[0].timeline_start = TimeCode(5);
        staggered.validate().unwrap();
        let (_dir, mut timeline) = open(&staggered);
        timeline.select(1);
        timeline.toggle_selection(9);
        assert_eq!(
            timeline.edit(Edit::Split, TimeCode(20)).unwrap_err(),
            "Linked clips have different spans"
        );
        assert_eq!(timeline.document().as_ref(), &staggered);
        assert!(!timeline.can_undo());

        let mut fast = multi_pair_sequence();
        fast.media_pool[0].fps = kinewright_core::Rational::new(30, 1).unwrap();
        for track in &mut fast.tracks {
            for clip in &mut track.clips {
                clip.source_range = TimeCode(100)..TimeCode(115);
            }
        }
        fast.tracks[2].clips[0].speed_percent = 200;
        fast.tracks[2].clips[0].source_range = TimeCode(100)..TimeCode(130);
        fast.validate().unwrap();
        let (_dir2, mut unrep) = open(&fast);
        unrep.select(1);
        unrep.toggle_selection(9);
        assert!(unrep.edit(Edit::Split, TimeCode(15)).is_err());
        assert_eq!(unrep.document().as_ref(), &fast);
        assert!(!unrep.can_undo());
    }

    #[test]
    fn trim_and_roll_refuse_multi_clip_selection_without_changing_state() {
        let doc = multi_pair_sequence();
        let (_dir, mut timeline) = open(&doc);
        timeline.select(1);
        timeline.slip(TimeCode(1)).unwrap();
        timeline.execute(Command::Undo).unwrap();
        timeline.select(1);
        timeline.toggle_selection(2);
        assert_eq!(
            timeline.edit(Edit::TrimIn, TimeCode(50)).unwrap_err(),
            "Trim requires a single clip"
        );
        assert_eq!(
            timeline.edit(Edit::TrimOut, TimeCode(60)).unwrap_err(),
            "Trim requires a single clip"
        );
        assert_eq!(
            timeline.roll(TimeCode(1)).unwrap_err(),
            "Roll requires a single clip"
        );
        assert_eq!(timeline.document().as_ref(), &doc);
        assert_eq!(timeline.selected(), 2);
        assert_eq!(selected_indexes(&timeline), [1, 2, 5, 6]);
        assert!(!timeline.dirty() && !timeline.can_undo() && timeline.can_redo());

        timeline.select(1);
        timeline.roll(TimeCode(1)).unwrap();
        assert_eq!(
            timeline.document().clip(ClipId(3)).unwrap().timeline_start,
            TimeCode(41)
        );
    }
}
