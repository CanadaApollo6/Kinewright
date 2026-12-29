use super::{clip_label, clock, paint_version_diff_marks, paint_well, po0};
use crate::{
    app::KinewrightApp,
    media_workflow::{MediaStatusStore, source_display_state},
    theme,
    visual_cache::{StoryRequest, VisualCache},
};
use eframe::egui::{self, Color32, Painter, Rect, Stroke, pos2, vec2};
use kinewright_core::{
    Analysis, Clip, ClipContent, Document, MediaAsset, MediaKind, Rational, TimeCode, TrackKind,
    WaveformData, clip_time_map,
};

#[derive(Clone, Copy)]
struct Scale {
    rect: Rect,
    duration: i64,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "project frames and screen points"
)]
impl Scale {
    fn x(self, frame: i64) -> f32 {
        self.rect.left()
            + self.rect.width() * (frame.clamp(0, self.duration) as f32 / self.duration as f32)
    }

    fn frame(self, x: f32) -> TimeCode {
        let fraction = ((x - self.rect.left()) / self.rect.width()).clamp(0.0, 1.0);
        TimeCode(((fraction * self.duration as f32).round() as i64).min(self.duration - 1))
    }
}

impl crate::project::ProjectSession {
    fn story_analysis(&self) -> Option<std::sync::Arc<dyn Analysis>> {
        (!self.is_owned())
            .then(|| self.analysis())
            .filter(|analysis| analysis.visual_cache_identity().is_some())
    }
}

impl KinewrightApp {
    #[allow(clippy::cast_precision_loss, reason = "accessible slider value")]
    pub(super) fn studio_timeline(&mut self, ui: &mut egui::Ui, rect: Rect) {
        paint_well(&ui.painter_at(rect.expand(40.0)), rect);
        let duration = self.program_document().duration.0;
        let scale = Scale {
            rect: rect.shrink2(vec2(theme::space::FOUR, 0.0)),
            duration: duration.max(1),
        };
        let response = ui.interact(
            scale.rect,
            ui.id().with("studio-timeline-scrub"),
            egui::Sense::click_and_drag(),
        );
        if (response.clicked() || response.dragged())
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let frame = scale.frame(pointer.x);
            if frame != self.program_position() {
                self.seek_to(frame);
            }
        }
        let at = self.program_position().0;
        response.widget_info(|| egui::WidgetInfo::slider(true, at as f64, "Frame"));
        let painter = ui.painter_at(rect);
        let ruler = Rect::from_min_size(scale.rect.min, vec2(scale.rect.width(), 24.0));
        if duration > 0 {
            paint_ruler(
                &painter,
                ruler,
                scale,
                self.program_document().fps,
                scale.x(at),
            );
        }
        if let Some(diff) = &self.focused().studio.version_diff {
            paint_version_diff_marks(&painter, ruler, scale.rect, scale.duration, &diff.spans);
        }

        let project = &self.projects[self.focused_project];
        let media = project.story_analysis();
        let mut strip = Strip {
            painter: &painter,
            doc: project.program_document(),
            cache: &mut self.visual_cache,
            status: &self.media_statuses,
            session_id: project.id,
            media: media.as_deref(),
            request: if self.playing || response.is_pointer_button_down_on() {
                StoryRequest::CachedOnly
            } else {
                StoryRequest::AllowDecode
            },
            neutral: project.studio.neutral,
        };
        strip.paint(scale, at, response.hover_pos());
        paint_playhead(&painter, rect, scale.x(at));
    }
}

struct Strip<'a> {
    painter: &'a Painter,
    doc: &'a Document,
    cache: &'a mut VisualCache,
    status: &'a MediaStatusStore,
    session_id: u64,
    media: Option<&'a dyn Analysis>,
    request: StoryRequest,
    neutral: bool,
}

const LANE_BUDGET: u16 = 32;

struct Run<'a> {
    clips: &'a [Clip],
    asset: Option<&'a MediaAsset>,
    end: i64,
    linked: bool,
    tiles: u16,
}

