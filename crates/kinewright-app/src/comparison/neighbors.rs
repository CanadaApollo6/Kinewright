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
    ) -> Option<TimeCode> {
        let (index, label) = match direction {
            Direction::Next => (0, if compact { "Next" } else { "Next loop" }),
            Direction::Previous => (1, if compact { "Previous" } else { "Previous loop" }),
        };
        let target = self.targets[index];
        let ready = matches!(self.entries[index], Entry::Ready(_));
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
            "Ready · switch loops on the same audio device"
        } else if preparing {
            "Preparing · choose this loop to switch as soon as it is ready"
        } else {
            "Compare this section of both cuts"
        });
        response.clicked().then_some(target).flatten()
    }

    pub(super) fn switching(&self) -> bool {
        self.switching.is_some()
    }

    pub(super) fn status(&self, ui: &mut egui::Ui) {
        if let Some(job) = &self.job {
            let which = if job.index == 0 { "next" } else { "previous" };
            let action = if job.requested {
                "Switching to"
            } else {
                "Preparing"
            };
            ui.small(format!("{action} {which} loop…"));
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
    fn collect_prefetch(&mut self, ctx: &egui::Context) {
        let Some(job) = self.job.as_ref().filter(|j| !j.requested) else {
            return;
        };
        self.entries[job.index] = match job.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Entry::Skipped,
            Ok(prepared) => Entry::Ready(Box::new(prepared)),
        };
        self.job = None;
        ctx.request_repaint();
    }

    fn rotate(&mut self, previous: PreparedComparison, current_charges: &mut Vec<LifetimeGuard>) {
        let Some((centre, charges)) = self.switching.take() else {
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
    // On exit only the original section can be used by the review panel.
    pub(super) fn into_cached(mut self, at: TimeCode) -> Option<Box<Prepared>> {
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
        self.texture = None;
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
        let neighbors = &mut self.neighbors;
        if neighbors.switching.is_some() {
            ctx.request_repaint();
            return None;
        }
        neighbors.collect_prefetch(ctx);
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
    pub(super) fn both_ready(&self) -> bool {
        self.entries
            .iter()
            .all(|entry| matches!(entry, Entry::Ready(_)))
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
