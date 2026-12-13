//! Noise-based aquifers: open space below the terrain is split into cells of 16×12×16 blocks
//! around randomly placed centres; each centre gets its own fluid level (water, lava or none),
//! and stone barriers separate neighbouring cells with different levels.

use std::collections::HashMap;

use serde_json::Value;

use super::density::{Graph, NodeId, Sampler};
use super::random::Positional;

/// Fluids of the noise stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fluid {
    Water,
    Lava,
}

/// What the noise stage places at a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Substance {
    Solid,
    Air,
    Fluid(Fluid),
}

/// A fluid surface: `fluid` below `top` (exclusive), air above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Level {
    top: i32,
    fluid: Fluid,
}

impl Level {
    fn at(self, y: i32) -> Substance {
        if y < self.top {
            Substance::Fluid(self.fluid)
        } else {
            Substance::Air
        }
    }
}

/// A level so low that the cell holds no fluid.
const NO_FLUID: i32 = -2032 * 16;
/// Lava fills open space below this height everywhere.
const LAVA_TOP: i32 = -54;
/// Similarity below which two cells are too far apart to need a barrier.
const MAX_SIMILARITY_DISTANCE: f32 = 25.0;

/// The chunk offsets around a cell centre whose surface estimate is consulted.
const SURFACE_OFFSETS: [(i32, i32); 13] = [
    (0, 0),
    (-2, -1),
    (-1, -1),
    (0, -1),
    (1, -1),
    (-3, 0),
    (-2, 0),
    (-1, 0),
    (1, 0),
    (-2, 1),
    (-1, 1),
    (0, 1),
    (1, 1),
];

/// The aquifer functions of the noise settings.
#[derive(Debug, Clone, Copy)]
pub struct AquiferFunctions {
    barrier: NodeId,
    exclusion: NodeId,
    floodedness: NodeId,
    spread: NodeId,
    lava: NodeId,
    surface_level: NodeId,
}

impl AquiferFunctions {
    /// The preliminary surface level used for aquifer decisions.
    pub fn surface_level(&self) -> NodeId {
        self.surface_level
    }

    pub fn parse(
        graph: &mut Graph,
        json: &Value,
        functions: &serde_json::Map<String, Value>,
        noises: &serde_json::Map<String, Value>,
        positional: Positional,
    ) -> Result<Self, String> {
        let mut field = |key: &str| {
            graph
                .add(&json[key], functions, noises, positional)
                .map_err(|e| format!("aquifers.{key}: {e}"))
        };
        Ok(Self {
            barrier: field("barrier")?,
            exclusion: field("exclusion")?,
            floodedness: field("fluid_level_floodedness")?,
            spread: field("fluid_level_spread")?,
            lava: field("lava")?,
            surface_level: field("surface_level")?,
        })
    }
}

fn floor_div(a: i32, b: i32) -> i32 {
    a.div_euclid(b)
}

fn inverse_lerp(v: f32, a: f32, b: f32) -> f32 {
    (v - a) / (b - a)
}

fn map(v: f32, a: f32, b: f32, c: f32, d: f32) -> f32 {
    c + inverse_lerp(v, a, b) * (d - c)
}

/// The aquifer state of one chunk being generated.
#[derive(Debug)]
pub struct Aquifer<'a> {
    functions: AquiferFunctions,
    positional: Positional,
    sea_level: i32,
    /// Random cell centres by cell.
    centres: HashMap<(i32, i32, i32), (i32, i32, i32)>,
    /// Fluid levels by cell.
    levels: HashMap<(i32, i32, i32), Level>,
    surface: &'a mut HashMap<(i32, i32), i32>,
    /// Above this height the default levels apply unchanged.
    skip_above: i32,
}

impl<'a> Aquifer<'a> {
    /// The aquifer of the chunk `(chunk_x, chunk_z)`; `positional` derives the world's
    /// aquifer sources. `surface` caches surface estimates and may be shared between chunks.
    pub fn new(
        sampler: &mut Sampler,
        functions: AquiferFunctions,
        positional: Positional,
        sea_level: i32,
        chunk_x: i32,
        chunk_z: i32,
        surface: &'a mut HashMap<(i32, i32), i32>,
    ) -> Self {
        let mut aquifer = Self {
            functions,
            positional,
            sea_level,
            centres: HashMap::new(),
            levels: HashMap::new(),
            surface,
            skip_above: 0,
        };
        // The highest surface estimate around the chunk bounds where cells can matter.
        let mut highest = i32::MIN;
        let (min_x, max_x) = ((chunk_x - 1) * 16, (chunk_x + 1) * 16 + 9);
        let (min_z, max_z) = ((chunk_z - 1) * 16, (chunk_z + 1) * 16 + 9);
        let mut z = min_z;
        while z <= max_z {
            let mut x = min_x;
            while x <= max_x {
                highest = highest.max(aquifer.surface_estimate(sampler, x, z));
                x += 4;
            }
            z += 4;
        }
        aquifer.skip_above = (floor_div(highest + 8 + 12, 12) + 1) * 12 + 11 - 1;
        aquifer
    }

