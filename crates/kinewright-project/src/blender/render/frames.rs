//! A stopped worker contributes only a contiguous prefix. Its successor
//! receives a frame number and a new stage, never this directory.
use std::io::Write as _;

use kinewright_hash::sha256_bytes;

use super::{Directory, err, files, png};

const MAX_PNG: u64 = 288 << 20;
const DIGEST: usize = 64;

pub(super) struct Frames {
    pub dir: Directory,
    pub size: (u32, u32),
    pub count: u32,
}

fn name(index: u32) -> String {
    format!("{index:06}.frame")
}

impl Frames {
    // Integrity is checked again at mux time, including after a restart.
    pub fn read(&self, index: u32) -> Result<Vec<u8>, String> {
        let mut bytes = self.dir.read(&name(index), MAX_PNG + DIGEST as u64)?;
        let len = bytes
            .len()
            .checked_sub(DIGEST)
            .ok_or("Incomplete saved frame.")?;
        let (frame, digest) = bytes.split_at(len);
        if sha256_bytes(frame).as_bytes() != digest {
            return Err("A saved Blender frame changed.".into());
        }
        bytes.truncate(len);
        png::validate(&mut bytes, self.size)?;
        Ok(bytes)
    }

    pub(super) fn save(&self, index: u32, mut bytes: Vec<u8>) -> Result<(), String> {
        png::validate(&mut bytes, self.size)?;
        let mut output = self.dir.temporary()?;
        output.file.write_all(&bytes).map_err(err)?;
        output
            .file
            .write_all(sha256_bytes(&bytes).as_bytes())
            .map_err(err)?;
        if !output.publish(&name(index))? {
            return Err("Blender frame already exists.".into());
        }
        Ok(())
    }

    pub fn prefix(
        &self,
        fresh: bool,
        progress: impl Fn(u32) -> Result<(), String>,
    ) -> Result<u32, String> {
        for index in 0..self.count {
            progress(index)?;
            if fresh
                || self
                    .dir
                    .find(&name(index), MAX_PNG + DIGEST as u64)?
                    .is_none()
            {
                // No later frame can belong to a verified, contiguous run.
                self.dir.discard("complete.json")?;
                for stale in index..self.count {
                    if stale % 256 == 0 {
                        progress(index)?;
                    }
                    self.dir.discard(&name(stale))?;
                }
                return Ok(index);
            }
            self.read(index)?;
        }
        progress(self.count)?;
        Ok(self.count)
    }

    pub fn collect(
        &self,
        completed: u32,
        success: bool,
        revoked: impl Fn() -> bool,
        mut read: impl FnMut(&str, u64) -> Result<Vec<u8>, String>,
    ) -> Result<(), String> {
        // Reserve the final frame for a worker with a matching completion reply.
        let until = if success { self.count } else { self.count - 1 };
        for index in completed..until {
            let leaf = format!("frame-{:06}.png", index - completed);
            files::check(&revoked)?;
            let bytes = read(&leaf, MAX_PNG);
            files::check(&revoked)?;
            let saved = bytes.and_then(|bytes| self.save(index, bytes));
            if let Err(error) = saved {
                if !success {
                    break;
                }
                // A malformed successful batch cannot seed the next attempt.
                for new in completed..index {
                    self.dir.discard(&name(new))?;
                }
                return Err(format!("Cannot keep Blender frame {}. {error}", index + 1));
            }
        }
        Ok(())
    }

    pub fn clear(&self) -> Result<(), String> {
        for index in 0..self.count {
            self.dir.discard(&name(index))?;
        }
        self.dir.discard("complete.json")
    }
}
