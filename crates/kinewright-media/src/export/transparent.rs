//! One clip as a folder of numbered PNG files that keep its transparency.
//!
//! The files are written into a hidden folder beside the chosen one, checked,
//! and only then given its name, so a folder with that name is always whole.
use std::{
    fs,
    io::{self, Write as _},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    process,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use kinewright_core::{
    Document, ExportCancellation, IsolatedClip, LinearRgbaImage, MediaAsset, MediaError,
    ProgressSink, TRANSPARENT_EXPORT_BIT_DEPTH, TimeCode, TransparentExportReport,
};
use rustix::fs::{AtFlags, Mode, OFlags};

use super::{LegacyRenderContext, send_progress};
use crate::{compositor::GpuContext, decode::backend, render::FrameRenderer};

mod file;
#[cfg(test)]
mod tests;

/// Free space left alone, beyond the frames being written.
const SPACE_RESERVE: u64 = 256 << 20;
const MOST_ENCODERS: usize = 4;
/// What the frames of one export may take in memory at a time. One frame waits
/// while another is encoded even when those two come to more.
const FRAME_MEMORY: u64 = 2 << 30;
/// Bytes of memory for each pixel of a drawn frame: four `f32` samples.
const DRAWN_BYTES: u64 = 16;
/// The same while it is encoded: its samples, those in the byte order of a
/// PNG, and the file twice, each no larger than 16 bits a sample.
const ENCODED_BYTES: u64 = 32;
/// The widest picture every supported graphics device can draw.
const LONGEST_SIDE: u32 = 8192;
/// Room in a file name for the number and extension.
const LONGEST_NAME: usize = 240;

/// Check that `folder` can take an export of `project`, and return where it
/// goes: a name not in use yet, or an empty folder, and not a place where media
/// of the project belongs. The export checks again when it starts and when it
/// finishes.
///
/// The returned path has no final `/` or `/.`, which would name what a link
/// points to in some calls and the link itself in others.
///
/// # Errors
///
/// Returns why not, for a person.
pub fn check_transparent_export_folder(
    folder: &Path,
    project: &Document,
) -> Result<PathBuf, String> {
    let name = folder.file_name().ok_or("Choose a folder name.")?;
    if name.len() > LONGEST_NAME {
        return Err("Choose a shorter folder name.".to_owned());
    }
    let folder = folder.with_file_name(name);
    let shown = folder.display();
    if !parent(&folder).is_dir() {
        return Err(format!(
            "The folder {} does not exist.",
            parent(&folder).display()
        ));
    }
    match fs::symlink_metadata(&folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{shown} cannot be used: {error}")),
        Ok(found) if !found.is_dir() => return Err(format!("{shown} is not a folder.")),
        Ok(_) => match fs::read_dir(&folder).map(|mut entries| entries.next().is_none()) {
            Ok(true) => {}
            Ok(false) => return Err(format!("{shown} already has files in it.")),
            Err(error) => return Err(format!("{shown} cannot be used: {error}")),
        },
    }
    if let Some(asset) = media_belonging_in(&folder, project) {
        return Err(format!(
            "{shown} is where {} belongs, which this project uses.",
            asset.name
        ));
    }
    Ok(folder)
}

/// Media of the project whose file is, or would be, at `folder` or inside it.
/// Missing media counts: files written there would take its place.
fn media_belonging_in<'a>(folder: &Path, project: &'a Document) -> Option<&'a MediaAsset> {
    let folder = without_links(folder)?;
    (project.media_pool.iter())
        .filter(|asset| !asset.path.as_os_str().is_empty())
        .find(|asset| without_links(&asset.path).is_some_and(|path| path.starts_with(&folder)))
}

