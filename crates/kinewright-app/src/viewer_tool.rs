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

/// Whether an edit, made on `base`, takes the effect away or puts another in
/// its place on the way. Numbers are given out again once they are free, so the
/// project before it and the one after it can hold two different effects, on two
/// different clips even, under the same ones.
fn gone_on_the_way(edit: &[Operation], base: &Document, target: MatteTarget) -> bool {
    if edit.iter().all(only_sets_values) {
        return false;
    }
    let Some(own) = effect_at(base, target) else {
        return true;
    };
    let mut document = base.clone();
    edit.iter().any(|operation| {
        operation.apply_to_unpublished(&mut document).is_err()
            || effect_at(&document, target).is_none_or(|effect| effect.name != own.name)
    })
}

/// Whether two projects hold the very same effect on the same clip source.
fn same_effect(before: &Document, after: &Document, target: MatteTarget) -> bool {
    let source = |document| clip_at(document, target).map(|clip| (clip.asset, &clip.content));
    source(before) == source(after) && effect_at(before, target) == effect_at(after, target)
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

    /// Close the open tool unless its effect is just as it was. For a project
    /// that was put in place of another without the edits between them.
    pub(crate) fn keep_same_tool(&mut self, before: &Document) {
        let after = &self.document;
        self.viewer_tool =
            (self.viewer_tool).filter(|tool| same_effect(before, after, tool.target));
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

    pub(crate) fn close_viewer_tool(&mut self) {
        self.focused_mut().viewer_tool = None;
        self.matte_overlay.close_clip_tool();
    }

    /// Take a card's choice of tool, and keep the open one open while its card
    /// is drawn.
    pub(crate) fn follow_viewer_tool(&mut self, edits: &InspectorEdits) {
        // A card reports the tool it drew, which a choice in the same frame
        // has already replaced.
        let shown = match edits.viewer_tool_choice() {
            Some(ToolChoice::Open(tool)) => {
                let session = self.focused_mut();
                session.shapes.stop();
                session.viewer_tool = Some(tool);
                Some(tool)
            }
            Some(ToolChoice::Close) => {
                self.close_viewer_tool();
                None
            }
            None => edits.viewer_tool_report(),
        };
        if let Some(tool) = shown {
            self.matte_overlay.report_clip_tool(tool.target, tool.kind);
        }
    }

    /// After an edit, an undo or a redo: a tool or a drag never passes from the
    /// effect it was opened on to another one with the same number.
    /// `replayed` is the edit that an undo or a redo went through.
    pub(crate) fn settle_viewer_tool(
        &mut self,
        project_index: usize,
        before: &Document,
        command: Option<&JournalCommand>,
        replayed: Option<&[Operation]>,
    ) {
        let session = &mut self.projects[project_index];
        let after = Arc::clone(&session.document);
        let replayed = replayed.unwrap_or_default();
        let another = |target: MatteTarget| {
            effect_at(&after, target).is_none()
                || match command {
                    // An undone edit led from the project as it is now.
                    Some(JournalCommand::Undo) => gone_on_the_way(replayed, &after, target),
                    Some(JournalCommand::Redo) => gone_on_the_way(replayed, before, target),
                    Some(edit) => gone_on_the_way(operations(edit), before, target),
                    None => !same_effect(before, &after, target),
                }
        };
        let open = session.viewer_tool;
        session.viewer_tool = open.filter(|tool| !another(tool.target));
        if project_index != self.focused_project {
            return;
        }
        if let Some(drag) = self.matte_overlay.drag()
            && drag.session_id == session.id
        {
            // The handles usually belong to the open tool. Replay a large
            // edit only once for the same target.
            let missing = if open.is_some_and(|tool| tool.target == drag.target) {
                session.viewer_tool.is_none()
            } else {
                another(drag.target)
            };
            if missing {
                self.matte_overlay.end_drag();
            }
        }
        if session.viewer_tool.is_none() {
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
