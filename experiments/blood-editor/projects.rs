use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    MUTED_GAIN, Player, Timeline, ingest, project_name,
    timeline::{self, Pending},
};
use kinewright_core::{Analysis, Document, Playback};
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
    pending: Option<std::vec::IntoIter<Pending>>,
    directory: Result<PathBuf, String>,
    current: Arc<Document>,
    next_check: Instant,
}

impl Draft {
    pub fn new(timeline: &Timeline) -> Self {
        Self {
            pending: None,
            directory: timeline::recovery_directory(),
            current: timeline.root_document().clone(),
            next_check: Instant::now() + Duration::from_secs(2),
        }
    }
}

impl Player {
    pub fn has_recovery(&mut self) -> bool {
        if self.job.is_some() || self.timeline.dirty() {
            return false;
        }
        let Ok(dir) = &self.draft.directory else {
            return false;
        };
        let drafts = self.draft.pending.get_or_insert_with(|| {
            timeline::pending(dir, self.timeline.path())
                .unwrap_or_else(|error| {
                    eprintln!("Recovery failed: {error}");
                    Vec::new()
                })
                .into_iter()
        });
        drafts.len() > 0
    }

    pub fn autosave(&mut self) -> u64 {
        let now = Instant::now();
        if now < self.draft.next_check || self.draft.pending.as_ref().is_some_and(|d| d.len() > 0) {
            return 0;
        }
        self.draft.next_check = now + Duration::from_secs(2);
        if Arc::ptr_eq(&self.draft.current, self.timeline.root_document()) {
            return 0;
        }
        let result = match &self.draft.directory {
            Ok(dir) => self.timeline.autosave(dir),
            Err(error) => Err(error.clone()),
        };
        match result {
            Ok(wrote) => {
                self.draft.current = self.timeline.root_document().clone();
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

    pub fn recover(&mut self, choice: u64) -> u64 {
        let Some(drafts) = self.draft.pending.as_mut() else {
            return 0;
        };
        if choice == 0 {
            *drafts = Default::default();
            return 1;
        }
        let Some(work) = drafts.next() else {
            return 0;
        };
        let result = match choice {
            1 => work.restore().and_then(|next| self.replace_project(next)),
            2 => work.discard(),
            _ => return 0,
        };
        match result {
            Ok(()) => 1,
            Err(error) => {
                eprintln!("Recovery failed: {error}");
                self.notice = if choice == 1 {
                    "Could not open the draft"
                } else {
                    "Could not discard the draft"
                }
                .into();
                0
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
        self.cameras = Default::default();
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
        self.engine.retire_media(&self.media_grant);
        self.media = self
            .engine
            .legacy_media(grant.clone(), next.document().clone());
        self.media_grant = grant;
        self.frames = self.media.frames();
        self.events = self.media.events();
        self.visuals = self.media.visual_asset_results();
        self.timeline = next;
        self.reset_project();
        Ok(())
    }
}
