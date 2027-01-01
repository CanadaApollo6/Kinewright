use std::{
    cell::Cell,
    fs::{File, Permissions},
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
};

use crossbeam_channel::Receiver;
use kinewright_core::{
    Analysis, DeliveryEncodeDepth, DeliveryProfile, Document, Export, ExportCancellation,
    ExportProgress, MediaAvailabilityKind, MediaError, ProgressSink, QaSeverity,
    delivery_conformance_for_settings,
};
use kinewright_media::SessionMedia;
use tempfile::TempPath;

type Exported = Result<Option<PathBuf>, String>;

pub(super) struct Movie {
    task: JoinHandle<Exported>,
    cancel: ExportCancellation,
    progress: Receiver<ExportProgress>,
    percent: Cell<u64>,
}

impl Movie {
    pub fn begin(
        media: Arc<SessionMedia>,
        document: Arc<Document>,
        path: PathBuf,
    ) -> Result<Self, String> {
        let cancel = ExportCancellation::default();
        let stop = cancel.clone();
        let (sender, progress) = crossbeam_channel::unbounded();
        let task = thread::Builder::new()
            .name("movie".into())
            .spawn(move || export(&media, document, path, &stop, sender))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            task,
            cancel,
            progress,
            percent: Cell::new(0),
        })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn percent(&self) -> u64 {
        if let Some(latest) = self.progress.try_iter().last() {
            let percent = latest.completed_frames.saturating_mul(100) / latest.total_frames.max(1);
            self.percent.set(percent.min(99));
        }
        self.percent.get()
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn finish(self) -> Exported {
        self.task
            .join()
            .unwrap_or_else(|_| Err("Movie export stopped unexpectedly".into()))
    }
}

fn check_inputs(
    media: &SessionMedia,
    document: &Document,
    path: &Path,
    cancel: &ExportCancellation,
) -> Result<(), String> {
    if document
        .media_pool
        .iter()
        .any(|asset| kinewright_project::same_project_file(path, &asset.path))
    {
        return Err("Choose a name outside the media pool".into());
    }
    for asset in document.timeline_referenced_media_assets() {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled.to_string());
        }
        let reason = match media.media_availability(asset).kind {
            MediaAvailabilityKind::OnlineVerified => continue,
            MediaAvailabilityKind::OnlineUnverified => "Unverified media",
            MediaAvailabilityKind::OfflineMissing => "Missing media",
            MediaAvailabilityKind::Changed => "Media changed",
            MediaAvailabilityKind::Unreadable => "Cannot read media",
        };
        return Err(format!("{reason}: {}", asset.name));
    }
    Ok(())
}

