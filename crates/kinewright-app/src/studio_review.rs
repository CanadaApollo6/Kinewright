use eframe::egui;
use kinewright_core::output_review::SealedReviewOutcome;
use kinewright_project::{
    review_job::{
        ReviewAnnotationFields, ReviewControl, ReviewPhase, ReviewReceipt, ReviewStatus,
        delivery::{SealedSaveStatus, describe_exception, outcome_label, save_action_label},
    },
    studio_records::SnapshotKey,
};

use crate::ja1_attachment::Action;
use crate::studio_review_ranges::{self, ReviewPlace};

pub(crate) struct ReviewRefresh(pub(crate) Option<ReviewStatus>);

/// Refresh review while no writer host holds the project.
pub(crate) const NO_HOST_REFRESH: &str =
    "Output reviews run while the writer host holds the saved project; showing the stored review.";

/// A review control and the version selected when it was sent; the reply
/// reloads that version's details, so a new receipt shows.
pub(crate) struct ReviewAction {
    pub(crate) control: ReviewControl,
    pub(crate) version: Option<SnapshotKey>,
}

/// What the panel shows for the selected version.
struct ReviewView<'a> {
    receipt: Option<(&'static str, Vec<String>)>,
    /// The selected version's own receipt, which a save names exactly.
    sealed: Option<&'a ReviewReceipt>,
    saved: Option<&'a ReviewAnnotationFields>,
    /// The details are the selected version's own.
    current: bool,
}

impl<'a> ReviewView<'a> {
    fn new(
        details: Option<&'a crate::ja1_attachment::EditorialDetails>,
        selected: Option<&SnapshotKey>,
    ) -> Self {
        let mut view = Self::of(
            details.and_then(|details| details.version.as_ref()),
            details
                .and_then(|details| details.receipt.as_ref())
                .map(|receipt| (&receipt.key.snapshot, &receipt.outcome)),
            details.and_then(|details| details.annotations.as_ref()),
            selected,
        );
        view.sealed = details
            .and_then(|details| details.receipt.as_ref())
            .filter(|receipt| view.receipt.is_some() && Some(&receipt.key.snapshot) == selected);
        view
    }

    fn of(
        read: Option<&SnapshotKey>,
        sealed: Option<(&SnapshotKey, &SealedReviewOutcome)>,
        saved: Option<&'a ReviewAnnotationFields>,
        selected: Option<&SnapshotKey>,
    ) -> Self {
        // Details read for another version say nothing about this one.
        let current = read.is_some() && read == selected;
        Self {
            receipt: sealed
                .filter(|_| current)
                .and_then(|(snapshot, outcome)| receipt_lines(snapshot, outcome, selected)),
            sealed: None,
            saved: saved.filter(|_| current),
            current,
        }
    }
}

#[derive(Default)]
pub(crate) struct OutputReview {
    status: Option<ReviewStatus>,
    annotation_drafts: Vec<AnnotationDraft>,
    /// The last save status the host reported, for `save_project`.
    save_status: Option<SealedSaveStatus>,
    /// Why the last save or stop was refused, in the host's words.
    save_notice: Option<String>,
    /// The project the save line belongs to.
    save_project: Option<kinewright_project::bundle_records::ProjectId>,
    /// Where the person asked to be taken, until the app goes there.
    place: Option<ReviewPlace>,
    /// Why the app could not go to the last one.
    place_note: Option<PlaceNote>,
}

struct PlaceNote {
    text: String,
    /// The versions on show when it was written: it is about one of them.
    versions: ShownVersions,
}

/// The selected version and the one whose review runs or waits.
type ShownVersions = [Option<SnapshotKey>; 2];

struct AnnotationDraft {
    version: SnapshotKey,
    sourced_elements: String,
    text_cards: String,
    intended_pauses: String,
    error: Option<String>,
    state: DraftState,
}

