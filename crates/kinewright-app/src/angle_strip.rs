//! The angle strip: every synced camera at the playhead, and the clicks and
//! keys that cut between them.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use eframe::egui;
use kinewright_core::{
    Angle, AngleChange, AngleError, AnglesAt, AssetId, ClipId, Command, Document, IncidentSubject,
    MediaKind, MediaSourceFingerprint, TimeCode, TimelineRevision, angles_at, plan_angle_switch,
};

use crate::{
    app::KinewrightApp,
    keys::KeyAction,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    studio::Mode,
    theme::{self, color, radius, space, type_size},
    timeline_ui::format_timecode,
};

const PICTURE: egui::Vec2 = egui::vec2(104.0, 58.0);
const PICTURE_PIXELS: u32 = 208;
/// How long the playhead stands still before the pictures are fetched.
const SETTLE_SECONDS: f64 = 0.12;

/// The strip's pictures, and what the last switch had to say.
#[derive(Default)]
pub(crate) struct AngleStrip {
    /// The timeline and frame the playhead has been at, and since when.
    still: Option<(u64, TimeCode, f64)>,
    /// The last picture of each camera, kept while the playhead moves.
    pictures: BTreeMap<AssetId, Picture>,
    said: Option<Said>,
    /// The frame the strip was last drawn in.
    drawn: Option<u64>,
}

impl AngleStrip {
    /// Drop the pictures of files that a relink has replaced.
    fn forget_replaced(&mut self, document: &Document) {
        self.pictures.retain(|id, picture| {
            document.asset(*id).is_some_and(|asset| {
                asset.path == picture.path && asset.source_fingerprint == picture.fingerprint
            })
        });
    }

    /// What the last switch had to say, while it is about what is on screen.
    fn words(
        &self,
        document: &Document,
        screen: u64,
        revision: TimelineRevision,
        at: TimeCode,
    ) -> Option<&Said> {
        self.said
            .as_ref()
            .filter(|said| said.screen == screen && said.at == at)
            .filter(|said| match said.made {
                None => said.revision == revision,
                // The project can still turn a switch down, so its words wait
                // until the shot is there. An undo goes past them.
                Some((clip, asset)) => {
                    said.revision.0 + 1 == revision.0
                        && document.clip(clip).is_some_and(|clip| clip.asset == asset)
                }
            })
    }

    /// Drop the last switch's words once the playhead or the project has moved
    /// on, or the strip was off screen, so that coming back does not bring them
    /// back.
    fn forget_words(
        &mut self,
        document: &Document,
        screen: u64,
        revision: TimelineRevision,
        at: TimeCode,
        frame: u64,
    ) {
        let on_screen = self.drawn.is_some_and(|drawn| drawn + 1 >= frame);
        // A switch the project has not answered yet has nothing to show.
        let waiting = self.said.as_ref().is_some_and(|said| {
            said.made.is_some()
                && said.revision == revision
                && (said.screen, said.at) == (screen, at)
        });
        let current = waiting || self.words(document, screen, revision, at).is_some();
        if !on_screen || !current {
            self.said = None;
        }
    }
}

#[cfg(test)]
impl AngleStrip {
    pub(crate) fn hold_picture(
        &mut self,
        asset: &kinewright_core::MediaAsset,
        texture: egui::TextureHandle,
    ) {
        let picture = Picture {
            path: asset.path.clone(),
            fingerprint: asset.source_fingerprint.clone(),
            source_at: TimeCode::ZERO,
            texture,
        };
        self.pictures.insert(asset.id, picture);
    }

    pub(crate) fn has_picture(&self, asset: AssetId) -> bool {
        self.pictures.contains_key(&asset)
    }
}

struct Picture {
    path: PathBuf,
    fingerprint: MediaSourceFingerprint,
    source_at: TimeCode,
    texture: egui::TextureHandle,
}

struct Said {
    screen: u64,
    at: TimeCode,
    /// The revision the switch was planned at.
    revision: TimelineRevision,
    /// The clip a switch made and the camera it shows, or `None` for a refusal.
    made: Option<(ClipId, AssetId)>,
    text: String,
}

