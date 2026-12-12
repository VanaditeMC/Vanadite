//! Movement of non-player entities through the block world: axis-aligned boxes that collide
//! with block collision shapes.

use vanadite_world::BlockPos;

use super::blocks::Blocks;

/// An axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Aabb {
    /// A box of `width` × `height` standing on `pos`.
    pub fn at(pos: (f64, f64, f64), width: f64, height: f64) -> Self {
        let h = width / 2.0;
        Self {
            min: [pos.0 - h, pos.1, pos.2 - h],
            max: [pos.0 + h, pos.1 + height, pos.2 + h],
        }
    }

    pub fn offset(self, d: [f64; 3]) -> Self {
        Self {
            min: [self.min[0] + d[0], self.min[1] + d[1], self.min[2] + d[2]],
            max: [self.max[0] + d[0], self.max[1] + d[1], self.max[2] + d[2]],
        }
    }

    pub fn inflate(self, x: f64, y: f64, z: f64) -> Self {
        Self {
            min: [self.min[0] - x, self.min[1] - y, self.min[2] - z],
            max: [self.max[0] + x, self.max[1] + y, self.max[2] + z],
        }
    }

    pub fn intersects(&self, o: &Aabb) -> bool {
        (0..3).all(|i| self.min[i] < o.max[i] && self.max[i] > o.min[i])
    }

    /// Expands the box in the direction of `d` (the space swept by a move).
    fn expand_towards(self, d: [f64; 3]) -> Self {
        let mut out = self;
        for i in 0..3 {
            if d[i] < 0.0 {
                out.min[i] += d[i];
            } else {
                out.max[i] += d[i];
            }
        }
        out
    }
}

/// Block collision boxes in world coordinates that touch `area`.
pub fn block_boxes(world: &dyn Blocks, area: Aabb) -> Vec<Aabb> {
    let mut out = Vec::new();
    let lo = [
        area.min[0].floor() as i32,
        area.min[1].floor() as i32 - 1,
        area.min[2].floor() as i32,
    ];
    let hi = [
        area.max[0].floor() as i32,
        area.max[1].floor() as i32,
        area.max[2].floor() as i32,
    ];
    for x in lo[0]..=hi[0] {
        for y in lo[1]..=hi[1] {
            for z in lo[2]..=hi[2] {
                // Unloaded chunks are solid so entities do not fall out of the world.
                let Some(state) = world.get(BlockPos::new(x, y, z)) else {
                    out.push(Aabb {
                        min: [f64::from(x), f64::from(y), f64::from(z)],
                        max: [f64::from(x) + 1.0, f64::from(y) + 1.0, f64::from(z) + 1.0],
                    });
                    continue;
                };
                for b in state.collision_boxes() {
                    let bx = Aabb {
                        min: [
                            f64::from(x) + b[0],
                            f64::from(y) + b[1],
                            f64::from(z) + b[2],
                        ],
                        max: [
                            f64::from(x) + b[3],
                            f64::from(y) + b[4],
                            f64::from(z) + b[5],
                        ],
                    };
                    if bx.intersects(&area) {
                        out.push(bx);
                    }
                }
            }
        }
    }
    out
}

/// Clips movement `d` of `aabb` against blocks. Returns the allowed movement and, per axis,
/// whether it was blocked.
pub fn collide(world: &dyn Blocks, aabb: Aabb, d: [f64; 3]) -> ([f64; 3], [bool; 3]) {
    let boxes = block_boxes(world, aabb.expand_towards(d));
    let mut moved = aabb;
    let mut out = [0.0; 3];
    let mut blocked = [false; 3];
    // Vertical first, then the larger horizontal axis, like the reference game.
    let order = if d[0].abs() < d[2].abs() {
        [1, 2, 0]
    } else {
        [1, 0, 2]
    };
    for axis in order {
        let mut v = d[axis];
        if v == 0.0 {
            continue;
        }
        for b in &boxes {
            let overlaps = (0..3)
                .filter(|&i| i != axis)
                .all(|i| moved.min[i] < b.max[i] - 1e-7 && moved.max[i] > b.min[i] + 1e-7);
            if !overlaps {
                continue;
            }
            if v > 0.0 && b.min[axis] >= moved.max[axis] - 1e-7 {
                v = v.min(b.min[axis] - moved.max[axis]);
            } else if v < 0.0 && b.max[axis] <= moved.min[axis] + 1e-7 {
                v = v.max(b.max[axis] - moved.min[axis]);
            }
        }
        if v != d[axis] {
            blocked[axis] = true;
        }
        let mut step = [0.0; 3];
        step[axis] = v;
        moved = moved.offset(step);
        out[axis] = v;
    }
    (out, blocked)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use vanadite_data::{BlockState, default_state};

    use super::*;

    struct Floor(HashMap<(i32, i32, i32), BlockState>);

    impl Blocks for Floor {
        fn get(&self, pos: BlockPos) -> Option<BlockState> {
            Some(
                self.0
                    .get(&(pos.x, pos.y, pos.z))
                    .copied()
                    .unwrap_or(if pos.y < 0 {
                        default_state("minecraft:stone")
                    } else {
                        BlockState::AIR
                    }),
            )
        }
    }

    #[test]
    fn falls_onto_the_floor_and_stops_at_walls() {
        let mut map = Floor(HashMap::new());
        let b = Aabb::at((0.5, 1.0, 0.5), 0.25, 0.25);
        let (d, blocked) = collide(&map, b, [0.0, -3.0, 0.0]);
        assert!((d[1] + 1.0).abs() < 1e-9);
        assert!(blocked[1]);
        map.0.insert((1, 0, 0), default_state("minecraft:stone"));
        let b = Aabb::at((0.5, 0.0, 0.5), 0.25, 0.25);
        let (d, blocked) = collide(&map, b, [2.0, 0.0, 0.0]);
        assert!((d[0] - 0.375).abs() < 1e-9);
        assert!(blocked[0]);
        // Slabs are half a block high.
        map.0.insert((0, 0, 0), default_state("minecraft:oak_slab"));
        let b = Aabb::at((0.5, 2.0, 0.5), 0.25, 0.25);
        let (d, _) = collide(&map, b, [0.0, -3.0, 0.0]);
        assert!((d[1] + 1.5).abs() < 1e-9);
    }
}
