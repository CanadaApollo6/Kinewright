//! The six designs: their fields, and where everything goes in each shape.
//!
//! Sizes are in design units, one pixel of a frame 1080 pixels across its
//! shorter edge. Fields are read by position, in the order `fields` lists them.

use super::stage::{Cue, Fitted, From, Motion, PRIMARY, Rect, SECONDARY, Shape, Stage, Type};
use super::{BuiltInGraphic, GraphicField, GraphicValue};
use crate::{SolidColor, TitleAlignment};

const INK: SolidColor = rgb(0x1E, 0x27, 0x33);
const AMBER: SolidColor = rgb(0xFF, 0xB0, 0x20);
const BLUE: SolidColor = rgb(0x3B, 0x82, 0xF6);
const ORANGE: SolidColor = rgb(0xF9, 0x73, 0x16);
const PAPER: SolidColor = rgb(0xE6, 0xEC, 0xF2);
const HAIRLINE: SolidColor = rgb(0x4A, 0x57, 0x66);

/// How many statistics a comparison has room for.
const ROWS: usize = 5;

const fn rgb(r: u8, g: u8, b: u8) -> SolidColor {
    SolidColor { r, g, b }
}

fn text(name: &str, value: &str) -> GraphicField {
    GraphicField {
        name: name.to_owned(),
        value: GraphicValue::Text(value.to_owned()),
    }
}

fn color(name: &str, value: SolidColor) -> GraphicField {
    GraphicField {
        name: name.to_owned(),
        value: GraphicValue::Color(value),
    }
}

pub(super) fn fields(graphic: BuiltInGraphic) -> Vec<GraphicField> {
    match graphic {
        BuiltInGraphic::LowerThird => vec![
            text("Name", "First Last"),
            text("Role", "What they do"),
            color("Accent", AMBER),
            color("Panel", INK),
        ],
        BuiltInGraphic::TitleCard => vec![
            text("Kicker", "Part one"),
            text("Title", "Your title goes here"),
            text("Subtitle", "One line about what comes next"),
            color("Accent", AMBER),
            color("Background", INK),
        ],
        BuiltInGraphic::EndCard => vec![
            text("Headline", "Thanks for watching"),
            text("Line", "What to do next"),
            text("Link", "example.com"),
            color("Accent", AMBER),
            color("Background", INK),
        ],
        BuiltInGraphic::Callout => vec![
            text("Label", "Look here"),
            text("Detail", "Why it matters"),
            color("Accent", AMBER),
            color("Panel", INK),
        ],
        BuiltInGraphic::BigStatistic => vec![
            text("Statistic", "00%"),
            text("Caption", "What the number counts, in one short line"),
            text("Source", "Source: where it comes from"),
            color("Accent", AMBER),
            color("Panel", INK),
        ],
        BuiltInGraphic::PlayerComparison => {
            let mut fields = vec![
                text("Title", "Head to head"),
                text("Left name", "First Player"),
                text("Left detail", "Position, team"),
                text("Right name", "Second Player"),
                text("Right detail", "Position, team"),
                color("Left colour", BLUE),
                color("Right colour", ORANGE),
                color("Background", INK),
            ];
            let labels = ["Games", "Catches", "Yards", "Touchdowns", "Yards per catch"];
            for (row, label) in (1..).zip(labels) {
                fields.push(text(&format!("Row {row} label"), label));
                fields.push(text(&format!("Row {row} left"), "0"));
                fields.push(text(&format!("Row {row} right"), "0"));
            }
            fields
        }
    }
}

pub(super) fn draw(graphic: BuiltInGraphic, stage: &mut Stage<'_>) {
    match graphic {
        BuiltInGraphic::LowerThird => lower_third(stage),
        BuiltInGraphic::TitleCard => title_card(stage),
        BuiltInGraphic::EndCard => end_card(stage),
        BuiltInGraphic::Callout => callout(stage),
        BuiltInGraphic::BigStatistic => big_statistic(stage),
        BuiltInGraphic::PlayerComparison => player_comparison(stage),
    }
}

const fn bold(size: f64, least: f64, lines: usize) -> Type {
    Type {
        size,
        least,
        lines,
        bold: true,
        color_token: PRIMARY,
    }
}

const fn quiet(size: f64, least: f64, lines: usize) -> Type {
    Type {
        size,
        least,
        lines,
        bold: false,
        color_token: SECONDARY,
    }
}

