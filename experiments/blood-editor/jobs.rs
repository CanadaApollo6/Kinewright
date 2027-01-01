use std::{fs, io::ErrorKind, path::PathBuf};

use crate::{Player, import::Import, movie::Movie};

pub(super) enum Job {
    Import(Import),
    Export(Movie),
}

impl Job {
    pub fn cancel(&self) {
        match self {
            Self::Import(job) => job.cancel(),
            Self::Export(job) => job.cancel(),
        }
    }

    pub fn stop(self) {
        self.cancel();
        match self {
            Self::Import(job) => drop(job.finish()),
            Self::Export(job) => drop(job.finish()),
        }
    }

    fn finished(&self) -> bool {
        match self {
            Self::Import(job) => job.finished(),
            Self::Export(job) => job.finished(),
        }
    }
}

fn destination(mut path: PathBuf) -> Result<PathBuf, String> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("Choose a movie filename".into());
    }
    match path.extension() {
        None => {
            path.add_extension("mp4");
        }
        Some(e) if e.eq_ignore_ascii_case("mp4") => {}
        Some(_) => return Err("Choose an .mp4 filename".into()),
    }
    match fs::symlink_metadata(&path) {
        Ok(_) => return Err("That movie name is taken".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.to_string()),
    }
    let folder = path
        .parent()
        .unwrap()
        .canonicalize()
        .map_err(|e| e.to_string())?;
    Ok(folder.join(path.file_name().unwrap()))
}

impl Player {
    pub fn export(&mut self) -> u64 {
        if self.job.is_some() || self.program_end() <= 0 {
            return 0;
        }
        if self.playing {
            self.seek(self.position);
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Export MP4")
            .set_file_name(format!("{}.mp4", self.name))
            .add_filter("MP4 · H.264 / AAC", &["mp4"])
            .save_file()
        else {
            return 0;
        };
        let path = match destination(path) {
            Ok(path) => path,
            Err(error) => return self.export_error(error),
        };
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        match Movie::begin(self.media.clone(), self.timeline.document().clone(), path) {
            Ok(job) => {
                self.job = Some(Job::Export(job));
                eprintln!("Export started {name}");
                self.notice = name;
                1
            }
            Err(error) => self.export_error(error),
        }
    }

    fn export_error(&mut self, error: String) -> u64 {
        eprintln!("Export failed: {error}");
        self.notice = format!("Export failed: {error}");
        2
    }

    pub fn poll_job(&mut self) -> u64 {
        let Some(job) = self.job.take_if(|job| job.finished()) else {
            return 0;
        };
        let movie = match job {
            Job::Import(import) => return self.finish_import(import),
            Job::Export(movie) => movie,
        };
        match movie.finish() {
            Ok(Some(path)) => {
                eprintln!("Exported {}", path.display());
                self.notice = format!(
                    "Exported {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                );
                1
            }
            Ok(None) => {
                eprintln!("Export cancelled");
                self.notice = "Export cancelled".into();
                3
            }
            Err(error) => self.export_error(error),
        }
    }
}

#[test]
fn movie_names_preserve_the_selected_folder_and_require_a_free_mp4() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let path = folder.join("my edit.mp4");
    assert_eq!(destination(folder.join("my edit")).unwrap(), path);
    let caps = path.with_extension("MP4");
    assert_eq!(destination(caps.clone()).unwrap(), caps);
    assert!(destination(path.with_extension("kinewright")).is_err());
    symlink("missing.mp4", &path).unwrap();
    assert!(destination(folder.join("my edit")).is_err());
    assert!(!folder.join("missing.mp4").exists());
}
