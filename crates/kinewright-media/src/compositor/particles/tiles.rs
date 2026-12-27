use super::motion::Instance;

pub(super) const BATCH: usize = 512;
const GRID_LIMIT: u32 = 128;
const DIRECT_BLENDS: u8 = 8;

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Tile {
    origin: [u32; 2],
    slots: [u32; BATCH / 32],
}

#[derive(Default)]
pub(super) struct Tiles {
    pub edge: u32,
    pub counts: Vec<u32>,
    pub instances: Vec<Tile>,
}

struct Grid {
    edge: u32,
    cols: u32,
    rows: u32,
}

impl Grid {
    fn len(&self) -> usize {
        (self.rows * self.cols) as usize
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn touched(&self, particle: &Instance) -> impl Iterator<Item = u32> {
        let [x, y] = particle.center.map(f64::from);
        let [a, b] = particle.axis.map(f64::from);
        let [rx, ry] = particle.radii.map(|radius| f64::from(radius) + 1.0);
        let dx = a.abs() * rx + b.abs() * ry;
        let dy = b.abs() * rx + a.abs() * ry;
        let span = |lo: f64, hi: f64, limit: u32| {
            let start = (lo as u32) / self.edge;
            let end = (hi.ceil() as u32).div_ceil(self.edge).min(limit);
            start..end
        };
        let edge = f64::from(self.edge);
        span(y - dy, y + dy, self.rows).flat_map(move |row| {
            let (mut left, mut right) = (x - dx, x + dx);
            if b != 0.0 {
                let mid_y = (f64::from(row) + 0.5) * edge;
                let mid_x = x + (mid_y - y) * a / b;
                let reach = (ry + 0.5 * edge * a.abs()) / b.abs();
                left = left.max(mid_x - reach);
                right = right.min(mid_x + reach);
            }
            span(left, right, self.cols).map(move |col| row * self.cols + col)
        })
    }

    fn crowded(&self, particles: &[Instance]) -> bool {
        if particles.len() <= usize::from(DIRECT_BLENDS) {
            return false;
        }
        let mut hits = vec![0_u8; self.len()];
        particles.iter().any(|particle| {
            self.touched(particle).any(|cell| {
                hits[cell as usize] += 1;
                hits[cell as usize] > DIRECT_BLENDS
            })
        })
    }
}

pub(super) fn bin(particles: &[Instance], width: u32, height: u32) -> Tiles {
    let edge = width.max(height).div_ceil(GRID_LIMIT).max(8);
    let grid = Grid {
        edge,
        cols: width.div_ceil(edge),
        rows: height.div_ceil(edge),
    };
    if !grid.crowded(particles) {
        return Tiles::default();
    }
    let mut tiles = Tiles {
        edge,
        ..Tiles::default()
    };
    let mut cells = vec![None; grid.len()];
    for batch in particles.chunks(BATCH) {
        cells.fill(None);
        let start = tiles.instances.len();
        for (slot, particle) in batch.iter().enumerate() {
            for cell in grid.touched(particle) {
                let index = *cells[cell as usize].get_or_insert_with(|| {
                    let index = tiles.instances.len();
                    tiles.instances.push(Tile {
                        origin: [cell % grid.cols * edge, cell / grid.cols * edge],
                        ..Tile::default()
                    });
                    index
                });
                tiles.instances[index].slots[slot / 32] |= 1 << (slot % 32);
            }
        }
        tiles.counts.push(
            u32::try_from(tiles.instances.len() - start).expect("at most one instance per tile"),
        );
    }
    tiles
}

#[cfg(test)]
impl Tile {
    pub(super) fn population(&self) -> u32 {
        self.slots.iter().map(|word| word.count_ones()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::{Grid, Instance};

    #[test]
    fn a_full_diagonal_keeps_the_streak_in_each_direction() {
        let grid = Grid {
            edge: 32,
            cols: 128,
            rows: 128,
        };
        let k = std::f32::consts::FRAC_1_SQRT_2;
        for (axis, ascending) in [
            ([k, k], false),
            ([-k, -k], false),
            ([-k, k], true),
            ([k, -k], true),
        ] {
            let streak = Instance {
                center: [2048.0; 2],
                axis,
                radii: [6000.0, 1.0],
                tint: [1.0; 4],
            };
            let mut covered = vec![false; grid.len()];
            for cell in grid.touched(&streak) {
                covered[cell as usize] = true;
            }
            for row in 0..128 {
                let col = if ascending { 127 - row } else { row };
                assert!(covered[row * 128 + col], "axis {axis:?}, row {row}");
                assert!(!covered[row * 128 + ((col + 64) % 128)]);
            }
        }
    }
}