/// `1` to `9` cut to a camera, and with Shift they change the whole shot. The
/// physical key comes first because Shift turns the digits into punctuation.
pub(crate) fn angle_key(
    key: egui::Key,
    physical_key: Option<egui::Key>,
    modifiers: egui::Modifiers,
) -> Option<KeyAction> {
    if modifiers.ctrl || modifiers.alt || modifiers.command {
        return None;
    }
    let number = [physical_key, Some(key)]
        .into_iter()
        .flatten()
        .find_map(digit)?;
    Some(if modifiers.shift {
        KeyAction::ChangeShotAngle(number)
    } else {
        KeyAction::CutToAngle(number)
    })
}

fn digit(key: egui::Key) -> Option<usize> {
    [
        egui::Key::Num1,
        egui::Key::Num2,
        egui::Key::Num3,
        egui::Key::Num4,
        egui::Key::Num5,
        egui::Key::Num6,
        egui::Key::Num7,
        egui::Key::Num8,
        egui::Key::Num9,
    ]
    .iter()
    .position(|digit| *digit == key)
    .map(|index| index + 1)
}

impl KinewrightApp {
    /// Show a synced camera at the playhead, as one undo step.
    pub(crate) fn switch_angle(&mut self, number: usize, change: AngleChange) {
        if self.refuse_ja1_manual_edit() {
            return;
        }
        let document = Arc::clone(self.focused().view());
        let at = self.program_position();
        let screen = self.focused().screen_id();
        let revision = self.focused().revision;
        let plan = if self.edit_loop.is_some() {
            Err("Close Loop Cut to switch cameras.".to_owned())
        } else {
            plan_angle_switch(&document, at, number, change)
                .map_err(|error| refusal(&document, &error))
        };
        let (text, made) = match plan {
            Ok(plan) => {
                let command = Command::DoBatchIfRevision {
                    expected: revision,
                    operations: plan.operations,
                };
                if let Err(error) = self.focused_mut().send_manual_command(command) {
                    self.multicam.strip.said = None;
                    self.note_manual_send_error(
                        error,
                        IncidentSubject::Project,
                        "Core actor stopped while switching cameras",
                    );
                    return;
                }
                (plan.notes.join(" "), Some((plan.clip, plan.asset)))
            }
            Err(refused) => (refused, None),
        };
        self.multicam.strip.said = Some(Said {
            screen,
            at,
            revision,
            made,
            text,
        });
    }

    /// Whether a number key can reach the strip: it is on screen, and no window
    /// is open over it.
    pub(crate) fn angle_keys_ready(&self, ctx: &egui::Context) -> bool {
        let session = self.focused();
        let now = ctx.cumulative_frame_nr();
        let drawn = self
            .multicam
            .strip
            .drawn
            .is_some_and(|frame| frame + 1 >= now);
        let covered = ctx.memory(|memory| {
            let layers = memory.areas().visible_layer_ids();
            layers
                .iter()
                .any(|layer| matches!(layer.order, egui::Order::Middle | egui::Order::Foreground))
        });
        drawn
            && !covered
            && session.studio.mode == Mode::Editor
            && session.studio.selection.is_none()
    }

