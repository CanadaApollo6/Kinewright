use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use kinewright_core::{AssetId, Document, Operation, ProbeEvent, ProbeObserver};
use kinewright_media::SessionMedia;

use crate::{ingest, relink};

type Imported = Result<Vec<Operation>, String>;

#[derive(Clone, Default)]
struct Cancel(Arc<AtomicBool>);

impl ProbeObserver for Cancel {
    fn observe(&self, _: ProbeEvent) -> bool {
        !self.cancelled()
    }

    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn interrupt_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.0.clone())
    }
}

pub(super) struct Import {
    task: JoinHandle<Imported>,
    cancel: Cancel,
}

impl Import {
    pub fn begin(
        media: Arc<SessionMedia>,
        doc: Arc<Document>,
        paths: Vec<PathBuf>,
    ) -> Result<Self, String> {
        let cancel = Cancel::default();
        let observer = cancel.clone();
        let task = thread::Builder::new()
            .name("footage".into())
            .spawn(move || ingest::plan(&doc, &paths, media.as_ref(), &observer))
            .map_err(|e| e.to_string())?;
        Ok(Self { task, cancel })
    }

    pub fn relink(
        media: Arc<SessionMedia>,
        doc: Arc<Document>,
        asset: AssetId,
        path: PathBuf,
    ) -> Result<Self, String> {
        let cancel = Cancel::default();
        let observer = cancel.clone();
        let task = thread::Builder::new()
            .name("relink".into())
            .spawn(move || relink::plan(&doc, asset, &path, media.as_ref(), &observer))
            .map_err(|e| e.to_string())?;
        Ok(Self { task, cancel })
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn cancel(&self) {
        self.cancel.0.store(true, Ordering::Release);
    }

    pub fn finish(self) -> Option<Imported> {
        let result = self
            .task
            .join()
            .unwrap_or_else(|_| Err("Could not read the footage".into()));
        (!self.cancel.cancelled()).then_some(result)
    }
}

#[test]
fn cancellation_wins_even_when_the_probe_has_already_finished() {
    let import = Import {
        task: thread::spawn(|| Ok(Vec::new())),
        cancel: Cancel::default(),
    };
    while !import.finished() {
        thread::yield_now();
    }
    let observer = import.cancel.clone();
    let flag = observer.interrupt_flag().unwrap();
    assert!(!observer.cancelled());
    import.cancel();
    assert!(flag.load(Ordering::Acquire));
    assert!(observer.cancelled());
    assert!(import.finish().is_none());
}
