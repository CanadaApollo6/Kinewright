//! One clip as a folder of numbered PNG files that keep its transparency.
//!
//! The files are written into a hidden folder beside the chosen one, checked,
//! and only then given its name, so a folder with that name is always whole.
use std::{
    fs, io,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicBool, Ordering},
};

use kinewright_core::{
    ExportCancellation, IsolatedClip, LinearRgbaImage, MediaError, ProgressSink,
    TRANSPARENT_EXPORT_BIT_DEPTH, TimeCode, TransparentExportReport,
};

use super::{LegacyRenderContext, send_progress};
use crate::{compositor::GpuContext, decode::backend, render::FrameRenderer};

mod file;
#[cfg(test)]
mod tests;

/// Free space left alone, beyond the frames being written.
const SPACE_RESERVE: u64 = 256 << 20;
const MOST_ENCODERS: usize = 4;
/// The widest picture every supported graphics device can draw.
const LONGEST_SIDE: u32 = 8192;
/// Room in a file name for the number and extension.
const LONGEST_NAME: usize = 240;

/// Check that `folder` can take an export: a name not in use yet, or an empty
/// folder. The export checks again when it starts and when it finishes.
///
/// # Errors
///
/// Returns why not, for a person.
pub fn check_transparent_export_folder(folder: &Path) -> Result<(), String> {
    let name = folder.file_name().ok_or("Choose a folder name.")?;
    if name.len() > LONGEST_NAME {
        return Err("Choose a shorter folder name.".to_owned());
    }
    let shown = folder.display();
    if !parent(folder).is_dir() {
        return Err(format!(
            "The folder {} does not exist.",
            parent(folder).display()
        ));
    }
    match fs::symlink_metadata(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{shown} cannot be used: {error}")),
        Ok(found) if !found.is_dir() => Err(format!("{shown} is not a folder.")),
        Ok(_) => match fs::read_dir(folder).map(|mut entries| entries.next().is_none()) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!("{shown} already has files in it.")),
            Err(error) => Err(format!("{shown} cannot be used: {error}")),
        },
    }
}

fn parent(folder: &Path) -> &Path {
    folder
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn free_space(folder: &Path) -> Result<u64, MediaError> {
    let space = rustix::fs::statvfs(folder).map_err(backend)?;
    Ok(space.f_bavail.saturating_mul(space.f_frsize))
}

/// The hidden folder the files are written to, removed unless it was published.
struct Staging {
    path: PathBuf,
    name: String,
    frames: u64,
    published: bool,
}

impl Staging {
    fn create(folder: &Path, frames: u64) -> Result<Self, MediaError> {
        let name = folder.file_name().and_then(|name| name.to_str());
        let mut attempt = 0_u32;
        loop {
            let hidden = format!(".kinewright-export-{}-{attempt}", process::id());
            let path = parent(folder).join(hidden);
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        name: name.unwrap_or("frame").to_owned(),
                        frames,
                        published: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
                Err(error) => return Err(backend(error)),
            }
        }
    }

    fn file_name(&self, index: u64) -> String {
        let digits = self.frames.to_string().len().max(5);
        format!("{}_{:0digits$}.png", self.name, index + 1)
    }

    fn file(&self, index: u64) -> PathBuf {
        self.path.join(self.file_name(index))
    }

    /// Give the folder its name. A folder that has files in it stays as it is.
    fn publish(mut self, folder: &Path) -> Result<(), MediaError> {
        match fs::rename(&self.path, folder) {
            Ok(()) => {
                self.published = true;
                Ok(())
            }
            Err(error) => Err(MediaError::Backend(
                check_transparent_export_folder(folder)
                    .err()
                    .unwrap_or_else(|| error.to_string()),
            )),
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.published {
            for index in 0..self.frames {
                let _ = fs::remove_file(self.file(index));
            }
            let _ = fs::remove_dir(&self.path);
        }
    }
}

/// What came of one frame.
#[derive(Clone, Copy)]
struct Written {
    index: u64,
    samples: u64,
    empty: bool,
    clipped: bool,
}

/// Everything the encoders share.
struct Job<'a> {
    staging: &'a Staging,
    size: (u32, u32),
    /// Free space needed before a frame is written.
    needed: u64,
    free: &'a (dyn Fn(&Path) -> Result<u64, MediaError> + Sync),
    failed: AtomicBool,
}

impl Job<'_> {
    fn check_space(&self) -> Result<(), MediaError> {
        if (self.free)(&self.staging.path)? < self.needed {
            return Err(MediaError::Backend(
                "The export stopped because the disk is almost full.".to_owned(),
            ));
        }
        Ok(())
    }

    fn write(&self, index: u64, frame: Option<&LinearRgbaImage>) -> Result<Written, MediaError> {
        let encoded = file::encode(frame, self.size)?;
        self.check_space()?;
        fs::write(self.staging.file(index), &encoded.bytes).map_err(backend)?;
        Ok(Written {
            index,
            samples: encoded.samples,
            empty: encoded.empty,
            clipped: encoded.clipped,
        })
    }
}

pub(crate) fn export_transparent(
    clip: &IsolatedClip,
    folder: &Path,
    cancellation: &ExportCancellation,
    progress: &ProgressSink,
    gpu: GpuContext,
    context: LegacyRenderContext,
) -> Result<TransparentExportReport, MediaError> {
    context.grant.check()?;
    let mut renderer = FrameRenderer::new_export(gpu);
    renderer.set_legacy_media(Some(context.grant));
    renderer.set_lut_library(context.library);
    let render = |at| renderer.render_isolated(&clip.document, clip.clip, at);
    export_frames(clip, folder, cancellation, progress, &free_space, render)
}

