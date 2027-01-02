use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, RwLock},
    time::{Instant, SystemTime},
};

use kinewright_core::{IncidentLog, LegacyMediaGrant, TimelineRevision};
use kinewright_project::{
    LockfileError, LockfileHandle, SidecarMode, SidecarSession, bundle::BundleWriteAdmission,
    canonical_project_identity, digest_bytes, lockfile::acquire_gui_project_lock, save_headless,
    serialize_project_document, sidecar_path_for_project,
};

use super::Timeline;

pub(super) fn sync_folder(path: &Path) {
    let synced = path.parent().map(|dir| fs::File::open(dir)?.sync_all());
    if let Some(Err(error)) = synced {
        eprintln!("Could not sync the folder of {}: {error}", path.display());
    }
}

impl Timeline {
    /// Opens a standalone project. Refuses Studio projects and formats this build cannot save.
    pub fn open(path: &Path) -> Result<Self, String> {
        let source = BundleWriteAdmission::read(path).map_err(|e| e.to_string())?;
        let document = source.legacy_document().map_err(|e| e.to_string())?;
        Ok(Self::new(source, document.into()))
    }

    /// The file [`Self::save`] replaces, with links resolved. `None` until the first save.
    pub fn path(&self) -> Option<&Path> {
        self.source.source()
    }

    pub fn needs_path(&self) -> bool {
        self.path().is_none()
    }

    pub fn legacy_media(&self) -> Option<LegacyMediaGrant> {
        self.source.legacy_media()
    }

    /// Replaces the project file with the current document and keeps the undo history.
    ///
    /// Refuses if the file is missing, read-only, open in another editor, or differs from
    /// what this timeline last read or wrote. The edits stay unsaved and [`Self::save_as`]
    /// can still write them elsewhere. A clean timeline writes nothing.
    pub fn save(&mut self) -> Result<(), String> {
        let path = self.path().ok_or("Missing project path")?.to_owned();
        self.check_unchanged(&path)?;
        if !self.dirty() {
            self.adopt(self.source.clone());
            return Ok(());
        }
        self.editable()?;
        let writer = acquire_gui_project_lock(&path)
            .map_err(|e| match e {
                LockfileError::Contention { .. } => "Project is open in another editor".into(),
                other => other.to_string(),
            })?
            .handle;
        let replaced = self.replace(&path, &writer);
        if let Err(error) = writer.release() {
            eprintln!("Could not release {}: {error}", path.display());
        }
        self.adopt(replaced?);
        sync_folder(&path);
        Ok(())
    }

