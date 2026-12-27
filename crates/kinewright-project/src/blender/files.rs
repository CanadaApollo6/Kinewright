//! Work relative to held directories. Only the private temporary is writable.
//! Publishing a scene, frame or movie never overwrites a previous take.
use std::{
    ffi::OsStr,
    fs::File,
    io::{Read as _, Seek as _, Write as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::Path,
};

use kinewright_hash::sha256_reader_observed;
use rustix::{
    fs::{self as at, AtFlags, Mode, OFlags, RenameFlags},
    io::Errno,
};

pub(super) const MAX_SCENE: u64 = 1 << 30;
const DIR: OFlags = OFlags::DIRECTORY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY);

pub(super) fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(super) fn random() -> Result<String, String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(err)?;
    Ok(format!("{:032x}", u128::from_le_bytes(id)))
}

pub(super) fn check(cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    if cancelled() {
        Err("Blender cancelled.".into())
    } else {
        Ok(())
    }
}

pub(super) fn sha(
    file: &mut File,
    limit: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    check(cancelled)?;
    sha256_reader_observed(
        file,
        |size| {
            if size > limit {
                return Err("File exceeds the allowed size.".into());
            }
            check(cancelled)
        },
        err,
    )
}

fn valid(file: &File, limit: u64, single: bool) -> Result<u64, String> {
    let meta = file.metadata().map_err(err)?;
    if meta.is_file() && (!single || meta.nlink() == 1) && (1..=limit).contains(&meta.len()) {
        Ok(meta.len())
    } else {
        Err("Invalid file type or size.".into())
    }
}

pub(super) fn source(path: &Path, limit: u64) -> Result<(File, u64), String> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .map_err(err)?;
    let size = valid(&file, limit, false)?;
    Ok((file, size))
}

pub(super) fn copy(
    mut file: File,
    dest: &mut File,
    length: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    let mut buf = vec![0; 1 << 20];
    let mut total = 0;
    loop {
        check(cancelled)?;
        let n = file.read(&mut buf).map_err(err)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > length {
            return Err("Scene grew while reading.".into());
        }
        dest.write_all(&buf[..n]).map_err(err)?;
    }
    if total != length {
        return Err("Scene changed while reading.".into());
    }
    dest.rewind().map_err(err)?;
    sha(dest, length, cancelled)
}

fn leaf(name: &OsStr) -> Result<(), String> {
    if Path::new(name).file_name() == Some(name) {
        Ok(())
    } else {
        Err("Invalid stored file name.".into())
    }
}

pub(super) struct Directory(File);

impl Directory {
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        at::open(path, DIR, Mode::empty())
            .map(|fd| Self(fd.into()))
            .map_err(err)
    }

    pub(super) fn under(root: &Path, subdir: &str, create: bool) -> Result<Self, String> {
        let parent = root.parent().ok_or("Missing scene storage directory.")?;
        let name = root.file_name().ok_or("Missing scene storage name.")?;
        // A pinned Save As path may name its parent through /proc/self/fd.
        Self(File::open(parent).map_err(err)?)
            .child(name, create)?
            .child(subdir, create)
    }

    pub(super) fn child(&self, name: impl AsRef<OsStr>, create: bool) -> Result<Self, String> {
        let name = name.as_ref();
        leaf(name)?;
        if create {
            match at::mkdirat(&self.0, name, Mode::RWXU) {
                Ok(()) => self.0.sync_all().map_err(err)?,
                Err(Errno::EXIST) => (),
                Err(error) => return Err(err(error)),
            }
        }
        at::openat(&self.0, name, DIR, Mode::empty())
            .map(|fd| Self(fd.into()))
            .map_err(err)
    }

    pub(super) fn find(&self, name: &str, max: u64) -> Result<Option<File>, String> {
        leaf(OsStr::new(name))?;
        let file = match at::openat(&self.0, name, READ, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(err(error)),
        };
        valid(&file, max, true)?;
        Ok(Some(file))
    }

    pub(super) fn read(&self, name: &str, max: u64) -> Result<Vec<u8>, String> {
        let file = self.find(name, max)?.ok_or("Missing stored file.")?;
        let length = valid(&file, max, true)?;
        let mut data = Vec::new();
        file.take(length + 1).read_to_end(&mut data).map_err(err)?;
        if data.len() as u64 != length {
            return Err("Stored file changed while reading.".into());
        }
        Ok(data)
    }

    pub(super) fn discard(&self, name: &str) -> Result<(), String> {
        leaf(OsStr::new(name))?;
        match at::unlinkat(&self.0, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(err(e)),
        }
    }

    pub(super) fn temporary(&self) -> Result<Pending<'_>, String> {
        let name = format!(".{}.part", random()?);
        let flags =
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::CREATE | OFlags::EXCL;
        let file = at::openat(&self.0, &name, flags, Mode::RUSR | Mode::WUSR)
            .map_err(err)?
            .into();
        Ok(Pending {
            dir: self,
            name,
            file,
        })
    }

    pub(super) fn install(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let mut tmp = self.temporary()?;
        tmp.file.write_all(bytes).map_err(err)?;
        if tmp.publish(name)? || self.read(name, bytes.len() as u64)? == bytes {
            Ok(())
        } else {
            Err("A stored file has different contents.".into())
        }
    }

    pub(super) fn copy_scene(
        &self,
        file: File,
        digest: &str,
        length: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if !(1..=MAX_SCENE).contains(&length) {
            return Err("Invalid scene size.".into());
        }
        let mut tmp = self.temporary()?;
        if copy(file, &mut tmp.file, length, cancelled)? != digest {
            return Err("The scene has changed.".into());
        }
        let name = format!("{digest}.blend");
        if tmp.publish(&name)? {
            return Ok(());
        }
        let mut old = self.find(&name, length)?.ok_or("Missing scene.")?;
        if sha(&mut old, length, cancelled)? != digest {
            return Err("The stored scene has changed.".into());
        }
        Ok(())
    }
}

pub(super) struct Pending<'a> {
    dir: &'a Directory,
    name: String,
    pub file: File,
}

impl Pending<'_> {
    pub(super) fn publish(self, name: &str) -> Result<bool, String> {
        leaf(OsStr::new(name))?;
        self.file.sync_all().map_err(err)?;
        let parent = &self.dir.0;
        match at::renameat_with(parent, &self.name, parent, name, RenameFlags::NOREPLACE) {
            Ok(()) => {
                parent.sync_all().map_err(err)?;
                Ok(true)
            }
            Err(Errno::EXIST) => Ok(false),
            Err(error) => Err(err(error)),
        }
    }
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let _ = at::unlinkat(&self.dir.0, &self.name, AtFlags::empty());
    }
}

#[cfg(test)]
#[path = "files/tests.rs"]
mod tests;