const fn cue(at: i64, out: i64) -> Cue {
    Cue { at, out }
}

/// Text blocks one under another. Blank ones take no room.
struct Column {
    blocks: Vec<(Option<Fitted>, f64)>,
}

impl Column {
    /// Each block with the gap above it, which the first one drops.
    fn new(blocks: impl IntoIterator<Item = (Option<Fitted>, f64)>) -> Self {
        let mut blocks: Vec<_> = blocks
            .into_iter()
            .map(|(block, gap)| {
                let gap = if block.is_some() { gap } else { 0.0 };
                (block, gap)
            })
            .collect();
        if let Some(first) = blocks.iter_mut().find(|(block, _)| block.is_some()) {
            first.1 = 0.0;
        }
        Self { blocks }
    }

    fn width(&self) -> f64 {
        self.blocks
            .iter()
            .filter_map(|(block, _)| block.as_ref())
            .map(|block| block.w)
            .fold(0.0, f64::max)
    }

    fn height(&self) -> f64 {
        self.blocks
            .iter()
            .map(|(block, gap)| gap + block.as_ref().map_or(0.0, |block| block.h))
            .sum()
    }

    /// Show the blocks from `top` down, each `step` milliseconds after the
    /// one above it.
    fn show(
        &self,
        stage: &mut Stage<'_>,
        alignment: TitleAlignment,
        (x, top): (f64, f64),
        slide: (f64, f64),
        (first, step): (Cue, i64),
    ) {
        let mut y = top;
        let mut at = first.at;
        for (block, gap) in &self.blocks {
            let Some(block) = block else { continue };
            y += gap;
            stage.show(
                block,
                alignment,
                (x, y + block.h * 0.5),
                slide,
                cue(at, first.out),
            );
            y += block.h;
            at += step;
        }
    }
}

/// An accent post with a panel that opens out of it.
fn lower_third(stage: &mut Stage<'_>) {
    const NAME: usize = 0;
    const ROLE: usize = 1;
    const ACCENT: usize = 2;
    const PANEL: usize = 3;
    let u = stage.unit;
    let (post, side, edge) = (12.0 * u, 40.0 * u, 28.0 * u);
    let (name, role, widest) = match stage.shape {
        Shape::Landscape => (bold(64.0, 36.0, 1), quiet(40.0, 28.0, 1), stage.w * 0.6),
        Shape::Square => (bold(64.0, 36.0, 2), quiet(40.0, 28.0, 2), stage.safe.w),
        Shape::Portrait => (bold(72.0, 40.0, 2), quiet(44.0, 32.0, 2), stage.safe.w),
    };
    let room = widest - post - side * 2.0;
    let tall = stage.h * 0.3;
    let name = stage.fit(NAME, name, room, tall);
    let role = stage.fit(ROLE, role, room, tall);
    let words = Column::new([(name, 0.0), (role, 4.0 * u)]);
    let height = words.height() + edge * 2.0;
    let post = Rect {
        x: stage.safe.x,
        y: stage.safe.bottom() - height,
        w: post,
        h: height,
    };
    let panel = Rect {
        x: post.right(),
        w: words.width() + side * 2.0,
        ..post
    };
    stage.field_solid(PANEL, panel, Motion::Grow(From::Left), cue(160, 80));
    stage.field_solid(ACCENT, post, Motion::Grow(From::Bottom), cue(0, 0));
    words.show(
        stage,
        TitleAlignment::Left,
        (panel.x + side, panel.y + edge),
        (-36.0 * u, 0.0),
        (cue(380, 260), 90),
    );
}

