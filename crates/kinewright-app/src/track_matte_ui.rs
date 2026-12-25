//! MO5: choosing the track that shapes a clip, and showing on the timeline
//! which clip is shaped and by what.

use eframe::egui;
use kinewright_core::{Clip, Document, MatteChannel, Operation, Track, TrackId, TrackMatte};

use crate::{
    inspector_ui::InspectorEdits,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    theme::{self, color, radius, space, type_size},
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
        ui.label("Track matte").on_hover_text(
            "Show this clip only where another track has a picture, such as inside the letters \
             of a title. That track is then not drawn on its own.",
        );
        let source = egui::ComboBox::from_id_salt(("clip-track-matte", clip.id.0))
            .selected_text(chosen.map_or_else(
                || "None".to_owned(),
                |matte| track_name(document, matte.track),
            ))
            .show_ui(ui, |ui| {
                let none = ui.selectable_value(&mut chosen, None, "None");
                record_strip_rect("track_matte_none", none.rect);
                let kept = clip.track_matte;
                let timeline = document.timeline();
                let choices = timeline.matte_choices(clip.id);
                if choices.is_empty() {
                    ui.weak("Add another video track to use as a matte.");
                }
                for track in choices {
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
                let button = ui
                    .selectable_value(&mut matte.channel, channel, channel_label(channel))
                    .on_hover_text(match channel {
                        MatteChannel::Alpha => "Show the clip where the matte is solid",
                        MatteChannel::Luma => "Show the clip where the matte is bright",
                    });
                record_strip_rect(channel_label(channel), button.rect);
            }
            let invert = ui
                .checkbox(&mut matte.invert, "Invert")
                .on_hover_text("Show the clip everywhere else instead");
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
    let Some(matte) = clip.track_matte else {
        return;
    };
    let width = rect.width() - 4.0 * space::ONE;
    if width < 24.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple(
        format!("Matte: {}", track_name(document, matte.track)),
        egui::FontId::new(type_size::MICRO, egui::FontFamily::Proportional),
        color::TEXT_PRIMARY,
        width,
    );
    job.wrap.max_rows = 1;
    let galley = painter.layout_job(job);
    let at = egui::pos2(rect.left() + 2.0 * space::ONE, rect.top() + 21.0);
    let pill = egui::Rect::from_min_size(at, galley.size()).expand(2.0);
    painter.rect_filled(pill, radius::SM, color::SURFACE_RAISED);
    painter.galley(at, galley, color::TEXT_PRIMARY);
    record_keyed_rect("clip_matte_badge", clip.id.0, pill);
}

/// Mark a track that shapes a clip, under the icon in its header.
pub(crate) fn paint_track_mark(
    ui: &egui::Ui,
    document: &Document,
    track: &Track,
    icon: egui::Rect,
) {
    let users = document.timeline().matte_users(track.id).count();
    if users == 0 {
        return;
    }
    let galley = (ui.painter()).layout_job(theme::caps_label("MATTE", color::ACCENT));
    let mark = egui::Rect::from_min_size(icon.left_bottom(), galley.size());
    ui.painter().galley(mark.min, galley, color::ACCENT);
    let shapes = if users == 1 { "a clip" } else { "clips" };
    ui.interact(
        mark,
        ui.make_persistent_id(("track-matte", track.id.0)),
        egui::Sense::hover(),
    )
    .on_hover_text(format!(
        "This track shapes {shapes} on another track, and is not drawn on its own meanwhile."
    ));
    record_keyed_rect("track_matte_mark", track.id.0, mark);
}

#[cfg(test)]
#[path = "track_matte_ui_tests.rs"]
mod tests;
