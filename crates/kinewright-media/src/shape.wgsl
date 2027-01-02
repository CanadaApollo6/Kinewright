// Shape clips. The host works out one shape's geometry in the pixels of the
// raster it is drawn at, before its transform, with the middle of the frame at
// zero and y down. Every pixel is cut by the edges that cross it, in screen
// pixels, and what is left of it is how much the shape covers. There is no
// picture to enlarge. `shape_reference.rs` is the same arithmetic on the CPU.
struct ShapeParams {
    // Screen pixels to the shape's own: two rows, each with its shift. The last
    // word is how much of the frame's width or height the quad covers; zero
    // means the draw is not a shape.
    row_x: vec4<f32>,
    row_y: vec4<f32>,
    // What it is (0 corners, 1 ellipse, 2 line, 3 nothing) and how many corners
    // it has. Line: then whether it has a head at its start and at its end.
    kind: vec4<f32>,
    // Where the drawn part of the outline stops. Corners: which side, and how
    // far along it from the middle of the frame, or 12 and which corner, and
    // which way the edge faces there. Ellipse: its half width and half height,
    // then the sine and the negative cosine of the angle.
    measure: vec4<f32>,
    // Outline thickness, nothing, where along the edge the outline stops, and
    // the length of the whole edge.
    outline: vec4<f32>,
    // Working-space colour, and how much the fill covers.
    fill: vec4<f32>,
    outline_color: vec4<f32>,
    // Corners, clockwise on screen: the middle of the corner's arc, where the
    // side after it starts along the edge, and the radius.
    corners: array<vec4<f32>, 12>,
    // The side after each corner: which way it faces, how far that way it is
    // from the middle of the frame, and its length. Line: from the fifth on,
    // three for each arrow head.
    sides: array<vec4<f32>, 12>,
};

@group(0) @binding(9) var<uniform> shape: ShapeParams;

// Corners one pixel can have left after the shape's edges cut it.
const CELL: u32 = 24u;
// How often a pixel's cut corners are tried against a curved edge.
const ROUNDS: u32 = 3u;
// How far past a curved edge a corner has to be to be cut again, in pixels.
const PAST: f32 = 1.0e-4;
// Where one pixel is asked how much of the outline is drawn: across and down.
const SPOTS: u32 = 4u;
const TAU: f32 = 6.2831853;

// What is left of one pixel: its corners, from its middle, in screen pixels.
var<private> cell: array<vec2<f32>, 25>;
var<private> cell_corners: u32;

fn is_shape() -> bool {
    return shape.row_x.w > 0.0;
}

fn shape_local(position: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(
        shape.row_x.x * position.x + shape.row_x.y * position.y + shape.row_x.z,
        shape.row_y.x * position.x + shape.row_y.y * position.y + shape.row_y.z,
    );
}

var<private> local_x: vec2<f32>;
var<private> local_y: vec2<f32>;

// The step in the shape's space for a step on the screen.
fn shape_step(step: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(dot(local_x, step), dot(local_y, step));
}

// How far from its middle a pixel reaches in the shape's space, at most.
fn shape_reach() -> f32 {
    return (length(vec2<f32>(local_x.x, local_y.x))
        + length(vec2<f32>(local_x.y, local_y.y))) * 0.5;
}

// How fast a distance in this direction of the shape's space grows on screen.
fn shape_slope(direction: vec2<f32>) -> vec2<f32> {
    return local_x * direction.x + local_y * direction.y;
}

// How many of the shape's pixels one screen pixel covers in this direction.
fn shape_footprint(direction: vec2<f32>) -> f32 {
    return max(length(shape_slope(direction)), 1.0e-20);
}

fn cross2(a: vec2<f32>, b: vec2<f32>) -> f32 {
    return a.x * b.y - a.y * b.x;
}

fn start_cell() {
    cell[0] = vec2<f32>(-0.5, -0.5);
    cell[1] = vec2<f32>(0.5, -0.5);
    cell[2] = vec2<f32>(0.5, 0.5);
    cell[3] = vec2<f32>(-0.5, 0.5);
    cell_corners = 4u;
}

