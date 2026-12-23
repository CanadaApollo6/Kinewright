//! Keep at most one decoded loop on each side of the playing pair.
//! There is only one speculative job. A click promotes it or redirects it.
use super::{KinewrightApp, LifetimeGuard, Monitor, Origin, Prepared, Sources};
use crate::theme::color;
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui;
use kinewright_core::{AgentCancel, TimeCode};
use kinewright_media::{ComparisonSource, PreparedComparison};
use std::{ops::Range, sync::Arc};

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Next,
    Previous,
}

// The first loop defines the grid. A full loop clamped against the start
// or end must step back to the same neighbour, even on odd frame counts.
struct Grid {
    length: i64,
    offset: i64,
    last: i64,
}
impl Grid {
    fn new(range: &Range<TimeCode>, duration: TimeCode) -> Self {
        let length = range.end.0 - range.start.0;
        Self {
            length,
            offset: range.start.0 % length,
            last: duration.0 - length,
        }
    }
    fn centre(&self, at: TimeCode) -> TimeCode {
        let half = self.length / 2;
        TimeCode(at.0.saturating_sub(half).clamp(0, self.last) + half)
    }
    fn targets(&self, centre: TimeCode) -> [Option<TimeCode>; 2] {
        let half = self.length / 2;
        let start = centre.0 - half;
        let step = self.length;
        let next = (start < self.last).then(|| {
            let distance = step - (start - self.offset).rem_euclid(step);
            TimeCode(start.saturating_add(distance).min(self.last) + half)
        });
        let previous = (start > 0).then(|| {
            let distance = 1 + (start - self.offset - 1).rem_euclid(step);
            TimeCode((start - distance).max(0) + half)
        });
        [next, previous]
    }
}

#[derive(Default)]
enum Entry {
    #[default]
    Empty,
    Ready(Box<Prepared>),
    // The player owns the decoded pair until the boundary reaches the speakers.
    Armed(Vec<LifetimeGuard>),
    Skipped,
}
struct Job {
    index: usize,
    requested: bool,
    cancel: AgentCancel,
    result: Receiver<Prepared>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) struct Neighbors {
    grid: Grid,
    current: TimeCode,
    targets: [Option<TimeCode>; 2],
    entries: [Entry; 2],
    job: Option<Job>,
    // Wait for the callback and the presentation clock before recycling
    // the outgoing pictures, PCM and Studio memory reservations.
    switching: Option<(TimeCode, Vec<LifetimeGuard>)>,
}

impl Neighbors {
    pub(super) fn new(range: &Range<TimeCode>, duration: TimeCode) -> Self {
        let grid = Grid::new(range, duration);
        let current = TimeCode(range.start.0 + grid.length / 2);
        Self {
            targets: grid.targets(current),
            grid,
            current,
            entries: Default::default(),
            job: None,
            switching: None,
        }
    }

    pub(super) fn button(
        &self,
        ui: &mut egui::Ui,
        direction: Direction,
        compact: bool,
        continuous: bool,
    ) -> Option<TimeCode> {
        let (index, label) = match direction {
            Direction::Next => (
                0,
                if compact || continuous {
                    "Next"
                } else {
                    "Next loop"
                },
            ),
            Direction::Previous => (
                1,
                if compact || continuous {
                    "Previous"
                } else {
                    "Previous loop"
                },
            ),
        };
        let target = self.targets[index];
        let ready = matches!(self.entries[index], Entry::Ready(_) | Entry::Armed(_));
        let preparing = self.job.as_ref().is_some_and(|job| job.index == index);
        let text = egui::RichText::new(label);
        let text = if ready {
            text.color(color::ACCENT)
        } else {
            text
        };
        let response = ui.add_enabled(
            target.is_some() && self.switching.is_none(),
            egui::Button::new(text),
        );
        let response = response.on_hover_text(if ready {
            "Ready · jump to the start of this section"
        } else if preparing {
            "Preparing · jump to this section when ready"
        } else {
            "Compare this section of both cuts"
        });
        response.clicked().then_some(target).flatten()
    }

    pub(super) fn switching(&self) -> bool {
        self.switching.is_some()
    }

    pub(super) fn status(&self, ui: &mut egui::Ui, buffering: bool) {
        if matches!(self.entries[0], Entry::Skipped) {
            ui.small("Next section unavailable. Choose Next to retry.");
        } else if buffering {
            ui.small("Buffering the next section…");
        } else if let Some(job) = &self.job {
            let which = if job.index == 0 { "next" } else { "previous" };
            let action = if job.requested {
                "Switching to"
            } else {
                "Preparing"
            };
            ui.small(format!("{action} {which} section…"));
        }
    }