impl Run<'_> {
    fn start(&self) -> i64 {
        self.clips[0].timeline_start.0
    }

    fn spans(&self) -> impl Iterator<Item = (&Clip, i64)> {
        let ends = self.clips[1..].iter().map(|clip| clip.timeline_start.0);
        self.clips.iter().zip(ends.chain([self.end]))
    }

    fn paint_cuts(
        &self,
        painter: &Painter,
        scale: Scale,
        block: Rect,
        at: i64,
        hover: Option<egui::Pos2>,
        audio: bool,
    ) {
        let hovered = hover
            .filter(|p| block.contains(*p))
            .map(|p| scale.frame(p.x).0);
        if self.linked && hovered.is_none() {
            return;
        }
        let mut tick = block.left();
        for (clip, end) in self.spans() {
            let start = clip.timeline_start.0;
            let left = scale.x(start);
            if !self.linked && left - tick >= 3.0 {
                painter.vline(
                    left,
                    egui::Rangef::new(block.bottom() - 5.0, block.bottom()),
                    Stroke::new(1.0, Color32::from_white_alpha(110)),
                );
                tick = left;
            }
            let span = start..end;
            if hovered.is_some_and(|frame| span.contains(&frame)) || (!audio && span.contains(&at))
            {
                let bounds =
                    Rect::from_x_y_ranges(left..=scale.x(end), block.y_range()).intersect(block);
                if !bounds.is_positive() {
                    continue;
                }
                painter.rect(
                    bounds,
                    1,
                    po0::FILL_3,
                    Stroke::new(1.0, po0::TEXT_2),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
}

fn linked_picture(doc: &Document, audio: &Clip) -> bool {
    if audio.link.is_none() || !audio.content.is_media() {
        return false;
    }
    doc.tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
        .any(|track| {
            let Ok(index) = track
                .clips
                .binary_search_by_key(&audio.timeline_start, |c| c.timeline_start)
            else {
                return false;
            };
            let picture = &track.clips[index];
            picture.content.is_media()
                && picture.link == audio.link
                && picture.asset == audio.asset
                && picture.source_range == audio.source_range
                && picture.speed_percent == audio.speed_percent
                && picture.time_remap == audio.time_remap
        })
}

fn plays_source_audio(clip: &Clip) -> bool {
    clip.content.is_media() && clip.speed_percent == 100 && clip.time_remap.is_none()
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "tile counts are bounded by the lane budget"
)]
fn lane_runs(doc: &Document, kind: TrackKind, scale: Scale) -> Vec<Run<'_>> {
    let audio = kind == TrackKind::Audio;
    let compact_width = (scale.rect.width() / f32::from(LANE_BUDGET)).max(48.0);
    let mut runs: Vec<Run<'_>> = Vec::new();
    for track in doc.tracks.iter().filter(|track| track.kind == kind) {
        let mut group_start = None;
        for (index, clip) in track.clips.iter().enumerate() {
            let Ok(duration) = doc.clip_duration(clip) else {
                group_start = None;
                continue;
            };
            let start = clip.timeline_start.0;
            let end = start.saturating_add(duration.0);
            let linked = audio && linked_picture(doc, clip);
            let narrow = scale.x(end) - scale.x(start) < compact_width;
            let compact = (linked || narrow)
                && if audio {
                    plays_source_audio(clip)
                } else {
                    clip.content.is_media()
                };
            if compact
                && let Some(first) = group_start
                && let Some(run) = runs.last_mut()
                && run.end == start
                && run.clips[0].asset == clip.asset
                && run.linked == linked
            {
                run.clips = &track.clips[first..=index];
                run.end = end;
            } else {
                group_start = compact.then_some(index);
                runs.push(Run {
                    clips: &track.clips[index..=index],
                    asset: None,
                    end,
                    linked,
                    tiles: 0,
                });
            }
        }
    }

    let mut sources = Vec::new();
    for run in runs.iter_mut().rev() {
        let width = scale.x(run.end) - scale.x(run.start()) - 2.0;
        let clip = &run.clips[0];
        if audio && (width < 9.0 || !plays_source_audio(clip))
            || !audio && (width < 15.0 || !clip.content.references_asset())
        {
            continue;
        }
        let Some(asset) = doc.asset(clip.asset) else {
            continue;
        };
        if audio {
            if !asset.kind.supports(TrackKind::Audio) {
                continue;
            }
            if !sources.contains(&clip.asset) {
                if sources.len() == usize::from(LANE_BUDGET) {
                    continue;
                }
                sources.push(clip.asset);
            }
            run.tiles = 1;
        } else if matches!(asset.kind, MediaKind::Video | MediaKind::AudioVideo) {
            run.tiles = ((width / 72.0).round() as u16).clamp(1, LANE_BUDGET);
        }
        run.asset = Some(asset);
    }
    if !audio && runs.iter().map(|r| usize::from(r.tiles)).sum::<usize>() > usize::from(LANE_BUDGET)
    {
        let slot = |frame: i64| {
            let span = i128::from((scale.duration - 1).max(1));
            let at = i128::from(frame).clamp(0, span);
            ((at * i128::from(LANE_BUDGET - 1) + span / 2) / span) as usize
        };
        let mut available = [true; LANE_BUDGET as usize];
        for run in runs.iter_mut().rev().filter(|r| r.tiles > 0) {
            let slots = &mut available[slot(run.start())..=slot(run.end - 1)];
            run.tiles = run
                .tiles
                .min(slots.iter().filter(|&&free| free).count() as u16);
            slots.fill(false);
        }
    }
    runs
}

impl Strip<'_> {
    fn paint(&mut self, scale: Scale, at: i64, hover: Option<egui::Pos2>) {
        let top = scale.rect.top();
        for (kind, y) in [
            (TrackKind::Video, top + 30.0..=top + 70.0),
            (TrackKind::Audio, top + 76.0..=top + 98.0),
        ] {
            let lane = Rect::from_x_y_ranges(scale.rect.x_range(), y);
            self.painter.rect_filled(lane, 5, po0::TRACK);
            let audio = kind == TrackKind::Audio;
            for run in lane_runs(self.doc, kind, scale) {
                let left = scale.x(run.start());
                let right = scale.x(run.end);
                if right - left < 4.0 {
                    self.painter
                        .vline(left, lane.y_range(), Stroke::new(1.0, po0::TEXT_OFF));
                    continue;
                }
                let block = Rect::from_x_y_ranges(left + 1.0..=right - 1.0, lane.y_range());
                let current = (run.start()..run.end).contains(&at);
                let hovered = hover.is_some_and(|p| block.contains(p));
                let single = run.clips.len() == 1;
                let fill = if audio {
                    po0::CLIP_AUDIO
                } else if single && (current || hovered) {
                    po0::CLIP_CURRENT
                } else {
                    po0::CLIP
                };
                let painter = self.painter;
                painter.rect_filled(block, 5, fill);
                let clip = &run.clips[0];
                if run.tiles > 0
                    && (audio || !self.neutral)
                    && let Some(media) = self.media
                    && let Some(asset) = run.asset
                    && source_display_state(self.status.status(self.session_id, asset).as_ref())
                        .allows_verified_source_access()
                {
                    if audio {
                        if let Some(wave) = self.cache.story_waveform(media, asset, self.request) {
                            paint_waveform(painter, block, &run, &wave, scale.x(at));
                        }
                    } else {
                        let tint = if single && hovered {
                            235
                        } else if single && current {
                            214
                        } else {
                            153
                        };
                        self.filmstrip(media, asset, &run, block, tint);
                    }
                }
                if !single {
                    run.paint_cuts(painter, scale, block, at, hover, audio);
                }
                let label_width = if hovered {
                    38.0
                } else if audio {
                    96.0
                } else {
                    72.0
                };
                if !run.linked && block.width() >= label_width {
                    paint_label(painter, block, clip_label(self.doc, clip), audio);
                }
                let edge = if current && !audio && single {
                    90
                } else if hovered && single {
                    64
                } else {
                    27
                };
                painter.rect_stroke(
                    block,
                    5,
                    Stroke::new(1.0, Color32::from_white_alpha(edge)),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "each tile samples a project frame inside this run"
    )]
    fn filmstrip(
        &mut self,
        media: &dyn Analysis,
        asset: &MediaAsset,
        run: &Run<'_>,
        block: Rect,
        tint: u8,
    ) {
        let count = run.tiles;
        let width = block.width() / f32::from(count);
        let duration = i128::from(run.end - run.start());
        let (span, steps) = if run.clips.len() > 1 && count > 1 {
            (duration - 1, count - 1)
        } else {
            (duration, count)
        };
        for i in 0..count {
            let offset = span * i128::from(i) / i128::from(steps);
            let at = run.start() + offset as i64;
            let index = run.clips.partition_point(|c| c.timeline_start.0 <= at);
            let clip = &run.clips[index - 1];
            let frame = match &clip.content {
                ClipContent::Media => {
                    let local = TimeCode(at - clip.timeline_start.0);
                    let Ok(moment) = clip_time_map(asset.fps, clip)
                        .and_then(|map| map.moment(&clip.source_range, local, self.doc.fps))
                    else {
                        continue;
                    };
                    moment.frame
                }
                ClipContent::Freeze(hold) => hold.source_frame,
                _ => return,
            };
            let Some(texture) = self
                .cache
                .story_thumbnail(media, asset, frame, self.request)
            else {
                continue;
            };
            let first = i == 0;
            let last = i + 1 == count;
            let left = block.left() + f32::from(i) * width;
            let tile = Rect::from_x_y_ranges(
                left..=left + width - if last { 0.0 } else { 1.0 },
                block.y_range(),
            );
            let radius = egui::CornerRadius {
                nw: if first { 5 } else { 0 },
                sw: if first { 5 } else { 0 },
                ne: if last { 5 } else { 0 },
                se: if last { 5 } else { 0 },
            };
            let crop = tile.aspect_ratio() / texture.aspect_ratio();
            let uv =
                Rect::from_center_size(pos2(0.5, 0.5), vec2(crop.min(1.0), crop.recip().min(1.0)));
            self.painter.add(
                egui::epaint::RectShape::filled(tile, radius, Color32::from_gray(tint))
                    .with_texture(texture.id(), uv),
            );
        }
    }
}

fn paint_label(painter: &Painter, block: Rect, label: String, audio: bool) {
    let (font, ink) = if audio {
        (theme::medium(10.0), po0::TEXT_2)
    } else {
        (theme::semibold(11.0), po0::CLIP_LABEL)
    };
    let available = if audio {
        block.width() * 0.5
    } else {
        block.width() - 16.0
    };
    let galley = painter.layout_job(egui::text::LayoutJob {
        wrap: egui::text::TextWrapping::truncate_at_width(available),
        ..egui::text::LayoutJob::simple_singleline(label, font, ink)
    });
    let y = if audio {
        block.center().y - galley.size().y / 2.0
    } else {
        block.top() + 4.0
    };
    let mut shade = egui::Mesh::default();
    let dark = if audio {
        Color32::from_rgba_unmultiplied(22, 22, 26, 242)
    } else {
        Color32::from_black_alpha(190)
    };
    let left = block.left() + 1.0;
    let right = (left + galley.size().x + 11.0).min(block.right() - 1.0);
    let bottom = if audio {
        block.bottom() - 1.0
    } else {
        block.bottom() - 4.0
    };
    for (x, color) in [
        (left, dark),
        (right, dark),
        (
            (right + 32.0).min(block.right() - 1.0),
            Color32::TRANSPARENT,
        ),
    ] {
        shade.colored_vertex(pos2(x, block.top() + 1.0), color);
        shade.colored_vertex(
            pos2(x, bottom),
            if audio { color } else { Color32::TRANSPARENT },
        );
    }
    for i in [0, 2] {
        shade.add_triangle(i, i + 1, i + 2);
        shade.add_triangle(i + 1, i + 2, i + 3);
    }
    painter.add(shade);
    painter.galley(pos2(block.left() + 8.0, y), galley, ink);
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "screen columns map to a bounded peak envelope"
)]
fn paint_waveform(painter: &Painter, block: Rect, run: &Run, wave: &WaveformData, playhead: f32) {
    let count = wave.peaks.len();
    if wave.source_frames.0 <= 0 || count == 0 || block.width() < 6.0 {
        return;
    }
    let bars = ((block.width() / 3.0).floor() as usize).min(kinewright_media::MAX_WAVEFORM_PEAKS);
    let width = block.width() / bars as f32;
    let pixels = painter.pixels_per_point();
    let bar_width = (1.6 * pixels).round().max(1.0) / pixels;
    let mid = block.center().y;
    let column =
        |frame: i64| (frame - run.start()) as f64 * bars as f64 / (run.end - run.start()) as f64;
    let mut levels = vec![0_u16; bars];
    for (clip, end) in run.spans() {
        let first = column(clip.timeline_start.0);
        let last = column(end);
        let span = (clip.source_range.end.0 - clip.source_range.start.0) as f64;
        let bucket = |i: usize| {
            let at = ((i as f64 - first) / (last - first)).clamp(0.0, 1.0);
            (clip.source_range.start.0 as f64 + at * span) * count as f64
                / wave.source_frames.0 as f64
        };
        for (i, level) in levels
            .iter_mut()
            .enumerate()
            .take(last.ceil() as usize)
            .skip(first.floor() as usize)
        {
            let range = bucket(i).floor() as usize..bucket(i + 1).ceil() as usize;
            if let Some(peaks) = wave.peaks.get(range) {
                for peak in peaks {
                    *level = (*level)
                        .max(peak.maximum.unsigned_abs())
                        .max(peak.minimum.unsigned_abs());
                }
            }
        }
    }
    let mut mesh = egui::Mesh::default();
    mesh.reserve_vertices(6 * bars);
    mesh.reserve_triangles(4 * bars);
    for (i, level) in levels.into_iter().enumerate() {
        let x = block.left() + (i as f32 + 0.5) * width;
        let left = ((x - bar_width * 0.5) * pixels).round() / pixels;
        let amplitude = (f32::from(level) / f32::from(i16::MAX) * 9.0).max(0.5);
        let (center, edge) = if x < playhead { (214, 110) } else { (112, 47) };
        let base = mesh.vertices.len() as u32;
        for (y, alpha) in [
            (mid - amplitude, edge),
            (mid, center),
            (mid + amplitude, edge),
        ] {
            let color = Color32::from_white_alpha(alpha);
            mesh.colored_vertex(pos2(left, y), color);
            mesh.colored_vertex(pos2(left + bar_width, y), color);
        }
        for j in [base, base + 2] {
            mesh.add_triangle(j, j + 1, j + 2);
            mesh.add_triangle(j + 1, j + 2, j + 3);
        }
    }
    painter.add(mesh);
}

#[allow(
    clippy::cast_precision_loss,
    reason = "fractions of the timeline width"
)]
fn paint_ruler(painter: &Painter, ruler: Rect, scale: Scale, rate: Rational, playhead: f32) {
    let fps = i64::from(crate::timeline_ui::nominal_fps(rate).max(1));
    let step = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600]
        .into_iter()
        .map(|s| s * fps)
        .chain(std::iter::successors(Some(7200 * fps), |step| {
            step.checked_mul(2)
        }))
        .find(|step| ruler.width() * *step as f32 / scale.duration as f32 >= 84.0)
        .unwrap_or(i64::MAX);
    let (time, frames) = clock(TimeCode(scale.duration), rate);
    let end = painter.layout_no_wrap(format!("{time}:{frames}"), theme::ruler_font(), po0::TEXT_2);
    let end_left = ruler.right() - 8.0 - end.size().x;
    let y = ruler.top() + 2.0;
    if playhead + 8.0 < end_left {
        painter.galley(pos2(end_left, y), end, po0::TEXT_2);
    }
    let mut major = 0;
    while major < scale.duration {
        let x = scale.x(major);
        let label = clock(TimeCode(major), rate).0;
        let galley = painter.layout_no_wrap(label, theme::ruler_font(), po0::TEXT_3);
        let left = (x - galley.size().x / 2.0).max(ruler.left() + 8.0);
        let right = left + galley.size().x;
        if right + 16.0 <= end_left && !(left - 8.0..=right + 8.0).contains(&playhead) {
            painter.galley(pos2(left, y), galley, po0::TEXT_3);
        }
        let divisions = step.min(4);
        for i in 0..divisions {
            let tick =
                major.saturating_add(step / divisions * i + step % divisions * i / divisions);
            if tick >= scale.duration {
                break;
            }
            let (height, alpha) = if i == 0 { (7.0, 78) } else { (3.0, 39) };
            painter.vline(
                scale.x(tick),
                egui::Rangef::new(ruler.bottom() - height, ruler.bottom() - 1.0),
                Stroke::new(1.0, Color32::from_white_alpha(alpha)),
            );
        }
        major = major.saturating_add(step);
    }
    painter.vline(
        ruler.right(),
        egui::Rangef::new(ruler.bottom() - 8.0, ruler.bottom() - 1.0),
        Stroke::new(1.0, Color32::from_white_alpha(78)),
    );
}

