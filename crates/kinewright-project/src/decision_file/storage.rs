use std::{
    fs::{self, File, Metadata},
    io::{self, Read as _, Write as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};

use super::{
    Binding, STALE,
    envelope::{FILE_LIMIT, random_id},
};
use crate::recovery::open_regular;

const UNSAFE_FILE: &str = "Expected a regular file with no other links.";

pub(super) fn log_path(project: &Path) -> Result<PathBuf, String> {
    let mut name = project.file_stem().ok_or(STALE)?.to_owned();
    name.push(".kinewright-decisions.jsonl");
    Ok(project.with_file_name(name))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stamp {
    pub(super) device: u64,
    inode: u64,
    created: Option<SystemTime>,
    changed: (i64, i64),
    modified: (i64, i64),
    pub length: u64,
}

impl Stamp {
    pub fn at(path: &Path) -> Result<Self, String> {
        Self::from_metadata(&fs::symlink_metadata(path).map_err(io_error)?)
    }

    fn from_metadata(meta: &Metadata) -> Result<Self, String> {
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(UNSAFE_FILE.into());
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            created: meta.created().ok(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: (meta.mtime(), meta.mtime_nsec()),
            length: meta.len(),
        })
    }
}

fn io_error(error: impl std::fmt::Display) -> String {
    format!("Cannot access the project or its decisions. {error}")
}

pub(super) fn open_project(path: &Path) -> Result<(File, Stamp, u64), String> {
    let file = open_regular(path, false)
        .map_err(io_error)?
        .ok_or(UNSAFE_FILE)?;
    let stamp = Stamp::from_metadata(&file.metadata().map_err(io_error)?)?;
    let filesystem = rustix::fs::fstatvfs(&file).map_err(io_error)?.f_fsid;
    Ok((file, stamp, filesystem))
}

pub(super) fn check_project(path: &Path, binding: &Binding) -> Result<(), String> {
    let (file, stamp, filesystem) = open_project(path)?;
    if stamp != binding.stamp || filesystem != binding.filesystem {
        return Err(STALE.into());
    }
    let mut reader = file.take(binding.stamp.length + 1);
    if kinewright_hash::sha256_reader(&mut reader).map_err(io_error)? != binding.sha256
        || Stamp::at(path)? != binding.stamp
    {
        return Err(STALE.into());
    }
    Ok(())
}

pub(super) fn read_log(path: &Path) -> Result<Option<(Stamp, Vec<u8>)>, String> {
    let file = match open_regular(path, false) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(error)),
        Ok(None) => return Err(UNSAFE_FILE.into()),
        Ok(Some(file)) => file,
    };
    let stamp = Stamp::from_metadata(&file.metadata().map_err(io_error)?)?;
    if stamp.length > FILE_LIMIT as u64 {
        return Err("The decision log is too large.".into());
    }
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if stamp.length != bytes.len() as u64 || Stamp::at(path)? != stamp {
        return Err(STALE.into());
    }
    Ok(Some((stamp, bytes)))
}

// Cloned handles share a flock. Only the last comparison and rename must be indivisible.
static PUBLICATION: Mutex<()> = Mutex::new(());

pub(super) fn publish(
    path: &Path,
    bytes: &[u8],
    replacing: bool,
    check_project: impl FnOnce() -> Result<(), String>,
    verify: impl FnOnce() -> Result<(), String>,
) -> Result<Stamp, String> {
    let dir = File::open(path.parent().ok_or(STALE)?).map_err(io_error)?;
    let temp = path.with_file_name(format!(".decisions-{}.tmp", random_id()?));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io_error)?;
    let result = (|| {
        file.write_all(bytes).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        let written = Stamp::from_metadata(&file.metadata().map_err(io_error)?)?;
        check_project()?;
        let _guard = PUBLICATION.lock().map_err(|_| STALE)?;
        verify()?;
        if Stamp::at(&temp)? != written {
            return Err(STALE.into());
        }
        if replacing {
            fs::rename(&temp, path).map_err(io_error)?;
        } else {
            renameat_with(CWD, &temp, CWD, path, RenameFlags::NOREPLACE).map_err(io_error)?;
        }
        Stamp::from_metadata(&file.metadata().map_err(io_error)?)
    })();
    if result.is_err()
        && let (Ok(open), Ok(named)) = (file.metadata(), fs::symlink_metadata(&temp))
        && (open.dev(), open.ino()) == (named.dev(), named.ino())
    {
        let _ = fs::remove_file(&temp);
    }
    let stamp = result?;
    dir.sync_all().map_err(io_error)?;
    Ok(stamp)
}
