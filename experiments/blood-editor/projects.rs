use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    MUTED_GAIN, Player, Timeline, ingest, project_name,
    timeline::{self, Pending},
};
use kinewright_core::{Document, Playback};
use kinewright_project::bundle::BundleWriteAdmission;

pub(super) fn fresh() -> Timeline {
    Timeline::new(
        BundleWriteAdmission::new_document(),
        Arc::new(ingest::project()),
    )
}

pub(super) fn name(timeline: &Timeline) -> String {
    timeline
        .path()
        .map_or_else(|| "Untitled".into(), project_name)
}

pub(super) struct Draft {
    pending: Option<Pending>,
    directory: Result<PathBuf, String>,
    current: Arc<Document>,
    next_check: Instant,
}

impl Draft {
    pub fn new(timeline: &Timeline) -> Self {
        Self {
            pending: None,
            directory: timeline::recovery_directory(),
            current: timeline.document().clone(),
            next_check: Instant::now() + Duration::from_secs(2),
        }
    }
}

impl Player {
    pub fn has_recovery(&mut self) -> bool {
        if self.job.is_some() || self.timeline.dirty() {
            return false;
        }
        if self.draft.pending.is_none() {
            let Ok(dir) = &self.draft.directory else {
                return false;
            };
            match timeline::pending(dir, self.timeline.path()) {
                Ok(work) => self.draft.pending = work.into_iter().next(),
                Err(error) => eprintln!("Recovery failed: {error}"),
            }
        }
        self.draft.pending.is_some()
    }

    pub fn autosave(&mut self) -> u64 {
        let now = Instant::now();
        if now < self.draft.next_check || self.draft.pending.is_some() {
            return 0;
        }
        self.draft.next_check = now + Duration::from_secs(2);
        if Arc::ptr_eq(&self.draft.current, self.timeline.document()) {
            return 0;
        }
        let result = match &self.draft.directory {
            Ok(dir) => self.timeline.autosave(dir),
            Err(error) => Err(error.clone()),
        };
        match result {
            Ok(wrote) => {
                self.draft.current = self.timeline.document().clone();
                u64::from(wrote)
            }
            Err(error) => {
                self.file_error("Autosave failed", error);
                2
            }
        }
    }

    pub fn discard(&mut self) -> u64 {
        match self.timeline.discard_recovery() {
            Ok(()) => 1,
            Err(error) => self.file_error("Discard failed", error),
        }
    }

    pub fn recover(&mut self, restore: bool) -> u64 {
        let Some(work) = self.draft.pending.take() else {
            return 0;
        };
        let result = if restore {
            work.restore().and_then(|next| self.replace_project(next))
        } else {
            work.discard()
        };
        match result {
            Ok(()) => 1,
            Err(error) => {
                self.has_recovery();
                self.file_error("Recovery failed", error)
            }
        }
    }

    fn pause_for_dialog(&mut self) {
        if self.playing {
            self.seek(self.position);
        }
    }

    pub fn save(&mut self, choose: bool) -> u64 {
        if self.job.is_some() {
            return 0;
        }
        let result = if choose || self.timeline.needs_path() {
            self.pause_for_dialog();
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save project")
                .set_file_name(format!("{}.kinewright", self.name))
                .add_filter("Project", &["kinewright"]);
            if let Some(folder) = self.timeline.path().and_then(|p| p.parent()) {
                dialog = dialog.set_directory(folder);
            }
            let Some(mut path) = dialog.save_file() else {
                return 2;
            };
            if path.extension().is_none_or(|ext| ext != "kinewright") {
                path.add_extension("kinewright");
            }
            self.timeline.save_as(&path)
        } else {
            self.timeline.save()
        };
        match result {
            Ok(()) => {
                self.name = name(&self.timeline);
                self.draft = Draft::new(&self.timeline);
                if let Some(path) = self.timeline.path() {
                    eprintln!("Saved {}", path.display());
                }
                self.notice = format!("Saved {}", self.name);
                1
            }
            Err(error) => self.file_error("Save failed", error),
        }
    }

    fn file_error(&mut self, action: &str, error: String) -> u64 {
        self.notice = format!("{action}: {error}");
        eprintln!("{}", self.notice);
        0
    }

    fn reset_project(&mut self) {
        self.name = name(&self.timeline);
        self.source = None;
        self.waves.reset();
        self.notice.clear();
        self.last_audio_retry = None;
        self.draft = Draft::new(&self.timeline);
        self.media.set_monitor_gain_tenth_db(MUTED_GAIN);
        self.switch_view(0);
        eprintln!(
            "Opened {} ({} frames, {} tracks, {} clips)",
            self.name,
            self.timeline.document().duration.0,
            self.timeline.document().tracks.len(),
            self.timeline.segments.len()
        );
    }

    pub fn switch_project(&mut self, new: bool) -> u64 {
        if self.job.is_some() {
            return 0;
        }
        self.pause_for_dialog();
        let next = if new {
            fresh()
        } else {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Open project")
                .add_filter("Project", &["kinewright"])
                .pick_file()
            else {
                return 2;
            };
            match Timeline::open(&path) {
                Ok(timeline) => timeline,
                Err(error) => return self.file_error("Open failed", error),
            }
        };
        match self.replace_project(next) {
            Ok(()) => 1,
            Err(error) => self.file_error("Open failed", error),
        }
    }

    fn replace_project(&mut self, next: Timeline) -> Result<(), String> {
        let grant = next.media_grant()?;
        self.timeline.discard_recovery()?;
        self.media = self.engine.legacy_media(grant, next.document().clone());
        self.timeline = next;
        self.reset_project();
        Ok(())
    }
}