/// A headline set large against the left margin.
fn title_card(stage: &mut Stage<'_>) {
    const KICKER: usize = 0;
    const TITLE: usize = 1;
    const SUBTITLE: usize = 2;
    const ACCENT: usize = 3;
    const BACKGROUND: usize = 4;
    let u = stage.unit;
    let safe = stage.safe;
    let (title, title_room, small) = match stage.shape {
        Shape::Landscape => (bold(144.0, 60.0, 3), 0.55, 44.0),
        Shape::Square => (bold(120.0, 52.0, 4), 0.5, 40.0),
        Shape::Portrait => (bold(136.0, 60.0, 5), 0.55, 48.0),
    };
    let kicker = Type {
        bold: true,
        ..quiet(small, 28.0, 1)
    };
    let kicker = stage.fit(KICKER, kicker, safe.w, safe.h * 0.1);
    let title = stage.fit(TITLE, title, safe.w, safe.h * title_room);
    let subtitle = stage.fit(SUBTITLE, quiet(small, 28.0, 3), safe.w, safe.h * 0.2);

    let full = Rect {
        x: 0.0,
        y: 0.0,
        w: stage.w,
        h: stage.h,
    };
    stage.field_solid(
        BACKGROUND,
        full,
        Motion::GrowThenFade(From::Left),
        cue(0, 0),
    );
    let above = Column::new([(kicker, 0.0), (title, 12.0 * u)]);
    let below = Column::new([(subtitle, 0.0)]);
    let rule = 12.0 * u;
    let gap = 40.0 * u;
    let under = if below.height() > 0.0 {
        gap + below.height()
    } else {
        0.0
    };
    let height = above.height() + gap + rule + under;
    let top = safe.y + (safe.h - height) * 0.5;
    above.show(
        stage,
        TitleAlignment::Left,
        (safe.x, top),
        (0.0, 48.0 * u),
        (cue(260, 200), 90),
    );
    let rule = Rect {
        x: safe.x,
        y: top + above.height() + gap,
        w: 180.0 * u,
        h: rule,
    };
    stage.field_solid(
        ACCENT,
        rule,
        Motion::GrowThenFade(From::Left),
        cue(480, 200),
    );
    below.show(
        stage,
        TitleAlignment::Left,
        (safe.x, rule.bottom() + gap),
        (0.0, 32.0 * u),
        (cue(560, 200), 0),
    );
}

/// A centred sign-off, with the link on its own under a rule.
fn end_card(stage: &mut Stage<'_>) {
    const HEADLINE: usize = 0;
    const LINE: usize = 1;
    const LINK: usize = 2;
    const ACCENT: usize = 3;
    const BACKGROUND: usize = 4;
    let u = stage.unit;
    let safe = stage.centered_safe();
    let (headline, body_size, address_size) = match stage.shape {
        Shape::Landscape => (bold(112.0, 56.0, 2), 44.0, 72.0),
        Shape::Square => (bold(104.0, 52.0, 3), 42.0, 64.0),
        Shape::Portrait => (bold(116.0, 56.0, 4), 48.0, 72.0),
    };
    let headline = stage.fit(HEADLINE, headline, safe.w, safe.h * 0.42);
    let line = stage.fit(LINE, quiet(body_size, 28.0, 3), safe.w, safe.h * 0.2);
    // An address is never broken, because a hyphen at the break reads as part of it.
    let address = stage.fit(LINK, bold(address_size, 32.0, 1), safe.w, safe.h * 0.2);

    let full = Rect {
        x: 0.0,
        y: 0.0,
        w: stage.w,
        h: stage.h,
    };
    stage.field_solid(BACKGROUND, full, Motion::Fade, cue(0, 0));
    let above = Column::new([(headline, 0.0), (line, 24.0 * u)]);
    let below = Column::new([(address, 0.0)]);
    let gap = 52.0 * u;
    let thick = 8.0 * u;
    let height = above.height() + gap * 2.0 + thick + below.height();
    let top = safe.y + (safe.h - height) * 0.5;
    let center = safe.center_x();
    above.show(
        stage,
        TitleAlignment::Center,
        (center, top),
        (0.0, 40.0 * u),
        (cue(200, 200), 110),
    );
    let wide = 320.0 * u;
    let rule = Rect {
        x: center - wide * 0.5,
        y: top + above.height() + gap,
        w: wide,
        h: thick,
    };
    stage.field_solid(
        ACCENT,
        rule,
        Motion::GrowThenFade(From::Middle),
        cue(460, 200),
    );
    below.show(
        stage,
        TitleAlignment::Center,
        (center, rule.bottom() + gap),
        (0.0, 40.0 * u),
        (cue(600, 200), 0),
    );
}