fn export(
    media: &SessionMedia,
    document: Arc<Document>,
    path: PathBuf,
    cancel: &ExportCancellation,
    progress: ProgressSink,
) -> Exported {
    let folder = path.parent().ok_or("Missing movie folder")?;
    let staging = tempfile::Builder::new()
        .prefix(".kinewright-movie-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(folder)
        .map_err(|e| e.to_string())?;
    let staged = staging.path().join("movie.mp4");
    let settings = DeliveryProfile::SourceMaster.export_settings(
        &document,
        DeliveryEncodeDepth::Eight,
        cancel.clone(),
    );
    let render = || {
        let report =
            delivery_conformance_for_settings(&document, DeliveryProfile::SourceMaster, &settings);
        if let Some(issue) = report
            .issues
            .into_iter()
            .find(|issue| issue.severity == QaSeverity::Error)
        {
            return Err(issue.message);
        }
        check_inputs(media, &document, &path, cancel)?;
        media
            .export_document(document.clone(), &staged, settings, progress)
            .map_err(|e| e.to_string())?;
        check_inputs(media, &document, &path, cancel)?;
        publish(&staged, &path, cancel)
    };
    let result = render();
    let cleaned = staging.close().map_err(|e| e.to_string());
    if let Err(error) = &cleaned {
        eprintln!("Movie staging left behind: {error}");
    }
    match result {
        Ok(()) => Ok(Some(path)),
        Err(_) if cancel.is_cancelled() => cleaned.map(|()| None),
        Err(error) => Err(error),
    }
}

fn publish(staged: &Path, path: &Path, cancel: &ExportCancellation) -> Result<(), String> {
    File::open(staged)
        .and_then(|file| file.sync_all())
        .map_err(|e| e.to_string())?;
    let staged = TempPath::try_from_path(staged).map_err(|e| e.to_string())?;
    if cancel.is_cancelled() {
        return Err(MediaError::Cancelled.to_string());
    }
    staged.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == ErrorKind::AlreadyExists {
            "That movie name is taken".into()
        } else {
            e.error.to_string()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{
        Clip, ClipContent, ClipId, MediaKind, MediaSourceOrigin, SolidColor, TimeCode,
    };
    use kinewright_media::{FfmpegMediaEngine, GpuContext};
    use std::{
        fs,
        os::unix::fs::symlink,
        time::{Duration, Instant},
    };

    struct Studio {
        media: Arc<SessionMedia>,
        origin: MediaSourceOrigin,
        folder: tempfile::TempDir,
        _cache: tempfile::TempDir,
    }

    impl Studio {
        fn open() -> Self {
            let gpu = GpuContext::headless(true).unwrap();
            assert_eq!(gpu.device.adapter_info().device_type, wgpu::DeviceType::Cpu);
            let cache = tempfile::tempdir().unwrap();
            let engine =
                FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu, cache.path().into()).unwrap();
            let origin = MediaSourceOrigin::new_project();
            let live = Arc::new(crate::ingest::project());
            Self {
                media: Arc::new(engine).legacy_media(origin.legacy_media().unwrap(), live),
                origin,
                folder: tempfile::tempdir().unwrap(),
                _cache: cache,
            }
        }

        fn begin(&self, frames: i64, name: &str) -> (Movie, PathBuf) {
            let mut doc = crate::ingest::project();
            doc.resolution = (320, 180);
            doc.duration = TimeCode(frames);
            doc.tracks[0].clips.push(Clip::showing(
                ClipId(1),
                ClipContent::Solid(SolidColor {
                    r: 200,
                    g: 40,
                    b: 40,
                }),
                TimeCode::ZERO..doc.duration,
                TimeCode::ZERO,
            ));
            doc.validate().unwrap();
            let path = self.folder.path().join(name);
            let movie = Movie::begin(self.media.clone(), Arc::new(doc), path.clone()).unwrap();
            (movie, path)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.folder.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    fn wait(what: &str, mut ready: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "{what} timed out"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn publishes_the_given_document_and_keeps_neighbouring_files() {
        let studio = Studio::open();
        let partial = format!(".Cut.kinewright-part-{}.mp4", std::process::id());
        let neighbour = studio.folder.path().join(&partial);
        fs::write(&neighbour, b"keep").unwrap();
        let (movie, path) = studio.begin(12, "Cut.mp4");
        wait("export", || {
            assert!(movie.percent() < 100);
            movie.finished()
        });
        assert_eq!(movie.percent(), 99);
        movie.cancel();
        assert_eq!(movie.finish().unwrap().as_ref(), Some(&path));
        assert_eq!(studio.names(), [partial, "Cut.mp4".into()]);
        assert_eq!(fs::read(neighbour).unwrap(), b"keep");
        let asset = studio.media.probe(&path).unwrap();
        assert_eq!(asset.kind, MediaKind::AudioVideo);
        assert_eq!(asset.resolution, Some((320, 180)));
        assert_eq!(asset.duration, TimeCode(12));
    }

    #[test]
    fn a_changed_take_blocks_delivery_but_an_unused_one_only_reserves_its_name() {
        let studio = Studio::open();
        let (source, path) = studio.begin(12, "Source.mp4");
        source.finish().unwrap().unwrap();
        let asset = studio.media.probe(&path).unwrap();
        let mut doc = crate::ingest::project();
        doc.resolution = (320, 180);
        let id = asset.id;
        doc.media_pool.push(asset);
        fs::remove_file(&path).unwrap();
        let output = path.with_file_name("Output.mp4");
        let check =
            |doc, out| check_inputs(&studio.media, doc, out, &ExportCancellation::default());
        check(&doc, &output).unwrap();
        assert!(check(&doc, &path).is_err());

        let (ops, _) = crate::append::plan(&doc, id).unwrap();
        kinewright_core::apply_batch(&mut doc, &ops).unwrap();
        fs::write(&path, b"replacement").unwrap();
        let movie = Movie::begin(studio.media.clone(), Arc::new(doc), output).unwrap();
        assert_eq!(movie.finish().unwrap_err(), "Media changed: Source.mp4");
        assert_eq!(studio.names(), ["Source.mp4"]);
    }

    #[test]
    fn a_name_taken_during_the_export_is_never_replaced() {
        let studio = Studio::open();
        let (movie, path) = studio.begin(12, "file.mp4");
        File::create_new(&path).unwrap();
        fs::write(&path, b"keep").unwrap();
        assert_eq!(movie.finish().unwrap_err(), "That movie name is taken");
        assert_eq!(fs::read(&path).unwrap(), b"keep");

        let (movie, path) = studio.begin(12, "link.mp4");
        symlink("missing.mp4", &path).unwrap();
        assert_eq!(movie.finish().unwrap_err(), "That movie name is taken");
        assert_eq!(fs::read_link(&path).unwrap(), Path::new("missing.mp4"));
        assert_eq!(studio.names(), ["file.mp4", "link.mp4"]);
    }

    #[test]
    fn stopping_mid_render_leaves_nothing_behind() {
        let studio = Studio::open();
        let (movie, _) = studio.begin(1_500, "cancelled.mp4");
        wait("first percent", || movie.percent() > 0);
        let [staging] = studio.names().try_into().unwrap();
        let mode = fs::metadata(studio.folder.path().join(staging)).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o700);
        movie.cancel();
        assert_eq!(movie.finish().unwrap(), None);
        assert!(studio.names().is_empty());

        let (movie, _) = studio.begin(1_500, "revoked.mp4");
        wait("first percent", || movie.percent() > 0);
        studio.origin.revoke_legacy_media();
        assert_eq!(
            movie.finish().unwrap_err(),
            MediaError::MediaAdmissionRequired.to_string()
        );
        assert!(studio.names().is_empty());
    }
}
