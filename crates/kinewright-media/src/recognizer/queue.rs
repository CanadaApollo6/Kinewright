//! A process-wide serial model worker. Handles never cross threads. Queued
//! requests reuse the model; an empty queue releases it before waiting again.
use super::{
    BuiltinRecognizer, Error, FEED_SAMPLES, Identity, Recognition, Recognizer, SAMPLE_RATE,
    Session, Update, cancelled, pause, samples_us,
};
use crate::audio::analysis_clock::{AnalysisClock, RecordingClock};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use kinewright_core::ExportCancellation;
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

// Taking the slot drops the previous model before a replacement is loaded.
struct Models<C> {
    value: Option<(&'static str, Identity, C)>,
}
impl<C> Models<C> {
    fn new() -> Self {
        Self { value: None }
    }
    fn resolve(
        &mut self,
        key: &'static str,
        identity: &Identity,
        valid: impl FnOnce(&C) -> bool,
        load: impl FnOnce() -> Result<C, Error>,
    ) -> Result<&mut C, Error>
    where
        C: Recognizer,
    {
        let (requested, next) = match self.value.take() {
            Some((previous_key, previous_requested, loaded))
                if previous_key == key
                    && (loaded.identity() == identity || &previous_requested == identity)
                    && valid(&loaded) =>
            {
                (previous_requested, loaded)
            }
            previous => {
                drop(previous);
                (identity.clone(), load()?)
            }
        };
        Ok(&mut self.value.insert((key, requested, next)).2)
    }
    fn run_with_gpu_fallback(
        &mut self,
        key: &'static str,
        identity: &Identity,
        cancel: &ExportCancellation,
        valid: impl FnOnce(&C) -> bool,
        mut load: impl FnMut(&Identity) -> Result<C, Error>,
        mut work: impl FnMut(&mut dyn Recognizer) -> Result<DecodedRecognition, Error>,
    ) -> Result<Recognized, Error>
    where
        C: Recognizer,
    {
        let loaded = self.resolve(key, identity, valid, || load(identity))?;
        match work(loaded) {
            Ok((recognition, recording)) => {
                cancelled(cancel)?;
                Ok(Recognized {
                    identity: loaded.identity().clone(),
                    recognition,
                    recording,
                })
            }
            Err(error)
                if loaded.identity().compute_backend == super::ComputeBackend::Vulkan
                    && error.is_cohere_gpu_oom() =>
            {
                // Drop the failing GPU model before checking cancellation so a
                // cancelled request never leaves it resident for a queued sibling.
                self.value = None;
                cancelled(cancel)?;
                let mut cpu_identity = identity.clone();
                cpu_identity.compute_backend = super::ComputeBackend::Cpu;
                let fallback = load(&cpu_identity)?;
                let loaded = &mut self.value.insert((key, identity.clone(), fallback)).2;
                let (recognition, recording) = work(loaded)?;
                cancelled(cancel)?;
                Ok(Recognized {
                    identity: loaded.identity().clone(),
                    recognition,
                    recording,
                })
            }
            Err(error) => Err(error),
        }
    }
}

type Task<C, R> = Box<dyn FnOnce(&mut Option<C>) -> Result<R, Error> + Send>;
struct Work<C, R> {
    task: Task<C, R>,
    complete: Box<dyn FnOnce(Result<R, Error>) + Send>,
}
fn run<C, R>(receiver: &Receiver<Work<C, R>>) {
    while let Ok(mut work) = receiver.recv() {
        let mut current = None;
        loop {
            let Work { task, complete } = work;
            // A failed operation's context is discarded before any further job.
            let result = if let Ok(result) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&mut current)))
            {
                result
            } else {
                drop(current.take());
                Err(Error::WorkerPanicked)
            };
            match receiver.try_recv() {
                Ok(next) => {
                    complete(result);
                    work = next;
                }
                Err(TryRecvError::Empty) => {
                    drop(current.take());
                    complete(result);
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    drop(current.take());
                    complete(result);
                    return;
                }
            }
        }
    }
}