/// A marker on the subject, a line out of it, and the label at its far end.
fn callout(stage: &mut Stage<'_>) {
    const LABEL: usize = 0;
    const DETAIL: usize = 1;
    const ACCENT: usize = 2;
    const PANEL: usize = 3;
    let u = stage.unit;
    let safe = stage.safe;
    let (side, edge) = (36.0 * u, 24.0 * u);
    let (dot, thin) = (28.0 * u, 6.0 * u);
    let sideways = stage.shape == Shape::Landscape;
    let (point, reach, room) = if sideways {
        let point = (stage.w * 0.36, stage.h * 0.5);
        let reach = 150.0 * u;
        (point, reach, safe.right() - point.0 - reach)
    } else {
        ((safe.center_x(), stage.h * 0.58), 130.0 * u, safe.w)
    };
    let room = room - side * 2.0;
    let (label, detail) = match stage.shape {
        Shape::Portrait => (bold(64.0, 36.0, 3), quiet(42.0, 30.0, 3)),
        _ => (bold(56.0, 34.0, 2), quiet(38.0, 28.0, 3)),
    };
    let gap = 4.0 * u;
    // Beside its marker the panel is centred on it. Otherwise it stands over the
    // marker, and has to stop at the top of the safe area.
    let tallest = if sideways {
        stage.h * 0.4
    } else {
        point.1 - reach - safe.y - edge * 2.0 - gap
    };
    let label = stage.fit(LABEL, label, room, tallest * 0.5);
    let left = tallest - label.as_ref().map_or(0.0, |label| label.h);
    let detail = stage.fit(DETAIL, detail, room, left.min(stage.h * 0.2));
    let words = Column::new([(label, 0.0), (detail, gap)]);
    let (width, height) = (words.width() + side * 2.0, words.height() + edge * 2.0);
    let (panel, line, opens, draws) = if sideways {
        (
            Rect {
                x: point.0 + reach,
                y: point.1 - height * 0.5,
                w: width,
                h: height,
            },
            Rect {
                x: point.0,
                y: point.1 - thin * 0.5,
                w: reach,
                h: thin,
            },
            From::Left,
            From::Left,
        )
    } else {
        (
            Rect {
                x: point.0 - width * 0.5,
                y: point.1 - reach - height,
                w: width,
                h: height,
            },
            Rect {
                x: point.0 - thin * 0.5,
                y: point.1 - reach,
                w: thin,
                h: reach,
            },
            From::Bottom,
            From::Bottom,
        )
    };
    let marker = Rect {
        x: point.0 - dot * 0.5,
        y: point.1 - dot * 0.5,
        w: dot,
        h: dot,
    };
    stage.solid("Line", PAPER, line, Motion::Grow(draws), cue(120, 80));
    stage.field_solid(PANEL, panel, Motion::Grow(opens), cue(320, 180));
    stage.field_solid(ACCENT, marker, Motion::Fade, cue(0, 0));
    let travel = if sideways {
        (-28.0 * u, 0.0)
    } else {
        (0.0, 28.0 * u)
    };
    words.show(
        stage,
        TitleAlignment::Left,
        (panel.x + side, panel.y + edge),
        travel,
        (cue(480, 340), 90),
    );
}

/// One number as large as its panel allows.
fn big_statistic(stage: &mut Stage<'_>) {
    const STATISTIC: usize = 0;
    const CAPTION: usize = 1;
    const SOURCE: usize = 2;
    const ACCENT: usize = 3;
    const PANEL: usize = 4;
    let u = stage.unit;
    let safe = stage.safe;
    let pad = 56.0 * u;
    let band = 12.0 * u;
    let beside = stage.shape == Shape::Square;
    // Beside the number on a square frame, under it on the others.
    let widest = match stage.shape {
        Shape::Landscape => 760.0 * u,
        Shape::Square | Shape::Portrait => safe.w,
    };
    let inner = widest - pad * 2.0;
    let gutter = 48.0 * u;
    let (number_room, words_room) = if beside {
        (inner * 0.5, inner * 0.5 - gutter)
    } else {
        (inner, inner)
    };
    let number = stage.fit(STATISTIC, bold(280.0, 90.0, 1), number_room, safe.h * 0.4);
    let caption = Type {
        color_token: PRIMARY,
        ..quiet(46.0, 32.0, if beside { 5 } else { 4 })
    };
    let caption = stage.fit(CAPTION, caption, words_room, safe.h * 0.3);
    let source = stage.fit(SOURCE, quiet(30.0, 24.0, 2), words_room, safe.h * 0.1);
    let words = Column::new([(caption, 0.0), (source, 24.0 * u)]);
    let (number_width, number_box) = number.as_ref().map_or((0.0, 0.0), |n| (n.w, n.h));
    // The top of the first line of figures is air. The padding gives that.
    let air = number.as_ref().map_or(0.0, |n| n.line() * 0.17);
    let gap = if number_box > 0.0 { gutter } else { 0.0 };
    let (wide, content) = if beside {
        (
            number_width + gap + words.width(),
            (number_box - air).max(words.height()),
        )
    } else {
        (
            number_width.max(words.width()),
            number_box - air + words.height(),
        )
    };
    let (width, height) = (
        (wide + pad * 2.0).max(420.0 * u).min(widest),
        band + content + pad * 2.0,
    );
    let panel = Rect {
        x: safe.x,
        y: match stage.shape {
            Shape::Landscape => safe.center_y() - height * 0.5,
            Shape::Square | Shape::Portrait => safe.bottom() - height,
        },
        w: width,
        h: height,
    };
    let accent = Rect { h: band, ..panel };
    stage.field_solid(PANEL, panel, Motion::Grow(From::Top), cue(120, 60));
    stage.field_solid(ACCENT, accent, Motion::Grow(From::Left), cue(0, 0));
    let (left, top) = (panel.x + pad, panel.y + band + pad);
    let (number_middle, words_at) = if beside {
        let middle = top + content * 0.5;
        (
            middle,
            (left + number_width + gap, middle - words.height() * 0.5),
        )
    } else {
        let number_top = top - air;
        (
            number_top + number_box * 0.5,
            (left, number_top + number_box),
        )
    };
    if let Some(number) = &number {
        stage.show(
            number,
            TitleAlignment::Left,
            (left, number_middle),
            (0.0, 60.0 * u),
            cue(300, 280),
        );
    }
    words.show(
        stage,
        TitleAlignment::Left,
        words_at,
        (0.0, 36.0 * u),
        (cue(440, 280), 110),
    );
}

