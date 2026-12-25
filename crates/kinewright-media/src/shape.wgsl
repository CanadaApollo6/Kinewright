// Shape clips. The host works out one shape's geometry in the pixels of the
// raster it is drawn at, before its transform, with the middle of the frame at
// zero and y down. Every pixel asks how far it is from the edge, so there is no
// picture to enlarge. `shape_reference.rs` is the same arithmetic on the CPU.
struct ShapeParams {
    // Screen pixels to the shape's own: two rows, each with its shift. The last
    // word is how much of the frame's width or height the quad covers; zero
    // means the draw is not a shape.
    row_x: vec4<f32>,
    row_y: vec4<f32>,
    // What it is (0 corners, 1 ellipse, 2 line, 3 nothing) and how many corners
    // it has.
    kind: vec4<f32>,
    // Corners: the radius. Ellipse: its half width and half height.
    // Line: where its body starts and ends, half its thickness.
    measure: vec4<f32>,
    // Outline thickness, the shape's shorter side, where along the edge the
    // outline stops, and the length of the whole edge.
    outline: vec4<f32>,
    // Working-space colour, and how much the fill covers.
    fill: vec4<f32>,
    outline_color: vec4<f32>,
    // Corners, clockwise on screen: the middle of the corner's arc, where the
    // side after it starts along the edge, and the length of the arc before it.
    // Line: the tip, base and half width of each arrow head, or zeroes, then
    // whether each end is round.
    corners: array<vec4<f32>, 12>,
    // The side after each corner: which way it faces, and its length.
    sides: array<vec4<f32>, 12>,
};

@group(0) @binding(9) var<uniform> shape: ShapeParams;

struct NearestEdge {
    // Negative inside.
    distance: f32,
    // Which way the edge faces there.
    normal: vec2<f32>,
    // Where the nearest point is, clockwise along the edge.
    along: f32,
    // How far this pixel moves for one step along the edge.
    stretch: f32,
    // The same place seen from the next nearest side, and how much of this
    // pixel is nearer to `along`. They differ where two sides meet inside, and
    // across a shape that is thinner than a pixel.
    other: f32,
    share: f32,
};

fn is_shape() -> bool {
    return shape.row_x.w > 0.0;
}

fn shape_local(position: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(
        shape.row_x.x * position.x + shape.row_x.y * position.y + shape.row_x.z,
        shape.row_y.x * position.x + shape.row_y.y * position.y + shape.row_y.z,
    );
}

// Where the nearest point of one side is, along the whole edge.
fn along_side(p: vec2<f32>, side: u32) -> f32 {
    let normal = shape.sides[side].xy;
    let at = dot(p - shape.corners[side].xy, vec2<f32>(-normal.y, normal.x));
    return shape.corners[side].z + clamp(at, 0.0, shape.sides[side].z);
}

fn nearest_corner_edge(p: vec2<f32>) -> NearestEdge {
    let count = u32(shape.kind.y);
    let radius = shape.measure.x;
    // How far outside each side the pixel is: the two largest say which side it
    // belongs to and which one is next.
    var plane = -1.0e30;
    var plane_side = 0u;
    var second = -1.0e30;
    var second_side = 0u;
    for (var i = 0u; i < count; i++) {
        let height = dot(p - shape.corners[i].xy, shape.sides[i].xy);
        if height > plane {
            second = plane;
            second_side = plane_side;
            plane = height;
            plane_side = i;
        } else if height > second {
            second = height;
            second_side = i;
        }
    }
    let facing = shape.sides[plane_side].xy;
    let at = dot(p - shape.corners[plane_side].xy, vec2<f32>(-facing.y, facing.x));
    if plane <= 0.0 || (at >= 0.0 && at <= shape.sides[plane_side].z) {
        let turn = facing - shape.sides[second_side].xy;
        return NearestEdge(
            plane - radius,
            facing,
            along_side(p, plane_side),
            1.0,
            along_side(p, second_side),
            clamp(0.5 + (plane - second) / shape_footprint(turn), 0.5, 1.0),
        );
    }
    // Past an end of the side it faces, a pixel is nearest to the corner there.
    // Asking for the nearest corner instead would be a guess when the largest
    // radius brings the middles of all the arcs together.
    let corner = select((plane_side + 1u) % count, plane_side, at < 0.0);
    let toward = p - shape.corners[corner].xy;
    let away = length(toward);
    let normal = toward / max(away, 1.0e-20);
    let previous = (corner + count - 1u) % count;
    let before = shape.sides[previous].xy;
    let after = shape.sides[corner].xy;
    var end = shape.corners[corner].z;
    if corner == 0u {
        end = shape.outline.w;
    }
    let turn = atan2(before.x * normal.y - before.y * normal.x, dot(before, normal));
    // Past either end of this arc when the side there has no length left, which
    // is where the next arc runs.
    let along = end - shape.corners[corner].w + radius * turn;
    var stretch = 1.0;
    if radius > 0.0 {
        stretch = away / radius;
    }
    // Next to the middle of the arc a pixel also sees the side further off.
    var further = corner;
    if dot(normal, before) < dot(normal, after) {
        further = previous;
    }
    let apart = away * (1.0 - dot(before, after)) / shape_footprint(before - after);
    return NearestEdge(
        away - radius,
        normal,
        along,
        stretch,
        along_side(p, further),
        clamp(0.5 + apart, 0.5, 1.0),
    );
}

