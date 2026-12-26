//! Finding new words that run into another title before a copy is placed.
//!
//! This compares text areas on one still frame. It draws no pixels, so two
//! areas can overlap where no letters touch.

use std::collections::BTreeMap;

use kinewright_core::{
    Clip, ClipId, CompositeShot, Document, Parents, TemplateFields, TimeCode, Title,
    TitlePixelBounds, title_layout,
};
use kinewright_media::{OverlayGeometry, project_text_box, review_layer_reshapes_below_at};

use super::{Field, layers, timing};

/// Two titles whose text areas overlap more with a copy's new words than with
/// the original ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextOverlap {
    /// The two layers in the original shot, with the lower ID first.
    pub first: ClipId,
    pub second: ClipId,
    /// The name of the template field, or "Layer N" for any other title.
    pub first_label: String,
    pub second_label: String,
    /// The frame of the copy that was checked, the same for every pair.
    pub at: TimeCode,
}

/// Where a title's words are with the original text and with the new text.
struct Words {
    clip: ClipId,
    before: TitlePixelBounds,
    after: TitlePixelBounds,
}

/// The copy still has the source layer IDs. A length change already found
/// the first still frame with the new words. Otherwise find it only when
/// text changed, and skip this estimate if the graphic never holds still.
pub(super) fn text_overlaps(
    document: &Document,
    copy: &CompositeShot,
    changes: &BTreeMap<ClipId, &Field>,
    still_start: Option<TimeCode>,
) -> Vec<TextOverlap> {
    if !layers(copy).any(|clip| edited(clip, changes).is_some()) {
        return Vec::new();
    }
    let at = match still_start {
        Some(start) => start,
        None => match timing::still_part(copy, changes) {
            Ok(range) => TimeCode(range.start),
            Err(_) => return Vec::new(),
        },
    };
    let shown: Vec<_> = layers(copy).filter(|clip| is_shown(clip, at)).collect();
    let parents = Parents::of(document.stored_timeline(copy), shown.iter().copied());
    // An adjustment layer that moves or crops the picture takes every title
    // below it somewhere this cannot follow.
    let lowest = shown
        .iter()
        .rposition(|clip| review_layer_reshapes_below_at(&parents, clip, at))
        .unwrap_or(0);
    let mut titles: Vec<_> = shown[lowest..]
        .iter()
        .filter_map(|clip| {
            let title = clip.content.title()?;
            let before = text_area(&parents, clip, title, at)?;
            let after = match edited(clip, changes) {
                Some(text) => {
                    let replacement = Title {
                        text: text.into(),
                        words_revealed_curve: None,
                        lettering: title.lettering.clone(),
                        ..*title
                    };
                    text_area(&parents, clip, &replacement, at)?
                }
                None => before,
            };
            Some(Words {
                clip: clip.id,
                before,
                after,
            })
        })
        .collect();
    titles.sort_unstable_by_key(|words| words.clip);

    let mut overlaps = Vec::new();
    for (index, first) in titles.iter().enumerate() {
        for second in &titles[index + 1..] {
            // Two titles that keep their words never overlap more than before.
            if shared_pixels(first.after, second.after) > shared_pixels(first.before, second.before)
            {
                overlaps.push(TextOverlap {
                    first: first.clip,
                    second: second.clip,
                    first_label: label(copy, first.clip),
                    second_label: label(copy, second.clip),
                    at,
                });
            }
        }
    }
    overlaps
}

fn edited<'a>(clip: &Clip, changes: &BTreeMap<ClipId, &'a Field>) -> Option<&'a str> {
    let Field::Text { value, .. } = *changes.get(&clip.id)? else {
        return None;
    };
    (clip.content.title()?.text.as_ref() != value).then_some(value)
}

fn is_shown(clip: &Clip, at: TimeCode) -> bool {
    let local = at.0 - clip.timeline_start.0;
    let length = clip.source_range.end.0 - clip.source_range.start.0;
    (0..length).contains(&local) && clip.is_enabled_at(TimeCode(local))
}

/// Where the words of `title` land when `clip` shows it at frame `at`. The area
/// is empty when they cannot be seen, and `None` when it cannot be worked out.
///
/// All the words count, even where an original that appears word by word still
/// waits for some. An overlap in the finished design is not a new one.
fn text_area(
    parents: &Parents<'_>,
    clip: &Clip,
    title: &Title,
    at: TimeCode,
) -> Option<TitlePixelBounds> {
    if title.word_count() == 0 {
        return Some(TitlePixelBounds::default());
    }
    let size = parents.timeline().resolution;
    let bounds = title_layout(title, size)?.text_bounds;
    match project_text_box(parents, clip, at, bounds).ok()? {
        OverlayGeometry::Hidden => Some(TitlePixelBounds::default()),
        OverlayGeometry::Unresolved => None,
        OverlayGeometry::Visible(area) => Some(area),
    }
}

fn shared_pixels(a: TitlePixelBounds, b: TitlePixelBounds) -> i64 {
    let width = a.right.min(b.right) - a.left.max(b.left);
    let height = a.bottom.min(b.bottom) - a.top.max(b.top);
    i64::from(width.max(0)) * i64::from(height.max(0))
}

fn label(shot: &CompositeShot, clip: ClipId) -> String {
    match &shot.template_fields {
        TemplateFields::Selected(selected) => selected
            .iter()
            .find(|field| field.clip == clip)
            .map(|field| field.name.clone()),
        TemplateFields::All => None,
    }
    .unwrap_or_else(|| format!("Layer {clip}"))
}
