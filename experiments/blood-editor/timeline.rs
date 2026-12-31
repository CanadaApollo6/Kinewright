use std::{collections::HashMap, fs, io::Write, path::PathBuf, sync::Arc};

use kinewright_core::{
    BatchError, ClipContent, ClipId, Command, Document, OpError, TimeCode,
    undo::{Error, History, RetentionPolicy, RoleBounds},
};
use kinewright_project::{bundle::BundleWriteAdmission, serialize_project_document};

use crate::cut::{self, Edit};

pub(super) struct Segment {
    id: ClipId,
    pub start: u64,
    pub duration: u64,
    pub lane: u64,
    pub group: u64,
    pub name: String,
}

fn segments(document: &Document) -> Vec<Segment> {
    let mut result = Vec::new();
    let mut groups = HashMap::new();
    for (lane, track) in document.tracks.iter().enumerate() {
        for clip in &track.clips {
            let name = match &clip.content {
                ClipContent::Title(title) => title.text.to_string(),
                ClipContent::Composite(_) => "Composite".into(),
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
                group: clip.link.map_or(0, |link| {
                    *groups.entry(link).or_insert(result.len() as u64 + 1)
                }),
                name,
            });
        }
    }
    result
}

pub(super) struct Timeline {
    source: BundleWriteAdmission,
    saved: Arc<Document>,
    history: Option<History>,
    selected: Option<ClipId>,
    pub segments: Vec<Segment>,
}

impl Timeline {
    pub fn new(source: BundleWriteAdmission, document: Arc<Document>) -> Self {
        Self {
            source,
            segments: segments(&document),
            saved: document,
            history: None,
            selected: None,
        }
    }

    pub fn document(&self) -> &Arc<Document> {
        self.history.as_ref().map_or(&self.saved, History::document)
    }

    pub fn dirty(&self) -> bool {
        *self.document() != self.saved
    }

    pub fn can_undo(&self) -> bool {
        self.history.as_ref().is_some_and(|h| !h.undo().is_empty())
    }

    pub fn can_redo(&self) -> bool {
        self.history.as_ref().is_some_and(|h| !h.redo().is_empty())
    }

    pub fn select(&mut self, index: u64) {
        self.selected = index
            .checked_sub(1)
            .and_then(|i| self.segments.get(i as usize))
            .map(|s| s.id);
    }

    pub fn selected(&self) -> usize {
        self.segments
            .iter()
            .position(|s| Some(s.id) == self.selected)
            .map_or(0, |i| i + 1)
    }

    pub fn edit(&mut self, edit: Edit, at: TimeCode) -> Result<(), String> {
        let clip = self.selected.ok_or("Select a clip")?;
        let doc = self.document();
        if !doc.lut_assets.is_empty()
            || !doc.model_assets.is_empty()
            || !doc.blender_scenes.is_empty()
        {
            return Err("External project assets require the original editor".into());
        }
        let (operations, selected) = cut::plan(doc, clip, at, edit)?;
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
        self.execute(Command::DoBatch(operations))?;
        self.selected = Some(selected);
        Ok(())
    }

    pub fn execute(&mut self, command: Command) -> Result<(), String> {
        let history = self.history.as_mut().ok_or("No edits")?;
        history.execute(command).map_err(|e| match e {
            Error::Batch(BatchError::OperationFailed { error, .. }) => match error {
                OpError::ClipOverlap { .. } => "Clips would overlap".into(),
                other => other.to_string(),
            },
            _ => e.to_string(),
        })?;
        self.segments = segments(history.document());
        self.selected = self
            .selected
            .filter(|id| history.document().clip(*id).is_some());
        Ok(())
    }

