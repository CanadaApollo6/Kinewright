use crate::{Timeline, with_player};
use kinewright_core::{TimeCode, clip_time_map};

fn inside(timeline: &Timeline, at: i64) -> Option<i64> {
    let doc = timeline.document();
    let (id, shot) = timeline.selected_shot().ok()?;
    let clip = doc.clip(id)?;
    let local = at.checked_sub(clip.timeline_start.0)?;
    let at = if (0..doc.clip_duration(clip).ok()?.0).contains(&local) {
        local
    } else {
        0
    };
    let map = clip_time_map(doc.composite_fps(shot)?, clip).ok()?;
    Some(
        map.moment(&clip.source_range, TimeCode(at), doc.fps)
            .ok()?
            .frame
            .0,
    )
}

#[unsafe(no_mangle)]
extern "C" fn kw_shot_depth() -> u64 {
    with_player(|p| p.timeline.shot_depth() as u64)
}

#[unsafe(no_mangle)]
extern "C" fn kw_shot_selected() -> u64 {
    with_player(|p| p.timeline.selected_shot().is_ok()) as u64
}

#[unsafe(no_mangle)]
extern "C" fn kw_shot(action: u64) -> u64 {
    with_player(|p| {
        if p.job.is_some() {
            return false;
        }
        p.notice.clear();
        if p.source.is_some() {
            return false;
        }
        match action {
            0 => p.change(Timeline::make_shot),
            1 => {
                let at = inside(&p.timeline, p.position).unwrap_or(0);
                p.change_at(|_| at, Timeline::enter_shot)
            }
            2 => p.change_at(
                |p| {
                    p.timeline
                        .selected_shot()
                        .ok()
                        .and_then(|(id, _)| p.timeline.document().clip(id))
                        .map_or(0, |clip| clip.timeline_start.0)
                },
                Timeline::leave_shot,
            ),
            3 => p.change(Timeline::break_shot),
            _ => false,
        }
    }) as u64
}
