//! The one tool a mask or key card can hold open in the Program viewer.
//!
//! The choice belongs to the project, so it lives in its session. Cards read
//! it from [`Shown`], which the inspector publishes before it draws them, and
//! ask for a change through [`InspectorEdits`].

use eframe::egui;
use kinewright_core::{Clip, Document, EffectId};

use crate::{app::KinewrightApp, inspector_ui::InspectorEdits, matte_overlay_ui::MatteTarget};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolKind {
    /// Drag the windows of a mask on the picture.
    Handles,
    /// See what a mask or key lets through, white for all of it.
    Matte,
    /// Click the picture to take a key's colour from it.
    Pick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerTool {
    pub(crate) target: MatteTarget,
    pub(crate) kind: ToolKind,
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
        .filter(|tool| tool.target == target);
    for (kind, label) in kinds {
        let tool = ViewerTool {
            target,
            kind: *kind,
        };
        let toggle = ui.selectable_label(open == Some(tool), *label);
        crate::mixer_ui::record_strip_rect("viewer_tool", toggle.rect);
        if toggle.clicked() {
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
        if let Some(choice) = edits.viewer_tool_choice() {
            self.focused_mut().viewer_tool = match choice {
                ToolChoice::Open(tool) => Some(tool),
                ToolChoice::Close => None,
            };
        }
        if let Some(tool) = edits.viewer_tool_report() {
            self.matte_overlay.report_clip_tool(tool.target, tool.kind);
        }
    }
}
