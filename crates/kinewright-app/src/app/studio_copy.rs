//! Open an ordinary project in Studio as a separate, unsaved copy.
//!
//! The ordinary tab keeps its file, history, sidecar and recovery journal.
//! Nothing here writes beside the original project.
use super::KinewrightApp;
use crate::{ja1_attachment::Ja1Attachment, project::ProjectSession};
use kinewright_project::{
    SidecarMode,
    bundle::BundleWriteAdmission,
    editing_session::{OrdinaryCopy, OrdinaryCopyError},
    same_project_file,
    storage_budget::StorageLimits,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

/// One copy in preparation. Hashing and probing media stays off the UI thread.
pub(crate) struct StudioCopyJob {
    /// The tab the person asked from. It takes no part in the copy.
    session: u64,
    origin: PathBuf,
    name: String,
    worker: JoinHandle<Result<OrdinaryCopy, OrdinaryCopyError>>,
}

impl ProjectSession {
    /// Whether turning on Studio makes a copy, because this tab edits an
    /// ordinary project file.
    pub(crate) fn opens_as_studio_copy(&self) -> bool {
        self.project_path.is_some()
            && !self.is_owned()
            && self.ja1_activation.is_none()
            // Studio revokes this grant for good, so a tab that lost its
            // Studio attachment never passes for an ordinary project.
            && self.source_admission.legacy_media().is_some()
    }

    /// What the person is looking at until the copy has its own file.
    pub(crate) fn studio_copy_note(&self) -> Option<String> {
        let origin = self
            .studio_copy_of
            .as_deref()
            .filter(|_| self.project_path.is_none())?;
        Some(format!(
            "This is a separate Studio copy of {}. Save it as a new file. The original stays as it is, with its Undo history and incidents.",
            origin.display()
        ))
    }
}

impl KinewrightApp {
    pub(super) fn begin_studio_copy(&mut self) {
        let Some(origin) = self.focused().project_path.clone() else {
            return;
        };
        if let Some(index) = self.projects.iter().position(|project| {
            project
                .studio_copy_of
                .as_deref()
                .is_some_and(|copied| same_project_file(copied, &origin))
        }) {
            self.focus_project(index);
            self.status = format!(
                "A Studio copy of {} is already open. Close it first to copy the current edit again.",
                origin.display()
            );
            return;
        }
        if self.studio_copy.is_some() {
            self.status = "A Studio copy is already being prepared.".into();
            return;
        }
        if !self.focused().opens_as_studio_copy() {
            self.status =
                "This tab lost its Studio attachment. Close it and open the project again.".into();
            return;
        }
        match self.spawn_studio_copy(origin.clone()) {
            Ok(job) => {
                self.studio_copy = Some(job);
                self.status = format!(
                    "Copying {} and its media for Studio. You can keep editing the original.",
                    origin.display()
                );
            }
            Err(error) => self.refuse_studio_copy(&origin, &error),
        }
    }

    fn spawn_studio_copy(&self, origin: PathBuf) -> Result<StudioCopyJob, String> {
        use kinewright_project::operation_history::{CreationKind, CreationSizing};

        let session = self.focused();
        session
            .source_admission
            .require_supported()
            .map_err(|error| error.to_string())?;
        session
            .document
            .validate()
            .map_err(|error| error.to_string())?;
        if let Some(look) = session.document.lut_assets.iter().find(|look| {
            matches!(
                look.source,
                kinewright_core::LutAssetSource::Imported { .. }
            )
        }) {
            return Err(format!(
                "Studio cannot export or recover the imported look “{}”. Keep editing this project in the ordinary editor.",
                look.title
            ));
        }
        // Ordinary histories have a fixed reservation. Check room for the tab
        // and a save snapshot before the worker starts copying media.
        session
            .core
            .history_pool()
            .admit_sized(CreationSizing {
                kind: CreationKind::Ordinary,
                baseline_live: 0,
                baseline_owners: 0,
                initial_batch: kinewright_core::undo::Charge::default(),
            })
            .and_then(|tab| tab.capture())
            .map_err(|error| error.to_string())?;
        let parent = crate::recovery::directory().map_err(|error| error.to_string())?;
        // The live edit, saved or not.
        let document = Arc::clone(&session.document);
        let looks = session.lut_store.clone();
        let worker = std::thread::Builder::new()
            .name("kinewright-studio-copy".into())
            .spawn(move || {
                OrdinaryCopy::prepare(&parent, document, looks.as_ref(), StorageLimits::default())
            })
            .map_err(|error| error.to_string())?;
        Ok(StudioCopyJob {
            session: session.id,
            origin,
            name: format!("{} (Studio copy)", self.project_name()),
            worker,
        })
    }

    fn refuse_studio_copy(&mut self, origin: &Path, error: &str) {
        self.status = format!(
            "Could not open {} in Studio. {error} The original is unchanged.",
            origin.display()
        );
    }

    pub(super) fn poll_studio_copy(&mut self, ctx: &eframe::egui::Context) {
        let Some(job) = &self.studio_copy else {
            return;
        };
        if !job.worker.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let job = self.studio_copy.take().expect("finished copy");
        let origin = job.origin;
        let copy = match job.worker.join() {
            Ok(Ok(copy)) => copy,
            Ok(Err(error)) => return self.refuse_studio_copy(&origin, &error.to_string()),
            Err(_) => return self.refuse_studio_copy(&origin, "The copy stopped unexpectedly."),
        };
        match self.install_studio_copy(job.name, &origin, copy) {
            Ok(index) => {
                // Do not pull the person out of another tab.
                if self.focused().id == job.session {
                    self.focus_project(index);
                    self.status = format!(
                        "Studio copy ready. Save it as a new file; {} is unchanged.",
                        origin.display()
                    );
                } else {
                    self.status = format!(
                        "The Studio copy of {} is ready in its tab.",
                        origin.display()
                    );
                }
            }
            Err(error) => self.refuse_studio_copy(&origin, &error),
        }
    }

    fn install_studio_copy(
        &mut self,
        name: String,
        origin: &Path,
        copy: OrdinaryCopy,
    ) -> Result<usize, String> {
        let mut session = self.create_project_session(
            name,
            (**copy.document()).clone(),
            BundleWriteAdmission::new_document(),
            None,
            &SidecarMode::None,
        )?;
        let attachment = match copy.open(&session.core).and_then(Ja1Attachment::new) {
            Ok(attachment) => attachment,
            Err(error) => {
                session.recovery.close_legacy(true);
                let prepared = session.request_close("The Studio copy could not open");
                let revision = session.revision;
                session.finish_close(prepared, Some(revision));
                self.retirement.project(session);
                return Err(error.to_string());
            }
        };
        // The original tab may be discarded or edited further before this copy
        // is saved. Only its file covers the copied edit, and only when equal.
        let on_disk = super::inspect_project_document(origin)
            .is_ok_and(|(document, ..)| document == *session.document);
        if on_disk {
            session.recovery.close_legacy(true);
        } else {
            session.recovery.hold_for_studio_copy();
        }
        session.studio_copy_of = Some(origin.to_path_buf());
        session.studio.mode = crate::studio::Mode::Studio;
        session.retire_legacy_agent_threads("Studio host attachment", &mut self.retirement);
        let grant = session.source_admission.legacy_media();
        session.source_admission.revoke_legacy_media();
        self.projects.push(session);
        let index = self.projects.len() - 1;
        if let Some(grant) = grant.filter(|grant| !grant.is_quiescent()) {
            self.projects[index].ja1_activation = Some((grant, attachment));
        } else {
            self.finish_ja1_activation(index, attachment);
        }
        Ok(index)
    }

    /// Why a Studio copy may not save to `path`: it would replace its original.
    pub(super) fn studio_copy_save_refusal(&self, path: &Path) -> Option<String> {
        let origin = self.focused().studio_copy_of.as_deref()?;
        same_project_file(origin, path).then(|| {
            format!(
                "{} is the original of this Studio copy. Choose another file name.",
                origin.display()
            )
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "studio_copy_tests.rs"]
mod tests;