// Keep the part of the cell with `slope . v <= room`.
fn cut_cell(slope: vec2<f32>, room: f32) {
    let steep = max(length(slope), 1.0e-20);
    let n = slope / steep;
    let limit = room / steep;
    if limit >= 0.75 || cell_corners >= CELL {
        return;
    }
    if limit <= -0.75 {
        cell_corners = 0u;
        return;
    }
    var kept: array<vec2<f32>, 25>;
    var count = 0u;
    for (var i = 0u; i < cell_corners; i++) {
        let a = cell[i];
        let b = cell[(i + 1u) % cell_corners];
        let da = dot(n, a) - limit;
        let db = dot(n, b) - limit;
        if da <= 0.0 {
            kept[count] = a;
            count++;
        }
        if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
            kept[count] = a + (b - a) * (da / (da - db));
            count++;
        }
    }
    for (var i = 0u; i < count; i++) {
        cell[i] = kept[i];
    }
    cell_corners = count;
}

fn cell_area() -> f32 {
    var twice = 0.0;
    for (var i = 0u; i < cell_corners; i++) {
        twice += cross2(cell[i], cell[(i + 1u) % cell_corners]);
    }
    return clamp(twice * 0.5, 0.0, 1.0);
}

// How far a place is outside one side.
fn beyond_side(p: vec2<f32>, side: u32) -> f32 {
    return dot(p, shape.sides[side].xy) - shape.sides[side].z;
}

// Cut the cell by the sides from `first` up to `end`, each moved in by `inset`.
fn cut_sides(p: vec2<f32>, first: u32, end: u32, inset: f32) {
    for (var side = first; side < end; side++) {
        cut_cell(shape_slope(shape.sides[side].xy), -(beyond_side(p, side) + inset));
    }
}

// The nearest edge of a shape: how far away it is, negative inside, and which
// way it faces.
struct Edge {
    distance: f32,
    normal: vec2<f32>,
    // Where on an ellipse it is, as the point of the circle it was stretched
    // from.
    turn: vec2<f32>,
};

// The nearest point of an ellipse. In sizes of its shorter half, a nearest
// point (c, s) of the circle it was stretched from is c = far / (u + spread)
// and s = near / u for the one u that puts it on the circle. The sum falls all
// the way, so steps along its slope reach that u from anywhere below it.
fn ellipse_edge(p: vec2<f32>) -> Edge {
    let wide = shape.measure.x >= shape.measure.y;
    let half = select(shape.measure.yx, shape.measure.xy, wide);
    let q = select(abs(p.yx), abs(p), wide);
    let ratio = half.x / half.y;
    let near = max(q.y / half.y, 1.0e-9);
    let far = q.x / half.x * ratio * ratio;
    let spread = (half.x - half.y) * (half.x + half.y) / (half.y * half.y);
    let least = max(near, far - spread);
    var u = least;
    if far <= spread {
        // Between the centres of its curves both terms can start far too low.
        let inside = far / max(spread, 1.0e-20);
        let sine = sqrt(max((1.0 - inside) * (1.0 + inside), 1.0e-14));
        let guess = pow(2.0 * spread * near * near, 1.0 / 3.0);
        u = max(u, 0.7 * min(guess, near / sine));
    }
    for (var i = 0; i < 8; i++) {
        let on = vec2<f32>(far / (u + spread), near / u);
        let fall = 2.0 * (on.x * on.x / (u + spread) + on.y * on.y / u);
        u = max(u + (dot(on, on) - 1.0) / fall, least);
    }
    var on = vec2<f32>(far / (u + spread), near / u);
    on /= length(on);
    let facing = vec2<f32>(on.x * half.y, on.y * half.x);
    let normal = facing / length(facing);
    // The gap to the nearest point, from the end of the half it is closer to.
    var gap = q - half * on;
    if on.x > on.y {
        gap.x = q.x - half.x + half.x * on.y * on.y / (1.0 + on.x);
    } else {
        gap.y = q.y - half.y + half.y * on.x * on.x / (1.0 + on.y);
    }
    let signs = select(vec2<f32>(1.0), vec2<f32>(-1.0), p < vec2<f32>(0.0));
    return Edge(
        dot(gap, normal),
        select(normal.yx, normal, wide) * signs,
        select(on.yx, on, wide) * signs,
    );
}

