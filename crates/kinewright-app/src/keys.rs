#[cfg(test)]
use std::collections::HashSet;

use eframe::egui;
use kinewright_core::{
    AngleChange, Clip, ClipContent, FrameRounding, IncidentSubject, LabelIncident, ThreePointMode,
    TimeCode, map_frames_with_rounding,
};

use crate::app::{KinewrightApp, MaterialTab};
use crate::edit_loop::point::adjacent_edit;
use crate::timeline_ui::{TimelineTool, constant_rate};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum KeyAction {
    TogglePlayback,
    LoopCut,
    Split,
    Delete,
    RippleDelete,
    AddMarker,
    Undo,
    Redo,
    ShuttleBackwardFrame,
    Pause,
    PlayForward,
    StepBackward,
    StepForward,
    PreviousEdit,
    NextEdit,
    JumpStart,
    JumpEnd,
    SetIn,
    SetOut,
    SelectAll,
    MakeCompositeShot,
    StepOut,
    Save,
    Export,
    /// CC6 §8.1: open the read-only Colour QC window.
    ColorQc,
    /// AU1 §5.1: open the material strip on the Mixer tab.
    Mixer,
    Help,
    Tool(TimelineTool),
    Copy,
    Cut,
    Paste,
    PasteInsert,
    Duplicate,
    /// Cut to this synced camera at the playhead.
    CutToAngle(usize),
    /// Show this synced camera for the whole shot at the playhead.
    ChangeShotAngle(usize),
}

