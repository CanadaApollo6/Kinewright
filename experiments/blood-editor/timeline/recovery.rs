use std::{
    cmp::Reverse,
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use kinewright_core::{
    Document,
    undo::{History, RetentionPolicy, RoleBounds},
};
use kinewright_project::{
    bundle::BundleWriteAdmission, canonical_project_identity, default_recovery_directory,
    journal_file_name, serialize_project_document,
};

use super::{Timeline, files::sync_folder};

// A file holds these fields separated by NUL, which neither a path nor JSON can contain:
// this line, the project path, the project bytes the edits started from, the edited project.
const FORMAT: &[u8] = b"kinewright-blood-recovery-1";
const EXTENSION: &str = "recovery";
const LINUX_PATH_MAX: u64 = 4096;

fn field(mut reader: impl BufRead) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .read_until(0, &mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.pop() != Some(0) {
        return Err("Incomplete recovery file".into());
    }
    Ok(bytes)
}

struct Held {
    path: PathBuf,
    file: File,
}

impl Held {
    fn is_current(&self) -> io::Result<bool> {
        let (held, named) = (self.file.metadata()?, fs::symlink_metadata(&self.path)?);
        Ok((held.dev(), held.ino()) == (named.dev(), named.ino()))
    }

    fn remove(&self) -> Result<(), String> {
        let removed = self.is_current().and_then(|current| {
            if current {
                fs::remove_file(&self.path)?;
            }
            Ok(())
        });
        match removed {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub(super) struct Snapshot {
    held: Held,
    document: Arc<Document>,
}

/// Where sessions keep unsaved work. Errors if no folder would survive a restart.
pub fn recovery_directory() -> Result<PathBuf, String> {
    default_recovery_directory()
        .map(|shared| shared.with_file_name("blood-recovery"))
        .map_err(|e| e.to_string())
}

/// Unsaved work from a session that ended without saving or discarding it.
///
/// Other sessions cannot claim the file while this value exists. Dropping it leaves the
/// file on disk, which is how to cancel.
pub struct Pending {
    held: Held,
    project: Option<PathBuf>,
    base: Vec<u8>,
    edited: Vec<u8>,
    written: SystemTime,
}

/// Finds unsaved work in `directory`, newest first, without changing any file.
///
/// `Some` finds work on that project. `None` finds untitled work and work whose project
/// file is gone. Files of running sessions are left out.
pub fn pending(directory: &Path, project: Option<&Path>) -> Result<Vec<Pending>, String> {
    let wanted = project
        .map(canonical_project_identity)
        .transpose()
        .map_err(|e| e.to_string())?;
    let entries = match fs::read_dir(directory) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(|e| e.to_string())?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new(EXTENSION))
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        match Pending::claim(path.clone(), wanted.as_deref()) {
            Ok(work) => found.extend(work),
            Err(error) => eprintln!("Skipped {}: {error}", path.display()),
        }
    }
    found.sort_by_key(|work| Reverse(work.written()));
    Ok(found)
}

impl Pending {
    fn claim(path: PathBuf, wanted: Option<&Path>) -> Result<Option<Self>, String> {
        let file = File::open(&path).map_err(|e| e.to_string())?;
        if file.try_lock().is_err() {
            return Ok(None);
        }
        let mut reader = BufReader::new(&file);
        if field(reader.by_ref().take(FORMAT.len() as u64 + 1))? != FORMAT {
            return Err("Not a recovery file this version can read".into());
        }
        let project = field(reader.by_ref().take(LINUX_PATH_MAX))?;
        let project = (!project.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(&project)));
        let matches = match (&project, wanted) {
            (Some(project), Some(wanted)) => project == wanted,
            (Some(project), None) => !project.exists(),
            (None, wanted) => wanted.is_none(),
        };
        if !matches {
            return Ok(None);
        }
        let written = file
            .metadata()
            .and_then(|m| m.modified())
            .map_err(|e| e.to_string())?;
        let base = field(&mut reader)?;
        let mut edited = Vec::new();
        reader
            .read_until(0, &mut edited)
            .map_err(|e| e.to_string())?;
        if edited.last() == Some(&0) {
            return Err("Unexpected field in recovery file".into());
        }
        if let Some(path) = &project
            && path.is_file()
            && fs::read(path).is_ok_and(|saved| saved == edited)
        {
            return Ok(None);
        }
        let work = Self {
            held: Held { path, file },
            project,
            base,
            edited,
            written,
        };
        Ok(work
            .held
            .is_current()
            .is_ok_and(|current| current)
            .then_some(work))
    }

    #[cfg(test)]
    pub fn path(&self) -> Option<&Path> {
        self.project.as_deref()
    }

    pub fn written(&self) -> SystemTime {
        self.written
    }

    /// Opens the work as unsaved edits, with no undo history.
    ///
    /// The project file is not written. If it changed after the edits started, the
    /// timeline refuses [`Timeline::save`] and needs [`Timeline::save_as`]. The recovery
    /// file stays until the work is saved or discarded, and survives an error here.
    pub fn restore(self) -> Result<Timeline, String> {
        let admit = |bytes: &[u8]| {
            let path = self.project.as_deref().unwrap_or(&self.held.path);
            let source = BundleWriteAdmission::from_written_legacy(path, bytes)
                .map_err(|e| e.to_string())?;
            let document = source.legacy_document().map_err(|e| e.to_string())?;
            Ok::<_, String>((source, Arc::new(document)))
        };
        let document = admit(&self.edited)?.1;
        let (source, saved) = if self.project.is_some() {
            admit(&self.base)?
        } else {
            (
                BundleWriteAdmission::new_document(),
                crate::ingest::project().into(),
            )
        };
        let history = History::new(
            document.clone(),
            RetentionPolicy::Fold,
            RoleBounds::ORDINARY,
        )
        .map_err(|e| e.to_string())?;
        let mut timeline = Timeline::new(source, document.clone());
        timeline.saved = saved;
        timeline.history = Some(history);
        timeline.recovery = Some(Snapshot {
            held: self.held,
            document,
        });
        Ok(timeline)
    }

    /// Deletes this recovery file. The project file is not touched.
    pub fn discard(self) -> Result<(), String> {
        self.held.remove()
    }
}

impl Timeline {
    /// Keeps unsaved edits recoverable after a crash. Call it once per autosave interval.
    ///
    /// Writes one file per session in `directory` and returns whether it wrote. It skips a
    /// document it already wrote and removes the file once nothing is unsaved. It never
    /// writes the project file. After an error the last good file stays and the next call
    /// tries again.
    pub fn autosave(&mut self, directory: &Path) -> Result<bool, String> {
        if !self.dirty() {
            self.discard_recovery()?;
            return Ok(false);
        }
        if let Some(last) = &self.recovery
            && last.document == *self.root_document()
        {
            return Ok(false);
        }
        let held = self.write_recovery(directory).map_err(|e| e.to_string())?;
        sync_folder(&held.path);
        self.recovery = Some(Snapshot {
            held,
            document: self.root_document().clone(),
        });
        Ok(true)
    }

    /// Deletes this session's recovery file. Call it when the user discards unsaved edits
    /// or closes the project. Dropping the timeline without it counts as a crash.
    pub fn discard_recovery(&mut self) -> Result<(), String> {
        if let Some(last) = &self.recovery {
            last.held.remove()?;
            self.recovery = None;
        }
        Ok(())
    }

    fn write_recovery(&self, directory: &Path) -> io::Result<Held> {
        let edited = serialize_project_document(self.root_document()).map_err(io::Error::other)?;
        let current = self.recovery.as_ref().map(|last| last.held.path.as_path());
        let directory = current.and_then(Path::parent).unwrap_or(directory);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let name = self.path().map_or("untitled".into(), journal_file_name);
        let mut file = tempfile::Builder::new()
            .prefix(&format!("{}-", name.trim_end_matches(".journal")))
            .suffix(".tmp")
            .tempfile_in(directory)?;
        file.as_file().lock()?;
        let project = self.path().map_or(OsStr::new(""), Path::as_os_str);
        file.write_all(
            &[
                FORMAT,
                project.as_bytes(),
                self.source.raw_bytes(),
                edited.as_bytes(),
            ]
            .join(&0),
        )?;
        file.as_file().sync_all()?;
        let (path, file) = match current {
            Some(path) => (path.to_owned(), file.persist(path)?),
            None => {
                let path = file.path().with_extension(EXTENSION);
                (path.clone(), file.persist_noclobber(path)?)
            }
        };
        Ok(Held { path, file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cut::{self, Edit},
        timeline::tests::open,
    };
    use kinewright_core::{Command, TimeCode};
    use kinewright_project::load_document;
    use std::os::unix::fs::PermissionsExt;

    fn split(timeline: &mut Timeline, at: i64) {
        timeline.select(1);
        timeline.edit(Edit::Split, TimeCode(at)).unwrap();
    }

    fn files(directory: &Path) -> Vec<PathBuf> {
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    fn only(directory: &Path, project: Option<&Path>) -> Pending {
        let mut found = pending(directory, project).unwrap();
        assert_eq!(found.len(), 1);
        found.remove(0)
    }

    fn crashed() -> (tempfile::TempDir, PathBuf, PathBuf, Arc<Document>) {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let state = dir.path().join("state/blood-recovery");
        split(&mut timeline, 30);
        assert!(timeline.autosave(&state).unwrap());
        let edited = timeline.document().clone();
        let path = dir.path().join("Rush.kinewright");
        (dir, path, state, edited)
    }

    #[test]
    fn a_crash_keeps_the_edits_until_they_are_saved_into_an_unchanged_project() {
        let (_dir, path, state, edited) = crashed();
        let bytes = fs::read(&path).unwrap();
        let work = only(&state, Some(&path));
        assert_eq!(work.path(), Some(path.canonicalize().unwrap().as_path()));
        assert!(work.written().elapsed().unwrap().as_secs() < 60);
        assert!(pending(&state, Some(&path)).unwrap().is_empty());
        drop(work);

        let mut restored = only(&state, Some(&path)).restore().unwrap();
        assert_eq!(restored.document(), &edited);
        assert_eq!(restored.segments.len(), 4);
        assert!(restored.dirty() && !restored.can_undo() && !restored.can_redo());
        assert!(!restored.autosave(&state).unwrap());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        drop(restored);

        let mut restored = only(&state, Some(&path)).restore().unwrap();
        split(&mut restored, 20);
        assert!(restored.autosave(&state).unwrap());
        assert_eq!(files(&state).len(), 1);
        let latest = restored.document().clone();
        drop(restored);

        let mut restored = only(&state, Some(&path)).restore().unwrap();
        assert_eq!(restored.document(), &latest);
        restored.save().unwrap();
        assert_eq!(load_document(&path).unwrap().0, *latest);
        assert!(!restored.dirty() && files(&state).is_empty());
        split(&mut restored, 16);
        restored.execute(Command::Undo).unwrap();
        assert!(!restored.dirty());
    }

    #[test]
    fn a_killed_process_leaves_its_work_to_the_next_one() {
        const PROJECT: &str = "BLOOD_RECOVERY_TEST_PROJECT";
        if let Some(path) = std::env::var_os(PROJECT).map(PathBuf::from) {
            let mut timeline = Timeline::open(&path).unwrap();
            split(&mut timeline, 30);
            timeline.autosave(&path.with_file_name("state")).unwrap();
            loop {
                std::thread::park();
            }
        }
        let (dir, _timeline) = open(&cut::tests::linked());
        let path = dir.path().join("Rush.kinewright");
        let state = dir.path().join("state");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "timeline::recovery::tests::a_killed_process_leaves_its_work_to_the_next_one",
            ])
            .env(PROJECT, &path)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        let written = || {
            state.exists()
                && files(&state)
                    .iter()
                    .any(|file| file.extension() == Some(OsStr::new(EXTENSION)))
        };
        while !written() && started.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let while_running = pending(&state, Some(&path)).unwrap().len();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(while_running, 0);
        let restored = only(&state, Some(&path)).restore().unwrap();
        assert_eq!(restored.segments.len(), 4);
    }

    #[test]
    fn recovered_edits_never_replace_a_newer_or_missing_project() {
        for newer in [true, false] {
            let (dir, path, state, edited) = crashed();
            if newer {
                let mut other = Timeline::open(&path).unwrap();
                split(&mut other, 40);
                other.save().unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
            let on_disk = fs::read(&path).ok();
            let mut restored = only(&state, newer.then_some(path.as_path()))
                .restore()
                .unwrap();
            assert_eq!(restored.document(), &edited);
            assert!(restored.save().is_err() && restored.dirty());
            assert_eq!(fs::read(&path).ok(), on_disk);
            assert_eq!(files(&state).len(), 1);
            let other = dir.path().join("Recovered.kinewright");
            restored.save_as(&other).unwrap();
            assert_eq!(load_document(&other).unwrap().0, *edited);
            assert_eq!(fs::read(&path).ok(), on_disk);
            assert!(files(&state).is_empty());
        }
    }

    #[test]
    fn untitled_work_comes_back_untitled_and_apart_from_named_projects() {
        let (dir, path, state, _) = crashed();
        let doc = cut::tests::linked();
        let mut untitled = Timeline::new(
            BundleWriteAdmission::new_document(),
            crate::ingest::project().into(),
        );
        assert!(!untitled.autosave(&state).unwrap());
        untitled
            .add_media(vec![kinewright_core::Operation::AddAsset {
                asset: doc.media_pool[0].clone(),
            }])
            .unwrap();
        assert!(untitled.autosave(&state).unwrap());
        let edited = untitled.document().clone();
        assert!(pending(&state, None).unwrap().is_empty());
        drop(untitled);

        assert_eq!(pending(&state, Some(&path)).unwrap().len(), 1);
        let mut restored = only(&state, None).restore().unwrap();
        assert!(restored.needs_path() && restored.dirty());
        assert_eq!(restored.document(), &edited);
        assert!(restored.legacy_media().is_some());
        let named = dir.path().join("Day 1.kinewright");
        restored.save_as(&named).unwrap();
        assert!(!restored.needs_path() && !restored.dirty());
        assert_eq!(load_document(&named).unwrap().0, *edited);
        assert!(pending(&state, None).unwrap().is_empty());
        assert_eq!(files(&state).len(), 1);
    }

    #[test]
    fn autosave_writes_only_new_edits_and_clears_its_file_after_undo() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let state = dir.path().join("state");
        let path = dir.path().join("Rush.kinewright");
        let bytes = fs::read(&path).unwrap();
        assert!(!timeline.autosave(&state).unwrap());
        assert!(!state.exists());
        split(&mut timeline, 30);
        assert!(timeline.autosave(&state).unwrap());
        let [file] = &files(&state)[..] else { panic!() };
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&state), mode(file)), (0o700, 0o600));
        let inode = fs::metadata(file).unwrap().ino();
        assert!(!timeline.autosave(&state).unwrap());
        assert_eq!(fs::metadata(file).unwrap().ino(), inode);
        assert!(
            timeline
                .save_as(timeline.path().unwrap().with_extension("bad").as_path())
                .is_err()
        );
        assert_eq!(files(&state).len(), 1);
        timeline.execute(Command::Undo).unwrap();
        assert!(!timeline.autosave(&state).unwrap());
        assert!(files(&state).is_empty());
        timeline.execute(Command::Redo).unwrap();
        assert!(timeline.autosave(&state).unwrap());
        timeline.execute(Command::Undo).unwrap();
        timeline.save().unwrap();
        assert!(files(&state).is_empty());
        timeline.execute(Command::Redo).unwrap();
        assert!(timeline.autosave(&state).unwrap());
        timeline.discard_recovery().unwrap();
        assert!(files(&state).is_empty() && timeline.dirty());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn sessions_on_one_project_keep_separate_files() {
        let (_dir, path, state, first) = crashed();
        let mut live = Timeline::open(&path).unwrap();
        split(&mut live, 40);
        assert!(live.autosave(&state).unwrap());
        let mut third = Timeline::open(&path).unwrap();
        split(&mut third, 50);
        assert!(third.autosave(&state).unwrap());
        assert_eq!(files(&state).len(), 3);

        let work = only(&state, Some(&path));
        third.discard_recovery().unwrap();
        live.save().unwrap();
        assert_eq!(files(&state).len(), 1);
        assert_eq!(work.restore().unwrap().document(), &first);
        only(&state, Some(&path)).discard().unwrap();
        assert!(files(&state).is_empty());
        assert_eq!(load_document(&path).unwrap().0, **live.document());
    }

    #[test]
    fn a_save_that_outlived_its_recovery_file_is_not_offered_again() {
        let (_dir, path, state, _) = crashed();
        let file = files(&state).remove(0);
        let bytes = fs::read(&file).unwrap();
        only(&state, Some(&path)).restore().unwrap().save().unwrap();
        fs::write(&file, &bytes).unwrap();
        assert!(pending(&state, Some(&path)).unwrap().is_empty());
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }

    #[test]
    fn damaged_files_are_kept_and_do_not_hide_good_ones() {
        let (_dir, path, state, edited) = crashed();
        let good = fs::read(&files(&state)[0]).unwrap();
        let bad = state.join("bad.recovery");
        fs::write(&bad, b"kinewright-blood-recovery-2\0\0\0").unwrap();
        let half = state.join("half.recovery");
        fs::write(&half, &good[..good.len() - 10]).unwrap();
        fs::write(state.join("partial.tmp"), &good).unwrap();
        std::os::unix::fs::symlink(&path, state.join("link.recovery")).unwrap();
        let (restored, failed): (Vec<_>, Vec<_>) = pending(&state, Some(&path))
            .unwrap()
            .into_iter()
            .map(Pending::restore)
            .partition(Result::is_ok);
        assert_eq!((restored.len(), failed.len()), (1, 1));
        assert_eq!(restored[0].as_ref().unwrap().document(), &edited);
        assert!(bad.exists() && half.exists());
        assert!(pending(&state.join("missing"), None).unwrap().is_empty());
    }

    #[test]
    fn a_failed_autosave_keeps_the_last_good_file_and_tries_again() {
        let (dir, mut timeline) = open(&cut::tests::linked());
        let blocked = dir.path().join("blocked");
        fs::write(&blocked, "").unwrap();
        split(&mut timeline, 30);
        assert!(timeline.autosave(&blocked).is_err());
        let state = dir.path().join("state");
        assert!(timeline.autosave(&state).unwrap());
        let good = timeline.document().clone();
        split(&mut timeline, 20);
        let lock = |mode| fs::set_permissions(&state, fs::Permissions::from_mode(mode)).unwrap();
        lock(0o500);
        assert!(timeline.autosave(&state).is_err());
        let path = dir.path().join("Rush.kinewright");
        drop(timeline);
        let mut restored = only(&state, Some(&path)).restore().unwrap();
        assert_eq!(restored.document(), &good);
        lock(0o700);
        split(&mut restored, 20);
        assert!(restored.autosave(&state).unwrap());
    }
}