// The nearest point of an ellipse, by walking its centre of curvature.
fn nearest_ellipse_edge(p: vec2<f32>) -> NearestEdge {
    let half = shape.measure.xy;
    let q = abs(p);
    let spread = half.x * half.x - half.y * half.y;
    var t = vec2<f32>(0.70710678);
    for (var i = 0; i < 6; i++) {
        let centre = vec2<f32>(
            spread * t.x * t.x * t.x / half.x,
            -spread * t.y * t.y * t.y / half.y,
        );
        let radius = length(half * t - centre);
        let toward = q - centre;
        let reach = max(length(toward), 1.0e-20);
        let next = clamp(
            (toward * (radius / reach) + centre) / half,
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        // The centre of a circle is as far from every point.
        if length(next) > 1.0e-6 {
            t = next / length(next);
        }
    }
    // The centre of a flat ellipse is far away, which costs digits. One step on
    // the gap itself brings them back.
    let gap = q - half * t;
    let slope = vec2<f32>(-half.x * t.y, half.y * t.x);
    let steep = dot(slope, slope) + dot(gap, half * t);
    if steep > 1.0e-12 {
        t = normalize(max(t + vec2<f32>(-t.y, t.x) * (dot(gap, slope) / steep), vec2<f32>(0.0)));
    }
    let on = half * t;
    let inside = dot(q / half, q / half) < 1.0;
    let away = length(q - on);
    var normal = t / half;
    normal = normal / max(length(normal), 1.0e-20);
    let turned = select(vec2<f32>(1.0), vec2<f32>(-1.0), p < vec2<f32>(0.0));
    let distance = select(away, -away, inside);
    // Clockwise from the top, as an angle of the circle it was stretched from.
    var angle = atan2(t.x * turned.x, -t.y * turned.y);
    if angle < 0.0 {
        angle += 6.2831853;
    }
    let speed = length(vec2<f32>(half.x * t.y, half.y * t.x));
    let bend = speed * speed * speed / (half.x * half.y);
    let stretch = speed * max(bend + distance, 0.0) / max(bend, 1.0e-20);
    return NearestEdge(distance, normal * turned, angle, stretch, angle, 1.0);
}

// How many of the shape's pixels one screen pixel covers in this direction.
fn shape_footprint(direction: vec2<f32>) -> f32 {
    return max(length(vec2<f32>(
        shape.row_x.x * direction.x + shape.row_y.x * direction.y,
        shape.row_x.y * direction.x + shape.row_y.y * direction.y,
    )), 1.0e-20);
}

// How much of a pixel a strip covers that starts at an edge and is this thick,
// both in screen pixels. Exact for a pixel that faces the edge.
fn strip_coverage(distance: f32, thickness: f32) -> f32 {
    return clamp(0.5 - distance, 0.0, 1.0) - clamp(0.5 - distance - thickness, 0.0, 1.0);
}

// How much of a pixel lies in the drawn part of the outline, for a place along
// the edge and how many pixels one step along it is.
fn drawn_coverage(along: f32, pixels: f32) -> f32 {
    let stop = shape.outline.z;
    let whole = shape.outline.w;
    if whole * pixels <= 1.0 {
        return stop / whole;
    }
    let drawn = stop * pixels;
    // The edge is a loop, so its end is next to its start.
    return strip_coverage(-along * pixels, drawn)
        + strip_coverage((whole - along) * pixels, drawn)
        + strip_coverage(-(whole + along) * pixels, drawn);
}

// A line's body, or nothing when its arrow heads take up all of it.
fn body_coverage(p: vec2<f32>) -> f32 {
    let half_length = (shape.measure.y - shape.measure.x) * 0.5;
    if half_length <= 0.0 {
        return 0.0;
    }
    let half = shape.measure.z;
    let x = p.x - (shape.measure.x + half_length);
    let round_end = select(shape.corners[2].y, shape.corners[2].x, x < 0.0);
    if round_end == 0.0 {
        let wide = shape_footprint(vec2<f32>(1.0, 0.0));
        let high = shape_footprint(vec2<f32>(0.0, 1.0));
        return strip_coverage((abs(x) - half_length) / wide, 2.0 * half_length / wide)
            * strip_coverage((abs(p.y) - half) / high, 2.0 * half / high);
    }
    let radius = min(half, half_length);
    let q = vec2<f32>(abs(x) - half_length + radius, abs(p.y) - half + radius);
    var normal = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), q.x > q.y);
    var distance = max(q.x, q.y) - radius;
    if q.x > 0.0 && q.y > 0.0 {
        let away = length(q);
        distance = away - radius;
        normal = q / max(away, 1.0e-20);
    }
    let turned = select(vec2<f32>(1.0), vec2<f32>(-1.0), vec2<f32>(x, p.y) < vec2<f32>(0.0));
    let pixel = shape_footprint(normal * turned);
    return strip_coverage(distance / pixel, 2.0 * min(half, half_length) / pixel);
}