fn is_ellipse() -> bool {
    return shape.kind.x > 0.5 && shape.kind.x < 1.5;
}

// How far a place is past the curved edge it faces, moved in by `inset`, and
// which way that edge faces. Zero where it faces none.
fn past_curve(q: vec2<f32>, inset: f32) -> vec3<f32> {
    if is_ellipse() {
        let edge = ellipse_edge(q);
        return vec3<f32>(edge.distance + inset, edge.normal);
    }
    let count = u32(shape.kind.y);
    for (var i = 0u; i < count; i++) {
        let radius = shape.corners[i].w - inset;
        if radius <= 0.0 {
            continue;
        }
        let away = q - shape.corners[i].xy;
        let distance = length(away);
        if distance > radius
            && cross2(shape.sides[(i + count - 1u) % count].xy, away) >= 0.0
            && cross2(away, shape.sides[i].xy) >= 0.0 {
            return vec3<f32>(distance - radius, away / distance);
        }
    }
    return vec3<f32>(0.0);
}

// Cut the cell by the curved edges: at each of its corners that is past one, by
// the straight line that touches the edge nearest to it.
fn cut_curves(p: vec2<f32>, inset: f32) {
    for (var round = 0u; round < ROUNDS; round++) {
        var cuts: array<vec3<f32>, 25>;
        var count = 0u;
        for (var i = 0u; i < cell_corners; i++) {
            let past = past_curve(p + shape_step(cell[i]), inset);
            let slope = shape_slope(past.yz);
            if past.x > PAST * length(slope) {
                cuts[count] = vec3<f32>(slope, dot(slope, cell[i]) - past.x);
                count++;
            }
        }
        if count == 0u {
            return;
        }
        for (var i = 0u; i < count; i++) {
            cut_cell(cuts[i].xy, cuts[i].z);
        }
    }
}

// How much of a pixel lies in the shape, or in what is left of it when its edge
// moves in by `inset`.
fn region_coverage(p: vec2<f32>, inset: f32) -> f32 {
    start_cell();
    if is_ellipse() {
        // Most pixels of a large ellipse are nowhere near its edge.
        let past = ellipse_edge(p).distance + inset;
        if abs(past) > shape_reach() {
            return select(0.0, 1.0, past < 0.0);
        }
    } else {
        cut_sides(p, 0u, u32(shape.kind.y), inset);
    }
    cut_curves(p, inset);
    return cell_area();
}

// A line: its body, and what each arrow head covers beside it.
fn line_coverage(p: vec2<f32>) -> f32 {
    let count = u32(shape.kind.y);
    var covered = 0.0;
    if count > 0u {
        covered = region_coverage(p, 0.0);
    }
    for (var head = 0u; head < 2u; head++) {
        if select(shape.kind.w, shape.kind.z, head == 0u) < 0.5 {
            continue;
        }
        start_cell();
        cut_sides(p, 4u + 3u * head, 7u + 3u * head, 0.0);
        covered += cell_area();
        if count > 0u {
            cut_sides(p, 0u, count, 0.0);
            cut_curves(p, 0.0);
            covered -= cell_area();
        }
    }
    return clamp(covered, 0.0, 1.0);
}

// How much of a pixel is before an end this far ahead.
fn ramp(ahead: f32) -> f32 {
    return clamp(0.5 + ahead, 0.0, 1.0);
}

// How much of a pixel is in the drawn part, this far past the start, past the
// end of what is drawn, and before the end of the whole edge.
fn drawn_between(start: f32, stop: f32, left: f32, pixels: f32) -> f32 {
    let drawn = shape.outline.z;
    let whole = shape.outline.w;
    if whole * pixels <= 1.0 {
        return drawn / whole;
    }
    // The edge is a loop, so its end is next to its start.
    let here = ramp(start * pixels) - ramp(stop * pixels);
    let next = ramp(-left * pixels) - ramp((-left - drawn) * pixels);
    let last = 1.0 - ramp((stop + whole) * pixels);
    return clamp(here + next + last, 0.0, 1.0);
}

