//! MO3 layer parenting in the editor: choosing the clip a layer follows,
//! showing it on the timeline, controllers, and moving a carried layer in the
//! viewer. See `docs/MO3-COMPOSITE-SHOTS.md`, "Layer parenting".

use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashMap},
};

use eframe::egui;
use kinewright_core::{
    Clip, ClipContent, ClipId, Document, Effect, EffectId, OpError, Operation, ParamValue,
    ParentLink, ParentOffset, TimeCode, Timeline, TrackId, TrackKind,
};

use crate::{
    app::KinewrightApp,
    inspector_ui::InspectorEdits,
    mixer_ui::{record_keyed_rect, record_strip_rect},
    theme::color,
    timeline_ui::{format_timecode, generated_clip_placement, lane_caption},
};

/// A clip with a transform and no picture: a solid whose opacity is held at
/// zero. The renderer draws nothing for it, in the viewer or in an export.
pub(crate) fn is_controller(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Solid(_))
        && clip.effects.iter().any(|effect| {
            effect.name == "opacity"
                && effect.enabled
                && effect.enabled_curve.is_none()
                && effect.keyframes.is_empty()
                && effect.integer_parameter_at("percent", TimeCode::ZERO) == Some(0)
        })
}

/// What a person calls a clip.
fn clip_name(document: &Document, clip: &Clip) -> String {
    match &clip.content {
        ClipContent::Solid(_) if is_controller(clip) => "Controller".to_owned(),
        ClipContent::Solid(_) => "Solid".to_owned(),
        ClipContent::Title(title) => (title.text.lines())
            .find(|line| !line.trim().is_empty())
            .unwrap_or("Title")
            .chars()
            .take(40)
            .collect(),
        _ => crate::studio::clip_label(document, clip),
    }
}

/// The clips with a picture on one timeline and the track each is on, found
/// once, and only when one is asked for.
pub(crate) struct PlacedClips<'a> {
    timeline: Timeline<'a>,
    places: OnceCell<HashMap<ClipId, (usize, &'a Clip)>>,
}

impl<'a> PlacedClips<'a> {
    pub(crate) const fn on(timeline: Timeline<'a>) -> Self {
        Self {
            timeline,
            places: OnceCell::new(),
        }
    }

    fn place(&self, clip: ClipId) -> Option<(usize, &'a Clip)> {
        let places = self.places.get_or_init(|| {
            (self.timeline.tracks.iter().enumerate())
                .filter(|(_, track)| track.kind == TrackKind::Video)
                .flat_map(|(index, track)| track.clips.iter().map(move |clip| (index, clip)))
                .map(|(index, clip)| (clip.id, (index, clip)))
                .collect()
        });
        places.get(&clip).copied()
    }

    /// The track a clip is on, then its name.
    fn name(&self, clip: ClipId) -> Option<String> {
        let (index, clip) = self.place(clip)?;
        let lane = lane_caption(&self.timeline.tracks[index], index).0;
        let name = clip_name(self.timeline.project, clip);
        Some(format!("{lane} \u{b7} {name}"))
    }
}

/// The Inspector's "Parent" row, for a clip on a video track. `at` is the frame
/// on the timeline where a changed parent leaves the clip in place.
pub(crate) fn section(
    ui: &mut egui::Ui,
    document: &Document,
    clip: &Clip,
    at: TimeCode,
    pending: &mut InspectorEdits,
) {
    let link = clip.parent.as_deref().copied().unwrap_or_default();
    let mut chosen = link.clip;
    ui.horizontal(|ui| {
        ui.label("Parent");
        let placed = PlacedClips::on(document.timeline());
        let shown = (chosen.and_then(|id| placed.name(id))).unwrap_or_else(|| "None".to_owned());
        let picker = egui::ComboBox::from_id_salt(("clip-parent", clip.id.0))
            .selected_text(shown)
            .show_ui(ui, |ui| choices(ui, &placed, clip, &mut chosen));
        record_strip_rect("clip_parent", picker.response.rect);
        if link.offset != ParentOffset::NONE {
            let reset = ui.button("Reset offset");
            record_strip_rect("clip_parent_reset", reset.rect);
            if reset.clicked() {
                pending.push(Operation::SetClipParent {
                    clip: clip.id,
                    parent: link.clip,
                    keep_at: None,
                    offset: None,
                });
            }
        }
    });
    if chosen != link.clip {
        pending.push(Operation::SetClipParent {
            clip: clip.id,
            parent: chosen,
            keep_at: Some(at),
            offset: None,
        });
    }
}

