use crate::{Timeline, copy_text, with_player};
use kinewright_core::{CaptionPreset, TimeCode, TitleAlignment, TitlePosition};

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_title_text(dst: *mut u8, len: u64) -> u64 {
    with_player(|p| {
        p.timeline
            .lettering()
            .map_or(0, |title| unsafe { copy_text(&title.text, dst, len) })
    })
}

#[unsafe(no_mangle)]
extern "C" fn kw_title_style(field: u64) -> i64 {
    with_player(|p| {
        let t = p.timeline.lettering()?;
        Some(match field {
            0 => i64::from(t.font_size_token),
            1 => i64::from(t.color_token),
            2 => match t.position {
                TitlePosition::Center => 0,
                TitlePosition::LowerThird => 1,
                TitlePosition::Top => 2,
            },
            3 => match t.alignment {
                TitleAlignment::Center => 0,
                TitleAlignment::Left => 1,
                TitleAlignment::Right => 2,
            },
            4 => i64::from(t.background_scrim),
            5 => match t.caption_preset {
                None => 0,
                Some(CaptionPreset::Clean) => 1,
                Some(CaptionPreset::Social) => 2,
                Some(CaptionPreset::Minimal) => 3,
            },
            _ => return None,
        })
    })
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_write_text(
    at: u64,
    duration: u64,
    preset: u64,
    ptr: *const u8,
    len: u64,
) -> u64 {
    with_player(|p| {
        if p.source.is_some() || p.job.is_some() || ptr.is_null() {
            return false;
        }
        if len > 2048 {
            p.notice = "Text exceeds 512 characters".into();
            return false;
        }
        let Ok(text) =
            std::str::from_utf8(unsafe { std::slice::from_raw_parts(ptr, len as usize) })
        else {
            return false;
        };
        if duration == 0 {
            return p.change(|t| t.rewrite_lettering(text));
        }
        let preset = match preset {
            0 => None,
            1 => Some(CaptionPreset::Clean),
            _ => return false,
        };
        let (Ok(at), Ok(duration)) = (i64::try_from(at), i64::try_from(duration)) else {
            return false;
        };
        p.change_at(
            |_| at,
            |t| t.insert_lettering(TimeCode(at), TimeCode(duration), text, preset),
        )
    }) as u64
}

#[unsafe(no_mangle)]
extern "C" fn kw_style_text(field: u64, value: u64) -> u64 {
    with_player(|p| {
        p.source.is_none() && p.job.is_none() && p.change(|t| t.style_lettering(field, value))
    }) as u64
}

#[unsafe(no_mangle)]
extern "C" fn kw_transition(part: u64) -> i64 {
    with_player(|p| {
        let (index, length) = p.timeline.transition()?;
        match part {
            0 => Some(index as i64),
            1 => Some(length as i64),
            _ => None,
        }
    })
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
extern "C" fn kw_set_transition(kind: u64, frames: u64) -> u64 {
    with_player(|p| {
        p.source.is_none() && p.job.is_none() && p.change(|t| t.set_transition(kind, frames))
    }) as u64
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_grade_values(dst: *mut i64, len: u64) -> u64 {
    let Some(values) = with_player(|p| p.timeline.grade_values()) else {
        return 0;
    };
    if dst.is_null() || !dst.is_aligned() || len != values.len() as u64 {
        return 0;
    }
    unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), dst, values.len()) };
    1
}

#[unsafe(no_mangle)]
extern "C" fn kw_preview_grade(field: u64, value: i64) -> u64 {
    with_player(|p| {
        if !p.can_preview() {
            return false;
        }
        let Ok(doc) = p.timeline.preview_grade(field, value) else {
            return false;
        };
        p.show_adjustment(doc);
        true
    }) as u64
}

fn apply_setting(action: impl FnOnce(&mut Timeline) -> Result<(), String>) -> u64 {
    with_player(|p| {
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let ok = p.attempt(action);
        p.show_adjustment(p.timeline.document().clone());
        ok
    }) as u64
}

#[unsafe(no_mangle)]
extern "C" fn kw_grade(field: u64, value: i64) -> u64 {
    apply_setting(|t| t.set_grade(field, value))
}

#[unsafe(no_mangle)]
extern "C" fn kw_reset_grade() -> u64 {
    apply_setting(Timeline::reset_grade)
}

