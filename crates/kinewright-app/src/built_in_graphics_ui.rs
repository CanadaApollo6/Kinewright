//! **Add graphic…**: the graphics that come with the editor, each with a
//! picture of how it looks in this project. Choosing one opens the dialog that
//! also places copies of shots.

use std::collections::BTreeMap;
use std::sync::Arc;

use eframe::egui;
use kinewright_agent::graphic_copy;
use kinewright_core::{
    AudioMix, BuiltInGraphic, Clip, ClipContent, Document, MAIN_TIMELINE, Rational, SolidColor,
    TimeCode, Track, TrackKind,
};

use crate::{
    app::KinewrightApp,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    studio::Mode,
    theme::{self, color, space, type_size},
};

/// Wide enough for a card on a display drawn at twice the size.
const PICTURE_WIDTH: u32 = 384;
/// The room a card gives its picture. A portrait project has narrow pictures.
const PICTURE_SIZE: egui::Vec2 = egui::vec2(192.0, 108.0);
const COLUMNS: usize = 3;

/// The project settings a picture was drawn for.
type Drawn = ((u32, u32), Rational);

#[derive(Default)]
pub(crate) struct GraphicPicker {
    /// The project it is open for.
    open: Option<u64>,
    drawn: Option<Drawn>,
    /// `None` for a graphic that could not be drawn.
    pictures: BTreeMap<&'static str, Option<egui::TextureHandle>>,
    rendering: bool,
}

impl KinewrightApp {
    pub(crate) fn add_graphic_button(&mut self, ui: &mut egui::Ui) {
        let blocked = self.graphic_placement_block("add a graphic");
        let mut button = ui
            .add_enabled(blocked.is_none(), egui::Button::new("Add graphic…").small())
            .on_hover_text("Add a ready-made animated title, label or statistic");
        if let Some(reason) = blocked {
            button = button.on_disabled_hover_text(reason);
        }
        record_strip_rect("graphic_add", button.rect);
        if button.clicked() {
            self.graphic_picker.open = Some(self.focused().id);
        }
    }

    pub(crate) fn show_graphic_picker(&mut self, ctx: &egui::Context) {
        let session = self.focused();
        if self.graphic_picker.open != Some(session.id)
            || session.studio.mode != Mode::Editor
            || session.studio.selection.is_some()
            || session.open_timeline() != MAIN_TIMELINE
        {
            self.graphic_picker.open = None;
            return;
        }
        self.draw_next_picture(ctx);
        let blocked = self.graphic_placement_block("add a graphic");
        let mut open = true;
        let mut chosen = None;
        egui::Window::new("Add graphic")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label("Choose one, then fill in its words, colours and length.");
                ui.add_space(space::TWO);
                if let Some(reason) = &blocked {
                    ui.colored_label(color::STATUS_WARNING, reason);
                }
                let height = (ui.ctx().content_rect().height() - 160.0).max(160.0);
                egui::ScrollArea::vertical()
                    .id_salt("graphic-picker")
                    .max_height(height)
                    // Both rows of cards, when the window has room for them.
                    .min_scrolled_height(height.min(420.0))
                    .show(ui, |ui| {
                        ui.add_enabled_ui(blocked.is_none(), |ui| {
                            chosen = self.graphic_picker.cards(ui);
                        });
                    });
            });
        if let Some(graphic) = chosen {
            self.graphic_picker.open = None;
            self.open_built_in_dialog(graphic);
        } else if !open || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.graphic_picker.open = None;
        }
    }

    /// Draw the first picture that is missing, one at a time and off the
    /// window's thread.
    fn draw_next_picture(&mut self, ctx: &egui::Context) {
        let document = Arc::clone(&self.focused().document);
        let settings = (document.resolution, document.fps);
        let picker = &mut self.graphic_picker;
        if picker.drawn != Some(settings) {
            picker.drawn = Some(settings);
            picker.pictures.clear();
        }
        if picker.rendering {
            return;
        }
        let Some(graphic) = BuiltInGraphic::ALL
            .into_iter()
            .find(|graphic| !picker.pictures.contains_key(graphic.id()))
        else {
            return;
        };
        picker.rendering = true;
        let analysis = self.focused().analysis();
        self.off_ui(
            ctx,
            move || {
                let (view, at) = picture_of(&document, graphic).ok()?;
                analysis
                    .thumbnail_for_document(Arc::new(view), at, PICTURE_WIDTH)
                    .ok()
            },
            move |app, ctx, frame| {
                let picker = &mut app.graphic_picker;
                picker.rendering = false;
                if picker.drawn != Some(settings) {
                    return;
                }
                let picture = frame.map(|frame| {
                    ctx.load_texture(
                        format!("graphic-{}", graphic.id()),
                        egui::ColorImage::from_rgba_unmultiplied(
                            [frame.width as usize, frame.height as usize],
                            &frame.pixels,
                        ),
                        egui::TextureOptions::LINEAR,
                    )
                });
                picker.pictures.insert(graphic.id(), picture);
            },
        );
    }
}

