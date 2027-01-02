use std::{fs, io::ErrorKind, path::PathBuf, sync::Arc};

use crate::{
    Player,
    import::Import,
    matching::Matching,
    movie::Movie,
    pick::KeySample,
    track_mask::{MaskTrack, TrackMode},
    with_player,
};
use kinewright_core::{ClipId, Document, TimeCode};

pub(super) enum Job {
    Import(Import),
    Export(Movie),
    Match(Matching),
    Sample { job: KeySample, target: FrameTarget },
    Track { job: MaskTrack, target: FrameTarget },
}

pub(super) struct FrameTarget {
    document: Arc<Document>,
    clip: ClipId,
    at: TimeCode,
}

impl FrameTarget {
    fn current(&self, p: &Player) -> bool {
        p.source.is_none()
            && !p.playing
            && Arc::ptr_eq(&self.document, p.timeline.document())
            && p.timeline.inspected() == Some(self.clip)
            && p.playhead_frame() == self.at
    }
}

impl Job {
    pub fn cancel(&self) {
        match self {
            Self::Import(job) => job.cancel(),
            Self::Export(job) => job.cancel(),
            Self::Match(job) => job.cancel(),
            Self::Sample { job, .. } => job.cancel(),
            Self::Track { job, .. } => job.cancel(),
        }
    }

    pub fn stop(self) {
        self.cancel();
        match self {
            Self::Import(job) => drop(job.finish()),
            Self::Export(job) => drop(job.finish()),
            Self::Match(job) => drop(job.finish()),
            Self::Sample { job, .. } => drop(job.finish()),
            Self::Track { job, .. } => drop(job.finish()),
        }
    }