/// Where a comparison puts its columns and rows.
struct Table {
    /// The middle of the left, label and right columns.
    columns: [f64; 3],
    side: f64,
    middle: f64,
    name: Type,
    detail: Type,
    value: Type,
    label: Type,
    row: f64,
    /// The label sits above its two values instead of between them.
    stacked: bool,
}

impl Table {
    fn new(stage: &Stage<'_>, safe: Rect) -> Self {
        let u = stage.unit;
        let gap = 20.0 * u;
        // A frame near 4:3 has less room across than the design asks for.
        let narrow = ((safe.w - gap * 2.0) / (1_520.0 * u)).min(1.0);
        let (side, middle) = match stage.shape {
            Shape::Landscape => (560.0 * u * narrow, 400.0 * u * narrow),
            Shape::Square => (safe.w * 0.34, safe.w * 0.28),
            Shape::Portrait => (safe.w * 0.47, safe.w),
        };
        let center = safe.center_x();
        let away = match stage.shape {
            Shape::Landscape => f64::midpoint(side, middle) + gap,
            Shape::Square | Shape::Portrait => (safe.w - side) * 0.5,
        };
        let (name, detail, value, label, row) = match stage.shape {
            Shape::Landscape => (
                bold(60.0, 34.0, 3),
                quiet(34.0, 26.0, 2),
                bold(64.0, 34.0, 1),
                quiet(36.0, 26.0, 2),
                106.0,
            ),
            Shape::Square => (
                bold(48.0, 28.0, 3),
                quiet(30.0, 24.0, 2),
                bold(56.0, 30.0, 1),
                quiet(32.0, 24.0, 2),
                104.0,
            ),
            Shape::Portrait => (
                bold(60.0, 32.0, 3),
                quiet(38.0, 28.0, 2),
                bold(92.0, 40.0, 1),
                quiet(42.0, 28.0, 1),
                196.0,
            ),
        };
        Self {
            columns: [center - away, center, center + away],
            side,
            middle,
            name,
            detail,
            value,
            label,
            row: row * u,
            stacked: stage.shape == Shape::Portrait,
        }
    }
}

/// Two texts that are compared look equal, so the larger takes the size of the
/// smaller.
fn same_size(pair: [Option<Fitted>; 2]) -> [Option<Fitted>; 2] {
    let smaller = pair.iter().flatten().map(Fitted::pixels).reduce(f64::min);
    pair.map(|text| text.zip(smaller).map(|(text, size)| text.at_size(size)))
}