    /// The default fluid levels: lava deep down, the sea elsewhere.
    fn default_level(&self, y: i32) -> Level {
        if y < LAVA_TOP.min(self.sea_level) {
            Level {
                top: LAVA_TOP,
                fluid: Fluid::Lava,
            }
        } else {
            Level {
                top: self.sea_level,
                fluid: Fluid::Water,
            }
        }
    }

    fn surface_estimate(&mut self, sampler: &mut Sampler, x: i32, z: i32) -> i32 {
        let (x, z) = (x >> 2 << 2, z >> 2 << 2);
        if let Some(&v) = self.surface.get(&(x, z)) {
            return v;
        }
        let v = sampler
            .sample(self.functions.surface_level, x, 0, z)
            .floor() as i32;
        self.surface.insert((x, z), v);
        v
    }

    fn centre(&mut self, cell: (i32, i32, i32)) -> (i32, i32, i32) {
        let positional = self.positional;
        *self.centres.entry(cell).or_insert_with(|| {
            let mut random = positional.at(cell.0, cell.1, cell.2);
            (
                cell.0 * 16 + random.next_bounded(10) as i32,
                cell.1 * 12 + random.next_bounded(9) as i32,
                cell.2 * 16 + random.next_bounded(10) as i32,
            )
        })
    }

    /// The substance at an open or solid position given its terrain density.
    pub fn substance(
        &mut self,
        sampler: &mut Sampler,
        x: i32,
        y: i32,
        z: i32,
        density: f32,
    ) -> Substance {
        if density > 0.0 {
            return Substance::Solid;
        }
        let default = self.default_level(y);
        if y > self.skip_above {
            return default.at(y);
        }
        if default.at(y) == Substance::Fluid(Fluid::Lava) {
            return Substance::Fluid(Fluid::Lava);
        }
        let (gx, gy, gz) = (
            floor_div(x - 5, 16),
            floor_div(y + 1, 12),
            floor_div(z - 5, 16),
        );
        // The four closest of the twelve surrounding centres; earlier candidates win ties.
        let mut nearest = [((0, 0, 0), i32::MAX); 4];
        for dy in [1, 0, -1] {
            for (dx, dz) in [(1, 1), (1, 0), (0, 1), (0, 0)] {
                let cell = (gx + dx, gy + dy, gz + dz);
                let c = self.centre(cell);
                let d = (c.0 - x).pow(2) + (c.1 - y).pow(2) + (c.2 - z).pow(2);
                if let Some(slot) = nearest.iter().position(|(_, best)| d < *best) {
                    nearest[slot..].rotate_right(1);
                    nearest[slot] = (cell, d);
                }
            }
        }
        let similarity = |a: i32, b: i32| 1.0 - (b - a).abs() as f32 / MAX_SIMILARITY_DISTANCE;
        let first = self.level(sampler, nearest[0].0);
        let here = first.at(y);
        let s12 = similarity(nearest[0].1, nearest[1].1);
        if s12 <= 0.0 {
            return here;
        }
        if here == Substance::Fluid(Fluid::Water)
            && self.default_level(y - 1).at(y - 1) == Substance::Fluid(Fluid::Lava)
        {
            return here;
        }
        let mut barrier = None;
        let second = self.level(sampler, nearest[1].0);
        if density + s12 * self.pressure(sampler, &mut barrier, x, y, z, first, second) > 0.0 {
            return Substance::Solid;
        }
        let third = self.level(sampler, nearest[2].0);
        let s13 = similarity(nearest[0].1, nearest[2].1);
        if s13 > 0.0
            && density + s12 * s13 * self.pressure(sampler, &mut barrier, x, y, z, first, third)
                > 0.0
        {
            return Substance::Solid;
        }
        let s23 = similarity(nearest[1].1, nearest[2].1);
        if s23 > 0.0
            && density + s12 * s23 * self.pressure(sampler, &mut barrier, x, y, z, second, third)
                > 0.0
        {
            return Substance::Solid;
        }
        here
    }