impl GraphicPicker {
    fn cards(&self, ui: &mut egui::Ui) -> Option<BuiltInGraphic> {
        let mut chosen = None;
        for (row, graphics) in BuiltInGraphic::ALL.chunks(COLUMNS).enumerate() {
            if row > 0 {
                ui.add_space(space::TWO);
            }
            ui.horizontal_top(|ui| {
                for graphic in graphics {
                    if self.card(ui, *graphic) {
                        chosen = Some(*graphic);
                    }
                }
            });
        }
        chosen
    }

    fn card(&self, ui: &mut egui::Ui, graphic: BuiltInGraphic) -> bool {
        let picture = self.pictures.get(graphic.id());
        let card = theme::card_frame(false)
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(PICTURE_SIZE.x);
                    let (space, _) = ui.allocate_exact_size(PICTURE_SIZE, egui::Sense::hover());
                    paint_picture(ui, space, picture);
                    ui.add_space(space::ONE);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(graphic.name())
                                .font(theme::semibold(type_size::BODY)),
                        )
                        .selectable(false),
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(graphic.summary()).color(color::TEXT_MUTED),
                        )
                        .selectable(false)
                        .wrap(),
                    );
                });
            })
            .response;
        let id = ui.id().with(("graphic-card", graphic.id()));
        let button = ui.interact(card.rect, id, egui::Sense::click());
        button.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), graphic.name())
        });
        if button.hovered() || button.has_focus() {
            ui.painter().rect_stroke(
                card.rect,
                theme::radius::MD,
                egui::Stroke::new(1.0, color::ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        let index = BuiltInGraphic::ALL.iter().position(|held| *held == graphic);
        record_keyed_rect("graphic_card", index.unwrap_or(0) as u64, card.rect);
        button.clicked()
    }
}

/// The picture in the middle of its space, at its own shape.
fn paint_picture(ui: &egui::Ui, space: egui::Rect, picture: Option<&Option<egui::TextureHandle>>) {
    let painter = ui.painter();
    painter.rect_filled(space, theme::radius::SM, color::MEDIA_SHADOW);
    let message = match picture {
        Some(Some(texture)) => {
            let size = texture.size_vec2();
            let scale = (space.width() / size.x).min(space.height() / size.y);
            painter.image(
                texture.id(),
                egui::Rect::from_center_size(space.center(), size * scale),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            return;
        }
        Some(None) => "No picture",
        None => "Drawing…",
    };
    painter.text(
        space.center(),
        egui::Align2::CENTER_CENTER,
        message,
        egui::FontId::proportional(type_size::BODY),
        color::TEXT_MUTED,
    );
}

/// The graphic at rest, as a timeline of its own. One that leaves the picture
/// showing stands on a plain grey one.
fn picture_of(
    document: &Document,
    graphic: BuiltInGraphic,
) -> Result<(Document, TimeCode), String> {
    let shot = graphic_copy::built_in_template(document, graphic)?;
    let rest = graphic_copy::hold(&shot)?.start;
    let mut tracks = shot.tracks;
    if !graphic.fills_the_frame() {
        let grey = ClipContent::Solid(SolidColor {
            r: 0x6B,
            g: 0x74,
            b: 0x7D,
        });
        let next = tracks.iter().map(|track| track.id.0).max().unwrap_or(0) + 1;
        let backdrop = Track {
            id: kinewright_core::TrackId(next),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip::showing(
                kinewright_core::ClipId(next),
                grey,
                TimeCode::ZERO..shot.duration,
                TimeCode::ZERO,
            )],
        };
        tracks.insert(0, backdrop);
    }
    let view = Document {
        tracks,
        composites: Vec::new(),
        opened: None,
        markers: Vec::new(),
        motion_tracks: BTreeMap::new(),
        audio_mix: AudioMix::default(),
        duration: shot.duration,
        ..document.clone()
    };
    view.validate().map_err(|error| error.to_string())?;
    Ok((view, rest))
}

#[cfg(test)]
#[path = "built_in_graphics_ui_tests.rs"]
mod tests;