/// Two names over coloured bars, and the statistics between them.
fn player_comparison(stage: &mut Stage<'_>) {
    const TITLE: usize = 0;
    const COLORS: [usize; 2] = [5, 6];
    const BACKGROUND: usize = 7;
    const FIRST_ROW: usize = 8;
    let u = stage.unit;
    let safe = stage.centered_safe();
    let table = Table::new(stage, safe);
    let full = Rect {
        x: 0.0,
        y: 0.0,
        w: stage.w,
        h: stage.h,
    };
    stage.field_solid(BACKGROUND, full, Motion::Fade, cue(0, 0));

    let title_size = if table.stacked { 48.0 } else { 40.0 };
    let title = stage.fit(TITLE, quiet(title_size, 28.0, 1), safe.w, 80.0 * u);
    let names = [1, 3].map(|field| stage.fit(field, table.name, table.side, 220.0 * u));
    let details = [2, 4].map(|field| stage.fit(field, table.detail, table.side, 90.0 * u));
    let [left, right] = same_size(names);
    let [left_detail, right_detail] = same_size(details);
    let players = [(left, left_detail), (right, right_detail)]
        .map(|(name, detail)| Column::new([(name, 0.0), (detail, 4.0 * u)]));
    let rows: Vec<usize> = (0..ROWS)
        .map(|row| FIRST_ROW + row * 3)
        .filter(|label| (0..3).any(|cell| !stage.is_blank(label + cell)))
        .collect();

    let heading = players[0].height().max(players[1].height());
    let title_height = title.as_ref().map_or(0.0, |title| title.h + 32.0 * u);
    let bar = 10.0 * u;
    let (over_bar, under_bar) = (20.0 * u, 20.0 * u);
    #[allow(clippy::cast_precision_loss)]
    let count = rows.len() as f64;
    let above = title_height + heading + over_bar + bar + under_bar;
    // Long names take their room from the rows.
    let row_height = table.row.min((safe.h - above) / count.max(1.0));
    let height = above + row_height * count;
    let top = safe.y + (safe.h - height) * 0.5;

    if let Some(title) = &title {
        stage.show(
            title,
            TitleAlignment::Center,
            (table.columns[1], top + title.h * 0.5),
            (0.0, 24.0 * u),
            cue(200, 200),
        );
    }
    let bar_top = top + title_height + heading + over_bar;
    for (side, player) in players.iter().enumerate() {
        let x = table.columns[side * 2];
        let (from, slide) = if side == 0 {
            (From::Left, -48.0 * u)
        } else {
            (From::Right, 48.0 * u)
        };
        let bar = Rect {
            x: x - table.side * 0.5,
            y: bar_top,
            w: table.side,
            h: bar,
        };
        stage.field_solid(COLORS[side], bar, Motion::GrowThenFade(from), cue(260, 200));
        player.show(
            stage,
            TitleAlignment::Center,
            (x, bar_top - over_bar - player.height()),
            (slide, 0.0),
            (cue(320, 200), 80),
        );
    }
    let first = bar_top + bar + under_bar;
    for (index, label) in rows.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let y = first + row_height * index as f64;
        #[allow(clippy::cast_possible_wrap)]
        let at = 520 + 90 * index as i64;
        if index > 0 {
            let line = Rect {
                x: table.columns[0] - table.side * 0.5,
                y: y - u,
                w: table.columns[2] - table.columns[0] + table.side,
                h: (2.0 * u).max(1.0),
            };
            let motion = Motion::GrowThenFade(From::Middle);
            stage.solid(
                &format!("Row {} line", index + 1),
                HAIRLINE,
                line,
                motion,
                cue(at, 200),
            );
        }
        comparison_row(stage, &table, *label, (y, row_height), at);
    }
}

fn comparison_row(
    stage: &mut Stage<'_>,
    table: &Table,
    label: usize,
    (y, height): (f64, f64),
    at: i64,
) {
    let u = stage.unit;
    let (label_y, value_y, label_room, value_room) = if table.stacked {
        (
            y + height * 0.19,
            y + height * 0.66,
            height * 0.3,
            height * 0.64,
        )
    } else {
        let middle = y + height * 0.5;
        (middle, middle, height * 0.86, height * 0.86)
    };
    let cells = [
        (label, table.label, table.middle, label_room, 1, label_y),
        (label + 1, table.value, table.side, value_room, 0, value_y),
        (label + 2, table.value, table.side, value_room, 2, value_y),
    ];
    for (field, style, width, room, column, y) in cells {
        if let Some(fitted) = stage.fit(field, style, width, room) {
            stage.show(
                &fitted,
                TitleAlignment::Center,
                (table.columns[column], y),
                (0.0, 24.0 * u),
                cue(at, 200),
            );
        }
    }
}
