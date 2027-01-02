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

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_matte_values(key: u64, dst: *mut i64, len: u64) -> u64 {
    if key > 1 || dst.is_null() || !dst.is_aligned() || len != 7 {
        return 0;
    }
    let Some(values) = with_player(|p| p.timeline.matte_values(key == 1)) else {
        return 0;
    };
    unsafe { dst.cast::<[i64; 7]>().write(values) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_matte(key: u64, preview: u64, src: *const i64, len: u64) -> u64 {
    if key > 1 || preview > 1 || src.is_null() || !src.is_aligned() || len != 7 {
        return 0;
    }
    let values = unsafe { src.cast::<[i64; 7]>().read() };
    if preview == 0 {
        return apply_setting(|t| t.set_matte(key == 1, values));
    }
    with_player(|p| {
        if !p.can_preview() {
            return false;
        }
        let Ok(doc) = p.timeline.preview_matte(key == 1, values) else {
            return false;
        };
        p.show_adjustment(doc);
        true
    }) as u64
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_mask_placement(dst: *mut f32, len: u64) -> u64 {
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