    /// Writes a new project file and makes it the target of later saves.
    ///
    /// Refuses a name already used by another project or its companion files. Choosing the
    /// current file acts as [`Self::save`].
    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        self.editable()?;
        if let Some(current) = self.path()
            && current.exists()
            && canonical_project_identity(path).is_ok_and(|path| path == current)
        {
            return self.save();
        }
        let bytes = self.write_new(path)?.ok_or("That project name is taken")?;
        self.adopt(
            BundleWriteAdmission::from_written_legacy(path, bytes.as_bytes())
                .map_err(|e| e.to_string())?,
        );
        Ok(())
    }

    fn check_unchanged(&self, path: &Path) -> Result<(), String> {
        match fs::read(path) {
            Ok(bytes) if bytes == self.source.raw_bytes() => Ok(()),
            _ => Err("Project changed or unavailable. Save under another name".into()),
        }
    }

    fn adopt(&mut self, source: BundleWriteAdmission) {
        self.source = source;
        self.saved = self.root_document().clone();
        if let Err(error) = self.discard_recovery() {
            eprintln!("Could not remove the recovery file: {error}");
        }
    }

    fn replace(
        &self,
        path: &Path,
        writer: &LockfileHandle,
    ) -> Result<BundleWriteAdmission, String> {
        self.check_unchanged(path)?;
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|e| match e.kind() {
                ErrorKind::PermissionDenied => "Project is read-only".into(),
                _ => e.to_string(),
            })?;
        let previous = digest_bytes(self.source.raw_bytes());
        let mut companions = SidecarSession::load_owned(
            &SidecarMode::Load {
                project_digest: previous.clone(),
            },
            Some(path),
            Arc::new(RwLock::new(IncidentLog::with_start(
                Instant::now(),
                Some(SystemTime::now()),
            ))),
            TimelineRevision::default(),
            None,
            None,
            Some(writer.clone()),
        )
        .session;
        companions.sidecar_suspended |=
            !sidecar_path_for_project(Some(path)).is_some_and(|file| file.exists());
        let report = save_headless(
            self.root_document(),
            &self.source,
            path,
            None,
            &mut companions,
            &previous,
            TimelineRevision::default(),
            Path::new(""),
            None,
        )
        .map_err(|e| e.to_string())?;
        if let Some(notice) = report.project.decision_notice {
            eprintln!("{notice}");
        }
        if let Err(error) = report.sidecar {
            eprintln!("Could not update the incident history: {error}");
        }
        let written = BundleWriteAdmission::read(path).map_err(|e| e.to_string())?;
        if digest_bytes(written.raw_bytes()) != report.project.digest {
            return Err("Project changed while saving. Save under another name".into());
        }
        Ok(written)
    }

    fn write_new(&self, path: &Path) -> Result<Option<String>, String> {
        let parent = path.parent().ok_or("Missing project folder")?;
        if path.extension().is_none_or(|ext| ext != "kinewright") {
            return Err("Choose a .kinewright file".into());
        }
        for ext in [
            "kinewright",
            "kinewright-decisions.jsonl",
            "kinewright-assets",
            "kinewright-incidents",
        ] {
            match fs::symlink_metadata(path.with_extension(ext)) {
                Ok(_) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
            }
        }
        let bytes = serialize_project_document(self.root_document()).map_err(|e| e.to_string())?;
        let mode = self
            .path()
            .and_then(|source| fs::metadata(source).ok())
            .map_or(0o666, |source| source.permissions().mode() & 0o666 | 0o600);
        let mut file = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(mode))
            .tempfile_in(parent)
            .map_err(|e| e.to_string())?;
        file.write_all(bytes.as_bytes())
            .and_then(|()| file.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        if let Err(e) = file.persist_noclobber(path) {
            return if e.error.kind() == ErrorKind::AlreadyExists {
                Ok(None)
            } else {
                Err(e.to_string())
            };
        }
        sync_folder(path);
        Ok(Some(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cut::{self, Edit},
        timeline::tests::open,
    };
    use kinewright_core::{
        Command, LutAsset, LutAssetId, LutAssetKind, LutAssetSource, TimeCode, WorkingSpace,
    };
    use kinewright_project::{
        SidecarLoad, build_sidecar_bytes,
        decisions::{Author, Log, Request, parse},
        load_document, load_sidecar, sidecar_matches_project,
    };
    use std::os::unix::fs::symlink;

    const STUDIO: &[u8] = include_bytes!(
        "../../../crates/kinewright-agent/tests/fixtures/ja/s1-v3-bundle/studio.kinewright"
    );

    fn split(timeline: &mut Timeline, at: i64) {
        timeline.select(1);
        timeline.edit(Edit::Split, TimeCode(at)).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn save_replaces_the_project_and_keeps_history_mode_and_links() {
        let (dir, timeline) = open(&cut::tests::linked());
        drop(timeline);
        let path = dir.path().join("Rush.kinewright");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("Latest.kinewright");
        symlink(&path, &link).unwrap();
        let mut timeline = Timeline::open(&link).unwrap();
        let original = timeline.document().clone();
        let bytes = fs::read(&path).unwrap();
        timeline.save().unwrap();
        assert_eq!(names(dir.path()), ["Latest.kinewright", "Rush.kinewright"]);

        split(&mut timeline, 30);
        let edited = timeline.document().clone();
        timeline.save().unwrap();
        assert!(!timeline.dirty() && timeline.can_undo());
        assert_eq!(load_document(&path).unwrap().0, *edited);
        assert_eq!(mode(&path), 0o640);
        assert!(link.is_symlink());
        assert_eq!(
            names(dir.path()),
            [
                "Latest.kinewright",
                "Rush.kinewright",
                "Rush.kinewright.lock"
            ]
        );
        timeline.execute(Command::Undo).unwrap();
        assert!(timeline.dirty());
        timeline.execute(Command::Redo).unwrap();
        assert!(!timeline.dirty());
        timeline.execute(Command::Undo).unwrap();
        timeline.save().unwrap();
        assert!(!timeline.dirty() && timeline.can_redo());
        assert_eq!(load_document(&path).unwrap().0, *original);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn a_changed_or_missing_project_is_never_overwritten_and_the_edits_can_go_elsewhere() {
        for replacement in [Some(STUDIO), Some(b"not a project"), None] {
            let (dir, mut timeline) = open(&cut::tests::linked());
            let path = dir.path().join("Rush.kinewright");
            split(&mut timeline, 30);
            match replacement {
                Some(bytes) => fs::write(&path, bytes).unwrap(),
                None => fs::remove_file(&path).unwrap(),
            }
            assert!(timeline.save().is_err());
            assert!(timeline.dirty() && timeline.can_undo());
            assert_eq!(fs::read(&path).ok().as_deref(), replacement);

            let other = dir.path().join("Mine.kinewright");
            timeline.save_as(&other).unwrap();
            assert!(!timeline.dirty() && timeline.can_undo());
            assert_eq!(
                timeline.path(),
                Some(other.canonicalize().unwrap().as_path())
            );
            timeline.execute(Command::Undo).unwrap();
            timeline.save().unwrap();
            assert_eq!(load_document(&other).unwrap().0, **timeline.document());
            assert_eq!(fs::read(&path).ok().as_deref(), replacement);
        }
    }

    #[test]
    fn a_clean_project_reports_a_change_on_disk() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let path = dir.path().join("Rush.kinewright");
        let newer = format!("{}\n", fs::read_to_string(&path).unwrap());
        fs::write(&path, &newer).unwrap();
        assert!(timeline.save().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    }

    #[test]
    fn a_deleted_project_can_be_written_back_to_its_own_name() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let path = dir.path().join("Rush.kinewright");
        fs::remove_file(&path).unwrap();
        timeline.save_as(&path).unwrap();
        assert_eq!(load_document(&path).unwrap().0, **timeline.document());
        split(&mut timeline, 30);
        timeline.save().unwrap();
        assert_eq!(load_document(&path).unwrap().0, **timeline.document());
    }

    #[test]
    fn save_refuses_a_read_only_project_and_one_held_by_another_editor() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let path = dir.path().join("Rush.kinewright");
        let bytes = fs::read(&path).unwrap();
        split(&mut timeline, 30);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(timeline.save().unwrap_err(), "Project is read-only");
        let copy = dir.path().join("Writable.kinewright");
        Timeline::open(&path).unwrap().save_as(&copy).unwrap();
        assert_eq!(mode(&copy) & 0o600, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let owner = acquire_gui_project_lock(&path).unwrap().handle;
        assert_eq!(
            timeline.save().unwrap_err(),
            "Project is open in another editor"
        );
        assert!(timeline.dirty());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        owner.verify().unwrap();
        owner.release().unwrap();
        timeline.save().unwrap();
        assert_eq!(load_document(&path).unwrap().0, **timeline.document());
        assert_eq!(mode(&path), 0o600);
        let private = dir.path().join("Private.kinewright");
        timeline.save_as(&private).unwrap();
        assert_eq!(mode(&private), 0o600);
    }

    #[test]
    fn save_as_refuses_every_taken_name_and_keeps_the_current_project() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let path = dir.path().join("Rush.kinewright");
        let named = |name: &str| dir.path().join(name);
        split(&mut timeline, 30);
        fs::write(named("Other.kinewright"), fs::read(&path).unwrap()).unwrap();
        fs::hard_link(&path, named("Hard.kinewright")).unwrap();
        symlink(named("nowhere"), named("Dangling.kinewright")).unwrap();
        fs::create_dir(named("Assets.kinewright-assets")).unwrap();
        fs::write(named("Notes.kinewright-decisions.jsonl"), "kept").unwrap();
        let before = names(dir.path());
        for name in ["Other", "Hard", "Dangling", "Assets", "Notes"] {
            let error = timeline.save_as(&named(&format!("{name}.kinewright")));
            assert_eq!(error.unwrap_err(), "That project name is taken");
        }
        for name in ["Cut.mp4", "Cut", "missing/Cut.kinewright"] {
            assert!(timeline.save_as(&named(name)).is_err());
        }
        assert_eq!(names(dir.path()), before);
        assert!(timeline.dirty());
        assert_eq!(
            timeline.path(),
            Some(path.canonicalize().unwrap().as_path())
        );
        timeline.save_as(&path).unwrap();
        assert!(!timeline.dirty());
        assert_eq!(load_document(&path).unwrap().0, **timeline.document());
    }

    #[test]
    fn save_keeps_decisions_and_incident_history_paired_with_the_project() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let path = dir.path().join("Rush.kinewright");
        let incidents = path.with_extension("kinewright-incidents");
        let digest = digest_bytes(&fs::read(&path).unwrap());
        fs::write(&incidents, build_sidecar_bytes(&[], &digest, "").unwrap()).unwrap();
        let writer = acquire_gui_project_lock(&path).unwrap().handle;
        let Request::Change(change) = parse("avoid Freeze on the pass | Hides the ball").unwrap()
        else {
            unreachable!()
        };
        let admitted = BundleWriteAdmission::read(&path).unwrap();
        let log = Log::open(&writer, &admitted)
            .unwrap()
            .apply(&writer, &admitted, change, Author::Terminal)
            .unwrap();
        let history = log.view(&writer).unwrap().1.encode();
        writer.release().unwrap();

        split(&mut timeline, 30);
        timeline.save().unwrap();
        timeline.execute(Command::Undo).unwrap();
        timeline.save().unwrap();
        let writer = acquire_gui_project_lock(&path).unwrap().handle;
        let admitted = BundleWriteAdmission::read(&path).unwrap();
        let log = Log::open(&writer, &admitted).unwrap();
        assert_eq!(log.view(&writer).unwrap().1.encode(), history);
        writer.release().unwrap();
        let SidecarLoad::Current(loaded) = load_sidecar(&incidents) else {
            panic!()
        };
        let digest = digest_bytes(&fs::read(&path).unwrap());
        assert!(sidecar_matches_project(&loaded, &digest));
        let newer = format!("{}\n", fs::read_to_string(&path).unwrap());
        fs::write(&path, newer).unwrap();
        timeline.execute(Command::Redo).unwrap();
        assert!(timeline.save().is_err() && incidents.exists());
        assert!(!names(dir.path()).iter().any(|name| name.contains(".bak")));
    }

    #[test]
    fn studio_projects_and_external_assets_stay_with_the_original_editor() {
        let dir = tempfile::tempdir().unwrap();
        let studio = dir.path().join("Studio.kinewright");
        fs::write(&studio, STUDIO).unwrap();
        assert!(Timeline::open(&studio).is_err());
        assert_eq!(fs::read(&studio).unwrap(), STUDIO);
        assert!(Timeline::open(&dir.path().join("missing.kinewright")).is_err());
        assert_eq!(names(dir.path()), ["Studio.kinewright"]);

        let mut doc = cut::tests::linked();
        doc.lut_assets.push(LutAsset {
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
        let (dir, mut timeline) = open(&doc);
        let copy = dir.path().join("Copy.kinewright");
        assert!(timeline.save_as(&copy).is_err() && !copy.exists());
    }
}
