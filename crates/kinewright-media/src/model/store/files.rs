use std::{
    ffi::OsStr,
    fs::File,
    io::{Read as _, Write as _},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use kinewright_core::{MODEL_BYTE_LIMIT, MediaError};
use rustix::{
    fs::{self, AtFlags, Mode, OFlags, RenameFlags},
    io::Errno,
};

use crate::{decode::backend, locator, sha256::FileStamp};

pub(super) fn authorize() -> Result<(), MediaError> {
    locator::before_file_open()?;
    locator::check()
}

fn subdirectory(parent: &File, name: &OsStr, create: bool) -> Result<File, MediaError> {
    if create {
        match fs::mkdirat(parent, name, Mode::RWXU) {
            Ok(()) => parent.sync_all().map_err(backend)?,
            Err(Errno::EXIST) => {}
            Err(error) => return Err(backend(error)),
        }
    }
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    fs::openat(parent, name, flags, Mode::empty())
        .map(File::from)
        .map_err(backend)
}

// The session supplies the project parent (possibly a lock's pinned directory).
// Only the two fixed, store-owned components below it may be created.
pub(super) fn parent(path: &Path) -> Result<File, Errno> {
    fs::open(path, OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).map(File::from)
}

pub(super) fn directory(root: &Path, create: bool) -> Result<File, MediaError> {
    authorize()?;
    let invalid = || backend("Invalid model store location");
    let parent = parent(root.parent().ok_or_else(invalid)?).map_err(backend)?;
    let assets = subdirectory(&parent, root.file_name().ok_or_else(invalid)?, create)?;
    subdirectory(&assets, OsStr::new("models"), create)
}

pub(super) fn open(parent: &File, name: &OsStr) -> Result<File, Errno> {
    let flags =
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY;
    fs::openat(parent, name, flags, Mode::empty()).map(File::from)
}

pub(super) fn check(cancelled: &dyn Fn() -> bool) -> Result<(), MediaError> {
    if cancelled() {
        return Err(MediaError::Cancelled);
    }
    authorize()
}

pub(super) fn read(
    parent: &File,
    name: &OsStr,
    mut file: File,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, MediaError> {
    let before = FileStamp::read(&file).map_err(backend)?;
    if !(1..=MODEL_BYTE_LIMIT).contains(&before.length) {
        return Err(backend("Choose a nonempty GLB file up to 64 MiB"));
    }
    let mut bytes = vec![0; usize::try_from(before.length).map_err(backend)?];
    for chunk in bytes.chunks_mut(256 * 1024) {
        check(cancelled)?;
        file.read_exact(chunk).map_err(backend)?;
    }
    check(cancelled)?;
    if before != FileStamp::read(&file).map_err(backend)?
        || before != FileStamp::read(&open(parent, name).map_err(backend)?).map_err(backend)?
    {
        return Err(backend("The model changed while it was being read"));
    }
    Ok(bytes)
}

pub(super) fn install(root: &Path, name: &OsStr, bytes: &[u8]) -> Result<(), MediaError> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let dir = directory(root, true)?;
    let already_stored = || {
        let file = match open(&dir, name) {
            Ok(file) => file,
            Err(Errno::NOENT) => return Ok(false),
            Err(error) => return Err(backend(error)),
        };
        if read(&dir, name, file, &|| false)? != bytes {
            return Err(backend("The saved model conflicts with the imported file"));
        }
        Ok(true)
    };
    if already_stored()? {
        return Ok(());
    }
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let (tmp, mut file) = loop {
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp = format!(".model-{}-{serial}.part", std::process::id());
        match fs::openat(&dir, &tmp, flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => break (tmp, File::from(fd)),
            Err(Errno::EXIST) => {}
            Err(error) => return Err(backend(error)),
        }
    };
    let result = (|| {
        file.write_all(bytes).map_err(backend)?;
        file.sync_all().map_err(backend)?;
        authorize()?;
        match fs::renameat_with(&dir, &tmp, &dir, name, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(true),
            Err(Errno::EXIST) if already_stored()? => Ok(false),
            Err(error) => Err(backend(error)),
        }
    })();
    if !matches!(result, Ok(true)) {
        fs::unlinkat(&dir, &tmp, AtFlags::empty()).map_err(backend)?;
    }
    result?;
    dir.sync_all().map_err(backend)
}