#[cfg(test)]
const ALL_ACTIONS: [KeyAction; 38] = [
    KeyAction::TogglePlayback,
    KeyAction::LoopCut,
    KeyAction::Split,
    KeyAction::Delete,
    KeyAction::RippleDelete,
    KeyAction::AddMarker,
    KeyAction::Undo,
    KeyAction::Redo,
    KeyAction::ShuttleBackwardFrame,
    KeyAction::Pause,
    KeyAction::PlayForward,
    KeyAction::StepBackward,
    KeyAction::StepForward,
    KeyAction::PreviousEdit,
    KeyAction::NextEdit,
    KeyAction::JumpStart,
    KeyAction::JumpEnd,
    KeyAction::SetIn,
    KeyAction::SetOut,
    KeyAction::SelectAll,
    KeyAction::MakeCompositeShot,
    KeyAction::StepOut,
    KeyAction::Save,
    KeyAction::Export,
    KeyAction::ColorQc,
    KeyAction::Mixer,
    KeyAction::Help,
    KeyAction::Tool(TimelineTool::Select),
    KeyAction::Tool(TimelineTool::Roll),
    KeyAction::Tool(TimelineTool::Slip),
    KeyAction::Tool(TimelineTool::Slide),
    KeyAction::Copy,
    KeyAction::Cut,
    KeyAction::Paste,
    KeyAction::PasteInsert,
    KeyAction::Duplicate,
    KeyAction::CutToAngle(1),
    KeyAction::ChangeShotAngle(1),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct KeyBinding {
    pub(crate) key: egui::Key,
    pub(crate) ctrl: bool,
    pub(crate) shift: bool,
    pub(crate) action: KeyAction,
    pub(crate) shortcut: &'static str,
    pub(crate) description: &'static str,
}

pub(crate) const KEYMAP: [KeyBinding; 40] = [
    KeyBinding {
        key: egui::Key::Space,
        ctrl: false,
        shift: false,
        action: KeyAction::TogglePlayback,
        shortcut: "Space",
        description: "Play / pause",
    },
    KeyBinding {
        key: egui::Key::Space,
        ctrl: false,
        shift: true,
        action: KeyAction::LoopCut,
        shortcut: "Shift+Space",
        description: "Loop the nearest cut or stop looping (Up/Down changes cuts)",
    },
    KeyBinding {
        key: egui::Key::S,
        ctrl: false,
        shift: false,
        action: KeyAction::Split,
        shortcut: "S",
        description: "Split selected or active clip",
    },
    KeyBinding {
        key: egui::Key::Delete,
        ctrl: false,
        shift: false,
        action: KeyAction::Delete,
        shortcut: "Del",
        description: "Delete selected clips",
    },
    KeyBinding {
        key: egui::Key::Backspace,
        ctrl: false,
        shift: false,
        action: KeyAction::Delete,
        shortcut: "Backspace",
        description: "Delete selected clips",
    },
    KeyBinding {
        key: egui::Key::Delete,
        ctrl: false,
        shift: true,
        action: KeyAction::RippleDelete,
        shortcut: "Shift+Del",
        description: "Delete selected clips and close the gaps",
    },
    KeyBinding {
        key: egui::Key::M,
        ctrl: false,
        shift: false,
        action: KeyAction::AddMarker,
        shortcut: "M",
        description: "Add marker at playhead",
    },
    KeyBinding {
        key: egui::Key::Z,
        ctrl: true,
        shift: false,
        action: KeyAction::Undo,
        shortcut: "Ctrl+Z",
        description: "Undo",
    },
    KeyBinding {
        key: egui::Key::Y,
        ctrl: true,
        shift: false,
        action: KeyAction::Redo,
        shortcut: "Ctrl+Y",
        description: "Redo",
    },
    KeyBinding {
        key: egui::Key::Z,
        ctrl: true,
        shift: true,
        action: KeyAction::Redo,
        shortcut: "Ctrl+Shift+Z",
        description: "Redo",
    },
    KeyBinding {
        key: egui::Key::J,
        ctrl: false,
        shift: false,
        action: KeyAction::ShuttleBackwardFrame,
        shortcut: "J",
        description: "Step one frame backward (reverse shuttle unavailable)",
    },
    KeyBinding {
        key: egui::Key::K,
        ctrl: false,
        shift: false,
        action: KeyAction::Pause,
        shortcut: "K",
        description: "Pause",
    },
    KeyBinding {
        key: egui::Key::L,
        ctrl: false,
        shift: false,
        action: KeyAction::PlayForward,
        shortcut: "L",
        description: "Play forward",
    },
    KeyBinding {
        key: egui::Key::ArrowLeft,
        ctrl: false,
        shift: false,
        action: KeyAction::StepBackward,
        shortcut: "Left",
        description: "Step one frame backward",
    },
    KeyBinding {
        key: egui::Key::ArrowRight,
        ctrl: false,
        shift: false,
        action: KeyAction::StepForward,
        shortcut: "Right",
        description: "Step one frame forward",
    },
    KeyBinding {
        key: egui::Key::ArrowUp,
        ctrl: false,
        shift: false,
        action: KeyAction::PreviousEdit,
        shortcut: "Up",
        description: "Jump to the previous edit point",
    },
    KeyBinding {
        key: egui::Key::ArrowDown,
        ctrl: false,
        shift: false,
        action: KeyAction::NextEdit,
        shortcut: "Down",
        description: "Jump to the next edit point",
    },
    KeyBinding {
        key: egui::Key::Home,
        ctrl: false,
        shift: false,
        action: KeyAction::JumpStart,
        shortcut: "Home",
        description: "Jump to project start",
    },
    KeyBinding {
        key: egui::Key::End,
        ctrl: false,
        shift: false,
        action: KeyAction::JumpEnd,
        shortcut: "End",
        description: "Jump to project end",
    },
    KeyBinding {
        key: egui::Key::I,
        ctrl: false,
        shift: false,
        action: KeyAction::SetIn,
        shortcut: "I",
        description: "Trim selected clip in to playhead",
    },
    KeyBinding {
        key: egui::Key::O,
        ctrl: false,
        shift: false,
        action: KeyAction::SetOut,
        shortcut: "O",
        description: "Trim selected clip out to playhead",
    },
    KeyBinding {
        key: egui::Key::A,
        ctrl: true,
        shift: false,
        action: KeyAction::SelectAll,
        shortcut: "Ctrl+A",
        description: "Select every clip on the timeline",
    },
    KeyBinding {
        key: egui::Key::G,
        ctrl: true,
        shift: false,
        action: KeyAction::MakeCompositeShot,
        shortcut: "Ctrl+G",
        description: "Make a composite shot from the selected clips",
    },
    KeyBinding {
        key: egui::Key::ArrowUp,
        ctrl: true,
        shift: false,
        action: KeyAction::StepOut,
        shortcut: "Ctrl+Up",
        description: "Step out of the open composite shot",
    },
    KeyBinding {
        key: egui::Key::S,
        ctrl: true,
        shift: false,
        action: KeyAction::Save,
        shortcut: "Ctrl+S",
        description: "Save project",
    },
    KeyBinding {
        key: egui::Key::E,
        ctrl: true,
        shift: false,
        action: KeyAction::Export,
        shortcut: "Ctrl+E",
        description: "Open export dialog",
    },
    KeyBinding {
        key: egui::Key::C,
        ctrl: true,
        shift: true,
        action: KeyAction::ColorQc,
        shortcut: "Ctrl+Shift+C",
        description: "Open the Colour QC window (evidence only)",
    },
    KeyBinding {
        key: egui::Key::M,
        ctrl: true,
        shift: true,
        action: KeyAction::Mixer,
        shortcut: "Ctrl+Shift+M",
        description: "Open the Mixer",
    },
    KeyBinding {
        key: egui::Key::Questionmark,
        ctrl: false,
        shift: true,
        action: KeyAction::Help,
        shortcut: "?",
        description: "Show keyboard help",
    },
    KeyBinding {
        key: egui::Key::V,
        ctrl: false,
        shift: false,
        action: KeyAction::Tool(TimelineTool::Select),
        shortcut: "V",
        description: "Select, move or trim a clip",
    },
    KeyBinding {
        key: egui::Key::N,
        ctrl: false,
        shift: false,
        action: KeyAction::Tool(TimelineTool::Roll),
        shortcut: "N",
        description: "Roll a cut on linked tracks (Shift for one track)",
    },
    KeyBinding {
        key: egui::Key::Y,
        ctrl: false,
        shift: false,
        action: KeyAction::Tool(TimelineTool::Slip),
        shortcut: "Y",
        description: "Slip the source inside a clip",
    },
    KeyBinding {
        key: egui::Key::U,
        ctrl: false,
        shift: false,
        action: KeyAction::Tool(TimelineTool::Slide),
        shortcut: "U",
        description: "Slide a clip between its neighbors",
    },
    KeyBinding {
        key: egui::Key::C,
        ctrl: true,
        shift: false,
        action: KeyAction::Copy,
        shortcut: "Ctrl+C",
        description: "Copy",
    },
    KeyBinding {
        key: egui::Key::X,
        ctrl: true,
        shift: false,
        action: KeyAction::Cut,
        shortcut: "Ctrl+X",
        description: "Cut",
    },
    KeyBinding {
        key: egui::Key::V,
        ctrl: true,
        shift: false,
        action: KeyAction::Paste,
        shortcut: "Ctrl+V",
        description: "Paste over",
    },
    KeyBinding {
        key: egui::Key::V,
        ctrl: true,
        shift: true,
        action: KeyAction::PasteInsert,
        shortcut: "Ctrl+Shift+V",
        description: "Paste and shift",
    },
    KeyBinding {
        key: egui::Key::D,
        ctrl: true,
        shift: false,
        action: KeyAction::Duplicate,
        shortcut: "Ctrl+D",
        description: "Duplicate",
    },
    // `angle_key` reads the other eight digits.
    KeyBinding {
        key: egui::Key::Num1,
        ctrl: false,
        shift: false,
        action: KeyAction::CutToAngle(1),
        shortcut: "1 to 9",
        description: "Cut to that synced camera at the playhead",
    },
    KeyBinding {
        key: egui::Key::Num1,
        ctrl: false,
        shift: true,
        action: KeyAction::ChangeShotAngle(1),
        shortcut: "Shift+1 to 9",
        description: "Show that synced camera for the whole shot",
    },
];

/// The first shortcut pressed this frame, matched on the modifiers each press
/// carries. `InputState::modifiers` is what is held when the frame ends, which
/// would turn a quick Ctrl+S in a slow frame into a bare S.
///
/// Ctrl with C, X or V arrives as a clipboard event instead of a press, with no
/// modifiers of its own.
fn pressed_action(input: &egui::InputState) -> Option<KeyAction> {
    let shift = input.modifiers.shift;
    input.events.iter().find_map(|event| {
        let (key, physical_key, repeat, modifiers) = match event {
            egui::Event::Copy if shift => return Some(KeyAction::ColorQc),
            egui::Event::Copy => return Some(KeyAction::Copy),
            egui::Event::Cut => return Some(KeyAction::Cut),
            egui::Event::Paste(_) if shift => return Some(KeyAction::PasteInsert),
            egui::Event::Paste(_) => return Some(KeyAction::Paste),
            egui::Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat,
                modifiers,
            } => (key, physical_key, repeat, modifiers),
            _ => return None,
        };
        if let Some(action) = crate::angle_strip::angle_key(*key, *physical_key, *modifiers) {
            return (!repeat).then_some(action);
        }
        KEYMAP
            .iter()
            .find(|binding| {
                binding.key == *key
                    && binding.ctrl == modifiers.ctrl
                    && binding.shift == modifiers.shift
                    && !modifiers.alt
            })
            .map(|binding| binding.action)
    })
}