fn choices(ui: &mut egui::Ui, placed: &PlacedClips<'_>, clip: &Clip, chosen: &mut Option<ClipId>) {
    let none = ui.selectable_value(chosen, None, "None");
    record_strip_rect("clip_parent_none", none.rect);
    let choices: Vec<_> = (placed.timeline.parent_choices(clip.id).into_iter())
        .filter_map(|choice| Some((choice, placed.name(choice.id)?)))
        .collect();
    let mut uses = BTreeMap::<&str, usize>::new();
    for (_, name) in &choices {
        *uses.entry(name).or_default() += 1;
    }
    for (choice, name) in &choices {
        // Several of one name on a track differ by where they start.
        let text = if uses.get(name.as_str()).is_some_and(|uses| *uses > 1) {
            let start = format_timecode(choice.timeline_start, placed.timeline.fps);
            format!("{name} {start}")
        } else {
            name.clone()
        };
        let item = ui.selectable_value(chosen, Some(choice.id), text);
        record_keyed_rect("clip_parent_choice", choice.id.0, item.rect);
    }
}

/// Name the clip a layer follows, on the layer.
pub(crate) fn paint_clip_badge(
    painter: &egui::Painter,
    placed: &PlacedClips<'_>,
    clip: &Clip,
    mut rect: egui::Rect,
) {
    // No room for words, so the parent is not looked up.
    if rect.width() < 48.0 {
        return;
    }
    let Some(parent) = clip.parent_clip().and_then(|id| placed.name(id)) else {
        return;
    };
    if clip.track_matte.is_some() {
        // The matte's name takes the right half.
        let right = rect.right().min(painter.clip_rect().right());
        rect.max.x = right - rect.width() / 2.0;
    }
    let text = format!("Parent: {parent}");
    crate::track_matte_ui::paint_badge(painter, rect, text, ("clip_parent_badge", clip.id.0));
}

/// Where the parents of a clip take the points of the painted picture.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Carrying {
    image: egui::Rect,
    rows: Option<[f64; 6]>,
}

impl Carrying {
    pub(crate) fn of(document: &Document, clip: &Clip, at: TimeCode, image: egui::Rect) -> Self {
        let rows = (document.timeline().carrier(clip, at))
            .map(|placement| placement.shares(document.resolution));
        Self { image, rows }
    }

    /// From where the clip's own transform puts a point to where it is seen.
    #[allow(
        clippy::many_single_char_names,
        reason = "the four parts of a matrix and the two of a point"
    )]
    pub(crate) fn seen(&self, at: egui::Pos2) -> egui::Pos2 {
        let Some([a, b, x, c, d, y]) = self.rows else {
            return at;
        };
        let [across, down] = self.share(at);
        self.place([a * across + b * down + x, c * across + d * down + y])
    }

    /// Back from the screen. `None` when the parents leave no size to the
    /// picture.
    #[allow(
        clippy::many_single_char_names,
        reason = "the four parts of a matrix and the two of a point"
    )]
    pub(crate) fn own(&self, at: egui::Pos2) -> Option<egui::Pos2> {
        let Some([a, b, x, c, d, y]) = self.rows else {
            return Some(at);
        };
        let area = a * d - b * c;
        let [across, down] = self.share(at);
        let (across, down) = (across - x, down - y);
        (area.abs() > f64::EPSILON).then(|| {
            self.place([
                (d * across - b * down) / area,
                (a * down - c * across) / area,
            ])
        })
    }

    fn share(&self, at: egui::Pos2) -> [f64; 2] {
        let from = at - self.image.center();
        [
            f64::from(from.x) / f64::from(self.image.width().max(1.0)),
            f64::from(from.y) / f64::from(self.image.height().max(1.0)),
        ]
    }

    #[allow(clippy::cast_possible_truncation, reason = "screen points are f32")]
    fn place(&self, [across, down]: [f64; 2]) -> egui::Pos2 {
        self.image.center()
            + egui::vec2(
                (across * f64::from(self.image.width())) as f32,
                (down * f64::from(self.image.height())) as f32,
            )
    }
}