// How much is drawn next to the nearest point of one side.
fn side_drawn(p: vec2<f32>, side: u32, scale: f32) -> f32 {
    let along = vec2<f32>(-shape.sides[side].y, shape.sides[side].x);
    let start = shape.corners[side].z;
    let at = clamp(dot(p - shape.corners[side].xy, along), 0.0, shape.sides[side].w);
    var past = at - (shape.outline.z - start);
    if shape.measure.x == f32(side) {
        // From the middle of the frame, which keeps the digits of a long side.
        past = dot(p, along) - shape.measure.y;
    }
    let pixels = scale / shape_footprint(along);
    return drawn_between(start + at, past, shape.outline.w - start - at, pixels);
}

// What one place says about the outline around it, in pixels of the size it is
// asked for: how much of the pixel the outline covers, and how much of that is
// drawn.
fn outline_spot(p: vec2<f32>, scale: f32) -> vec2<f32> {
    var found: vec4<f32>;
    if is_ellipse() {
        found = ellipse_spot(p, scale);
    } else {
        found = corner_spot(p, scale);
    }
    let pixels = scale / shape_footprint(found.yz);
    let covered = ramp(-found.x * pixels) - ramp(-(found.x + shape.outline.x) * pixels);
    return vec2<f32>(covered, found.w);
}

// The nearest edge of a shape with corners: its distance, which way it faces,
// and how much is drawn there.
fn corner_spot(p: vec2<f32>, scale: f32) -> vec4<f32> {
    let count = u32(shape.kind.y);
    let radius = shape.corners[0].w;
    var side = 0u;
    var plane = beyond_side(p, 0u);
    for (var i = 1u; i < count; i++) {
        let height = beyond_side(p, i);
        if height > plane {
            plane = height;
            side = i;
        }
    }
    let facing = shape.sides[side].xy;
    let at = dot(p - shape.corners[side].xy, vec2<f32>(-facing.y, facing.x));
    if plane + radius <= 0.0 || (at >= 0.0 && at <= shape.sides[side].w) {
        // The side whose share of the shape begins nearest on screen.
        var gap = 1.0e30;
        var other = side;
        for (var i = 0u; i < count; i++) {
            if i != side {
                let turn = facing - shape.sides[i].xy;
                let next = (plane - beyond_side(p, i)) / shape_footprint(turn);
                if next < gap {
                    gap = next;
                    other = i;
                }
            }
        }
        let drawn = mix(side_drawn(p, other, scale), side_drawn(p, side, scale), ramp(gap * scale));
        return vec4<f32>(plane, facing, drawn);
    }
    // Past an end of the side it faces, a place is nearest to the corner there.
    let corner = select((side + 1u) % count, side, at < 0.0);
    let toward = p - shape.corners[corner].xy;
    let away = length(toward);
    let normal = toward / max(away, 1.0e-20);
    let previous = (corner + count - 1u) % count;
    let before = shape.sides[previous].xy;
    let after = shape.sides[corner].xy;
    let whole = shape.outline.w;
    let end = select(whole, shape.corners[corner].z, corner > 0u);
    let left = radius * atan2(cross2(normal, after), dot(normal, after));
    var past = end - shape.outline.z - left;
    if shape.measure.x == f32(12u + corner) {
        let stop = shape.measure.yz;
        past = radius * atan2(cross2(stop, normal), dot(stop, normal));
    }
    var stretch = 1.0;
    if radius > 0.0 {
        stretch = away / radius;
    }
    let pixels = scale * stretch / shape_footprint(vec2<f32>(-normal.y, normal.x));
    let own = drawn_between(end - left, past, whole - end + left, pixels);
    // Next to the middle of the arc a pixel also sees the side further off.
    let further = select(corner, previous, dot(normal, before) < dot(normal, after));
    let apart = away * (1.0 - dot(before, after)) / shape_footprint(before - after);
    let drawn = mix(side_drawn(p, further, scale), own, ramp(apart * scale));
    return vec4<f32>(away - radius, normal, drawn);
}