fn paint_playhead(painter: &Painter, rect: Rect, x: f32) {
    let y = rect.top() + 4.0;
    let keyline = Color32::from_black_alpha(218);
    let stem = egui::Rangef::new(y + 7.0, rect.bottom() - 6.0);
    painter.vline(x, stem, Stroke::new(4.0, keyline));
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(x - 6.0, y + 1.0),
            pos2(x - 5.0, y),
            pos2(x + 5.0, y),
            pos2(x + 6.0, y + 1.0),
            pos2(x + 6.0, y + 7.0),
            pos2(x, y + 13.0),
            pos2(x - 6.0, y + 7.0),
        ],
        po0::TEXT,
        Stroke::new(1.0, keyline),
    ));
    painter.vline(x, stem, Stroke::new(2.0, po0::TEXT));
}

#[test]
fn story_ruler_labels_clear_the_playhead_and_ticks_at_both_ends() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 112.0));
    let scale = Scale {
        rect: rect.shrink2(vec2(16.0, 0.0)),
        duration: 259,
    };
    let ruler = Rect::from_min_size(scale.rect.min, vec2(scale.rect.width(), 24.0));
    let rate = Rational::new(24, 1).unwrap();
    for at in [0, 231, 258] {
        let result = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            },
            |ui| {
                let painter = ui.painter_at(rect);
                paint_ruler(&painter, ruler, scale, rate, scale.x(at));
                paint_playhead(&painter, rect, scale.x(at));
            },
        );
        let mut labels = Vec::new();
        let mut marks = Vec::new();
        for shape in &result.shapes {
            let bounds = shape.shape.visual_bounding_rect();
            match &shape.shape {
                egui::Shape::Text(_) => labels.push(bounds),
                egui::Shape::Path(_) | egui::Shape::LineSegment { .. } => marks.push(bounds),
                _ => {}
            }
        }
        assert!(!labels.is_empty() && !marks.is_empty());
        for label in labels {
            assert!(ruler.contains_rect(label));
            assert!(
                !marks.iter().any(|mark| mark.intersects(label)),
                "at {at}: {label:?}"
            );
        }
    }
}