    fn start(
        &mut self,
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        sources: &Arc<Sources>,
        source: ComparisonSource,
        index: usize,
        requested: bool,
    ) {
        let Some(at) = self.targets[index] else {
            return;
        };
        let cached = std::mem::take(&mut self.entries[index]);
        let cancel = AgentCancel::default();
        let worker_cancel = cancel.clone();
        let (tx, result) = crossbeam_channel::bounded(1);
        let gate = Arc::clone(&app.comparison_cache.render);
        let sources = Arc::clone(sources);
        let ctx = ctx.clone();
        let spawned = app.spawn_media_worker("kinewright-ab-neighbor", move || {
            let cancel = &worker_cancel;
            let prepare = || {
                // Revalidate even on a backtrack. Hits skip the decode gate so
                // a cancelled speculative job never holds up a cached switch.
                if let Entry::Ready(pair) = cached
                    && pair.pair.is_current(cancel).ok()?
                {
                    return Some(*pair);
                }
                let _guard = gate
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if cancel.is_cancelled() {
                    return None;
                }
                let charges = sources.reserve().ok()?;
                let pair = source.prepare(at, cancel, || {}).ok()?;
                pair.is_current(cancel)
                    .ok()?
                    .then_some(Prepared { pair, charges })
            };
            if let Some(pair) = cancel.scope(prepare) {
                let _ = tx.send(pair);
            }
            drop(tx);
            ctx.request_repaint();
        });
        // A spawn or render failure disconnects the channel. A speculative
        // miss stays quiet, an explicit request can still load on demand.
        self.job = Some(Job {
            index,
            requested,
            cancel,
            result,
        });
        if spawned.is_err() {
            app.status = "A/B background worker unavailable".into();
        }
    }

    // Collect completed speculative results before handling clicks. A result
    // may have sat in the channel while the monitor was paused or hidden.
    fn collect_prefetch(&mut self, ctx: &egui::Context) -> Option<usize> {
        let job = self.job.as_ref().filter(|j| !j.requested)?;
        let index = job.index;
        self.entries[index] = match job.result.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Entry::Skipped,
            Ok(prepared) => Entry::Ready(Box::new(prepared)),
        };
        self.job = None;
        ctx.request_repaint();
        Some(index)
    }

    fn rotate(&mut self, previous: PreparedComparison, current_charges: &mut Vec<LifetimeGuard>) {
        self.job = None;
        let (centre, charges) = if let Some(jump) = self.switching.take() {
            jump
        } else if let (Some(centre), Entry::Armed(charges)) =
            (self.targets[0], std::mem::take(&mut self.entries[0]))
        {
            (centre, charges)
        } else {
            return;
        };
        let old = std::mem::replace(&mut self.current, centre);
        let prepared = Prepared {
            pair: previous,
            charges: std::mem::replace(current_charges, charges),
        };
        self.targets = self.grid.targets(centre);
        self.entries = Default::default();
        if prepared.pair.can_cache()
            && let Some(index) = self.targets.iter().position(|c| *c == Some(old))
        {
            self.entries[index] = Entry::Ready(Box::new(prepared));
        }
    }
}

impl Monitor {
    fn restore_next(&mut self) {
        if let Some(pair) = self.player.unstage()
            && let Entry::Armed(charges) = std::mem::take(&mut self.neighbors.entries[0])
        {
            self.neighbors.entries[0] = Entry::Ready(Box::new(Prepared { pair, charges }));
        }
    }

    // On exit only the original section can be used by the review panel.
    pub(super) fn into_cached(mut self, at: TimeCode) -> Option<Box<Prepared>> {
        self.restore_next();
        let centre = self.neighbors.grid.centre(at);
        if self.neighbors.current == centre {
            return Some(Box::new(Prepared {
                pair: self.player.into_prepared()?,
                charges: self.charges,
            }));
        }
        let index = self
            .neighbors
            .targets
            .iter()
            .position(|t| *t == Some(centre))?;
        match std::mem::take(&mut self.neighbors.entries[index]) {
            Entry::Ready(pair) => Some(pair),
            _ => None,
        }
    }

    pub(super) fn finish_switch(&mut self) -> Option<TimeCode> {
        let old = self.player.take_previous()?;
        self.neighbors.rotate(old, &mut self.charges);
        self.centre = self.neighbors.current.0;
        self.texture = super::Picture::default();
        Some(self.neighbors.current)
    }