/// A selected controller in the viewer.
pub(crate) fn paint_cross(painter: &egui::Painter, at: egui::Pos2) {
    const ARM: f32 = 9.0;
    for (width, line) in [(3.0, color::PANEL), (1.0, color::ACCENT)] {
        let stroke = egui::Stroke::new(width, line);
        painter.hline(at.x - ARM..=at.x + ARM, at.y, stroke);
        painter.vline(at.x, at.y - ARM..=at.y + ARM, stroke);
    }
    record_strip_rect(
        "viewer_controller",
        egui::Rect::from_center_size(at, egui::Vec2::splat(2.0 * ARM)),
    );
}

/// The edits that place a controller at the playhead, on a new track when none
/// has room.
fn controller_operations(
    document: &Document,
    playhead: TimeCode,
    target: Option<TrackId>,
) -> Result<Vec<Operation>, String> {
    let mut operations = Vec::new();
    let solid = generated_clip_placement(document, false, None, playhead, target);
    let solid = match solid {
        Err(refusal) if !refusal.overflow => {
            let track = document
                .next_track_id()
                .map_err(|error| error.to_string())?;
            let added = Operation::AddTrack {
                track: crate::timeline_ui::empty_track(track, TrackKind::Video),
            };
            let mut roomier = document.clone();
            (added.apply(&mut roomier)).map_err(|error| error.to_string())?;
            operations.push(added);
            generated_clip_placement(&roomier, false, None, playhead, Some(track))
        }
        placed => placed,
    };
    operations.push(solid.map_err(|refusal| refusal.to_string())?);
    let clip = document.next_clip_id().map_err(|error| error.to_string())?;
    let neutral = |name: &str| -> BTreeMap<String, ParamValue> {
        kinewright_core::effect_descriptor(name)
            .into_iter()
            .flat_map(|descriptor| descriptor.parameters)
            .map(|one| (one.name.to_owned(), ParamValue::Integer(one.neutral)))
            .collect()
    };
    let hidden = BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0))]);
    for (id, name, parameters) in [
        (1, "transform", neutral("transform")),
        (2, "opacity", hidden),
    ] {
        operations.push(Operation::AddEffect {
            clip,
            effect: Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(id),
                name: name.to_owned(),
                parameters,
                keyframes: BTreeMap::new(),
            },
        });
    }
    Ok(operations)
}