impl KinewrightApp {
    pub(crate) fn keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        let envelope_hover = self.focused_mut().envelope_hover.take();
        let key_lane_hover = self.focused_mut().key_lane_hover.take();
        let graph_focused = crate::inspector_ui::graph_has_focus(ctx);
        if (!graph_focused && ctx.egui_wants_keyboard_input())
            || self
                .graphic_copy_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.last_press_inside)
        {
            return;
        }
        let delete =
            ctx.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace));
        if delete
            && ctx.input(|i| i.modifiers.is_none())
            && ((envelope_hover.is_some() && self.remove_hovered_envelope_key(envelope_hover))
                || (key_lane_hover.is_some() && self.remove_hovered_lane_key(key_lane_hover)))
        {
            ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, egui::Key::Delete);
                i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace);
            });
            return;
        }
        if graph_focused && delete {
            return;
        }
        if self.focused().transcript_selection.is_some()
            && ctx.input(|input| {
                !input.modifiers.ctrl
                    && !input.modifiers.shift
                    && !input.modifiers.alt
                    && input.key_pressed(egui::Key::Backspace)
            })
        {
            self.delete_selected();
            return;
        }
        if let Some(action) = ctx.input(pressed_action) {
            if action == KeyAction::LoopCut && ctx.content_rect().width() < 1000.0 {
                self.status = "Widen the window to show the timeline and loop a cut.".into();
                return;
            }
            let angle = matches!(
                action,
                KeyAction::CutToAngle(_) | KeyAction::ChangeShotAngle(_)
            );
            if angle && !self.angle_keys_ready(ctx) {
                return;
            }
            self.perform_key_action(action, ctx);
        }
    }

    pub(crate) fn perform_key_action(&mut self, action: KeyAction, ctx: &egui::Context) {
        if self.focused().studio.selection.is_some()
            && !matches!(
                action,
                KeyAction::TogglePlayback
                    | KeyAction::ShuttleBackwardFrame
                    | KeyAction::Pause
                    | KeyAction::PlayForward
                    | KeyAction::StepBackward
                    | KeyAction::StepForward
                    | KeyAction::PreviousEdit
                    | KeyAction::NextEdit
                    | KeyAction::JumpStart
                    | KeyAction::JumpEnd
                    | KeyAction::Help
            )
        {
            self.status =
                "Choose Current edit or Edit a copy before using editing controls.".into();
            return;
        }
        if self.edit_loop_key(action) {
            return;
        }
        match action {
            KeyAction::LoopCut => self.toggle_edit_loop(),
            KeyAction::TogglePlayback => self.toggle_playback(),
            KeyAction::Split => self.split_at_playhead(),
            KeyAction::Delete => self.delete_selected(),
            KeyAction::RippleDelete => self.ripple_delete_selected(),
            KeyAction::AddMarker => self.add_marker_at_playhead(),
            KeyAction::Undo => self.undo(),
            KeyAction::Redo => self.redo(),
            KeyAction::ShuttleBackwardFrame | KeyAction::StepBackward => self.step_frames(-1),
            KeyAction::Pause => self.pause_playback(),
            KeyAction::PlayForward => self.play_forward(),
            KeyAction::StepForward => self.step_frames(1),
            KeyAction::PreviousEdit | KeyAction::NextEdit => {
                let to = adjacent_edit(
                    self.program_document(),
                    self.program_position(),
                    action == KeyAction::NextEdit,
                );
                if let Some(to) = to {
                    self.pause_and_seek(to);
                }
            }
            KeyAction::JumpStart => self.pause_and_seek(TimeCode::ZERO),
            KeyAction::JumpEnd => {
                self.pause_and_seek(TimeCode(
                    self.program_document().duration.0.saturating_sub(1).max(0),
                ));
            }
            KeyAction::SetIn => self.trim_selected_at_playhead(true),
            KeyAction::SetOut => self.trim_selected_at_playhead(false),
            KeyAction::SelectAll => {
                let selection = self.focused().selection().all(self.focused().view());
                self.focused_mut().set_selection(selection);
            }
            KeyAction::MakeCompositeShot => self.make_composite_shot(),
            KeyAction::StepOut => self.step_out_of_shot(),
            KeyAction::Save => {
                self.save_project(false);
            }
            KeyAction::Export => self.open_export_dialog(),
            KeyAction::ColorQc => self.color_qc.open = true,
            KeyAction::Mixer => {
                self.show_material_strip = true;
                self.material_tab = MaterialTab::Mixer;
            }
            KeyAction::Help => self.help_open = true,
            KeyAction::Tool(tool) => self.timeline_tool = tool,
            KeyAction::Copy => {
                self.copy_selected_clips(ctx);
            }
            KeyAction::Cut => self.cut_selected_clips(ctx),
            KeyAction::Paste => self.paste_clips_at_playhead(ThreePointMode::Overwrite),
            KeyAction::PasteInsert => self.paste_clips_at_playhead(ThreePointMode::Insert),
            KeyAction::Duplicate => self.duplicate_selected_clips(),
            KeyAction::CutToAngle(number) => self.switch_angle(number, AngleChange::CutHere),
            KeyAction::ChangeShotAngle(number) => {
                self.switch_angle(number, AngleChange::WholeShot);
            }
        }
    }

    fn pause_playback(&mut self) {
        self.playback.pause();
    }

    fn play_forward(&mut self) {
        if !self.playing {
            self.toggle_playback();
        }
    }

    fn step_frames(&mut self, delta: i64) {
        self.pause_and_seek(TimeCode(self.program_position().0.saturating_add(delta)));
    }

    fn pause_and_seek(&mut self, position: TimeCode) {
        self.playback.pause();
        self.seek_to(position);
    }

    /// The selected clip, or a note that there is none to trim.
    fn clip_to_trim(&mut self) -> Option<Clip> {
        let Some(clip_id) = self.focused().selected_clip else {
            // Appendix B row 65: the site fires because nothing is selected,
            // so it names no clip.
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Project,
                "Select a clip before setting an in or out point",
            );
            return None;
        };
        let clip = self.focused().view().clip(clip_id).cloned();
        if clip.is_none() {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip_id),
                format!("Clip {clip_id} no longer exists"),
            );
        }
        clip
    }

    fn trim_selected_at_playhead(&mut self, set_in: bool) {
        let Some(clip) = self.clip_to_trim() else {
            return;
        };
        let clip_id = clip.id;
        if clip.time_remap.is_some() {
            self.trim_ramp_to_playhead(&clip, set_in);
            return;
        }
        // The rate the clip plays its source at, speed change included. Titles
        // and other generated clips count in project frames.
        let source_fps = match &clip.content {
            ClipContent::Media => {
                let Some(asset) = self.focused().view().asset(clip.asset) else {
                    self.note_label(
                        LabelIncident::Operations,
                        IncidentSubject::Clip(clip_id),
                        format!("Asset {} no longer exists", clip.asset),
                    );
                    return;
                };
                constant_rate(asset.fps, &clip).ok()
            }
            ClipContent::Composite(shot) => self
                .focused()
                .view()
                .composite_fps(*shot)
                .and_then(|fps| constant_rate(fps, &clip).ok()),
            _ => Some(self.focused().view().fps),
        };
        let (Some(source_fps), Ok(project_duration)) =
            (source_fps, self.focused().view().clip_duration(&clip))
        else {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip_id),
                "Could not map the selected clip time base",
            );
            return;
        };
        let project_end = clip.timeline_start.0.saturating_add(project_duration.0);
        let position = self.program_position();
        if position < clip.timeline_start || position.0 > project_end {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip_id),
                "Move the playhead onto the selected clip first",
            );
            return;
        }
        let project_offset = TimeCode(position.0.saturating_sub(clip.timeline_start.0));
        let Ok(source_offset) = map_frames_with_rounding(
            project_offset,
            self.focused().view().fps,
            source_fps,
            FrameRounding::Nearest,
        ) else {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip_id),
                "Could not map the playhead to source frames",
            );
            return;
        };
        let source_at = TimeCode(
            clip.source_range
                .start
                .0
                .saturating_add(source_offset.0)
                .clamp(clip.source_range.start.0, clip.source_range.end.0),
        );
        let new_source = if set_in {
            if source_at >= clip.source_range.end {
                self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Clip(clip_id),
                    "The in point must be before the clip out point",
                );
                return;
            }
            source_at..clip.source_range.end
        } else {
            if source_at <= clip.source_range.start {
                self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Clip(clip_id),
                    "The out point must be after the clip in point",
                );
                return;
            }
            clip.source_range.start..source_at
        };
        self.apply_linked_trim(clip_id, new_source);
    }

    pub(crate) fn show_help(&mut self, ctx: &egui::Context) {
        if !self.help_open {
            return;
        }
        egui::Window::new("Keyboard shortcuts")
            .open(&mut self.help_open)
            .resizable(false)
            .vscroll(true)
            .show(ctx, |ui| {
                egui::Grid::new("keymap-help").striped(true).show(ui, |ui| {
                    for binding in KEYMAP {
                        ui.monospace(binding.shortcut);
                        ui.label(binding.description);
                        ui.end_row();
                    }
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_has_no_duplicates_and_every_action_is_reachable() {
        let bindings = KEYMAP
            .iter()
            .map(|binding| (binding.key, binding.ctrl, binding.shift))
            .collect::<HashSet<_>>();
        assert_eq!(bindings.len(), KEYMAP.len(), "duplicate key binding");

        assert_eq!(KEYMAP.len(), 40);
        let actions = KEYMAP
            .iter()
            .map(|binding| binding.action)
            .collect::<HashSet<_>>();
        assert_eq!(actions, HashSet::from(ALL_ACTIONS));
        assert!(
            actions.contains(&KeyAction::ColorQc),
            "the Colour QC window is reachable from the keyboard"
        );
    }

    /// A quick tap can start and finish inside one slow frame, so the frame
    /// ends with no modifier held. The press itself still carries them.
    #[test]
    fn a_tap_shorter_than_a_frame_keeps_its_modifiers() {
        let tapped = |key, modifiers| {
            let ctx = egui::Context::default();
            let mut action = None;
            let _ = ctx.run_ui(
                egui::RawInput {
                    modifiers: egui::Modifiers::NONE,
                    events: [true, false]
                        .map(|pressed| egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers,
                        })
                        .to_vec(),
                    ..Default::default()
                },
                |ui| action = ui.ctx().input(pressed_action),
            );
            action
        };
        let ctrl = egui::Modifiers::CTRL;
        assert_eq!(tapped(egui::Key::S, ctrl), Some(KeyAction::Save));
        assert_eq!(tapped(egui::Key::Z, ctrl), Some(KeyAction::Undo));
        assert_eq!(
            tapped(egui::Key::S, egui::Modifiers::NONE),
            Some(KeyAction::Split)
        );
        assert_eq!(tapped(egui::Key::S, egui::Modifiers::ALT), None);
        assert_eq!(
            tapped(egui::Key::Space, egui::Modifiers::SHIFT),
            Some(KeyAction::LoopCut)
        );
        assert_eq!(tapped(egui::Key::Y, ctrl), Some(KeyAction::Redo));
        assert_eq!(
            tapped(egui::Key::Y, egui::Modifiers::NONE),
            Some(KeyAction::Tool(TimelineTool::Slip))
        );
    }

    /// The window system turns these presses into clipboard events, so the key
    /// bindings alone would never fire in the real window.
    #[test]
    fn clipboard_events_reach_their_actions() {
        let sent = |event, modifiers| {
            let ctx = egui::Context::default();
            let mut action = None;
            let input = egui::RawInput {
                modifiers,
                events: vec![event],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| action = ui.ctx().input(pressed_action));
            action
        };
        let (ctrl, both) = (
            egui::Modifiers::CTRL,
            egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
        );
        let paste = || egui::Event::Paste("text".to_owned());
        assert_eq!(sent(egui::Event::Copy, ctrl), Some(KeyAction::Copy));
        assert_eq!(sent(egui::Event::Cut, ctrl), Some(KeyAction::Cut));
        assert_eq!(sent(paste(), ctrl), Some(KeyAction::Paste));
        assert_eq!(sent(paste(), both), Some(KeyAction::PasteInsert));
        assert_eq!(sent(egui::Event::Copy, both), Some(KeyAction::ColorQc));
    }

    /// AU1 §7 item 23: the mixer is reachable, and on the binding the contract
    /// names.
    #[test]
    fn the_mixer_is_bound_to_ctrl_shift_m() {
        let binding = KEYMAP
            .iter()
            .find(|binding| binding.action == KeyAction::Mixer)
            .expect("the Mixer action is bound");
        assert_eq!(binding.key, egui::Key::M);
        assert!(binding.ctrl);
        assert!(binding.shift);
        assert_eq!(binding.shortcut, "Ctrl+Shift+M");
        assert_eq!(binding.description, "Open the Mixer");
        // Bare M stays Add marker: the modifiers are what separate them.
        let marker = KEYMAP
            .iter()
            .find(|binding| binding.action == KeyAction::AddMarker)
            .expect("the marker action is bound");
        assert_eq!(marker.key, egui::Key::M);
        assert!(!marker.ctrl && !marker.shift);
    }
}