    /// The strip over the timeline. It is there while the open timeline has
    /// synced cameras, so it does not come and go under the playhead.
    pub(crate) fn angle_strip(&mut self, ui: &mut egui::Ui) {
        self.multicam.belong_to(self.focused().id);
        let document = Arc::clone(self.focused().view());
        if !has_synced_cameras(&document) {
            return;
        }
        let at = self.program_position();
        let frame = ui.ctx().cumulative_frame_nr();
        let (screen, revision) = (self.focused().screen_id(), self.focused().revision);
        let strip = &mut self.multicam.strip;
        strip.forget_words(&document, screen, revision, at, frame);
        strip.drawn = Some(frame);
        strip.forget_replaced(&document);
        let here = angles_at(&document, at);
        self.fetch_angle_pictures(ui.ctx(), &document, here.as_ref(), at);
        self.angle_strip_caption(ui, &document, at);
        let mut wanted = None;
        egui::ScrollArea::horizontal()
            .id_salt("angle-strip")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::ONE_HALF;
                    let Some(here) = &here else {
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(PICTURE.x * 3.0, PICTURE.y),
                            egui::Sense::hover(),
                        );
                        record_strip_rect("angle_strip_empty", rect);
                        ui.painter().text(
                            rect.left_center(),
                            egui::Align2::LEFT_CENTER,
                            "No synced cameras at the playhead",
                            egui::FontId::proportional(type_size::BODY),
                            color::TEXT_MUTED,
                        );
                        return;
                    };
                    for angle in &here.angles {
                        let picture = self.multicam.strip.pictures.get(&angle.asset);
                        if angle_card(ui, angle, picture).clicked() {
                            wanted = Some(angle.number);
                        }
                    }
                });
            });
        ui.add_space(space::ONE);
        if let Some(number) = wanted {
            let change = if ui.input(|input| input.modifiers.shift) {
                AngleChange::WholeShot
            } else {
                AngleChange::CutHere
            };
            self.switch_angle(number, change);
        }
    }

    fn angle_strip_caption(&self, ui: &mut egui::Ui, document: &Document, at: TimeCode) {
        let words = self.multicam.strip.words(
            document,
            self.focused().screen_id(),
            self.focused().revision,
            at,
        );
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("Cameras at {}", format_timecode(at, document.fps)))
                    .font(theme::semibold(type_size::CAPTION)),
            );
            let Some(words) = words else {
                return;
            };
            let color = if words.made.is_some() {
                color::TEXT_SECONDARY
            } else {
                color::STATUS_WARNING
            };
            let said = ui.add(
                egui::Label::new(
                    egui::RichText::new(&words.text)
                        .size(type_size::CAPTION)
                        .color(color),
                )
                .truncate(),
            );
            record_strip_rect("angle_strip_said", said.rect);
        });
    }

    /// Ask for each camera's picture once the playhead stands still, so neither
    /// playback nor a drag waits for the strip.
    fn fetch_angle_pictures(
        &mut self,
        ctx: &egui::Context,
        document: &Document,
        here: Option<&AnglesAt>,
        at: TimeCode,
    ) {
        let screen = self.focused().screen_id();
        let now = ctx.input(|input| input.time);
        let strip = &mut self.multicam.strip;
        let since = match strip.still {
            Some((held, frame, since)) if held == screen && frame == at => since,
            _ => {
                strip.still = Some((screen, at, now));
                now
            }
        };
        if self.playing || ctx.input(|input| input.pointer.any_down()) {
            return;
        }
        let left = SETTLE_SECONDS - (now - since);
        if left > 0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
            return;
        }
        let analysis = self.focused().analysis();
        for angle in here.into_iter().flat_map(|here| &here.angles) {
            let (Some(source_at), Some(asset)) = (angle.source_at, document.asset(angle.asset))
            else {
                continue;
            };
            let texture =
                self.visual_cache
                    .thumbnail(analysis.as_ref(), asset, source_at, PICTURE_PIXELS);
            if let Some(texture) = texture {
                self.multicam.strip.pictures.insert(
                    angle.asset,
                    Picture {
                        path: asset.path.clone(),
                        fingerprint: asset.source_fingerprint.clone(),
                        source_at,
                        texture,
                    },
                );
            }
        }
    }
}

fn has_synced_cameras(document: &Document) -> bool {
    let synced = |asset: AssetId| {
        document.catalog.sync_groups.iter().any(|group| {
            group.members.iter().any(|member| member.asset == asset)
                && group
                    .members
                    .iter()
                    .any(|member| is_camera(document, member.asset))
        })
    };
    !document.catalog.sync_groups.is_empty()
        && document
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .any(|clip| clip.content.is_media() && synced(clip.asset))
}

pub(crate) fn is_camera(document: &Document, asset: AssetId) -> bool {
    document
        .asset(asset)
        .is_some_and(|asset| matches!(asset.kind, MediaKind::Video | MediaKind::AudioVideo))
}

