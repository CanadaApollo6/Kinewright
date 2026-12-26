//! The one tool a mask or key card can hold open in the Program viewer.
//!
//! The choice belongs to the project, so it lives in its session. Cards read
//! it from [`Shown`], which the inspector publishes before it draws them, and
//! ask for a change through [`InspectorEdits`].

use std::sync::Arc;

use eframe::egui;
use kinewright_core::{Clip, Document, Effect, EffectId, JournalCommand, Operation};

use crate::{
    app::KinewrightApp, inspector_ui::InspectorEdits, matte_overlay_ui::MatteTarget,
    project::ProjectSession,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolKind {
    /// Drag the windows of a mask on the picture.
    Handles,
    /// See what a mask or key lets through, white for all of it.
    Matte,
    /// Click the picture to take a key's colour from it.
    Pick,
}

impl ToolKind {
    const fn works_on(self, effect: &str) -> bool {
        match effect.as_bytes() {
            b"mask" => matches!(self, Self::Handles | Self::Matte),
            b"chroma_key" => matches!(self, Self::Pick | Self::Matte),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerTool {
    pub(crate) target: MatteTarget,
    pub(crate) kind: ToolKind,
}

fn clip_at(document: &Document, target: MatteTarget) -> Option<&Clip> {
    let timeline = document.timeline_of_clip(target.clip)?;
    let mut timelines = document.timelines();
    let tracks = timelines.find(|candidate| candidate.id == timeline)?.tracks;
    (tracks.iter().flat_map(|track| &track.clips)).find(|clip| clip.id == target.clip)
}

/// The effect a number names in a project, in whichever shot its clip is.
fn effect_at(document: &Document, target: MatteTarget) -> Option<&Effect> {
    let mut effects = clip_at(document, target)?.effects.iter();
    effects.find(|effect| effect.id == target.effect)
}

fn only_sets_values(operation: &Operation) -> bool {
    matches!(
        operation.edit(),
        Operation::SetEffectParam { .. }
            | Operation::SetEffectKeyframes { .. }
            | Operation::UpsertEffectKeyframe { .. }
            | Operation::RemoveEffectKeyframe { .. }
            | Operation::ClearEffectKeyframes { .. }
    )
}

fn operations(command: &JournalCommand) -> &[Operation] {
    match command {
        JournalCommand::Do(operation) => std::slice::from_ref(operation),
        JournalCommand::DoBatch(operations)
        | JournalCommand::DoBatchCoalesced { operations, .. } => operations,
        JournalCommand::Undo | JournalCommand::Redo => &[],
    }
}

/// The effects one edit took away while it gave their numbers to others.
fn swapped_effects(operations: &[Operation]) -> impl Iterator<Item = MatteTarget> {
    let mut removed = Vec::new();
    operations.iter().filter_map(move |operation| {
        let (Operation::AddEffect { clip, effect } | Operation::InsertEffect { clip, effect, .. }) =
            operation.edit()
        else {
            if let Operation::RemoveEffect { clip, effect } = operation.edit() {
                removed.push(MatteTarget::new(*clip, *effect));
            }
            return None;
        };
        let target = MatteTarget::new(*clip, effect.id);
        removed.contains(&target).then_some(target)
    })
}

/// Whether the effect was gone at some point of one edit. Numbers are given out
/// again once they are free, so the project after it can hold another effect
/// with the same one, on a clip with the same number even.
fn gone_on_the_way(operations: &[Operation], before: &Document, target: MatteTarget) -> bool {
    if operations.len() < 2 || operations.iter().all(only_sets_values) {
        return false;
    }
    let mut document = before.clone();
    operations.iter().any(|operation| {
        operation.apply(&mut document).is_err() || effect_at(&document, target).is_none()
    })
}

/// Whether two projects hold different clips under one number.
fn other_clip(before: &Document, after: &Document, target: MatteTarget) -> bool {
    let source = |document| {
        clip_at(document, target).map(|clip| (clip.asset, std::mem::discriminant(&clip.content)))
    };
    source(before) != source(after)
}

impl ProjectSession {
    /// Close the open tool when its clip or effect is gone, or is not one that
    /// the tool works on.
    pub(crate) fn keep_fitting_tool(&mut self) {
        let document = &self.document;
        self.viewer_tool = self.viewer_tool.filter(|tool| {
            effect_at(document, tool.target).is_some_and(|effect| tool.kind.works_on(&effect.name))
        });
    }
}

/// What a card asks of the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolChoice {
    Open(ViewerTool),
    Close,
}

/// What the cards of one frame need to know about the viewer and the project.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shown {
    pub(crate) tool: Option<ViewerTool>,
    /// The window whose handles are drawn and whose values a card shows.
    pub(crate) window: usize,
    /// The effects with a window that follows a saved track.
    pub(crate) linked: Vec<EffectId>,
}

impl Shown {
    pub(crate) fn publish(self, ctx: &egui::Context) {
        ctx.data_mut(|data| data.insert_temp(egui::Id::new("viewer-tool-shown"), self));
    }

    pub(crate) fn read(ctx: &egui::Context) -> Self {
        ctx.data(|data| data.get_temp(egui::Id::new("viewer-tool-shown")))
            .unwrap_or_default()
    }
}

/// The toggles for one card's tools. The chosen one stays open while the card
/// is on screen.
pub(crate) fn toggles(
    ui: &mut egui::Ui,
    target: MatteTarget,
    kinds: &[(ToolKind, &str)],
    pending: &mut InspectorEdits,
) {
    let open = Shown::read(ui.ctx())
        .tool
        .filter(|tool| tool.target == target && kinds.iter().any(|(kind, _)| *kind == tool.kind));
    for (kind, label) in kinds {
        let tool = ViewerTool {
            target,
            kind: *kind,
        };
        let toggle = ui.selectable_label(open == Some(tool), *label);
        crate::mixer_ui::record_strip_rect("viewer_tool", toggle.rect);
        if toggle.clicked() {
            // The viewer is drawn before the cards: it follows one frame on.
            ui.ctx().request_repaint();
            pending.choose_viewer_tool(if open == Some(tool) {
                ToolChoice::Close
            } else {
                ToolChoice::Open(tool)
            });
        }
    }
    if let Some(tool) = open {
        pending.report_viewer_tool(tool);
    }
}

impl KinewrightApp {
    pub(crate) fn publish_viewer_tool(&self, ctx: &egui::Context, clip: &Clip) {
        let session = self.focused();
        let document: &Document = session.view();
        let linked = (clip.effects.iter())
            .filter(|effect| document.has_linked_windows(clip.id, effect.id))
            .map(|effect| effect.id)
            .collect();
        Shown {
            tool: session.viewer_tool,
            window: self.matte_overlay.selected_window(usize::MAX).unwrap_or(0),
            linked,
        }
        .publish(ctx);
    }

    /// Take a card's choice of tool, and keep the open one open while its card
    /// is drawn.
    pub(crate) fn follow_viewer_tool(&mut self, edits: &InspectorEdits) {
        // A card reports the tool it drew, which a choice in the same frame
        // has already replaced.
        let shown = match edits.viewer_tool_choice() {
            Some(ToolChoice::Open(tool)) => Some(tool),
            Some(ToolChoice::Close) => {
                self.matte_overlay.close_clip_tool();
                None
            }
            None => {
                if let Some(tool) = edits.viewer_tool_report() {
                    self.matte_overlay.report_clip_tool(tool.target, tool.kind);
                }
                return;
            }
        };
        self.focused_mut().viewer_tool = shown;
        if let Some(tool) = shown {
            self.matte_overlay.report_clip_tool(tool.target, tool.kind);
        }
    }

    /// After an edit, an undo or a redo: a tool or a drag never passes from the
    /// effect it was opened on to another one with the same number.
    pub(crate) fn settle_viewer_tool(
        &mut self,
        project_index: usize,
        before: &Document,
        command: Option<&JournalCommand>,
    ) {
        let session = &mut self.projects[project_index];
        let after = Arc::clone(&session.document);
        let edits = command.map_or(&[][..], operations);
        let undone = matches!(command, Some(JournalCommand::Undo | JournalCommand::Redo));
        for target in swapped_effects(edits) {
            // Undoing and redoing this edit swaps the two effects again.
            if !session.swapped_effects.contains(&target) {
                session.swapped_effects.push(target);
            }
        }
        let swapped = &session.swapped_effects;
        let another = |target: MatteTarget| {
            effect_at(&after, target).is_none()
                || if undone {
                    swapped.contains(&target) || other_clip(before, &after, target)
                } else {
                    gone_on_the_way(edits, before, target)
                }
        };
        session.viewer_tool = session.viewer_tool.filter(|tool| !another(tool.target));
        let drag = (self.matte_overlay.drag()).filter(|drag| drag.session_id == session.id);
        if drag.is_some_and(|drag| another(drag.target)) {
            self.matte_overlay.end_drag();
        }
        if self.projects[project_index].viewer_tool.is_none()
            && project_index == self.focused_project
        {
            self.matte_overlay.close_clip_tool();
        }
    }

    /// Show the tool of the project that just took the focus. Nothing the
    /// viewer held for the one before it carries over.
    pub(crate) fn show_project_tool(&mut self) {
        self.matte_overlay.leave_project();
        if let Some(tool) = self.focused().viewer_tool {
            self.matte_overlay.report_clip_tool(tool.target, tool.kind);
        }
    }
}