// The same for an ellipse. The two halves beside its longer axis meet along it.
fn ellipse_spot(p: vec2<f32>, scale: f32) -> vec4<f32> {
    let edge = ellipse_edge(p);
    let axis = select(vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0), shape.measure.y <= shape.measure.x);
    let mirror = vec2<f32>(1.0) - 2.0 * axis;
    let gap = abs(dot(p, axis)) / shape_footprint(axis);
    let drawn = mix(
        ellipse_drawn(p * mirror, edge.turn * mirror, axis, scale),
        ellipse_drawn(p, edge.turn, axis, scale),
        ramp(gap * scale),
    );
    return vec4<f32>(edge.distance, edge.normal, drawn);
}

// How much is drawn next to the nearest point of an ellipse. Places along its
// edge are angles, clockwise from the top. Near an end of the drawn part what
// counts is the straight line across the edge there.
fn ellipse_drawn(p: vec2<f32>, turn: vec2<f32>, axis: vec2<f32>, scale: f32) -> f32 {
    // The cosine of half a radian: as near to an end as its line is asked.
    let near = 0.87758256;
    let half = shape.measure.xy;
    let end = shape.measure.zw;
    let stop = shape.outline.z;
    let across = vec2<f32>(-half.x * end.y, half.y * end.x);
    let past = ramp(dot(p - half * end, across) / shape_footprint(across) * scale);
    let begun = ramp(p.x / shape_footprint(vec2<f32>(1.0, 0.0)) * scale);
    let beside = (dot(p, axis) < 0.0) == (dot(end, axis) < 0.0);
    let near_stop = beside && dot(turn, end) > near;
    let near_start = -turn.y > near;
    if near_start && near_stop {
        return clamp(begun - past + select(1.0, 0.0, stop < TAU * 0.5), 0.0, 1.0);
    }
    if near_start {
        return begun;
    }
    if near_stop {
        return 1.0 - past;
    }
    var angle = atan2(turn.x, -turn.y);
    if angle < 0.0 {
        angle += TAU;
    }
    return select(0.0, 1.0, angle < stop);
}

// How much of a pixel's outline is drawn.
fn drawn_share(p: vec2<f32>) -> f32 {
    // Nowhere near either end of the drawn part.
    let around = outline_spot(p, 1.0 / 3.0).y;
    if around <= 0.0 || around >= 1.0 {
        return around;
    }
    var weights = 0.0;
    var sum = 0.0;
    for (var y = 0u; y < SPOTS; y++) {
        for (var x = 0u; x < SPOTS; x++) {
            let place = (vec2<f32>(f32(x), f32(y)) + 0.5) / f32(SPOTS) - 0.5;
            let spot = outline_spot(p + shape_step(place), f32(SPOTS));
            weights += spot.x;
            sum += spot.x * spot.y;
        }
    }
    if weights > 1.0e-4 {
        return sum / weights;
    }
    return around;
}

// Straight working-space colour and coverage at a pixel centre.
fn shape_color(position: vec2<f32>, projected: bool) -> vec4<f32> {
    if shape.kind.x > 2.5 {
        return vec4<f32>(0.0);
    }
    let p = shape_local(position);
    local_x = shape.row_x.xy;
    local_y = shape.row_y.xy;
    if projected {
        let dx = dpdx(p);
        let dy = dpdy(p);
        local_x = vec2<f32>(dx.x, dy.x);
        local_y = vec2<f32>(dx.y, dy.y);
    }
    if shape.kind.x > 1.5 {
        return vec4<f32>(shape.outline_color.rgb, line_coverage(p));
    }
    let covered = region_coverage(p, 0.0);
    if covered <= 0.0 {
        return vec4<f32>(0.0);
    }
    // At zero length the ends coincide. Antialiasing them can leave a mark.
    var outlined = 0.0;
    if shape.outline.z > 0.0 {
        outlined = covered - min(region_coverage(p, shape.outline.x), covered);
        if outlined > 0.0 && shape.outline.z < shape.outline.w {
            outlined *= drawn_share(p);
        }
    }
    let filled = (covered - outlined) * shape.fill.a;
    let alpha = outlined + filled;
    let color = shape.outline_color.rgb * outlined + shape.fill.rgb * filled;
    return vec4<f32>(color / max(alpha, 1.0e-20), alpha);
}