    fn finished(&self) -> bool {
        match self {
            Self::Import(job) => job.finished(),
            Self::Export(job) => job.finished(),
            Self::Match(job) => job.finished(),
            Self::Sample { job, .. } => job.finished(),
            Self::Track { job, .. } => job.finished(),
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
        if self.job.is_some() || self.timeline.root_document().duration.0 <= 0 {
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
        match Movie::begin(
            self.media.clone(),
            self.timeline.root_document().clone(),
            path,
        ) {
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

    fn match_error(&mut self, error: String) -> u64 {
        self.notice = error;
        eprintln!("Sound match failed: {}", self.notice);
        2
    }

    fn track_error(&mut self, error: String) -> u64 {
        self.notice = error;
        eprintln!("Mask tracking failed: {}", self.notice);
        2
    }

    fn sample_error(&mut self, error: String) -> u64 {
        self.notice = error;
        eprintln!("Key sample failed: {}", self.notice);
        2
    }

    fn finish_sample(
        &mut self,
        job: KeySample,
        target: FrameTarget,
    ) -> Result<Option<[u8; 3]>, String> {
        let Some(rgb) = job.finish()? else {
            return Ok(None);
        };
        if !target.current(self) {
            return Err("Selection changed".into());
        }
        let mut values = self
            .timeline
            .chroma_values()
            .ok_or("Chroma key unavailable")?;
        let before = values;
        values[0] = 1;
        values[1..4].copy_from_slice(&rgb.map(i64::from));
        if before != values && !self.change_at(Self::program_position, |t| t.set_chroma(values)) {
            return Err(self.notice.clone());
        }
        Ok(Some(rgb))
    }

    pub fn poll_job(&mut self, marks: &mut [i64]) -> u64 {
        let Some(job) = self.job.take_if(|job| job.finished()) else {
            return 0;
        };
        let movie = match job {
            Job::Import(import) => return self.finish_import(import),
            Job::Export(movie) => movie,
            Job::Track { job, target } => {
                self.notice.clear();
                return match job.finish() {
                    Ok(None) => 3,
                    Err(error) => self.track_error(error),
                    Ok(Some(_)) if !target.current(self) => {
                        self.track_error("Selection changed".into())
                    }
                    Ok(Some(samples)) => {
                        if !self.change_at(Self::program_position, |t| t.track_mask(&samples)) {
                            return 2;
                        }
                        eprintln!("Tracked mask across {} frames", samples.len());
                        1
                    }
                };
            }
            Job::Sample { job, target } => {
                let result = self.finish_sample(job, target);
                self.notice.clear();
                return match result {
                    Ok(Some(rgb)) => {
                        eprintln!("Sampled key {rgb:?}");
                        1
                    }
                    Ok(None) => 3,
                    Err(error) => self.sample_error(error),
                };
            }
            Job::Match(job) => {
                return match job.finish() {
                    Ok(Some(result)) if result.len() == marks.len() => {
                        marks.copy_from_slice(&result);
                        self.notice = "Sound matched".into();
                        eprintln!("Sound matched {marks:?}");
                        1
                    }
                    Ok(None) => {
                        self.notice.clear();
                        3
                    }
                    Ok(Some(_)) => self.match_error("Sources changed".into()),
                    Err(error) => self.match_error(error),
                };
            }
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

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_match_sound(ptr: *const i64, len: u64) -> u64 {
    crate::with_player(|p| {
        if p.job.is_some() {
            return 0;
        }
        p.notice.clear();
        if p.source.is_some()
            || ptr.is_null()
            || !ptr.is_aligned()
            || len as usize != p.timeline.document().media_pool.len()
        {
            return 0;
        }
        let selected = unsafe { std::slice::from_raw_parts(ptr, len as usize) }
            .iter()
            .enumerate()
            .filter_map(|(index, mark)| (*mark >= 0).then_some(index))
            .collect::<Vec<_>>();
        match Matching::begin(p.media.clone(), p.timeline.document().clone(), &selected) {
            Ok(job) => {
                if p.playing {
                    p.seek(p.position);
                }
                p.job = Some(Job::Match(job));
                1
            }
            Err(e) => p.match_error(e),
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn kw_pick_key(x: f32, y: f32) -> u64 {
    with_player(|p| {
        if p.playing || p.failed || !p.can_preview() {
            return p.sample_error("Pause on a ready frame".into());
        }
        let Some(clip) = p
            .timeline
            .inspected()
            .filter(|_| p.timeline.chroma_values().is_some())
        else {
            return p.sample_error("Chroma key unavailable".into());
        };
        let document = p.timeline.document().clone();
        let at = p.playhead_frame();
        match KeySample::begin(p.media.clone(), document.clone(), clip, at, x, y) {
            Ok(job) => {
                p.job = Some(Job::Sample {
                    job,
                    target: FrameTarget { document, clip, at },
                });
                1
            }
            Err(error) => p.sample_error(error),
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn kw_track_mask(mode: u64, backward: u64) -> u64 {
    with_player(|p| {
        if p.job.is_some() {
            return 0;
        }
        if p.playing || p.failed || !p.can_preview() {
            return p.track_error("Pause on a ready frame".into());
        }
        let at = p.playhead_frame();
        let Some(clip) = p.timeline.inspected() else {
            return p.track_error("Select a video clip".into());
        };
        let Some(mask) = p.timeline.mask_at(at).filter(|m| m.values[0] != 0) else {
            return p.track_error("Mask unavailable".into());
        };
        let document = p.timeline.document().clone();
        let mode = match mode {
            0 => TrackMode::Position,
            1 => TrackMode::Similarity,
            2 => TrackMode::Plane,
            _ => return p.track_error("Unknown tracking mode".into()),
        };
        match MaskTrack::begin(
            p.media.clone(),
            document.clone(),
            clip,
            at,
            mask.values,
            mode,
            backward != 0,
        ) {
            Ok(job) => {
                p.job = Some(Job::Track {
                    job,
                    target: FrameTarget { document, clip, at },
                });
                1
            }
            Err(error) => p.track_error(error),
        }
    })
}