    /// Return a target only if the regular on-demand loader is needed.
    pub(super) fn drive_neighbors(
        &mut self,
        app: &mut KinewrightApp,
        ctx: &egui::Context,
        sources: &Arc<Sources>,
        origin: &Origin,
        request: Option<TimeCode>,
    ) -> Option<TimeCode> {
        let continuous = self.player.continuous() && self.player.playing();
        if !continuous || request.is_some() {
            self.restore_next();
        }
        let neighbors = &mut self.neighbors;
        if neighbors.switching.is_some() {
            ctx.request_repaint();
            return None;
        }
        let fresh = neighbors.collect_prefetch(ctx);
        if let Some(at) = request {
            let centre = neighbors.grid.centre(at);
            if centre == neighbors.current {
                self.centre = centre.0;
                neighbors.job.take_if(|j| j.requested);
                return None;
            }
            let Some(index) = neighbors.targets.iter().position(|t| *t == Some(centre)) else {
                return Some(at);
            };
            if let Some(job) = &mut neighbors.job
                && job.index == index
            {
                job.requested = true;
            } else {
                neighbors.job = None;
                neighbors.start(app, ctx, sources, self.player.source(), index, true);
            }
        }
        // Resuming or leaving Loop can restore a ready next section while
        // the previous one is still decoding. Revalidate ahead of that
        // speculative work, but always honour an explicit jump.
        if continuous && matches!(neighbors.entries[0], Entry::Ready(_)) {
            neighbors.job.take_if(|j| j.index == 1 && !j.requested);
        }
        if let Some(job) = &neighbors.job {
            if !job.requested {
                return None;
            }
            let centre = neighbors.targets[job.index]?;
            let prepared = match job.result.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => return Some(centre),
                Ok(prepared) => prepared,
            };
            neighbors.job = None;
            if !origin.matches_branch(app) || self.player.queue_window(prepared.pair).is_err() {
                return Some(centre);
            }
            neighbors.switching = Some((centre, prepared.charges));
            ctx.request_repaint();
            return None;
        }
        // Only a newly verified result goes straight to the audio thread.
        // Paused, previously played and loop-mode entries need a fresh check.
        if continuous && matches!(neighbors.entries[0], Entry::Ready(_)) {
            if !self.player.can_stage() {
                ctx.request_repaint();
                return None;
            }
            if fresh != Some(0) {
                neighbors.start(app, ctx, sources, self.player.source(), 0, false);
                return None;
            }
            if let Entry::Ready(next) = std::mem::take(&mut neighbors.entries[0]) {
                neighbors.entries[0] =
                    if origin.matches_branch(app) && self.player.stage_next(next.pair).is_ok() {
                        Entry::Armed(next.charges)
                    } else {
                        Entry::Skipped
                    };
            }
        }
        if self.player.buffering() && matches!(neighbors.entries[0], Entry::Skipped) {
            self.player.toggle();
            ctx.request_repaint();
        }
        if self.player.playing()
            && let Some(index) = (0..2).find(|&i| {
                neighbors.targets[i].is_some() && matches!(neighbors.entries[i], Entry::Empty)
            })
        {
            neighbors.start(app, ctx, sources, self.player.source(), index, false);
        }
        None
    }
}

#[cfg(test)]
impl Neighbors {
    pub(super) fn armed(&self) -> bool {
        matches!(self.entries[0], Entry::Armed(_))
    }

    pub(super) fn both_ready(&self) -> bool {
        self.entries
            .iter()
            .all(|entry| matches!(entry, Entry::Ready(_) | Entry::Armed(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_full_windows_round_trip_at_both_clamped_ends() {
        for (duration, length, first) in [
            (244, 119, 61),
            (250, 96, 3),
            (96, 96, 0),
            (193, 96, 0),
            (100, 99, 1),
        ] {
            let grid = Grid::new(
                &(TimeCode(first)..TimeCode(first + length)),
                TimeCode(duration),
            );
            let mut at = grid.centre(TimeCode::ZERO);
            assert_eq!(grid.targets(at)[1], None);
            while let Some(next) = grid.targets(at)[0] {
                assert!(next > at && next.0 - at.0 <= length);
                assert_eq!(grid.targets(next)[1], Some(at));
                at = next;
            }
            assert_eq!(at, grid.centre(TimeCode(duration)));
        }
    }
}