#[derive(PartialEq, Eq)]
enum DraftState {
    Clean,
    Edited,
    Submitted,
}

impl AnnotationDraft {
    fn load(version: &SnapshotKey, saved: Option<&ReviewAnnotationFields>) -> Self {
        Self {
            version: version.clone(),
            sourced_elements: json_array(saved.map(|saved| &saved.sourced_elements)),
            text_cards: json_array(saved.map(|saved| &saved.text_cards)),
            intended_pauses: json_array(saved.map(|saved| &saved.intended_pauses)),
            error: None,
            state: DraftState::Clean,
        }
    }

    fn show(&mut self, ui: &mut egui::Ui) -> Option<ReviewControl> {
        let version = &self.version;
        let editor_id = ui.make_persistent_id((
            "review annotation",
            &version.project,
            &version.version,
            &version.head,
            &version.document_hash,
            &version.input_manifest_ref.sha256,
        ));
        ui.label("Sourced clip IDs, as a JSON array");
        let sourced_changed = ui
            .add(
                egui::TextEdit::singleline(&mut self.sourced_elements)
                    .id(editor_id.with("sources")),
            )
            .changed();
        ui.label("Card clip IDs, as a JSON array");
        let cards_changed = ui
            .add(egui::TextEdit::singleline(&mut self.text_cards).id(editor_id.with("cards")))
            .changed();
        ui.label("Intended holds in project frames, e.g. [{\"start\":24,\"end\":48}]");
        let pauses_changed = ui
            .add(egui::TextEdit::singleline(&mut self.intended_pauses).id(editor_id.with("holds")))
            .changed();
        if sourced_changed || cards_changed || pauses_changed {
            self.state = DraftState::Edited;
        }
        if ui.button("Save annotations for this version").clicked() {
            match self.fields() {
                Ok(fields) => {
                    self.error = None;
                    self.state = DraftState::Submitted;
                    return Some(ReviewControl::Annotate {
                        snapshot: self.version.clone(),
                        fields,
                    });
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        if let Some(error) = &self.error {
            ui.label(error);
        }
        None
    }

    fn fields(&self) -> Result<ReviewAnnotationFields, serde_json::Error> {
        Ok(ReviewAnnotationFields {
            sourced_elements: serde_json::from_str(&self.sourced_elements)?,
            text_cards: serde_json::from_str(&self.text_cards)?,
            intended_pauses: serde_json::from_str(&self.intended_pauses)?,
        })
    }

    fn confirmed(&self, saved: Option<&ReviewAnnotationFields>) -> bool {
        self.state == DraftState::Submitted
            && saved.is_some_and(|saved| {
                self.fields().is_ok_and(|fields| {
                    saved.sourced_elements == fields.sourced_elements
                        && saved.text_cards == fields.text_cards
                        && saved.intended_pauses == fields.intended_pauses
                })
            })
    }
}

impl OutputReview {
    pub(crate) fn refresh(
        &mut self,
        reply: Option<ReviewRefresh>,
        project: Option<&kinewright_project::bundle_records::ProjectId>,
        save_notice: Option<String>,
    ) {
        if let Some(ReviewRefresh(status)) = reply {
            self.status = status;
        }
        // The save line of a project no longer shown goes with it.
        if self.save_project.as_ref() != project {
            self.save_project = project.cloned();
            self.save_status = None;
            self.save_notice = None;
            self.place_note = None;
        }
        if save_notice.is_some() {
            self.save_notice = save_notice;
        }
        if self
            .status
            .as_ref()
            .is_some_and(|status| Some(&status.token.project) != project)
        {
            self.status = None;
        }
    }

    /// The place whose "Show" was clicked, once.
    pub(crate) fn take_place(&mut self) -> Option<ReviewPlace> {
        self.place.take()
    }

    /// Say why the app stayed, until another version or project is on show.
    pub(crate) fn note_place(&mut self, text: String, selected: Option<&SnapshotKey>) {
        let versions = self.shown_versions(selected);
        self.place_note = Some(PlaceNote { text, versions });
    }

    pub(crate) fn clear_place_note(&mut self) {
        self.place_note = None;
    }

    fn shown_versions(&self, selected: Option<&SnapshotKey>) -> ShownVersions {
        let reviewed = self.status.as_ref().map(|it| it.token.snapshot.clone());
        [selected.cloned(), reviewed]
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        details: Option<&crate::ja1_attachment::EditorialDetails>,
        selected: Option<&SnapshotKey>,
        save_status: Option<SealedSaveStatus>,
    ) -> Option<Action> {
        if save_status.is_some() {
            self.save_status = save_status;
        }
        let versions = self.shown_versions(selected);
        self.place_note.take_if(|note| note.versions != versions);
        let version = selected;
        let view = ReviewView::new(details, selected);
        ui.separator();
        ui.strong("Output review");
        let mut control = ui
            .button("Refresh review")
            .clicked()
            .then_some(ReviewControl::Status);
        if let Some(status) = &self.status {
            let label = if status.stop_pending {
                "Stop pending"
            } else {
                match &status.phase {
                    ReviewPhase::Queued => "Queued",
                    ReviewPhase::Encoding => "Encoding",
                    ReviewPhase::Checking(_) => "Artifact ready for checks",
                    ReviewPhase::ReadyToSeal { .. } => "Ready to seal",
                    ReviewPhase::Paused { .. } => "Paused",
                    ReviewPhase::Stopping => "Stopping",
                    ReviewPhase::Stopped => "Stopped",
                }
            };
            ui.label(format!(
                "{label} · {}",
                status.token.snapshot.version.as_str()
            ));
            if let ReviewPhase::Paused {
                reason, findings, ..
            } = &status.phase
            {
                ui.label(reason);
                for finding in findings {
                    self.place =
                        studio_review_ranges::show_finding(ui, finding).or(self.place.take());
                }
            }
            let ranges = studio_review_ranges::of_phase(&status.phase);
            self.place = studio_review_ranges::show_ranges(ui, &ranges).or(self.place.take());
            ui.horizontal(|ui| {
                if !status.stop_pending
                    && matches!(
                        status.phase,
                        ReviewPhase::Queued | ReviewPhase::Paused { .. }
                    )
                    && ui.button("Resume review").clicked()
                {
                    control = Some(ReviewControl::Resume(status.token.clone()));
                }
                if status.phase != ReviewPhase::Stopped && ui.button("Stop review").clicked() {
                    control = Some(ReviewControl::Stop(status.token.clone()));
                }
            });
        }

        if let Some(note) = &self.place_note {
            ui.label(&note.text);
        }
        show_receipt(ui, view.receipt);
        if let Some(receipt) = view.sealed {
            ui.push_id("sealed ranges", |ui| {
                let ranges = studio_review_ranges::of_receipt(receipt);
                self.place = studio_review_ranges::show_ranges(ui, &ranges).or(self.place.take());
            });
        }
        if let Some(save) = self.show_save(ui, view.sealed) {
            control = Some(save);
        }

        if let Some(version) = version {
            if self
                .status
                .as_ref()
                .is_none_or(|status| status.phase == ReviewPhase::Stopped)
                && ui.button("Queue review of this version").clicked()
            {
                control = Some(ReviewControl::QueueDefault(version.clone()));
            }
            ui.collapsing("Review annotations", |ui| {
                if !view.current {
                    ui.label("Annotations are unavailable for this version.");
                    ui.add_enabled(
                        false,
                        egui::Button::new("Save annotations for this version"),
                    );
                    return;
                }
                if let Some(action) = self.show_annotations(ui, version, view.saved) {
                    control = Some(action);
                }
            });
        }
        control.map(|control| review_action(control, selected))
    }

    fn show_annotations(
        &mut self,
        ui: &mut egui::Ui,
        version: &SnapshotKey,
        saved: Option<&ReviewAnnotationFields>,
    ) -> Option<ReviewControl> {
        let mut draft = self
            .annotation_drafts
            .iter()
            .position(|draft| draft.version == *version)
            .map(|index| self.annotation_drafts.swap_remove(index))
            .filter(|draft| !draft.confirmed(saved))
            .unwrap_or_else(|| AnnotationDraft::load(version, saved));
        let action = draft.show(ui);
        if draft.state != DraftState::Clean && !ui.button("Discard annotation draft").clicked() {
            self.annotation_drafts.push(draft);
        }
        action
    }

    /// JA-1 S6 C2: the save action for a sealed cut, named by its own
    /// label, and the status line of a running or finished save.
    fn show_save(
        &mut self,
        ui: &mut egui::Ui,
        sealed: Option<&ReviewReceipt>,
    ) -> Option<ReviewControl> {
        let mut control = None;
        if let Some(receipt) = sealed
            && ui.button(save_action_label(&receipt.outcome)).clicked()
            && let Some(folder) = rfd::FileDialog::new().pick_folder()
        {
            control = Some(save_control(receipt, folder));
        }
        if let Some(notice) = &self.save_notice {
            ui.label(format!("Not saved: {notice}"));
        }
        match &self.save_status {
            Some(SealedSaveStatus::Saving { name }) => {
                ui.label(format!("Saving {name}…"));
                if ui.button("Stop saving").clicked() {
                    control = Some(ReviewControl::StopSave);
                }
            }
            Some(SealedSaveStatus::Saved { path }) => {
                ui.label(format!("Saved to {}", path.display()));
            }
            Some(SealedSaveStatus::Failed { reason }) => {
                ui.label(format!("Save failed: {reason}"));
            }
            None => {}
        }
        if control.is_some() {
            self.save_notice = None;
        }
        control
    }
}

fn json_array<T: serde::Serialize>(value: Option<&Vec<T>>) -> String {
    value
        .and_then(|value| serde_json::to_string(value).ok())
        .unwrap_or_else(|| "[]".into())
}

/// The save of exactly the receipt Studio shows.
fn save_control(receipt: &ReviewReceipt, folder: std::path::PathBuf) -> ReviewControl {
    ReviewControl::SaveSealed {
        snapshot: receipt.key.snapshot.clone(),
        coverage: receipt.key.profile,
        key_sha256: receipt.key_sha256.clone(),
        folder,
    }
}

fn review_action(control: ReviewControl, selected: Option<&SnapshotKey>) -> Action {
    Action::StudioReview(Box::new(ReviewAction {
        control,
        version: selected.cloned(),
    }))
}

/// The seal label of the selected version only, with what was not checked.
fn show_receipt(ui: &mut egui::Ui, receipt: Option<(&'static str, Vec<String>)>) {
    if let Some((label, not_checked)) = receipt {
        ui.strong(label);
        if !not_checked.is_empty() {
            ui.label("Not checked:");
            for line in not_checked {
                ui.label(format!("· {line}"));
            }
        }
    }
}

/// The label and the elements not checked, when the receipt is the selected
/// version's own.
fn receipt_lines(
    sealed: &SnapshotKey,
    outcome: &SealedReviewOutcome,
    selected: Option<&SnapshotKey>,
) -> Option<(&'static str, Vec<String>)> {
    if selected != Some(sealed) {
        return None;
    }
    let not_checked = match outcome {
        SealedReviewOutcome::Delivered => Vec::new(),
        SealedReviewOutcome::ReviewedFactsNotChecked { exceptions } => {
            exceptions.iter().map(describe_exception).collect()
        }
    };
    Some((outcome_label(outcome), not_checked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::output_review::{DeliveryException, EligibilityReason};
    use kinewright_project::bundle_records::{HeadId, ObjectRef, ProjectId, RecordKind};
    use kinewright_project::studio_records::VersionId;

    fn key() -> SnapshotKey {
        SnapshotKey {
            project: ProjectId::fresh().unwrap(),
            version: VersionId::fresh().unwrap(),
            head: HeadId::fresh().unwrap(),
            document_hash: "0".repeat(64),
            input_manifest_ref: ObjectRef {
                sha256: "0".repeat(64),
                byte_length: 1,
                record_kind: RecordKind::InputManifest,
            },
        }
    }

    fn click_events(at: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn label_position(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
        fn locate(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.pos + text.galley.rect.center().to_vec2())
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| locate(shape, label)),
                _ => None,
            }
        }
        for clipped in &output.shapes {
            if let Some(position) = locate(&clipped.shape, label) {
                return position;
            }
        }
        panic!("Missing UI label {label}");
    }

    #[test]
    fn astra_annotations_save_requires_selected_version_details() {
        let a = key();
        let mut b = key();
        b.project = a.project.clone();
        let details = crate::ja1_attachment::EditorialDetails {
            project: a.project.clone(),
            version: Some(a.clone()),
            audit: None,
            proposal: None,
            annotations: Some(ReviewAnnotationFields {
                sourced_elements: vec![kinewright_core::ClipId(7)],
                ..Default::default()
            }),
            receipt: None,
        };
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        let mut review = OutputReview::default();
        let mut frame = |version: &SnapshotKey, events| {
            let mut action = None;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| action = review.show(ui, Some(&details), Some(version), None),
            );
            (action, output)
        };
        let (_, output) = frame(&a, vec![]);
        let header = label_position(&output, "Review annotations");
        frame(&a, click_events(header, true));
        frame(&a, click_events(header, false));
        let (_, output) = frame(&a, vec![]);
        let save = label_position(&output, "Save annotations for this version");
        frame(&a, click_events(save, true));
        let (Some(Action::StudioReview(saved)), _) = frame(&a, click_events(save, false)) else {
            panic!("A's loaded annotations must be savable");
        };
        assert!(
            matches!(saved.control, ReviewControl::Annotate { snapshot, fields }
            if snapshot == a && fields.sourced_elements == [kinewright_core::ClipId(7)])
        );

        let (_, output) = frame(&b, vec![]);
        let save = label_position(&output, "Save annotations for this version");
        frame(&b, click_events(save, true));
        assert!(
            frame(&b, click_events(save, false)).0.is_none(),
            "failed details for B must not send A's clip IDs as B's annotations"
        );
    }

    #[test]
    fn astra_review_annotations_survive_a_version_round_trip() {
        let a = key();
        let mut b = key();
        b.project = a.project.clone();
        let details = |version: &SnapshotKey, clip| crate::ja1_attachment::EditorialDetails {
            project: version.project.clone(),
            version: Some(version.clone()),
            audit: None,
            proposal: None,
            annotations: Some(ReviewAnnotationFields {
                sourced_elements: vec![kinewright_core::ClipId(clip)],
                ..Default::default()
            }),
            receipt: None,
        };
        let a_details = details(&a, 7);
        let b_details = details(&b, 8);
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        let mut review = OutputReview::default();
        let mut frame = |details: &crate::ja1_attachment::EditorialDetails, events| {
            let mut action = None;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| action = review.show(ui, Some(details), details.version.as_ref(), None),
            );
            (action, output)
        };
        let (_, output) = frame(&a_details, vec![]);
        let header = label_position(&output, "Review annotations");
        frame(&a_details, click_events(header, true));
        frame(&a_details, click_events(header, false));
        let (_, output) = frame(&a_details, vec![]);
        let field = label_position(&output, "[7]");
        frame(&a_details, click_events(field, true));
        frame(&a_details, click_events(field, false));
        let (_, edited) = frame(
            &a_details,
            vec![
                egui::Event::Key {
                    key: egui::Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                },
                egui::Event::Paste("[42]".into()),
            ],
        );
        label_position(&edited, "[42]");
        let (_, b_output) = frame(&b_details, vec![]);
        label_position(&b_output, "[8]");
        let (_, a_output) = frame(&a_details, vec![]);
        let save = label_position(&a_output, "Save annotations for this version");
        frame(&a_details, click_events(save, true));
        let (Some(Action::StudioReview(saved)), _) = frame(&a_details, click_events(save, false))
        else {
            panic!("A's draft must be savable after returning from B");
        };
        assert!(
            matches!(saved.control, ReviewControl::Annotate { snapshot, fields }
            if snapshot == a && fields.sourced_elements == [kinewright_core::ClipId(42)]),
            "A's draft must survive a version round trip"
        );
        let (_, output) = frame(&a_details, vec![]);
        let discard = label_position(&output, "Discard annotation draft");
        frame(&a_details, click_events(discard, true));
        frame(&a_details, click_events(discard, false));
        let (_, output) = frame(&a_details, vec![]);
        label_position(&output, "[7]");
    }

    #[test]
    fn astra_review2_annotation_undo_stays_with_its_snapshot() {
        let a = key();
        let mut b = key();
        b.project = a.project.clone();
        let details = |version: &SnapshotKey, clip| crate::ja1_attachment::EditorialDetails {
            project: version.project.clone(),
            version: Some(version.clone()),
            audit: None,
            proposal: None,
            annotations: Some(ReviewAnnotationFields {
                sourced_elements: vec![kinewright_core::ClipId(clip)],
                ..Default::default()
            }),
            receipt: None,
        };
        let (a_details, b_details) = (details(&a, 7), details(&b, 8));
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        let mut review = OutputReview::default();
        let mut time = 0.0;
        let mut frame = |details: &crate::ja1_attachment::EditorialDetails, elapsed, events| {
            time += elapsed;
            let mut action = None;
            let output = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| action = review.show(ui, Some(details), details.version.as_ref(), None),
            );
            (action, output)
        };
        let command = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        let (_, output) = frame(&a_details, 0.01, vec![]);
        let open = label_position(&output, "Review annotations");
        frame(&a_details, 0.01, click_events(open, true));
        let (_, output) = frame(&a_details, 0.01, click_events(open, false));
        let field = label_position(&output, "[7]");
        frame(&a_details, 0.01, click_events(field, true));
        frame(&a_details, 0.01, click_events(field, false));
        let (_, edited) = frame(
            &a_details,
            0.01,
            vec![command(egui::Key::A), egui::Event::Paste("[42]".into())],
        );
        label_position(&edited, "[42]");
        // Let egui commit A's edited text to its undo history.
        frame(&a_details, 2.0, vec![]);
        let (_, output) = frame(&b_details, 0.01, vec![]);
        let field = label_position(&output, "[8]");
        frame(&b_details, 0.01, click_events(field, true));
        frame(&b_details, 0.01, click_events(field, false));
        let (_, output) = frame(&b_details, 0.01, vec![command(egui::Key::Z)]);
        let save = label_position(&output, "Save annotations for this version");
        frame(&b_details, 0.01, click_events(save, true));
        let (Some(Action::StudioReview(saved)), _) =
            frame(&b_details, 0.01, click_events(save, false))
        else {
            panic!("B's annotations must still be savable after Undo");
        };
        let ReviewControl::Annotate { snapshot, fields } = saved.control else {
            panic!("expected the annotation save");
        };
        assert_eq!(snapshot, b);
        assert_eq!(
            fields.sourced_elements,
            [kinewright_core::ClipId(8)],
            "Undo in B must not retrieve A's annotation"
        );
    }

    #[test]
    fn ja1_s5a_c7_studio_label_only_for_the_selected_version() {
        let sealed = key();
        let other = key();
        let facts = SealedReviewOutcome::ReviewedFactsNotChecked {
            exceptions: vec![DeliveryException::Element {
                element: kinewright_core::ClipId(2),
                reason: EligibilityReason::NumericCharacter,
            }],
        };
        assert_eq!(
            receipt_lines(&sealed, &facts, Some(&sealed)),
            Some((
                "Reviewed, facts not checked",
                vec!["Clip 2: it contains a number".to_owned()]
            ))
        );
        assert_eq!(
            receipt_lines(&sealed, &SealedReviewOutcome::Delivered, Some(&sealed)),
            Some(("Delivered", Vec::new()))
        );
        assert_eq!(
            receipt_lines(&sealed, &facts, Some(&other)),
            None,
            "C7_OTHER_VERSION"
        );
        assert_eq!(receipt_lines(&sealed, &facts, None), None, "C7_NO_VERSION");
    }

    #[test]
    fn ja1_s5a_c7_fix1_label_follows_the_person_selection() {
        let a = key();
        let b = key();
        let saved = ReviewAnnotationFields::default();
        let delivered = SealedReviewOutcome::Delivered;
        let view =
            |selected| ReviewView::of(Some(&a), Some((&a, &delivered)), Some(&saved), selected);
        // Selection A with A's details: A's label.
        let shown = view(Some(&a));
        assert_eq!(
            shown.receipt,
            Some(("Delivered", Vec::new())),
            "C7F_SELECTED_LABEL"
        );
        assert!(shown.current && shown.saved.is_some());
        // The person selects B before B's details arrive: no label, and A's
        // saved annotations are not shown as B's.
        let shown = view(Some(&b));
        assert_eq!(shown.receipt, None, "C7F_LABEL_FOLLOWS_SELECTION");
        assert!(
            !shown.current && shown.saved.is_none(),
            "C7F_STALE_DETAILS_IGNORED"
        );
        assert!(view(None).receipt.is_none());
    }

    #[test]
    fn ja1_s5a_c7_fix1_refresh_reloads_the_selected_version() {
        let b = key();
        let Action::StudioReview(review) = review_action(ReviewControl::Status, Some(&b)) else {
            panic!("C7F_REVIEW_ACTION");
        };
        assert!(matches!(review.control, ReviewControl::Status));
        assert_eq!(review.version, Some(b), "C7F_REFRESH_NAMES_THE_SELECTION");
    }

    /// JA-1 S6 C2 fix 1 (Neon F3/F4): the save line belongs to the project
    /// it was reported for, and a refusal is kept in the host's words.
    #[test]
    fn ja1_s6_c2_fix1_the_save_line_goes_with_its_project() {
        let a = key().project;
        let b = key().project;
        let mut review = OutputReview::default();
        review.refresh(None, Some(&a), None);
        review.save_status = Some(SealedSaveStatus::Saved {
            path: "/out/a-v1-delivered".into(),
        });
        review.refresh(
            None,
            Some(&a),
            Some(
                "A file or folder with that name already exists there; nothing was changed.".into(),
            ),
        );
        assert!(review.save_status.is_some(), "S6F1_SAME_PROJECT_KEEPS_IT");
        assert_eq!(
            review.save_notice.as_deref(),
            Some("A file or folder with that name already exists there; nothing was changed."),
            "S6F1_NOTICE_IN_THE_HOSTS_WORDS"
        );
        review.refresh(None, Some(&b), None);
        assert!(review.save_status.is_none(), "S6F1_SWITCH_DROPS_THE_STATUS");
        assert!(review.save_notice.is_none(), "S6F1_SWITCH_DROPS_THE_NOTICE");
        review.save_status = Some(SealedSaveStatus::Saving { name: "b".into() });
        review.refresh(None, None, None);
        assert!(review.save_status.is_none(), "S6F1_NO_PROJECT_NO_STATUS");
    }
}