/// The real place of `path`, also when its last parts do not exist.
fn without_links(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    path.ancestors().find_map(|existing| {
        let real = existing.canonicalize().ok()?;
        Some(real.join(path.strip_prefix(existing).ok()?))
    })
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
    /// The folder that was made, whatever its path leads to later.
    directory: OwnedFd,
    /// Frame number, device and inode recorded after an exclusive create.
    created: Mutex<Vec<(u64, u64, u64)>>,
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
                    let only_this = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                    return Ok(Self {
                        directory: rustix::fs::open(&path, only_this, Mode::empty())
                            .map_err(backend)?,
                        path,
                        created: Mutex::default(),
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

    /// Write a file that is not there yet.
    fn write(&self, index: u64, bytes: &[u8]) -> Result<(), MediaError> {
        let new = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let mode = Mode::from_raw_mode(0o666);
        let file = rustix::fs::openat(&self.directory, self.file_name(index), new, mode)
            .map_err(backend)?;
        let identity = rustix::fs::fstat(&file).map_err(backend)?;
        self.created
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((index, identity.st_dev, identity.st_ino));
        fs::File::from(file).write_all(bytes).map_err(backend)
    }

    fn still_at_path(&self) -> bool {
        matches!(
            (rustix::fs::fstat(&self.directory), rustix::fs::lstat(&self.path)),
            (Ok(held), Ok(here)) if held.st_dev == here.st_dev && held.st_ino == here.st_ino
        )
    }

    fn check_location(&self) -> Result<(), MediaError> {
        if !self.still_at_path() {
            return Err(MediaError::Backend(
                "The temporary export folder moved.".to_owned(),
            ));
        }
        Ok(())
    }

    /// Give the folder its name. A folder that has files in it stays as it is.
    fn publish(mut self, folder: &Path, project: &Document) -> Result<(), MediaError> {
        self.check_location()?;
        match fs::rename(&self.path, folder) {
            Ok(()) => {
                self.published = true;
                Ok(())
            }
            Err(error) => Err(MediaError::Backend(
                check_transparent_export_folder(folder, project)
                    .err()
                    .unwrap_or_else(|| error.to_string()),
            )),
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        let created = std::mem::take(
            self.created
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (index, device, inode) in created {
            let name = self.file_name(index);
            if rustix::fs::statat(&self.directory, &name, AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|found| found.st_dev == device && found.st_ino == inode)
            {
                let _ = rustix::fs::unlinkat(&self.directory, &name, AtFlags::empty());
            }
        }
        if self.still_at_path() {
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

/// How many frames are held at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pace {
    encoders: usize,
    /// Drawn frames that wait for an encoder, besides the newest one.
    waiting: usize,
}

impl Pace {
    /// As many as `cores` keep busy and [`FRAME_MEMORY`] holds.
    fn new((width, height): (u32, u32), cores: usize) -> Self {
        let most = cores.clamp(1, MOST_ENCODERS);
        (1..=most)
            .rev()
            .map(|encoders| Self {
                encoders,
                waiting: encoders,
            })
            .find(|pace| pace.memory((width, height)) <= FRAME_MEMORY)
            .unwrap_or(Self {
                encoders: 1,
                waiting: 0,
            })
    }

    /// The most bytes the frames take, the newest one included.
    fn memory(self, (width, height): (u32, u32)) -> u64 {
        let drawn = DRAWN_BYTES * (self.waiting as u64 + 1);
        let encoded = ENCODED_BYTES * self.encoders as u64;
        u64::from(width) * u64::from(height) * (drawn + encoded)
    }
}

/// Everything the encoders share.
struct Job<'a> {
    staging: &'a Staging,
    cancellation: &'a ExportCancellation,
    size: (u32, u32),
    /// Free space needed before a frame is written.
    needed: u64,
    free: FreeSpace<'a>,
    failed: AtomicBool,
}

impl Job<'_> {
    fn stopped(&self) -> bool {
        self.cancellation.is_cancelled() || self.failed.load(Ordering::Acquire)
    }

    fn check_space(&self) -> Result<(), MediaError> {
        if (self.free)(&self.staging.path)? < self.needed {
            return Err(MediaError::Backend(
                "The export stopped because the disk is almost full.".to_owned(),
            ));
        }
        Ok(())
    }

    fn write(&self, index: u64, frame: Option<LinearRgbaImage>) -> Result<Written, MediaError> {
        let encoded = file::encode(frame, self.size)?;
        if self.stopped() {
            return Err(MediaError::Cancelled);
        }
        self.check_space()?;
        self.staging.write(index, &encoded.bytes)?;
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
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    export_frames(
        clip,
        folder,
        cancellation,
        progress,
        (cores, &free_space),
        render,
    )
}

type FreeSpace<'a> = &'a (dyn Fn(&Path) -> Result<u64, MediaError> + Sync);

fn export_frames(
    clip: &IsolatedClip,
    folder: &Path,
    cancellation: &ExportCancellation,
    progress: &ProgressSink,
    (cores, free): (usize, FreeSpace<'_>),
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
    let folder =
        check_transparent_export_folder(folder, &clip.document).map_err(MediaError::Backend)?;
    let pace = Pace::new(size, cores);
    let staging = Staging::create(&folder, frames)?;
    let job = Job {
        staging: &staging,
        cancellation,
        size,
        // Even samples that do not compress take little more than their size.
        needed: u64::from(size.0) * u64::from(size.1) * 9 * pace.encoders as u64 + SPACE_RESERVE,
        free,
        failed: AtomicBool::new(false),
    };
    job.check_space()?;
    send_progress(progress, 0, frames);
    let mut written = write_frames(&job, clip, progress, pace, render)?;
    written.sort_unstable_by_key(|frame| frame.index);
    staging.check_location()?;
    let report = check_files(&staging, clip, &written, cancellation)?;
    if cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    staging.publish(&folder, &clip.document)?;
    send_progress(progress, frames, frames);
    Ok(report)
}

/// Render on this thread, which holds the media authority, and encode on others.
fn write_frames(
    job: &Job<'_>,
    clip: &IsolatedClip,
    progress: &ProgressSink,
    pace: Pace,
    mut render: impl FnMut(TimeCode) -> Result<Option<LinearRgbaImage>, MediaError>,
) -> Result<Vec<Written>, MediaError> {
    let frames = job.staging.frames;
    std::thread::scope(|scope| {
        let (frame_tx, frame_rx) =
            crossbeam_channel::bounded::<(u64, Option<LinearRgbaImage>)>(pace.waiting);
        let (done_tx, done_rx) = crossbeam_channel::unbounded();
        for _ in 0..pace.encoders {
            let (frame_rx, done_tx) = (frame_rx.clone(), done_tx.clone());
            scope.spawn(move || {
                for (index, frame) in frame_rx {
                    if job.stopped() {
                        return;
                    }
                    let result = job.write(index, frame);
                    let failed = result.is_err();
                    let _ = done_tx.send(result);
                    if failed {
                        job.failed.store(true, Ordering::Release);
                        return;
                    }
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
            if job.stopped() {
                break;
            }
            outcome = render(TimeCode(at)).and_then(|frame| {
                if frame_tx.send((index, frame)).is_err() {
                    job.failed.store(true, Ordering::Release);
                }
                done_rx.try_iter().try_for_each(&mut take)
            });
            if outcome.is_err() {
                job.failed.store(true, Ordering::Release);
                break;
            }
        }
        drop(frame_tx);
        for result in done_rx {
            if outcome.is_ok() {
                outcome = take(result);
            }
        }
        if outcome.is_ok() && job.cancellation.is_cancelled() {
            outcome = Err(MediaError::Cancelled);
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
