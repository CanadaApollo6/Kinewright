//! Queued exports of one clip with its transparency.

use kinewright_core::{ClipId, IsolatedClip, IsolationNote, ProgressSink, TransparentExportReport};

use super::*;

/// Long enough for a busy machine. Only a real hang gets here.
const A_HANG: Duration = Duration::from_secs(45);

/// Runs `during` where a real export would draw, then writes one file.
struct FolderExporter<F>(F);

impl<F: Fn(&ExportCancellation) -> Result<(), MediaError> + Send + Sync> Export
    for FolderExporter<F>
{
    fn export(&self, _: &Path, _: ExportSettings, _: ProgressSink) -> Result<(), MediaError> {
        unreachable!("only one clip is exported")
    }

    fn export_document(
        &self,
        _: Arc<Document>,
        out: &Path,
        _: ExportSettings,
        _: ProgressSink,
    ) -> Result<(), MediaError> {
        fs::write(out, "movie").map_err(|error| MediaError::Backend(error.to_string()))
    }

    fn export_transparent(
        &self,
        clip: &IsolatedClip,
        folder: &Path,
        cancellation: ExportCancellation,
        _: ProgressSink,
    ) -> Result<TransparentExportReport, MediaError> {
        (self.0)(&cancellation)?;
        fs::create_dir(folder).unwrap();
        fs::write(folder.join("card_00001.png"), "picture").unwrap();
        let (width, height) = clip.document.resolution;
        Ok(TransparentExportReport {
            frames: 30,
            width,
            height,
            fps: clip.document.fps,
            bit_depth: 16,
            color: "srgb".to_owned(),
            alpha: "straight".to_owned(),
            first_file: "card_00001.png".to_owned(),
            last_file: "card_00030.png".to_owned(),
            bytes: 7,
            empty_frames: 0,
            clipped_frames: 0,
        })
    }
}

fn exporting(
    during: impl Fn(&ExportCancellation) -> Result<(), MediaError> + Send + Sync + 'static,
    analysis: Arc<AvailabilityAnalysis>,
) -> ExportQueue {
    ExportQueue::new(Arc::new(FolderExporter(during)), analysis).unwrap()
}

/// Footage 1 under footage 2, with a file for the second only.
fn two_layers() -> (Document, Arc<AvailabilityAnalysis>) {
    let mut document = media_document_with_video_audio_and_unused();
    document.tracks[1].kind = TrackKind::Video;
    document.tracks[1].clips[0].blend_mode = kinewright_core::BlendMode::Screen;
    document.media_pool[1].kind = MediaKind::Video;
    document.validate().unwrap();
    let analysis = AvailabilityAnalysis::with_statuses([
        (AssetId(1), MediaAvailabilityKind::OfflineMissing),
        (AssetId(2), MediaAvailabilityKind::OnlineVerified),
    ]);
    (document, Arc::new(analysis))
}

#[test]
fn a_finished_job_names_the_clip_and_what_was_left_out() {
    let (document, analysis) = two_layers();
    let queue = exporting(|_| Ok(()), analysis);
    let directory = test_directory("transparent");
    let folder = directory.join("card");
    // Footage missing under the clip does not matter. Its own would.
    let refused = queue.enqueue_transparent(&document, ClipId(1), &folder);
    assert!(matches!(refused, Err(ExportQueueError::MediaPreflight(_))));
    let job = queue
        .enqueue_transparent(&document, ClipId(2), &folder)
        .unwrap();
    let job = wait_for_terminal(&queue, job.id);
    assert_eq!((job.state, &job.error), (ExportJobState::Completed, &None));
    assert_eq!(
        (job.progress.completed_frames, job.progress.total_frames),
        (30, 30)
    );
    assert_eq!(job.output_path, folder);
    let transparent = job.transparent.as_ref().unwrap();
    assert_eq!(transparent.clip, ClipId(2));
    assert_eq!(transparent.report.as_ref().unwrap().bit_depth, 16);
    let blend_mode = kinewright_core::BlendMode::Screen;
    assert_eq!(
        transparent.notes,
        [IsolationNote::BlendModeLeftOut { blend_mode }]
    );

    let value = serde_json::to_value(&job).unwrap();
    assert!(value.get("profile").is_none() && value.get("conformance").is_none());
    assert_eq!(value["delivery_bit_depth"], serde_json::Value::Null);
    assert_eq!(
        value["transparent"]["notes"][0]["kind"],
        "blend_mode_left_out"
    );
    assert_eq!(
        serde_json::from_value::<ExportJobRecord>(value).unwrap(),
        job
    );

    // The folder has files in it now.
    let again = queue.enqueue_transparent(&document, ClipId(2), &folder);
    let error = again.unwrap_err().to_string();
    assert!(error.contains("already has files in it"), "{error}");
    assert_eq!(queue.list().len(), 1);
    cleanup_directory(&directory);
}