fn export_frames(
    clip: &IsolatedClip,
    folder: &Path,
    cancellation: &ExportCancellation,
    progress: &ProgressSink,
    free: &(dyn Fn(&Path) -> Result<u64, MediaError> + Sync),
    render: impl FnMut(TimeCode) -> Result<Option<LinearRgbaImage>, MediaError>,
) -> Result<TransparentExportReport, MediaError> {
    let size = clip.document.resolution;
    let frames = u64::try_from(clip.range.end.0 - clip.range.start.0)
        .map_err(|_| MediaError::Backend("the clip has no frames".to_owned()))?;
    if size.0 == 0 || size.1 == 0 || frames == 0 {
        return Err(MediaError::Backend("the clip has no picture".to_owned()));
    }
    if size.0.max(size.1) > LONGEST_SIDE {
        return Err(MediaError::Backend(format!(
            "A picture of {}x{} is too large to export.",
            size.0, size.1
        )));
    }
    check_transparent_export_folder(folder).map_err(MediaError::Backend)?;
    let encoders = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MOST_ENCODERS);
    let staging = Staging::create(folder, frames)?;
    let job = Job {
        staging: &staging,
        size,
        // Even samples that do not compress take little more than their size.
        needed: u64::from(size.0) * u64::from(size.1) * 9 * encoders as u64 + SPACE_RESERVE,
        free,
        failed: AtomicBool::new(false),
    };
    job.check_space()?;
    send_progress(progress, 0, frames);
    let mut written = write_frames(&job, clip, cancellation, progress, encoders, render)?;
    written.sort_unstable_by_key(|frame| frame.index);
    let report = check_files(&staging, clip, &written, cancellation)?;
    if cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    staging.publish(folder)?;
    send_progress(progress, frames, frames);
    Ok(report)
}

/// Render on this thread, which holds the media authority, and encode on others.
fn write_frames(
    job: &Job<'_>,
    clip: &IsolatedClip,
    cancellation: &ExportCancellation,
    progress: &ProgressSink,
    encoders: usize,
    mut render: impl FnMut(TimeCode) -> Result<Option<LinearRgbaImage>, MediaError>,
) -> Result<Vec<Written>, MediaError> {
    let frames = job.staging.frames;
    std::thread::scope(|scope| {
        let (frame_tx, frame_rx) =
            crossbeam_channel::bounded::<(u64, Option<LinearRgbaImage>)>(encoders);
        let (done_tx, done_rx) = crossbeam_channel::unbounded();
        for _ in 0..encoders {
            let (frame_rx, done_tx) = (frame_rx.clone(), done_tx.clone());
            scope.spawn(move || {
                // Taking every frame, even after a failure, never blocks the renderer.
                for (index, frame) in frame_rx {
                    if job.failed.load(Ordering::Acquire) {
                        continue;
                    }
                    let result = job.write(index, frame.as_ref());
                    if result.is_err() {
                        job.failed.store(true, Ordering::Release);
                    }
                    let _ = done_tx.send(result);
                }
            });
        }
        drop((frame_rx, done_tx));
        let mut written = Vec::new();
        let mut take = |result: Result<Written, MediaError>| -> Result<(), MediaError> {
            written.push(result?);
            // The last frame counts once the folder is in place.
            send_progress(progress, (written.len() as u64).min(frames - 1), frames);
            Ok(())
        };
        let mut outcome = Ok(());
        for (index, at) in (0..frames).zip(clip.range.start.0..) {
            outcome = if cancellation.is_cancelled() {
                Err(MediaError::Cancelled)
            } else {
                render(TimeCode(at)).and_then(|frame| {
                    let _ = frame_tx.send((index, frame));
                    done_rx.try_iter().try_for_each(&mut take)
                })
            };
            if outcome.is_err() {
                job.failed.store(true, Ordering::Release);
                break;
            }
        }
        drop(frame_tx);
        for result in done_rx {
            if outcome.is_ok() {
                outcome = if cancellation.is_cancelled() {
                    job.failed.store(true, Ordering::Release);
                    Err(MediaError::Cancelled)
                } else {
                    take(result)
                };
            }
        }
        outcome.map(|()| written)
    })
}

/// Read the files back: how many there are, what each one states, and the
/// samples of the first, middle and last.
fn check_files(
    staging: &Staging,
    clip: &IsolatedClip,
    written: &[Written],
    cancellation: &ExportCancellation,
) -> Result<TransparentExportReport, MediaError> {
    let frames = fs::read_dir(&staging.path).map_err(backend)?.count() as u64;
    if frames != staging.frames || written.len() as u64 != frames {
        return Err(MediaError::Backend(format!(
            "{frames} of {} files were written",
            staging.frames
        )));
    }
    let size = clip.document.resolution;
    let mut bytes = 0;
    for frame in written {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        bytes += file::check(&staging.file(frame.index), size)?;
    }
    for sampled in [0, written.len() / 2, written.len() - 1] {
        let frame = written[sampled];
        if file::decoded_samples(&staging.file(frame.index))? != frame.samples {
            return Err(MediaError::Backend(format!(
                "{} does not hold the frame that was drawn",
                staging.file_name(frame.index)
            )));
        }
    }
    let count = |is: fn(&Written) -> bool| written.iter().filter(|frame| is(frame)).count() as u64;
    Ok(TransparentExportReport {
        frames,
        width: size.0,
        height: size.1,
        fps: clip.document.fps,
        bit_depth: TRANSPARENT_EXPORT_BIT_DEPTH,
        color: "srgb".to_owned(),
        alpha: "straight".to_owned(),
        first_file: staging.file_name(0),
        last_file: staging.file_name(frames - 1),
        bytes,
        empty_frames: count(|frame| frame.empty),
        clipped_frames: count(|frame| frame.clipped),
    })
}
