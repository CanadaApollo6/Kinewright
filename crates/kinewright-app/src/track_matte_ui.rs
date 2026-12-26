//! MO5: choosing the track that shapes a clip, and showing on the timeline
//! which clip is shaped and by what.

use eframe::egui;
use kinewright_core::{Clip, Document, MatteChannel, Operation, Track, TrackId, TrackMatte};

use crate::{
    inspector_ui::InspectorEdits,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    theme::{color, radius, space, type_size},
    timeline_ui::lane_caption,
};

/// The name a person sees on a track's header.
fn track_name(document: &Document, id: TrackId) -> String {
    (document.tracks.iter().enumerate())
        .find(|(_, track)| track.id == id)
        .map_or_else(
            || format!("Track {id}"),
            |(index, track)| lane_caption(track, index).0,
        )
}

const fn channel_label(channel: MatteChannel) -> &'static str {
    match channel {
        MatteChannel::Alpha => "Opacity",
        MatteChannel::Luma => "Brightness",
    }
}

/// The Inspector's "Track matte" section, for a clip on a video track.
pub(crate) fn section(
    ui: &mut egui::Ui,
    document: &Document,
    clip: &Clip,
    pending: &mut InspectorEdits,
) {
    let mut chosen = clip.track_matte;
    ui.horizontal(|ui| {
        ui.label("Track matte");
        let source = egui::ComboBox::from_id_salt(("clip-track-matte", clip.id.0))
            .selected_text(chosen.map_or_else(
                || "None".to_owned(),
                |matte| track_name(document, matte.track),
            ))
            .show_ui(ui, |ui| {
                let none = ui.selectable_value(&mut chosen, None, "None");
                record_strip_rect("track_matte_none", none.rect);
                let kept = clip.track_matte;
                for track in document.timeline().matte_choices(clip.id) {
                    let matte = TrackMatte {
                        track: track.id,
                        channel: kept.map_or_else(MatteChannel::default, |matte| matte.channel),
                        invert: kept.is_some_and(|matte| matte.invert),
                    };
                    let name = track_name(document, track.id);
                    let item = ui.selectable_value(&mut chosen, Some(matte), name);
                    record_keyed_rect("track_matte_track", track.id.0, item.rect);
                }
            });
        record_strip_rect("track_matte_source", source.response.rect);
    });
    if let Some(matte) = &mut chosen {
        ui.horizontal(|ui| {
            for channel in MatteChannel::ALL {
                let label = channel_label(channel);
                let button = ui.selectable_value(&mut matte.channel, channel, label);
                record_strip_rect(label, button.rect);
            }
            let invert = ui.checkbox(&mut matte.invert, "Invert");
            record_strip_rect("track_matte_invert", invert.rect);
        });
    }
    if chosen != clip.track_matte {
        pending.push(Operation::SetClipTrackMatte {
            clip: clip.id,
            matte: chosen,
        });
    }
}

/// Name the track that shapes a clip, on the clip.
pub(crate) fn paint_clip_badge(
    painter: &egui::Painter,
    document: &Document,
    clip: &Clip,
    rect: egui::Rect,
) {
    if let Some(matte) = clip.track_matte {
        let text = format!("Matte: {}", track_name(document, matte.track));
        paint_badge(painter, rect, text, ("clip_matte_badge", clip.id.0));
    }
}

/// Paint a few words at the top right of a clip.
pub(crate) fn paint_badge(
    painter: &egui::Painter,
    rect: egui::Rect,
    text: String,
    (name, id): (&'static str, u64),
) {
    // On the right of what is in view, where the clip's own name leaves room.
    let right = rect.right().min(painter.clip_rect().right()) - 2.0 * space::ONE;
    let width = rect.width() / 2.0 - 2.0 * space::ONE;
    if width < 24.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple(
        text,
        egui::FontId::new(type_size::MICRO, egui::FontFamily::Proportional),
        color::TEXT_PRIMARY,
        width,
    );
    job.wrap.max_rows = 1;
    let galley = painter.layout_job(job);
    let left = (right - galley.size().x).max(rect.left() + 2.0 * space::ONE);
    let at = egui::pos2(left, rect.top() + space::ONE);
    let pill = egui::Rect::from_min_size(at, galley.size()).expand(2.0);
    painter.rect_filled(pill, radius::SM, color::SURFACE_RAISED);
    painter.galley(at, galley, color::TEXT_PRIMARY);
    record_keyed_rect(name, id, pill);
}

/// Mark a track that shapes a clip, beside the icon in its header: a square
/// with a hole.
pub(crate) fn paint_track_mark(
    ui: &egui::Ui,
    document: &Document,
    track: &Track,
    icon: egui::Rect,
) {
    let uses = |clip: &Clip| {
        clip.track_matte
            .is_some_and(|matte| matte.track == track.id)
    };
    let shaped: Vec<String> = (document.tracks.iter())
        .filter(|other| other.clips.iter().any(uses))
        .map(|other| track_name(document, other.id))
        .collect();
    if shaped.is_empty() {
        return;
    }
    let mark = icon
        .translate(egui::vec2(icon.width() + space::ONE, 0.0))
        .shrink(1.0);
    (ui.painter()).rect_filled(mark, radius::SM, color::ACCENT);
    (ui.painter()).circle_filled(mark.center(), mark.width() / 4.0, color::PANEL);
    ui.interact(
        mark,
        ui.make_persistent_id(("track-matte", track.id.0)),
        egui::Sense::hover(),
    )
    .on_hover_text(format!("Shapes: {}", shaped.join(", ")));
    record_keyed_rect("track_matte_mark", track.id.0, mark);
}

#[cfg(test)]
#[path = "track_matte_ui_tests.rs"]
mod tests;