const MATTE_CONTROLS: usize = 7;
const MASK_COORDS: usize = kinewright_core::MASK_PATH_KNOT_LIMIT * 6;
const MASK_HEADER: usize = 12;

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_matte_values(key: u64, dst: *mut i64, len: u64) -> u64 {
    if key > 2
        || dst.is_null()
        || !dst.is_aligned()
        || len as usize != MASK_HEADER + MATTE_CONTROLS + MASK_COORDS
    {
        return 0;
    }
    let dst = unsafe { std::slice::from_raw_parts_mut(dst, len as usize) };
    let (navigation, fields) = dst.split_at_mut(MASK_HEADER);
    navigation[..4].copy_from_slice(&[-1, 0, -1, 0]);
    navigation[4..].copy_from_slice(&kinewright_core::MASK_MOTION_IDENTITY);
    with_player(|p| {
        if key == 1 {
            let Some(values) = p.timeline.chroma_values() else {
                return 0;
            };
            fields[..MATTE_CONTROLS].copy_from_slice(&values);
            return MATTE_CONTROLS as u64;
        }
        let at = p.playhead_frame();
        if key == 2 {
            let Some((points, active, animated)) = p.timeline.pins_at(at) else {
                return 0;
            };
            navigation[1] = i64::from(active);
            navigation[3] = i64::from(animated);
            fields[..8].copy_from_slice(&points);
            return 8;
        }
        let Some(state) = p.timeline.mask_at(at) else {
            if p.timeline.enable_tracked_mask(at).is_some() {
                navigation[3] = -1;
                fields[..MATTE_CONTROLS].fill(0);
                return MATTE_CONTROLS as u64;
            }
            return 0;
        };
        let count = MATTE_CONTROLS + state.points.len();
        if count > fields.len() {
            return 0;
        }
        fields[..MATTE_CONTROLS].copy_from_slice(&state.values);
        fields[MATTE_CONTROLS..count].copy_from_slice(&state.points);
        let before = state.nearby.partition_point(|&frame| frame < at);
        let here = state.nearby.get(before) == Some(&at);
        if before > 0 {
            navigation[0] = state.nearby[before - 1].0;
        }
        navigation[1] = i64::from(here);
        navigation[3] = i64::from(state.tracked);
        navigation[4..].copy_from_slice(&state.motion);
        if let Some(next) = state.nearby.get(before + usize::from(here)) {
            navigation[2] = next.0;
        }
        count as u64
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_matte(key: u64, preview: u64, src: *const i64, len: u64) -> u64 {
    if key > 2
        || preview > 1
        || src.is_null()
        || !src.is_aligned()
        || !(MATTE_CONTROLS..=MATTE_CONTROLS + MASK_COORDS).contains(&(len as usize))
    {
        return 0;
    }
    let src = unsafe { std::slice::from_raw_parts(src, len as usize) };
    let (values, points) = src.split_first_chunk::<MATTE_CONTROLS>().unwrap();
    let pins = <[i64; 8]>::try_from(src).ok().filter(|_| key == 2);
    if key == 2 && pins.is_none() || key != 2 && (key == 1 || values[0] != 3) && !points.is_empty()
    {
        return 0;
    }
    with_player(|p| {
        if p.source.is_some() || p.job.is_some() {
            return false;
        }
        let at = p.playhead_frame();
        if preview == 0 {
            let ok = p.attempt(|t| {
                if let Some(quad) = pins {
                    t.set_pins(at, quad)
                } else if key == 1 {
                    t.set_chroma(*values)
                } else {
                    t.set_mask(at, *values, points)
                }
            });
            p.show_adjustment(p.timeline.document().clone());
            return ok;
        }
        if !p.can_preview() {
            return false;
        }
        let Ok(doc) = (if let Some(quad) = pins {
            p.timeline.preview_pins(at, quad)
        } else if key == 1 {
            p.timeline.preview_chroma(*values)
        } else {
            p.timeline.preview_mask(at, *values, points)
        }) else {
            return false;
        };
        p.show_adjustment(doc);
        true
    }) as u64
}

#[unsafe(no_mangle)]
extern "C" fn kw_mask_key(action: u64) -> u64 {
    let at = with_player(|p| p.playhead_frame());
    match action {
        0 => apply_setting(|t| t.toggle_mask_key(at)),
        1 => apply_setting(|t| t.clear_mask_track(at)),
        2 => apply_setting(|t| t.pin_to_track(at)),
        3 => apply_setting(|t| t.clear_pins(at)),
        4 => apply_setting(|t| t.restore_tracked_mask(at)),
        _ => 0,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_mask_placement(page: u64, dst: *mut f32, len: u64) -> u64 {
    if dst.is_null() || !dst.is_aligned() || len != 6 {
        return 0;
    }
    let placement = with_player(|p| {
        let doc = p.timeline.document();
        let clip = doc.clip(p.timeline.inspected()?)?;
        let at = p.playhead_frame();
        let local = at.checked_sub(clip.timeline_start)?;
        if local < TimeCode::ZERO || local >= doc.clip_duration(clip).ok()? {
            return None;
        }
        if page != 2
            && clip
                .effects
                .iter()
                .any(|effect| effect.name == "corner_pin")
        {
            return None;
        }
        let own = kinewright_core::Placement::of(&clip.effects, local, doc.resolution);
        let full = doc
            .timeline()
            .carrier(clip, at)
            .map_or(own, |parent| parent.after(&own));
        full.inverse()?;
        Some(full.shares(doc.resolution).map(|x| x as f32))
    });
    let Some(rows) = placement else { return 0 };
    unsafe { dst.cast::<[f32; 6]>().write(rows) };
    1
}