    /// How strongly a barrier is needed between two cells at height `y`.
    #[allow(clippy::too_many_arguments)]
    fn pressure(
        &self,
        sampler: &mut Sampler,
        barrier: &mut Option<f32>,
        x: i32,
        y: i32,
        z: i32,
        a: Level,
        b: Level,
    ) -> f32 {
        let (sa, sb) = (a.at(y), b.at(y));
        let lava = Substance::Fluid(Fluid::Lava);
        let water = Substance::Fluid(Fluid::Water);
        if (sa == lava && sb == water) || (sa == water && sb == lava) {
            return 2.0;
        }
        let difference = (a.top - b.top).abs();
        if difference == 0 {
            return 0.0;
        }
        let middle = 0.5 * (a.top + b.top) as f32;
        let offset = y as f32 + 0.5 - middle;
        let half = difference as f32 / 2.0;
        let o = half - offset.abs();
        let q = if offset > 0.0 {
            if o > 0.0 { o / 1.5 } else { o / 2.5 }
        } else {
            let p = 3.0 + o;
            if p > 0.0 { p / 3.0 } else { p / 10.0 }
        };
        let noise = if (-2.0..=2.0).contains(&q) {
            *barrier.get_or_insert_with(|| sampler.sample(self.functions.barrier, x, y, z))
        } else {
            0.0
        };
        2.0 * (noise + q)
    }

    fn level(&mut self, sampler: &mut Sampler, cell: (i32, i32, i32)) -> Level {
        if let Some(&level) = self.levels.get(&cell) {
            return level;
        }
        let centre = self.centre(cell);
        let level = self.compute_level(sampler, centre);
        self.levels.insert(cell, level);
        level
    }

    /// The fluid level of the cell centred at `(x, y, z)`.
    fn compute_level(&mut self, sampler: &mut Sampler, (x, y, z): (i32, i32, i32)) -> Level {
        let default = self.default_level(y);
        let mut near_ocean = false;
        let mut lowest_surface = i32::MAX;
        for (ox, oz) in SURFACE_OFFSETS {
            let (sx, sz) = (x + ox * 16, z + oz * 16);
            let surface = self.surface_estimate(sampler, sx, sz);
            let top = surface + 8;
            let centre = ox == 0 && oz == 0;
            if centre && y - 12 > top {
                return default;
            }
            let below_surface = y + 12 > top;
            if below_surface || centre {
                let level = self.default_level(top);
                if level.at(top) != Substance::Air {
                    if centre {
                        near_ocean = true;
                    }
                    if below_surface {
                        return level;
                    }
                }
            }
            lowest_surface = lowest_surface.min(surface);
        }
        let top = self.fluid_top(sampler, x, y, z, default, lowest_surface, near_ocean);
        let mut fluid = default.fluid;
        if top <= -10 && top != NO_FLUID && default.fluid != Fluid::Lava {
            let at = (floor_div(x, 64), floor_div(y, 40), floor_div(z, 64));
            if sampler.sample(self.functions.lava, at.0, at.1, at.2).abs() > 0.3 {
                fluid = Fluid::Lava;
            }
        }
        Level { top, fluid }
    }

    #[allow(clippy::too_many_arguments)]
    fn fluid_top(
        &self,
        sampler: &mut Sampler,
        x: i32,
        y: i32,
        z: i32,
        default: Level,
        surface: i32,
        near_ocean: bool,
    ) -> i32 {
        let (flooded, partly) = if sampler.sample(self.functions.exclusion, x, y, z) > 0.0 {
            (-1.0, -1.0)
        } else {
            let depth = (surface + 8 - y) as f32;
            let f = if near_ocean {
                inverse_lerp(depth, 0.0, 64.0).clamp(0.0, 1.0) * (0.0 - 1.0) + 1.0
            } else {
                0.0
            };
            let g = sampler
                .sample(self.functions.floodedness, x, y, z)
                .clamp(-1.0, 1.0);
            let h = map(f, 1.0, 0.0, -0.3, 0.8);
            let k = map(f, 1.0, 0.0, -0.8, 0.4);
            (g - h, g - k)
        };
        if flooded > 0.0 {
            default.top
        } else if partly > 0.0 {
            let (gx, gy, gz) = (floor_div(x, 16), floor_div(y, 40), floor_div(z, 16));
            let spread = sampler.sample(self.functions.spread, gx, gy, gz) * 10.0;
            let level = (spread / 3.0).floor() as i32 * 3 + gy * 40 + 20;
            surface.min(level)
        } else {
            NO_FLUID
        }
    }
}