#[cfg(test)]
thread_local! {
    /// How often an edit was tried out for layers to let go.
    static TRIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Let go of the layers that follow a clip an edit takes away or covers, so the
/// edit can be made. They stay where they are on screen at `at`, and it is all
/// one undo step. Edits core refuses for another reason come back as they were,
/// and so does a followed clip that is moved among the sound.
pub(crate) fn letting_go(
    document: &Document,
    at: TimeCode,
    operations: Vec<Operation>,
) -> Vec<Operation> {
    let follows = |clip: &Clip| clip.parent_clip().is_some();
    if !document.timeline().video_clips().any(follows) {
        return operations;
    }
    #[cfg(test)]
    TRIED.set(TRIED.get() + 1);
    let mut working = document.clone();
    let mut planned = Vec::with_capacity(operations.len());
    for operation in &operations {
        match operation.apply(&mut working) {
            Ok(()) => {}
            Err(OpError::MissingClipParent { .. }) => {
                let lost = kinewright_core::parents_taken_away(&working, operation);
                let children = (working.tracks.iter_mut())
                    .flat_map(|track| &mut track.clips)
                    .filter(|clip| clip.parent_clip().is_some_and(|id| lost.contains(&id)));
                // Only their links matter to what comes next. Core works out
                // the offsets when it applies the plan.
                for clip in children {
                    clip.parent = None;
                    planned.push(Operation::SetClipParent {
                        clip: clip.id,
                        parent: None,
                        keep_at: Some(at),
                        offset: None,
                    });
                }
                if operation.apply(&mut working).is_err() {
                    return operations;
                }
            }
            Err(_) => return operations,
        }
        planned.push(operation.clone());
    }
    planned
}

/// What an edit did to layers that follow another, where it would go unseen: it
/// took away what they followed, or moved them against its keys.
pub(crate) fn notice(before: &Document, after: &Document) -> Option<String> {
    let layers = |count: usize| {
        if count == 1 {
            "1 layer".to_owned()
        } else {
            format!("{count} layers")
        }
    };
    let mut freed = BTreeMap::<ClipId, usize>::new();
    let followed = |document: &Document| -> BTreeMap<ClipId, ClipId> {
        (document.timelines())
            .flat_map(|timeline| timeline.video_clips())
            .filter_map(|clip| Some((clip.id, clip.parent_clip()?)))
            .collect()
    };
    let old = followed(before);
    if old.is_empty() {
        return None;
    }
    let there: BTreeMap<ClipId, Option<&ParentLink>> = (after.timelines())
        .flat_map(|timeline| timeline.video_clips())
        .map(|clip| (clip.id, clip.parent.as_deref()))
        .collect();
    for (clip, parent) in &old {
        let free = there
            .get(clip)
            .is_some_and(|link| link.is_none_or(|link| link.clip.is_none()));
        if free && !there.contains_key(parent) {
            *freed.entry(*parent).or_default() += 1;
        }
    }
    let mut said = Vec::new();
    match freed.iter().collect::<Vec<_>>().as_slice() {
        [] => {}
        [(parent, count)] => {
            let name = (before.timelines())
                .find_map(|timeline| PlacedClips::on(timeline).name(**parent))
                .unwrap_or_else(|| "a clip".to_owned());
            let verb = if **count == 1 { "follows" } else { "follow" };
            said.push(format!("{} no longer {verb} {name}", layers(**count)));
        }
        several => {
            let count = several.iter().map(|(_, count)| **count).sum();
            said.push(format!("{} no longer follow a parent", layers(count)));
        }
    }
    let slipped = kinewright_core::slipped_layers(before, after).len();
    if slipped > 0 {
        let end = if slipped == 1 {
            "is out of step with its parent"
        } else {
            "are out of step with their parents"
        };
        said.push(format!("{} {end}", layers(slipped)));
    }
    (!said.is_empty()).then(|| said.join(". "))
}

/// Layers of the open timeline whose picture an edit moved through what they
/// follow, though nothing of their own changed.
pub(crate) fn carried_anew(old: &Document, new: &Document) -> Vec<ClipId> {
    fn clips(document: &Document) -> BTreeMap<ClipId, &Clip> {
        (document.timeline().video_clips())
            .map(|clip| (clip.id, clip))
            .collect()
    }
    let children = || (new.timeline().video_clips()).filter(|clip| clip.parent_clip().is_some());
    if children().next().is_none() {
        return Vec::new();
    }
    let (were, are) = (clips(old), clips(new));
    let same_place = |was: &Clip, is: &Clip| {
        let places = |effect: &&Effect| effect.name == "transform";
        was.parent == is.parent
            && (was.effects.iter().filter(places)).eq(is.effects.iter().filter(places))
    };
    let moved = |clip: &Clip| (were.get(&clip.id)).is_some_and(|was| !same_place(was, clip));
    let mut found = kinewright_core::slipped_layers(old, new);
    for child in children() {
        let above = |clip: &Clip| clip.parent_clip().and_then(|id| are.get(&id).copied());
        let mut line = std::iter::successors(above(child), |clip| above(clip));
        if line.any(&moved) {
            found.push(child.id);
        }
    }
    found
}

impl KinewrightApp {
    pub(crate) fn add_controller(&mut self) {
        let session = self.focused();
        let planned = controller_operations(
            session.view(),
            session.position,
            session.source_video_target,
        );
        match planned {
            Ok(operations) => self.send_operations(operations),
            Err(error) => self.status = error,
        }
    }
}

#[cfg(test)]
#[path = "parent_ui_tests.rs"]
mod tests;
