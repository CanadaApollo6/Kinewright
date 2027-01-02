use crate::{
    Timeline,
    monitors::{CAMERA_COUNT, Monitors},
    picture::upload_rgba,
    timeline::SpeedEdit,
    with_player,
};
use kinewright_core::{FrameSampling, Playback, TimeCode, angles_at};

unsafe fn write_values<T: Copy>(dst: *mut T, len: u64, values: &[T]) -> u64 {
    if dst.is_null() || !dst.is_aligned() || len < values.len() as u64 {
        return 0;
    }
    unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), dst, values.len()) };
    values.len() as u64
}

fn speed_values(timeline: &Timeline, samples: i64) -> Option<Vec<i64>> {
    let id = timeline.inspected()?;
    let doc = timeline.document();
    let clip = doc.clip(id)?;
    let line = timeline.speed_line().ok()?;
    let constant = if clip.time_remap.is_none() {
        i64::from(clip.speed_percent)
    } else {
        0
    };
    let mut values = vec![constant, i64::from(line.sampling() == FrameSampling::Blend)];
    for i in 0..samples {
        let frame = i * (line.duration().0 - 1) / (samples - 1);
        values.push(line.speed_at(TimeCode(frame)));
    }
    for point in line.points() {
        values.extend([point.index as i64, point.at.0, point.before, point.after]);
    }
    Some(values)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_speed_state(samples: u64, dst: *mut i64, len: u64) -> u64 {
    if !(2..=1024).contains(&samples) {
        return 0;
    }
    with_player(|p| {
        speed_values(&p.timeline, samples as i64)
            .map_or(0, |values| unsafe { write_values(dst, len, &values) })
    })
}

#[unsafe(no_mangle)]
extern "C" fn kw_speed_edit(action: u64, key: u64, delta: i64, value: i64) -> u64 {
    with_player(|p| {
        p.notice.clear();
        if p.job.is_some() || p.source.is_some() || key > i64::MAX as u64 {
            return false;
        }
        let edit = match action {
            0 if (10..=1000).contains(&value) => SpeedEdit::Constant(value as u32),
            1 => SpeedEdit::Add(TimeCode(key as i64)),
            2 => SpeedEdit::Remove(key as usize),
            3 if (-100000..=100000).contains(&value)
                && delta.unsigned_abs() <= p.program_end() as u64 =>
            {
                SpeedEdit::Move(key as usize, delta, value)
            }
            4 if (1..=1000000).contains(&value) => SpeedEdit::Freeze(TimeCode(key as i64), value),
            5 => SpeedEdit::Reverse,
            6 => SpeedEdit::Sampling(if value == 0 {
                FrameSampling::Nearest
            } else {
                FrameSampling::Blend
            }),
            _ => return false,
        };
        p.change(|t| t.change_speed(edit))
    }) as u64
}

struct CameraImage {
    generation: u64,
    view: wgpu::TextureView,
}

#[derive(Default)]
pub(super) struct CameraViews {
    pub(super) monitors: Monitors,
    images: [Option<CameraImage>; CAMERA_COUNT],
    active: bool,
}

impl CameraViews {
    pub(super) fn reset(&mut self) {
        self.monitors.reset();
        self.images.fill_with(|| None);
        self.active = false;
    }

    pub(super) fn view(&self, index: usize) -> Option<&wgpu::TextureView> {
        self.images.get(index)?.as_ref().map(|cam| &cam.view)
    }

    fn upload(&mut self, gpu: &kinewright_media::GpuContext) -> u64 {
        let mut changed = 0;
        for (i, image) in self.images.iter_mut().enumerate() {
            let frame = self.monitors.frame(i);
            if frame.map(|f| f.request_generation) == image.as_ref().map(|cam| cam.generation) {
                continue;
            }
            changed |= 1 << i;
            *image = frame.map(|f| CameraImage {
                generation: f.request_generation,
                view: upload_rgba(
                    gpu,
                    f.image.width,
                    f.image.height,
                    &f.image.pixels,
                    image.take().map(|cam| cam.view),
                ),
            });
        }
        changed
    }
}

#[unsafe(no_mangle)]
extern "C" fn kw_camera_views(visible: u64) -> u64 {
    with_player(|p| {
        if visible == 0 || p.source.is_some() {
            if p.cameras.active {
                p.cameras.reset();
            }
            return 0;
        }
        if p.job.is_some() {
            return 0;
        }
        p.cameras.active = true;
        p.cameras.monitors.update(
            p.media.as_ref(),
            p.timeline.document(),
            TimeCode(p.position),
            p.playing,
        );
        p.cameras.upload(&p.gpu)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_camera_choices(at: u64, dst: *mut u64, len: u64) -> u64 {
    with_player(|p| {
        let doc = p.timeline.document();
        let at = TimeCode(at as i64);
        let Some(set) = angles_at(doc, at) else {
            return 0;
        };
        let retimed = set.shot.is_none()
            && doc
                .tracks
                .iter()
                .filter(|t| t.id == set.track)
                .flat_map(|t| &t.clips)
                .any(|clip| {
                    !clip.plays_in_real_time()
                        && clip.timeline_start <= at
                        && doc
                            .clip_duration(clip)
                            .is_ok_and(|duration| at.0 - clip.timeline_start.0 < duration.0)
                });
        let mut values = Vec::with_capacity(set.angles.len() * 5);
        for angle in set.angles {
            let Some(index) = doc.media_pool.iter().position(|a| a.id == angle.asset) else {
                return 0;
            };
            let state = if retimed {
                3
            } else if angle.showing {
                2
            } else {
                u64::from(angle.source_at.is_some())
            };
            let (width, height) = p
                .cameras
                .view(angle.number - 1)
                .filter(|_| angle.source_at.is_some())
                .map_or((0, 0), |view| {
                    (view.texture().width(), view.texture().height())
                });
            values.extend([
                angle.number as u64,
                index as u64,
                state,
                u64::from(width),
                u64::from(height),
            ]);
        }
        unsafe { write_values(dst, len, &values) }
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_sync_cameras(picture: u64, sound: u64, ptr: *const i64, len: u64) -> u64 {
    with_player(|p| {
        p.notice.clear();
        if p.job.is_some()
            || p.source.is_some()
            || ptr.is_null()
            || !ptr.is_aligned()
            || len as usize != p.timeline.document().media_pool.len()
        {
            return false;
        }
        let sources = unsafe { std::slice::from_raw_parts(ptr, len as usize) }
            .iter()
            .enumerate()
            .filter(|(_, mark)| **mark >= 0)
            .map(|(i, &mark)| (i, TimeCode(mark)))
            .collect::<Vec<_>>();
        let start = p.program_end();
        p.change_at(
            |_| start,
            |t| t.append_cameras(&sources, picture as usize, sound as usize),
        )
    }) as u64
}

#[unsafe(no_mangle)]
extern "C" fn kw_switch_camera(at: u64, number: u64, whole: u64) -> u64 {
    with_player(|p| {
        p.notice.clear();
        if p.job.is_some() || p.source.is_some() || at >= p.program_end() as u64 {
            return false;
        }
        let shown = TimeCode(at as i64);
        if !p.playing || whole != 0 {
            return p.change_at(
                |_| shown.0,
                |t| t.switch_camera(shown, number as usize, whole != 0),
            );
        }
        let now = p.media.position();
        if !p.attempt(|t| t.live_cut(shown, now, number as usize)) {
            return false;
        }
        p.media.switch_picture(p.timeline.document().clone());
        if p.trace {
            eprintln!(
                "Live cut angle={number} at={} epoch={}",
                now.0,
                p.media.stamp().epoch
            );
        }
        true
    }) as u64
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kw_camera_members(at: u64, dst: *mut i64, len: u64) -> u64 {
    with_player(|p| {
        let doc = p.timeline.document();
        let at = TimeCode(at as i64);
        let Some(set) = angles_at(doc, at) else {
            return 0;
        };
        let Some(group) = doc.catalog.sync_groups.iter().find(|g| g.id == set.group) else {
            return 0;
        };
        let sound = p.timeline.camera_sound_at(at);
        let mut members = Vec::with_capacity(3 * group.members.len());
        for member in &group.members {
            let Some(index) = doc.media_pool.iter().position(|a| a.id == member.asset) else {
                return 0;
            };
            let Some(offset) = crate::timeline::member_offset(doc, member) else {
                return 0;
            };
            members.extend([index as i64, offset, i64::from(sound == Some(member.asset))]);
        }
        unsafe { write_values(dst, len, &members) }
    })
}

#[unsafe(no_mangle)]
extern "C" fn kw_adjust_camera(at: u64, index: u64, delta: i64) -> u64 {
    with_player(|p| {
        if p.job.is_some() {
            return false;
        }
        p.notice.clear();
        if p.source.is_some() || at >= p.program_end() as u64 || !(-1..=1).contains(&delta) {
            return false;
        }
        let Some(asset) = p
            .timeline
            .document()
            .media_pool
            .get(index as usize)
            .map(|a| a.id)
        else {
            return false;
        };
        let at = TimeCode(at as i64);
        p.change_at(
            |_| at.0,
            |t| {
                if delta == 0 {
                    t.camera_sound(at, asset)
                } else {
                    t.step_camera(at, asset, delta)
                }
            },
        )
    }) as u64
}

#[unsafe(no_mangle)]
extern "C" fn kw_refine_switch(at: u64, delta: i64) -> u64 {
    with_player(|p| {
        if p.job.is_some() {
            return false;
        }
        p.notice.clear();
        if p.source.is_some() || at >= p.program_end() as u64 || !(-1..=1).contains(&delta) {
            return false;
        }
        let target = std::cell::Cell::new(at as i64);
        p.change_at(
            |_| target.get(),
            |t| {
                let time = t.refine_switch(TimeCode(at as i64), delta)?;
                target.set(time.0);
                Ok(())
            },
        )
    }) as u64
}