// An arrow head: the strip between its tip and its base, cut by its two sides.
fn head_coverage(p: vec2<f32>, head: vec4<f32>) -> f32 {
    let long = abs(head.x - head.y);
    if long <= 0.0 {
        return 0.0;
    }
    let facing = select(-1.0, 1.0, head.x > head.y);
    let ahead = (p.x - head.x) * facing;
    let slope = vec2<f32>(head.z, long) / length(vec2<f32>(head.z, long));
    let below = (ahead * slope.x + p.y * slope.y)
        / shape_footprint(vec2<f32>(slope.x * facing, slope.y));
    let above = (ahead * slope.x - p.y * slope.y)
        / shape_footprint(vec2<f32>(slope.x * facing, -slope.y));
    let sides = clamp(0.5 - below, 0.0, 1.0) + clamp(0.5 - above, 0.0, 1.0) - 1.0;
    let pixel = shape_footprint(vec2<f32>(1.0, 0.0));
    return max(sides, 0.0) * strip_coverage(ahead / pixel, long / pixel);
}

// Straight working-space colour and coverage at a pixel centre.
fn shape_color(position: vec2<f32>) -> vec4<f32> {
    if shape.kind.x > 2.5 {
        return vec4<f32>(0.0);
    }
    let p = shape_local(position);
    if shape.kind.x > 1.5 {
        // The heads never overlap. The body ends inside one, and beside it the
        // two edges cross at a right angle.
        let heads = head_coverage(p, shape.corners[0]) + head_coverage(p, shape.corners[1]);
        let open = (1.0 - body_coverage(p)) * (1.0 - min(heads, 1.0));
        return vec4<f32>(shape.outline_color.rgb, 1.0 - open);
    }
    var edge: NearestEdge;
    if shape.kind.x > 0.5 {
        edge = nearest_ellipse_edge(p);
    } else {
        edge = nearest_corner_edge(p);
    }
    let pixel = shape_footprint(edge.normal);
    let covered = strip_coverage(edge.distance / pixel, shape.outline.y / pixel);
    var outlined = strip_coverage(edge.distance / pixel, shape.outline.x / pixel);
    if shape.outline.z < shape.outline.w {
        let pixels = edge.stretch / shape_footprint(vec2<f32>(-edge.normal.y, edge.normal.x));
        outlined *= mix(
            drawn_coverage(edge.other, pixels),
            drawn_coverage(edge.along, pixels),
            edge.share,
        );
    }
    let filled = (covered - outlined) * shape.fill.a;
    let alpha = outlined + filled;
    let color = shape.outline_color.rgb * outlined + shape.fill.rgb * filled;
    return vec4<f32>(color / max(alpha, 1.0e-20), alpha);
}