    pub fn save_copy(&mut self) -> Result<PathBuf, String> {
        if !self.dirty() {
            return Err("No changes to save".into());
        }
        let source = self.source.source().ok_or("Missing project path")?;
        let parent = source.parent().ok_or("Missing project folder")?;
        let stem = source.file_stem().ok_or("Missing project name")?;
        for index in 1..=9999 {
            let mut name = stem.to_owned();
            name.push(format!(" - Edit {index}.kinewright"));
            let path = parent.join(name);
            if [
                "kinewright",
                "kinewright-decisions.jsonl",
                "kinewright-assets",
                "kinewright-incidents",
            ]
            .iter()
            .any(|ext| fs::symlink_metadata(path.with_extension(ext)).is_ok())
            {
                continue;
            }
            self.source
                .authorize_legacy_write(&path)
                .map_err(|_| "Project changed or unavailable")?;
            let bytes = serialize_project_document(self.document()).map_err(|e| e.to_string())?;
            let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
            file.write_all(bytes.as_bytes())
                .and_then(|()| file.as_file().sync_all())
                .map_err(|e| e.to_string())?;
            match file.persist_noclobber(&path) {
                Ok(_) => {
                    fs::File::open(parent)
                        .and_then(|d| d.sync_all())
                        .map_err(|e| e.to_string())?;
                    self.saved = self.document().clone();
                    return Ok(path);
                }
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("No free copy name".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_project::load_document;

    #[test]
    fn copies_preserve_the_source_and_undo_tracks_the_last_saved_cut() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Rush.kinewright");
        let original = serialize_project_document(&cut::tests::linked()).unwrap();
        fs::write(&path, &original).unwrap();
        let source = BundleWriteAdmission::read(&path).unwrap();
        let document = source.legacy_document().unwrap();
        let mut timeline = Timeline::new(source, Arc::new(document));
        assert!(timeline.save_copy().is_err());
        timeline.select(1);
        timeline.edit(Edit::Split, TimeCode(30)).unwrap();
        assert_eq!(timeline.selected(), 2);
        let groups = timeline
            .segments
            .iter()
            .map(|s| s.group)
            .collect::<Vec<_>>();
        assert_eq!(groups, [1, 2, 1, 2]);
        assert!(timeline.dirty());

        let occupied = dir.path().join("Rush - Edit 1.kinewright");
        std::os::unix::fs::symlink(&path, &occupied).unwrap();
        let decisions = dir.path().join("Rush - Edit 2.kinewright-decisions.jsonl");
        fs::write(&decisions, "reserved").unwrap();
        fs::create_dir(dir.path().join("Rush - Edit 3.kinewright-assets")).unwrap();
        fs::write(dir.path().join("Rush - Edit 4.kinewright-incidents"), "old").unwrap();
        let saved = timeline.save_copy().unwrap();
        assert_eq!(saved, dir.path().join("Rush - Edit 5.kinewright"));
        let (split, _, _) = load_document(&saved).unwrap();
        assert_eq!(&split, timeline.document().as_ref());
        assert!(!timeline.dirty());
        timeline.execute(Command::Undo).unwrap();
        assert_eq!(timeline.selected(), 0);
        assert_eq!(
            timeline.document().as_ref(),
            &load_document(&path).unwrap().0
        );
        assert!(timeline.dirty());
        assert!(timeline.can_redo());
        timeline.execute(Command::Redo).unwrap();
        assert!(!timeline.dirty());
        timeline.select(2);
        timeline.edit(Edit::Move, TimeCode(40)).unwrap();
        assert_eq!(
            timeline.save_copy().unwrap(),
            dir.path().join("Rush - Edit 6.kinewright")
        );
        assert_eq!(load_document(&saved).unwrap().0, split);
        assert!(occupied.is_symlink());
        assert_eq!(fs::read_to_string(decisions).unwrap(), "reserved");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        timeline.execute(Command::Undo).unwrap();
        fs::write(&path, format!("{original}\n")).unwrap();
        assert!(timeline.save_copy().is_err());
        assert!(timeline.dirty() && timeline.can_redo());
        assert!(!dir.path().join("Rush - Edit 7.kinewright").exists());
    }
}