type ModelWork = Work<Models<BuiltinRecognizer>, Recognized>;
fn sender() -> Result<&'static Sender<ModelWork>, Error> {
    static QUEUE: OnceLock<Result<Sender<ModelWork>, String>> = OnceLock::new();
    QUEUE
        .get_or_init(|| {
            let (send, receive) = bounded(1);
            std::thread::Builder::new()
                .name("kinewright-recognition".into())
                .spawn(move || run(&receive))
                .map_err(|e| e.to_string())?;
            Ok(send)
        })
        .as_ref()
        .map_err(|_| Error::QueueClosed)
}

type DecodedRecognition = (Recognition, Option<RecordingClock>);

pub(crate) struct Recognized {
    pub identity: Identity,
    pub recognition: Recognition,
    pub recording: Option<RecordingClock>,
}
pub(crate) fn queued(
    data_root: PathBuf,
    path: PathBuf,
    receipts: PathBuf,
    cancel: ExportCancellation,
    identity: Identity,
    mut work: impl FnMut(&mut dyn Recognizer) -> Result<DecodedRecognition, Error> + Send + 'static,
) -> Result<Recognized, Error> {
    cancelled(&cancel)?;
    let grant = crate::locator::capture();
    let (send, receive) = bounded(1);
    sender()?
        .send(Work {
            task: Box::new(move |current| {
                let mut operation = || -> Result<Recognized, Error> {
                    let _authority = grant.as_ref().map(crate::locator::LocatorAuthority::enter);
                    let _access = crate::locator::enter_retained(grant.as_ref())?;
                    cancelled(&cancel)?;
                    let spec = identity.model()?;
                    let models = current.get_or_insert_with(Models::new);
                    models.run_with_gpu_fallback(
                        spec.id,
                        &identity,
                        &cancel,
                        |loaded| loaded.verified.path() == path && loaded.verified.check().is_ok(),
                        |target_identity| {
                            BuiltinRecognizer::load_identity(
                                &path,
                                &receipts,
                                &cancel,
                                target_identity.clone(),
                                Some(&data_root),
                            )
                        },
                        &mut work,
                    )
                };
                operation()
            }),
            complete: Box::new(move |result| {
                let _ = send.send(result);
            }),
        })
        .map_err(|_| Error::QueueClosed)?;
    receive.recv().map_err(|_| Error::QueueClosed)?
}