fn angle_card(ui: &mut egui::Ui, angle: &Angle, picture: Option<&Picture>) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(PICTURE, egui::Sense::click());
    record_keyed_rect("angle", angle.number as u64, rect);
    let has_picture = angle.source_at.is_some();
    response.widget_info(|| {
        let state = if has_picture { "" } else { ", no picture here" };
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            has_picture,
            angle.showing,
            format!("Camera {}, {}{state}", angle.number, angle.name),
        )
    });
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, radius::SM, color::MEDIA_SHADOW);
    if !has_picture {
        painter.text(
            rect.center() - egui::vec2(0.0, 6.0),
            egui::Align2::CENTER_CENTER,
            "Not recording",
            egui::FontId::proportional(type_size::CAPTION),
            color::TEXT_MUTED,
        );
    } else if let Some(picture) = picture {
        // A picture of another moment is dimmed until the new one arrives.
        let tint = if Some(picture.source_at) == angle.source_at {
            egui::Color32::WHITE
        } else {
            egui::Color32::from_white_alpha(120)
        };
        let size = picture.texture.size_vec2();
        let fitted = size * (rect.width() / size.x).min(rect.height() / size.y);
        painter.image(
            picture.texture.id(),
            egui::Rect::from_center_size(rect.center(), fitted),
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            tint,
        );
    }
    paint_name(&painter, rect, angle);
    let stroke = if angle.showing {
        egui::Stroke::new(2.0, color::ACCENT)
    } else if response.hovered() || response.has_focus() {
        egui::Stroke::new(1.0, color::TEXT_SECONDARY)
    } else {
        egui::Stroke::new(1.0, color::BORDER_SUBTLE)
    };
    painter.rect_stroke(rect, radius::SM, stroke, egui::StrokeKind::Inside);
    response.on_hover_text(&angle.name)
}

fn paint_name(painter: &egui::Painter, rect: egui::Rect, angle: &Angle) {
    let bar = egui::Rect::from_min_max(rect.left_bottom() - egui::vec2(0.0, 17.0), rect.max);
    painter.rect_filled(bar, radius::NONE, color::MEDIA_SCRIM_78);
    let badge = egui::Rect::from_min_size(bar.min, egui::vec2(17.0, 17.0));
    let ink = if angle.showing {
        painter.rect_filled(badge, radius::NONE, color::ACCENT);
        color::CANVAS
    } else {
        color::TEXT_PRIMARY
    };
    painter.text(
        badge.center(),
        egui::Align2::CENTER_CENTER,
        angle.number,
        theme::semibold(type_size::CAPTION),
        ink,
    );
    let name = egui::text::LayoutJob::simple_singleline(
        angle.name.clone(),
        egui::FontId::proportional(type_size::CAPTION),
        color::TEXT_PRIMARY,
    );
    let name = painter.layout_job(egui::text::LayoutJob {
        wrap: egui::text::TextWrapping::truncate_at_width(bar.width() - badge.width() - 8.0),
        ..name
    });
    let top = bar.center().y - name.size().y * 0.5;
    painter.galley(
        egui::pos2(badge.right() + space::ONE, top),
        name,
        color::TEXT_PRIMARY,
    );
}

/// Why a switch was refused, with times as the person sees them.
pub(crate) fn refusal(document: &Document, error: &AngleError) -> String {
    let time = |at: &TimeCode| format_timecode((*at).max(TimeCode::ZERO), document.fps);
    match error {
        AngleError::NoSyncedCameras(_) => "There are no synced cameras at the playhead.".to_owned(),
        AngleError::UnknownAngle(number) => format!("There is no camera {number} here."),
        AngleError::AlreadyShowing(name) => format!("{name} is already showing."),
        AngleError::Gap {
            name, start, end, ..
        } => format!(
            "{name} was not recording here. Its picture runs from {} to {}.",
            time(start),
            time(end)
        ),
        AngleError::ShotNotCovered { name, start, end } => format!(
            "{name} does not cover this whole shot. Its picture runs from {} to {}.",
            time(start),
            time(end)
        ),
        AngleError::NoShot(_) => "No camera is showing here.".to_owned(),
        AngleError::TrackOccupied(_) => {
            "Another clip is in the way on the cameras\u{2019} track.".to_owned()
        }
        AngleError::PlaysItsOwnSound => "This shot plays its own sound.".to_owned(),
        AngleError::InsideTransition(_) => "A transition is running here.".to_owned(),
        AngleError::FrameRate(name) => format!("{name} has no matching frame here."),
        other => format!("The cameras were not switched: {other}."),
    }
}

#[cfg(test)]
impl KinewrightApp {
    pub(crate) fn angle_words(&self) -> String {
        let session = self.focused();
        let words = self.multicam.strip.words(
            session.view(),
            session.screen_id(),
            session.revision,
            self.program_position(),
        );
        words.map_or_else(String::new, |said| said.text.clone())
    }
}