/// The two kinds of job share one queue: they run one after another, and a
/// folder that a waiting job will create is taken.
#[test]
fn both_kinds_of_export_wait_in_one_queue() {
    let (started, entered) = crossbeam_channel::unbounded();
    let (release, wait) = crossbeam_channel::unbounded::<()>();
    let queue = exporting(
        move |cancellation| {
            started.send(()).unwrap();
            wait.recv_timeout(A_HANG).unwrap();
            if cancellation.is_cancelled() {
                Err(MediaError::Cancelled)
            } else {
                Ok(())
            }
        },
        Arc::new(AvailabilityAnalysis::default()),
    );
    let document = renderable_document(30);
    let directory = test_directory("transparent-queue");
    let add = |name| queue.enqueue_transparent(&document, ClipId(1), &directory.join(name));
    let first = add("first").unwrap();
    entered.recv_timeout(A_HANG).unwrap();
    assert!(matches!(
        add("first"),
        Err(ExportQueueError::OutputInUse(_))
    ));
    let film = request(directory.join("film.mp4"), false);
    let film = queue.enqueue(&document, film).unwrap();
    let last = add("last").unwrap();
    assert_eq!(queue.get(film.id).unwrap().state, ExportJobState::Queued);

    // One is cancelled while it draws, and one before it starts.
    assert_eq!(
        queue.cancel(first.id).unwrap().state,
        ExportJobState::Cancelled
    );
    queue.cancel(last.id).unwrap();
    release.send(()).unwrap();
    assert_eq!(
        wait_for_terminal(&queue, film.id).state,
        ExportJobState::Completed
    );
    for id in [first.id, last.id] {
        let job = queue.get(id).unwrap();
        assert_eq!(job.state, ExportJobState::Cancelled);
        assert_eq!(job.transparent.unwrap().report, None);
    }
    assert!(!directory.join("first").exists() && !directory.join("last").exists());
    cleanup_directory(&directory);
}

#[test]
fn a_cancel_that_comes_too_late_says_the_files_are_there() {
    let (started, entered) = crossbeam_channel::unbounded();
    let (release, wait) = crossbeam_channel::unbounded::<()>();
    // The folder is put in place although the job was cancelled just before.
    let queue = exporting(
        move |_| {
            started.send(()).unwrap();
            wait.recv_timeout(A_HANG).unwrap();
            Ok(())
        },
        Arc::new(AvailabilityAnalysis::default()),
    );
    let directory = test_directory("transparent-late");
    let folder = directory.join("card");
    let job = queue
        .enqueue_transparent(&renderable_document(30), ClipId(1), &folder)
        .unwrap();
    entered.recv_timeout(A_HANG).unwrap();
    queue.cancel(job.id).unwrap();
    release.send(()).unwrap();
    let deadline = Instant::now() + A_HANG;
    let record = loop {
        let record = queue.get(job.id).unwrap();
        if (record.transparent.as_ref()).is_some_and(|job| job.report.is_some()) {
            break record;
        }
        assert!(Instant::now() < deadline, "{record:?}");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(record.state, ExportJobState::Cancelled);
    assert!(folder.exists());
    cleanup_directory(&directory);
}

#[test]
fn footage_that_changes_during_the_export_moves_the_folder_aside() {
    let (document, analysis) = two_layers();
    let changed = Arc::clone(&analysis);
    let queue = exporting(
        move |_| {
            changed.set_status(AssetId(2), MediaAvailabilityKind::Changed);
            Ok(())
        },
        analysis,
    );
    let directory = test_directory("transparent-drift");
    let folder = directory.join("card");
    let taken = directory.join("card.untrusted");
    fs::create_dir(&taken).unwrap();
    let job = queue
        .enqueue_transparent(&document, ClipId(2), &folder)
        .unwrap();
    let job = wait_for_terminal(&queue, job.id);
    assert_eq!(job.state, ExportJobState::Failed);
    let error = job.error.unwrap();
    assert!(error.contains("card.untrusted-2"), "{error}");
    assert!(!folder.exists());
    assert_eq!(fs::read_dir(&taken).unwrap().count(), 0);
    assert!(directory.join("card.untrusted-2/card_00001.png").exists());
    assert_eq!(job.transparent.unwrap().report, None);
    cleanup_directory(&directory);
}

#[test]
fn a_backend_without_it_fails_and_says_so() {
    let queue = queue(Arc::new(WritingExporter { bytes: b"" }));
    let directory = test_directory("transparent-backend");
    let job = queue
        .enqueue_transparent(&renderable_document(30), ClipId(1), &directory.join("card"))
        .unwrap();
    let job = wait_for_terminal(&queue, job.id);
    assert_eq!(job.state, ExportJobState::Failed);
    assert!(
        job.error
            .unwrap()
            .contains("cannot export with transparency")
    );
    cleanup_directory(&directory);
}

/// The folder is refused when it is where media of the project belongs, and
/// looked at again when its turn comes.
#[test]
fn a_folder_that_is_taken_is_refused_now_and_later() {
    let (mut document, analysis) = two_layers();
    let directory = test_directory("transparent-place");
    document.media_pool[0].path = directory.join("footage.mp4");
    let (started, entered) = crossbeam_channel::unbounded();
    let (release, wait) = crossbeam_channel::unbounded::<()>();
    let queue = exporting(
        move |_| {
            started.send(()).unwrap();
            wait.recv_timeout(A_HANG).unwrap();
            Ok(())
        },
        analysis,
    );
    let add = |name| queue.enqueue_transparent(&document, ClipId(2), &directory.join(name));
    let refused = add("footage.mp4").unwrap_err();
    assert!(matches!(refused, ExportQueueError::OutputFolder(_)));
    assert!(refused.to_string().contains("which this project uses"));
    assert!(queue.list().is_empty());

    let first = add("first").unwrap();
    entered.recv_timeout(A_HANG).unwrap();
    let second = add("second").unwrap();
    fs::create_dir(directory.join("second")).unwrap();
    fs::write(directory.join("second/notes.txt"), "mine").unwrap();
    release.send(()).unwrap();
    assert_eq!(
        wait_for_terminal(&queue, first.id).state,
        ExportJobState::Completed
    );
    // Only the first one was let go, so the second never reached the exporter.
    let second = wait_for_terminal(&queue, second.id);
    assert_eq!(second.state, ExportJobState::Failed);
    let error = second.error.unwrap();
    assert!(error.contains("already has files in it"), "{error}");
    assert!(entered.is_empty());
    cleanup_directory(&directory);
}