fn drain(
    session: &mut dyn Session,
    words: &mut Vec<super::Word>,
    progress: &mut impl FnMut(u64),
) -> Result<(), Error> {
    while let Some(update) = session.step()? {
        progress(update.audio_processed_us());
        if let Update::Committed {
            words: committed, ..
        } = update
        {
            words.extend(committed);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn drive(
    recognizer: &mut dyn Recognizer,
    cancel: &ExportCancellation,
    audio: impl FnMut(&mut Vec<f32>) -> Result<bool, Error>,
    progress: impl FnMut(u64),
    commits: bool,
) -> Result<Recognition, Error> {
    drive_with_language(recognizer, cancel, None, audio, progress, commits)
}

pub(crate) fn drive_with_language(
    recognizer: &mut dyn Recognizer,
    cancel: &ExportCancellation,
    language: Option<&str>,
    mut audio: impl FnMut(&mut Vec<f32>) -> Result<bool, Error>,
    mut progress: impl FnMut(u64),
    commits: bool,
) -> Result<Recognition, Error> {
    recognizer.identity().validate()?;
    let policy = recognizer.identity().piece_policy;
    let feed_samples = recognizer.identity().feed_samples;
    let timing_source = recognizer.timing_source();
    let window_samples = policy.buffer_samples()?;
    let mut session = recognizer.session_with_language(0, cancel.clone(), language)?;
    let mut words = Vec::new();
    let mut window = Vec::new();
    let mut eof = false;
    let mut fed = 0_u64;
    loop {
        while !eof && window.len() < window_samples {
            cancelled(cancel)?;
            if !audio(&mut window)? {
                eof = true;
            }
        }
        if window.is_empty() {
            break;
        }
        let cut = if commits && !eof {
            pause::quiet_point(&window, &policy)?
        } else {
            window.len()
        };
        for samples in window[..cut].chunks(feed_samples) {
            session.feed(samples)?;
            drain(session.as_mut(), &mut words, &mut progress)?;
        }
        fed += u64::try_from(cut).map_err(|_| Error::Clock("decoded sample count overflow"))?;
        if commits && !eof {
            session.commit_at(samples_us(fed))?;
            drain(session.as_mut(), &mut words, &mut progress)?;
        }
        window.drain(..cut);
    }
    session.finish()?;
    drain(session.as_mut(), &mut words, &mut progress)?;
    cancelled(cancel)?;
    Ok(Recognition {
        timing_source,
        words,
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the data root is a security boundary distinct from the selected model directory"
)]
pub(crate) fn file(
    data_root: &Path,
    model_root: &Path,
    path: PathBuf,
    frames: kinewright_core::TimeCode,
    fps: kinewright_core::Rational,
    cancel: ExportCancellation,
    identity: Identity,
    language: Option<String>,
    mut profile: Option<crate::sound_profile::ProfileTarget>,
    source: Option<crate::owned_io::CertifiedSource>,
    mut progress: impl FnMut(u64) + Send + 'static,
) -> Result<Recognized, Error> {
    let request_cancel = cancel.clone();
    let mut high_water_us = 0_u64;
    queued(
        data_root.to_path_buf(),
        model_root.join(identity.model()?.files[0].name),
        model_root.join("verified"),
        cancel,
        identity,
        move |recognizer| {
            let end = crate::clock::frame_to_samples(frames, SAMPLE_RATE, fps);
            let mut monotonic_progress = |us: u64| {
                high_water_us = high_water_us.max(us);
                progress(high_water_us);
            };
            drive_file(
                recognizer,
                &path,
                end,
                &request_cancel,
                language.as_deref(),
                &mut profile,
                source.as_ref(),
                &mut monotonic_progress,
            )
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn drive_file(
    recognizer: &mut dyn Recognizer,
    path: &Path,
    end: u64,
    cancel: &ExportCancellation,
    language: Option<&str>,
    profile: &mut Option<crate::sound_profile::ProfileTarget>,
    source: Option<&crate::owned_io::CertifiedSource>,
    progress: &mut dyn FnMut(u64),
) -> Result<DecodedRecognition, Error> {
    let mut decoder = crate::audio::AudioDecoder::open_cancellable(
        path,
        SAMPLE_RATE,
        1,
        0..if profile.is_some() { u64::MAX } else { end },
        source,
        cancel,
    )?;
    let mut clock = AnalysisClock::new(&decoder, source);
    let mut measurement = profile
        .as_ref()
        .map(|_| crate::sound_profile::Measurement::new());
    let mut remaining = end;
    let recognition = drive_with_language(
        recognizer,
        cancel,
        language,
        |window| {
            let chunk = clock.next_chunk(&mut decoder, measurement.as_mut())?;
            if let Some(chunk) = chunk {
                // The profile covers the real stream; recognition keeps its
                // existing frame-bounded input contract.
                let take = usize::try_from(remaining)
                    .unwrap_or(usize::MAX)
                    .min(chunk.len());
                window.extend_from_slice(&chunk[..take]);
                remaining -= u64::try_from(take).expect("decoded chunk length");
                Ok(true)
            } else {
                Ok(false)
            }
        },
        progress,
        true,
    )?;
    if let (Some(target), Some(measurement)) = (profile.take(), measurement) {
        target.save(measurement.finish()?, cancel)?;
    }
    Ok((recognition, clock.finish(end - remaining)))
}

pub(crate) fn samples(
    data_root: &Path,
    model_root: &Path,
    samples: Vec<f32>,
    cancel: ExportCancellation,
    identity: Identity,
    language: Option<String>,
) -> Result<Recognized, Error> {
    let request_cancel = cancel.clone();
    queued(
        data_root.to_path_buf(),
        model_root.join(identity.model()?.files[0].name),
        model_root.join("verified"),
        cancel,
        identity,
        move |recognizer| {
            let mut chunks = samples.chunks(FEED_SAMPLES);
            // Voice notes are already bounded PCM; only the rolling pause window owns a copy.
            drive_with_language(
                recognizer,
                &request_cancel,
                language.as_deref(),
                |window| {
                    if let Some(chunk) = chunks.next() {
                        window.extend_from_slice(chunk);
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                },
                |_| {},
                true,
            )
            .map(|recognition| (recognition, None))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Context {
        dropped: Sender<()>,
    }
    impl Drop for Context {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }
    #[test]
    fn dq1_queued_job_waits_reuses_model_and_releases_before_idle_reply() {
        let (send, receive) = bounded::<Work<Context, ()>>(1);
        let worker = std::thread::spawn(move || run(&receive));
        let (arrived, arrival) = bounded(0);
        let (release, released) = bounded(0);
        let (second, second_started) = bounded(1);
        let (done, completed) = bounded(0);
        let (dropped, drop_observed) = bounded(1);
        send.send(Work {
            task: Box::new(move |current| {
                assert!(current.is_none());
                *current = Some(Context { dropped });
                arrived.send(()).unwrap();
                released.recv().unwrap();
                Ok(())
            }),
            complete: Box::new(|result| result.unwrap()),
        })
        .unwrap();
        arrival.recv().unwrap();
        send.send(Work {
            task: Box::new(move |current| {
                assert!(current.is_some(), "queued model must be reused");
                second.send(()).unwrap();
                Ok(())
            }),
            complete: Box::new(move |result| {
                result.unwrap();
                done.send(()).unwrap();
            }),
        })
        .unwrap();
        assert!(matches!(
            second_started.try_recv(),
            Err(TryRecvError::Empty)
        ));
        release.send(()).unwrap();
        second_started.recv().unwrap();
        completed.recv().unwrap();
        drop_observed
            .try_recv()
            .expect("idle context released before result delivery");
        drop(send);
        worker.join().unwrap();
    }
    #[test]
    fn dq1_panicked_job_and_its_queued_successor_both_get_answers() {
        let (send, receive) = bounded::<Work<Context, &'static str>>(1);
        let worker = std::thread::spawn(move || run(&receive));
        let (arrived, arrival) = bounded(0);
        let (release, released) = bounded(0);
        let (dropped, drop_observed) = bounded(1);
        let (first, first_reply) = bounded(1);
        let (second, second_reply) = bounded(1);
        send.send(Work {
            task: Box::new(move |current| {
                *current = Some(Context { dropped });
                arrived.send(()).unwrap();
                released.recv().unwrap();
                // Resume a genuine Rust unwind without the global panic hook's output
                // interleaving libtest's result line in the isolated CI harness.
                std::panic::resume_unwind(Box::new("injected recognition panic"))
            }),
            complete: Box::new(move |result| {
                let _ = first.send(result);
            }),
        })
        .unwrap();
        arrival.recv().unwrap();
        send.send(Work {
            task: Box::new(move |current| {
                assert!(current.is_none(), "DQ1_PANIC_DISCARDS_MODEL");
                drop_observed
                    .try_recv()
                    .expect("failed model dropped before successor starts");
                Ok("successor ran")
            }),
            complete: Box::new(move |result| {
                let _ = second.send(result);
            }),
        })
        .unwrap();
        assert!(matches!(second_reply.try_recv(), Err(TryRecvError::Empty)));
        release.send(()).unwrap();
        assert!(
            matches!(first_reply.recv().unwrap(), Err(Error::WorkerPanicked)),
            "DQ1_PANIC_TYPED_REPLY"
        );
        assert_eq!(
            second_reply.recv().unwrap().unwrap(),
            "successor ran",
            "DQ1_PANIC_QUEUED_REPLY"
        );
        let (third, third_reply) = bounded(1);
        send.send(Work {
            task: Box::new(|_| Ok("worker remains alive")),
            complete: Box::new(move |result| {
                let _ = third.send(result);
            }),
        })
        .unwrap();
        assert_eq!(third_reply.recv().unwrap().unwrap(), "worker remains alive");
        drop(send);
        worker.join().unwrap();
    }
    struct TrackedModel {
        identity: Identity,
        live: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TrackedModel {
        fn load(identity: Identity, live: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
            assert_eq!(
                live.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "DQ1_MODEL_DROP_BEFORE_LOAD"
            );
            live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Self {
                identity,
                live: std::sync::Arc::clone(live),
            }
        }
    }
    impl Drop for TrackedModel {
        fn drop(&mut self) {
            self.live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    impl Recognizer for TrackedModel {
        fn identity(&self) -> &Identity {
            &self.identity
        }
        fn supports_streaming(&self) -> bool {
            false
        }
        fn session(
            &mut self,
            _: u64,
            _: ExportCancellation,
        ) -> Result<Box<dyn Session + '_>, Error> {
            Err(Error::SessionOrder("model residency fixture"))
        }
    }
    #[test]
    fn dq1_queued_model_switch_drops_before_loading_and_before_idle_reply() {
        let live = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (send, receive) = bounded::<Work<Models<TrackedModel>, ()>>(1);
        let worker = std::thread::spawn(move || run(&receive));
        let (arrived, arrival) = bounded(0);
        let (release, released) = bounded(0);
        let (first, first_reply) = bounded(1);
        let (second, second_reply) = bounded(1);
        let first_live = std::sync::Arc::clone(&live);
        send.send(Work {
            task: Box::new(move |current| {
                let identity = Identity::english();
                current.get_or_insert_with(Models::new).resolve(
                    "english",
                    &identity,
                    |_| true,
                    || Ok(TrackedModel::load(identity.clone(), &first_live)),
                )?;
                arrived.send(()).unwrap();
                released.recv().unwrap();
                Ok(())
            }),
            complete: Box::new(move |r| {
                first.send(r).unwrap();
            }),
        })
        .unwrap();
        arrival.recv().unwrap();
        let second_live = std::sync::Arc::clone(&live);
        send.send(Work {
            task: Box::new(move |current| {
                let identity = Identity::for_model(&super::super::PARAKEET_MODEL);
                current.as_mut().unwrap().resolve(
                    "parakeet",
                    &identity,
                    |_| true,
                    || Ok(TrackedModel::load(identity.clone(), &second_live)),
                )?;
                assert_eq!(
                    second_live.load(std::sync::atomic::Ordering::SeqCst),
                    1,
                    "DQ1_ONE_RESIDENT_MODEL"
                );
                Ok(())
            }),
            complete: Box::new(move |r| {
                second.send(r).unwrap();
            }),
        })
        .unwrap();
        release.send(()).unwrap();
        first_reply.recv().unwrap().unwrap();
        second_reply.recv().unwrap().unwrap();
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "DQ1_IDLE_RELEASE_BEFORE_REPLY"
        );
        drop(send);
        worker.join().unwrap();
    }
    #[test]
    fn dq1_loaded_model_identity_change_reloads_the_same_id() {
        let live = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut models = Models::new();
        let first = Identity::english();
        models
            .resolve(
                "english",
                &first,
                |_| true,
                || Ok(TrackedModel::load(first.clone(), &live)),
            )
            .unwrap();
        models
            .resolve(
                "english",
                &first,
                |_| true,
                || panic!("same identity should reuse"),
            )
            .unwrap();
        let mut second = first.clone();
        second.lookahead = Some(7);
        let mut loaded = false;
        let result = models
            .resolve(
                "english",
                &second,
                |_| true,
                || {
                    loaded = true;
                    Ok(TrackedModel::load(second.clone(), &live))
                },
            )
            .unwrap();
        assert_eq!(result.identity(), &second, "DQ1_CHANGED_IDENTITY_RELOADS");
        assert!(loaded, "DQ1_CHANGED_IDENTITY_LOAD_CALLED");
    }
    #[test]
    fn cohere_v2_queued_gpu_fallback_reuses_loaded_model_in_batch() {
        let live = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut models = Models::new();
        let requested = Identity::for_model_with_backend(
            &super::super::COHERE_2B_MODEL,
            super::super::ComputeBackend::Vulkan,
        );
        let fallback = Identity::for_model_with_backend(
            &super::super::COHERE_2B_MODEL,
            super::super::ComputeBackend::Cpu,
        );
        let first = models
            .resolve(
                super::super::COHERE_2B_MODEL.id,
                &requested,
                |_| true,
                || Ok(TrackedModel::load(fallback.clone(), &live)),
            )
            .unwrap();
        assert_eq!(first.identity(), &fallback);
        let second = models
            .resolve(
                super::super::COHERE_2B_MODEL.id,
                &requested,
                |_| true,
                || panic!("queued Vulkan request after CPU fallback should reuse loaded model"),
            )
            .unwrap();
        assert_eq!(second.identity(), &fallback);
        let mut changed = requested.clone();
        changed.verbatim = false;
        let mut reloaded = false;
        models
            .resolve(
                super::super::COHERE_2B_MODEL.id,
                &changed,
                |_| true,
                || {
                    reloaded = true;
                    Ok(TrackedModel::load(changed.clone(), &live))
                },
            )
            .unwrap();
        assert!(reloaded, "changed recipe field must still reload");
    }
    fn empty_recognition() -> DecodedRecognition {
        (
            Recognition {
                timing_source: super::super::TimingSource::WordBoundaryAlignment,
                words: Vec::new(),
            },
            None,
        )
    }

    #[test]
    fn cohere_v2_gpu_oom_during_inference_restarts_once_on_cpu() {
        let live = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut models = Models::new();
        let requested = Identity::for_model_with_backend(
            &super::super::COHERE_2B_MODEL,
            super::super::ComputeBackend::Vulkan,
        );
        let cancel = ExportCancellation::default();
        let mut load_backends = Vec::new();
        let mut attempts = 0;
        let recognized = models
            .run_with_gpu_fallback(
                super::super::COHERE_2B_MODEL.id,
                &requested,
                &cancel,
                |_| true,
                |target| {
                    load_backends.push(target.compute_backend);
                    Ok(TrackedModel::load(target.clone(), &live))
                },
                |recognizer| {
                    attempts += 1;
                    if recognizer.identity().compute_backend == super::super::ComputeBackend::Vulkan
                    {
                        Err(Error::CohereNative(crate::cohere_v2::Error::Native(
                            crate::cohere_v2::NativeError {
                                status: crate::cohere_v2::Status::OutOfMemory,
                                message: "cohere-v2: encoder graph alloc failed".into(),
                            },
                        )))
                    } else {
                        Ok(empty_recognition())
                    }
                },
            )
            .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(
            load_backends,
            vec![
                super::super::ComputeBackend::Vulkan,
                super::super::ComputeBackend::Cpu,
            ]
        );
        assert_eq!(
            recognized.identity.compute_backend,
            super::super::ComputeBackend::Cpu
        );
        assert_eq!(live.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Next queued job for the same requested Vulkan identity reuses the CPU fallback model.
        let second = models
            .run_with_gpu_fallback(
                super::super::COHERE_2B_MODEL.id,
                &requested,
                &cancel,
                |_| true,
                |_| panic!("queued successor should reuse CPU fallback model"),
                |recognizer| {
                    assert_eq!(
                        recognizer.identity().compute_backend,
                        super::super::ComputeBackend::Cpu
                    );
                    Ok(empty_recognition())
                },
            )
            .unwrap();
        assert_eq!(
            second.identity.compute_backend,
            super::super::ComputeBackend::Cpu
        );

        // Non-OOM GPU error does not trigger CPU retry.
        let mut fresh = Models::new();
        let mut runtime_attempts = 0;
        let runtime_err = fresh.run_with_gpu_fallback(
            super::super::COHERE_2B_MODEL.id,
            &requested,
            &cancel,
            |_| true,
            |target| {
                Ok(TrackedModel::load(
                    target.clone(),
                    &std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                ))
            },
            |_| {
                runtime_attempts += 1;
                Err(Error::CohereNative(crate::cohere_v2::Error::Native(
                    crate::cohere_v2::NativeError {
                        status: crate::cohere_v2::Status::Runtime,
                        message: "unrelated failure".into(),
                    },
                )))
            },
        );
        assert!(runtime_err.is_err());
        assert_eq!(runtime_attempts, 1);
    }
    #[test]
    fn cohere_v2_cancelled_gpu_oom_drops_model_before_returning() {
        let requested = Identity::for_model_with_backend(
            &super::super::COHERE_2B_MODEL,
            super::super::ComputeBackend::Vulkan,
        );
        let live = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut models = Models::new();
        let cancel = ExportCancellation::default();
        let cancel_handle = cancel.clone();
        let err = models.run_with_gpu_fallback(
            super::super::COHERE_2B_MODEL.id,
            &requested,
            &cancel,
            |_| true,
            |target| Ok(TrackedModel::load(target.clone(), &live)),
            |_| {
                cancel_handle.cancel();
                Err(Error::CohereNative(crate::cohere_v2::Error::Native(
                    crate::cohere_v2::NativeError {
                        status: crate::cohere_v2::Status::OutOfMemory,
                        message: "cohere-v2: encoder graph alloc failed".into(),
                    },
                )))
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)));
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "failing GPU model must be dropped even when cancelled"
        );
    }
    #[test]
    fn dq1_error_and_cancel_answer_their_requester_and_run_the_successor() {
        for cancelled in [false, true] {
            let (send, receive) = bounded::<Work<(), &'static str>>(1);
            let worker = std::thread::spawn(move || run(&receive));
            let (arrived, arrival) = bounded(0);
            let (release, released) = bounded(0);
            let (first, first_reply) = bounded(1);
            let (second, second_reply) = bounded(1);
            send.send(Work {
                task: Box::new(move |_| {
                    arrived.send(()).unwrap();
                    released.recv().unwrap();
                    Err(if cancelled {
                        Error::Cancelled
                    } else {
                        Error::InvalidAudio
                    })
                }),
                complete: Box::new(move |r| {
                    first.send(r).unwrap();
                }),
            })
            .unwrap();
            arrival.recv().unwrap();
            send.send(Work {
                task: Box::new(|_| Ok("successor")),
                complete: Box::new(move |r| {
                    second.send(r).unwrap();
                }),
            })
            .unwrap();
            assert!(matches!(second_reply.try_recv(), Err(TryRecvError::Empty)));
            release.send(()).unwrap();
            let first = first_reply.recv().expect("DQ1_JOB_OWNS_ERROR_REPLY");
            assert!(
                matches!(
                    (&first, cancelled),
                    (Err(Error::Cancelled), true) | (Err(Error::InvalidAudio), false)
                ),
                "DQ1_JOB_OWNS_ERROR_REPLY"
            );
            assert_eq!(
                second_reply.recv().unwrap().unwrap(),
                "successor",
                "DQ1_ERROR_SUCCESSOR_REPLY"
            );
            drop(send);
            worker.join().unwrap();
        }
    }
}

#[cfg(test)]
pub(crate) mod measurement_tests {
    use super::*;
    struct RecordedAudio {
        identity: Identity,
        fed: Vec<f32>,
        finished: bool,
    }
    impl Recognizer for RecordedAudio {
        fn identity(&self) -> &Identity {
            &self.identity
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn session(
            &mut self,
            _: u64,
            _: ExportCancellation,
        ) -> Result<Box<dyn Session + '_>, Error> {
            Ok(Box::new(self))
        }
    }
    impl Session for &mut RecordedAudio {
        fn feed(&mut self, samples: &[f32]) -> Result<(), Error> {
            self.fed.extend_from_slice(samples);
            Ok(())
        }
        fn commit_at(&mut self, _: u64) -> Result<(), Error> {
            Ok(())
        }
        fn finish(&mut self) -> Result<(), Error> {
            self.finished = true;
            Ok(())
        }
        fn step(&mut self) -> Result<Option<Update>, Error> {
            Ok(None)
        }
    }
    pub(crate) fn recognize_fixture(
        path: &Path,
        cancel: &ExportCancellation,
        identity: &Identity,
        mut target: Option<crate::sound_profile::ProfileTarget>,
        on_load: impl Fn(),
    ) -> Result<Recognized, Error> {
        Models::new().run_with_gpu_fallback(
            "fixture",
            identity,
            cancel,
            |_| true,
            |id| {
                on_load();
                Ok(RecordedAudio {
                    identity: id.clone(),
                    fed: Vec::new(),
                    finished: false,
                })
            },
            |recognizer| {
                drive_file(
                    recognizer,
                    path,
                    1_600,
                    cancel,
                    None,
                    &mut target,
                    None,
                    &mut |_| {},
                )
            },
        )
    }

    #[test]
    fn dq_media_file_job_preserves_bounded_asr_pcm_and_caches_the_whole_source() {
        use crate::sound_profile::{
            ProfileIdentity, ProfileTarget, SoundMeasurement, SoundProfileCache,
        };
        use crate::test_support::{GeneratedMedia, TempDirectory, wav_f32};
        crate::initialize_ffmpeg().unwrap();
        let samples: Vec<f32> = (0..3200)
            .map(|i| if i % 17 < 8 { 0.125 } else { -0.125 })
            .collect();
        let source = GeneratedMedia::from_bytes(
            "dq-media-file-driver",
            "wav",
            &wav_f32(&samples, 16_000, 1),
        );
        let data = TempDirectory::new("dq-media-file-driver-root");
        let fingerprint = kinewright_core::MediaSourceFingerprint {
            content_sha256: Some(crate::sha256::sha256_file(source.path()).unwrap()),
            byte_len: Some(std::fs::metadata(source.path()).unwrap().len()),
        };
        let target = ProfileTarget {
            cache: SoundProfileCache::new(data.root()).unwrap(),
            identity: ProfileIdentity::new(&fingerprint, 0).unwrap(),
        };
        let mut backend = RecordedAudio {
            identity: Identity::english(),
            fed: Vec::new(),
            finished: false,
        };
        let mut target = Some(target);
        let mut progress = |_| {};
        let (_, clock) = drive_file(
            &mut backend,
            source.path(),
            1600,
            &ExportCancellation::default(),
            None,
            &mut target,
            None,
            &mut progress,
        )
        .unwrap();
        let clock = clock.unwrap();
        assert_eq!(clock.runs.len(), 1);
        assert_eq!(clock.runs[0].stream, 0..4_800);
        assert_eq!(clock.runs[0].start, 0);
        assert_eq!(backend.fed, samples[..1600], "DQ_MEDIA_ASR_PCM_AND_BOUND");
        assert!(
            backend.finished,
            "recognizer must finish before cache publication"
        );
        let cache = SoundProfileCache::new(data.root()).unwrap();
        let measured = cache
            .load(&ProfileIdentity::new(&fingerprint, 0).unwrap())
            .unwrap();
        let Some(SoundMeasurement::Measured { profile }) = measured else {
            panic!("DQ_MEDIA_FILE_JOB_PROFILE_PUBLICATION")
        };
        assert_eq!(
            profile.duration_micros(),
            200_000,
            "DQ_MEDIA_PROFILE_WHOLE_SOURCE"
        );
        assert_eq!(profile.len(), 20);
    }
}
