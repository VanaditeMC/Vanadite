//! The `vanilla` world generator: the seed-exact noise stage (terrain, aquifers, biomes) and
//! surface stage (material rules, badlands pillars) of the official overworld, with caves from
//! the noise router. Plants, ores and trees come from Vanadite's own feature placement (shared
//! with the `normal` generator) and are not vanilla-identical; carvers and structures are not
//! generated yet.

use std::cell::RefCell;
use std::collections::HashMap;

use vanadite_data::{BlockState, default_state};

use super::aquifer::{Fluid, Substance};
use super::density::Sampler;
use super::material::{Context, Materials};
use super::random::{biome_zoom_seed, zoomed_quart};
use super::{Router, data, fill_noise};
use crate::chunk::{Chunk, ChunkPos};
use crate::generator::{Geometry, WorldGenerator};
use crate::overworld::{Biome, Column, OverworldGenerator};

/// Seed-exact vanilla overworld terrain and surface with Vanadite features.
#[derive(Debug)]
pub struct VanillaGenerator {
    router: Router,
    materials: Materials,
    geometry: Geometry,
    zoom_seed: i64,
    /// Synchronised registry ids of the biome names of the parameter table.
    biome_ids: Vec<u32>,
    /// The feature biome of every biome name of the parameter table.
    feature_biomes: Vec<Biome>,
    /// Plants, ores and trees.
    features: OverworldGenerator,
    stone: BlockState,
    water: BlockState,
    lava: BlockState,
}

impl VanillaGenerator {
    /// Fails only if the generated worldgen data is incomplete or of an unsupported format.
    pub fn new(seed: i64, geometry: Geometry) -> Result<Self, String> {
        let mut router = Router::new(seed)?;
        let rule = data()["settings"]["material_rule"]
            .as_str()
            .ok_or("noise settings without material_rule")?
            .to_owned();
        let positional = router.positional;
        let names = router.biomes.biomes().to_vec();
        let materials = Materials::parse(
            data(),
            &rule,
            &names,
            &mut router.graph,
            positional,
            geometry.min_y,
            geometry.height,
        )?;
        let biome_ids = names
            .iter()
            .map(|n| {
                vanadite_data::synchronized_registry_id("minecraft:worldgen/biome", n)
                    .unwrap_or(geometry.biome)
            })
            .collect();
        Ok(Self {
            router,
            materials,
            geometry,
            zoom_seed: biome_zoom_seed(seed),
            biome_ids,
            feature_biomes: names.iter().map(|n| feature_biome(n)).collect(),
            features: OverworldGenerator::new(seed, geometry),
            stone: default_state("minecraft:stone"),
            water: default_state("minecraft:water"),
            lava: default_state("minecraft:lava"),
        })
    }

    /// The topmost solid block of a column in the noise stage (no aquifer barriers, no
    /// surface), searched around the preliminary surface estimate; `None` without one.
    pub fn density_surface(&self, sampler: &mut Sampler, x: i32, z: i32) -> Option<i32> {
        let estimate = sampler
            .sample(self.router.aquifers_surface_level(), x, 0, z)
            .floor() as i32;
        let max_y = self.geometry.min_y + self.geometry.height - 1;
        let top = (estimate + 32).min(max_y);
        let bottom = (estimate - 16).max(self.geometry.min_y);
        (bottom..=top)
            .rev()
            .find(|&y| sampler.sample(self.router.final_density, x, y, z) > 0.0)
    }

    /// The biome index at a block, through the fuzzy zoom.
    fn zoomed_biome(
        &self,
        sampler: &mut Sampler,
        cache: &mut HashMap<(i32, i32, i32), usize>,
        x: i32,
        y: i32,
        z: i32,
    ) -> usize {
        let quart = zoomed_quart(self.zoom_seed, x, y, z);
        *cache.entry(quart).or_insert_with(|| {
            let climate = self.router.climate(sampler, quart.0, quart.1, quart.2);
            self.router.biomes.find_index(climate)
        })
    }

    /// Runs the material rules over one column, top down.
    #[allow(clippy::too_many_arguments)]
    fn surface_column(
        &self,
        chunk: &mut Chunk,
        sampler: &mut Sampler,
        biome: &dyn Fn(i32, i32, i32) -> usize,
        heights: &[i32; 256],
        lx: i32,
        lz: i32,
    ) {
        let (x, z) = (chunk.pos.x * 16 + lx, chunk.pos.z * 16 + lz);
        let min_y = self.geometry.min_y;
        let top = heights[(lz * 16 + lx) as usize];
        let run_depth = self.materials.run_depth(x, z);
        let secondary_depth = self.materials.secondary_depth(x, z);
        let surface_min_y = sampler
            .sample(self.router.chunk_surface_level, x, 0, z)
            .floor() as i32
            + run_depth
            - 8;
        let height_at = |dx: i32, dz: i32| {
            let (nx, nz) = ((lx + dx).clamp(0, 15), (lz + dz).clamp(0, 15));
            heights[(nz * 16 + nx) as usize]
        };
        let steep =
            height_at(0, 1) >= height_at(0, -1) + 4 || height_at(-1, 0) >= height_at(1, 0) + 4;
        let open = |state: BlockState| state.is_air() || state == self.water || state == self.lava;
        let mut stone_depth_above = 0;
        let mut fluid_height = None;
        // Lowest y of the current solid run (exclusive search result cache).
        let mut run_bottom = i32::MAX;
        for y in (min_y..top).rev() {
            let state = chunk.block(x, y, z);
            if state.is_air() {
                stone_depth_above = 0;
                fluid_height = None;
                continue;
            }
            if state == self.water || state == self.lava {
                fluid_height.get_or_insert(y + 1);
                continue;
            }
            if run_bottom >= y {
                run_bottom = (min_y..y)
                    .rev()
                    .find(|&below| open(chunk.block(x, below, z)))
                    .map_or(-2032 * 16, |below| below + 1);
            }
            stone_depth_above += 1;
            let mut ctx = Context {
                sampler,
                x,
                y,
                z,
                stone_depth_above,
                stone_depth_below: y - run_bottom + 1,
                fluid_height,
                run_depth,
                secondary_depth,
                surface_min_y,
                steep,
                biome,
            };
            if let Some(new) = self.materials.apply(&mut ctx)
                && new != state
            {
                chunk.set_block(x, y, z, new);
            }
        }
    }

    /// Eroded badlands spires rise from the surface where their noises allow.
    fn badlands_pillar(&self, chunk: &mut Chunk, x: i32, z: i32, surface: i32) {
        let m = &self.materials;
        let (fx, fz) = (f64::from(x), f64::from(z));
        let base = (m.pillar_surface.sample(fx, 0.0, fz) * 8.25).abs();
        let pillar = m.pillar.sample(fx * 0.2, 0.0, fz * 0.2) * 15.0;
        let threshold = base.min(pillar);
        if threshold <= 0.0 {
            return;
        }
        let roof = (m.pillar_roof.sample(fx * 0.75, 0.0, fz * 0.75) * 1.5).abs();
        let height = 64.0 + (threshold * threshold * 2.5).min((roof * 50.0).ceil() + 24.0);
        let top = height.floor() as i32;
        if surface > top {
            return;
        }
        let min_y = self.geometry.min_y;
        for y in (min_y..=top).rev() {
            let state = chunk.block(x, y, z);
            if state == self.stone {
                break;
            }
            if state == self.water {
                return;
            }
        }
        for y in (min_y..=top).rev() {
            if !chunk.block(x, y, z).is_air() {
                break;
            }
            chunk.set_block(x, y, z, self.stone);
        }
    }
}

impl VanillaGenerator {
    /// The topmost terrain block of a column in the noise stage and the biome above it, for
    /// comparisons with the official generator.
    pub fn surface(&self, x: i32, z: i32) -> (i32, &str) {
        let mut sampler = Sampler::new(&self.router.graph);
        let height = self
            .density_surface(&mut sampler, x, z)
            .unwrap_or(self.geometry.min_y);
        let biome = self
            .router
            .biome(&mut sampler, x >> 2, (height + 1) >> 2, z >> 2);
        (height, biome)
    }

    /// The feature biome at a block.
    fn feature_biome_at(&self, sampler: &mut Sampler, x: i32, y: i32, z: i32) -> Biome {
        let climate = self.router.climate(sampler, x >> 2, y >> 2, z >> 2);
        self.feature_biomes[self.router.biomes.find_index(climate)]
    }

    /// The column a tree may grow from, decided from world coordinates alone so that every
    /// chunk a tree reaches into agrees on it.
    fn tree_column(&self, sampler: &mut Sampler, x: i32, z: i32) -> Option<(Column, i32)> {
        let estimate = sampler
            .sample(self.router.aquifers_surface_level(), x, 0, z)
            .floor() as i32;
        let biome = self.feature_biome_at(sampler, x, estimate, z);
        if !self.features.is_tree_cell(x, z, biome) {
            return None;
        }
        let height = self.density_surface(sampler, x, z)?;
        let slope = [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .iter()
            .map(|&(dx, dz)| {
                self.density_surface(sampler, x + dx, z + dz)
                    .map_or(i32::MAX, |h| (h - height).abs())
            })
            .max()
            .unwrap_or(0);
        Some((Column { height, biome }, slope))
    }

    /// Whether no tree reaches the column.
    fn clear_of_trees(&self, sampler: &mut Sampler, x: i32, z: i32) -> bool {
        (-TREE_REACH..=TREE_REACH).all(|dz| {
            (-TREE_REACH..=TREE_REACH).all(|dx| {
                self.tree_column(sampler, x + dx, z + dz)
                    .and_then(|(c, slope)| self.features.tree_on_ground(x + dx, z + dz, c, slope))
                    .is_none()
            })
        })
    }

    /// Plants, ores and trees (Vanadite's own placement, shared with `normal`).
    fn place_features(&self, chunk: &mut Chunk) {
        let g = self.geometry;
        let (bx, bz) = (chunk.pos.x * 16, chunk.pos.z * 16);
        let mut sampler = Sampler::new(&self.router.graph);
        let open = |s: BlockState| s.is_air() || s == self.water || s == self.lava;
        let heights = ground_heights(chunk, g.min_y, open);
        let mut columns = [Column {
            height: g.min_y,
            biome: Biome::Plains,
        }; 256];
        let mut mountains = false;
        for (i, column) in columns.iter_mut().enumerate() {
            let (x, z) = (bx + (i as i32 & 15), bz + (i as i32 >> 4));
            column.height = heights[i];
            column.biome = self.feature_biome_at(&mut sampler, x, heights[i], z);
            mountains |= column.biome.is_mountain();
        }
        let sampler = RefCell::new(sampler);
        let neighbour = |x: i32, z: i32| {
            if (bx..bx + 16).contains(&x) && (bz..bz + 16).contains(&z) {
                columns[((z - bz) * 16 + (x - bx)) as usize]
            } else {
                let sampler = &mut sampler.borrow_mut();
                let height = self.density_surface(sampler, x, z).unwrap_or(g.min_y);
                Column {
                    height,
                    biome: self.feature_biome_at(sampler, x, height, z),
                }
            }
        };
        for (i, column) in columns.iter().enumerate() {
            let (x, z) = (bx + (i as i32 & 15), bz + (i as i32 >> 4));
            self.features
                .decorate_column(chunk, x, z, *column, &neighbour);
        }
        self.features.place_ores(chunk, mountains);
        // Trees rooted in this chunk or close enough to reach into it, in a fixed order.
        let sampler = &mut sampler.borrow_mut();
        for z in bz - TREE_REACH..bz + 16 + TREE_REACH {
            for x in bx - TREE_REACH..bx + 16 + TREE_REACH {
                if let Some((column, slope)) = self.tree_column(sampler, x, z)
                    && let Some(kind) = self.features.tree_on_ground(x, z, column, slope)
                {
                    self.features.place_tree(chunk, kind, x, column.height, z);
                }
            }
        }
    }
}

/// How far a tree reaches sideways from its trunk.
const TREE_REACH: i32 = 4;

/// The height of the first air block above the topmost non-air block of every column.
fn surface_heights(chunk: &Chunk, min_y: i32) -> [i32; 256] {
    let mut heights = [min_y; 256];
    let (bx, bz) = (chunk.pos.x * 16, chunk.pos.z * 16);
    for lz in 0..16 {
        for lx in 0..16 {
            heights[(lz * 16 + lx) as usize] = (min_y..chunk.max_y() + 1)
                .rev()
                .find(|&y| !chunk.block(bx + lx, y, bz + lz).is_air())
                .map_or(min_y, |y| y + 1);
        }
    }
    heights
}

impl WorldGenerator for VanillaGenerator {
    fn generate(&self, pos: ChunkPos) -> Chunk {
        let g = self.geometry;
        let mut chunk = Chunk::empty(pos, g.min_y, g.height, g.biome);
        let mut sampler = Sampler::new(&self.router.graph);
        let mut estimates = HashMap::new();
        let noise = fill_noise(
            &self.router,
            &mut sampler,
            pos.x,
            pos.z,
            g.min_y,
            g.height,
            &mut estimates,
        );
        let (bx, bz) = (pos.x * 16, pos.z * 16);
        for (i, substance) in noise.iter().enumerate() {
            let state = match substance {
                Substance::Air => continue,
                Substance::Solid => self.stone,
                Substance::Fluid(Fluid::Water) => self.water,
                Substance::Fluid(Fluid::Lava) => self.lava,
            };
            let i = i as i32;
            chunk.set_block(
                bx + (i & 15),
                g.min_y + (i >> 8),
                bz + ((i >> 4) & 15),
                state,
            );
        }

        // Biomes of the chunk's 4×4×4 cells.
        let names = self.router.biomes.biomes();
        for qy in 0..g.height / 4 {
            for qz in 0..4 {
                for qx in 0..4 {
                    let (x, y, z) = (pos.x * 4 + qx, (g.min_y >> 2) + qy, pos.z * 4 + qz);
                    let climate = self.router.climate(&mut sampler, x, y, z);
                    let id = self.biome_ids[self.router.biomes.find_index(climate)];
                    chunk.set_biome(x * 4, y * 4, z * 4, id);
                }
            }
        }

        // Surface stage.
        let biome_sampler = RefCell::new(Sampler::new(&self.router.graph));
        let biome_cache = RefCell::new(HashMap::new());
        let biome = |x: i32, y: i32, z: i32| {
            self.zoomed_biome(
                &mut biome_sampler.borrow_mut(),
                &mut biome_cache.borrow_mut(),
                x,
                y,
                z,
            )
        };
        let eroded = names.iter().position(|n| n == "minecraft:eroded_badlands");
        if eroded.is_some() {
            let heights = surface_heights(&chunk, g.min_y);
            for lz in 0..16 {
                for lx in 0..16 {
                    let (x, z) = (bx + lx, bz + lz);
                    let top = heights[(lz * 16 + lx) as usize];
                    if Some(biome(x, top, z)) == eroded {
                        self.badlands_pillar(&mut chunk, x, z, top);
                    }
                }
            }
        }
        let heights = surface_heights(&chunk, g.min_y);
        for lz in 0..16 {
            for lx in 0..16 {
                self.surface_column(&mut chunk, &mut sampler, &biome, &heights, lx, lz);
            }
        }

        self.place_features(&mut chunk);
        chunk
    }

    fn spawn_height(&self, x: i32, z: i32) -> i32 {
        let mut sampler = Sampler::new(&self.router.graph);
        self.density_surface(&mut sampler, x, z)
            .map_or(self.geometry.sea_level, |y| {
                (y + 1).max(self.geometry.sea_level)
            })
    }

    fn find_spawn(&self) -> (i32, i32, i32) {
        let mut sampler = Sampler::new(&self.router.graph);
        let (sx, sz) = self.router.spawn_column(&mut sampler);
        let (cx, cz) = (sx >> 4, sz >> 4);
        // A dry block in the spawn chunk, scanning from its centre outwards.
        let mut best = None;
        for r in 0..8_i32 {
            for dx in -r..=r {
                for dz in -r..=r {
                    if dx.abs() != r && dz.abs() != r {
                        continue;
                    }
                    let (x, z) = (cx * 16 + 8 + dx, cz * 16 + 8 + dz);
                    if let Some(y) = self.density_surface(&mut sampler, x, z)
                        && y >= self.geometry.sea_level
                        && self.clear_of_trees(&mut sampler, x, z)
                    {
                        return (x, y + 1, z);
                    }
                    best.get_or_insert((x, z));
                }
            }
        }
        let (x, z) = best.unwrap_or((cx * 16 + 8, cz * 16 + 8));
        (x, self.spawn_height(x, z), z)
    }
}

/// The closest biome of Vanadite's feature placement for a vanilla biome.
fn feature_biome(name: &str) -> Biome {
    match name.strip_prefix("minecraft:").unwrap_or(name) {
        "forest" | "flower_forest" | "dark_forest" | "pale_garden" | "windswept_forest" => {
            Biome::Forest
        }
        "birch_forest" | "old_growth_birch_forest" => Biome::BirchForest,
        "taiga" | "old_growth_pine_taiga" | "old_growth_spruce_taiga" | "grove" => Biome::Taiga,
        "snowy_taiga" => Biome::SnowyTaiga,
        "snowy_plains" | "ice_spikes" => Biome::SnowyPlains,
        "desert" | "badlands" | "eroded_badlands" | "wooded_badlands" => Biome::Desert,
        "savanna" | "savanna_plateau" | "windswept_savanna" => Biome::Savanna,
        "jungle" | "sparse_jungle" | "bamboo_jungle" => Biome::Jungle,
        "swamp" | "mangrove_swamp" => Biome::Swamp,
        "windswept_hills" | "windswept_gravelly_hills" => Biome::WindsweptHills,
        "stony_peaks" | "jagged_peaks" => Biome::StonyPeaks,
        "snowy_slopes" => Biome::SnowySlopes,
        "frozen_peaks" => Biome::FrozenPeaks,
        "beach" | "stony_shore" | "mushroom_fields" => Biome::Beach,
        "snowy_beach" => Biome::SnowyBeach,
        "river" => Biome::River,
        "frozen_river" => Biome::FrozenRiver,
        "ocean" => Biome::Ocean,
        "deep_ocean" => Biome::DeepOcean,
        "cold_ocean" => Biome::ColdOcean,
        "deep_cold_ocean" => Biome::DeepColdOcean,
        "frozen_ocean" => Biome::FrozenOcean,
        "deep_frozen_ocean" => Biome::DeepFrozenOcean,
        "lukewarm_ocean" => Biome::LukewarmOcean,
        "deep_lukewarm_ocean" => Biome::DeepLukewarmOcean,
        "warm_ocean" => Biome::WarmOcean,
        _ => Biome::Plains,
    }
}

/// The topmost block of every column that is neither air nor fluid.
fn ground_heights(chunk: &Chunk, min_y: i32, open: impl Fn(BlockState) -> bool) -> [i32; 256] {
    let mut heights = [min_y; 256];
    let (bx, bz) = (chunk.pos.x * 16, chunk.pos.z * 16);
    for lz in 0..16 {
        for lx in 0..16 {
            heights[(lz * 16 + lx) as usize] = (min_y..chunk.max_y() + 1)
                .rev()
                .find(|&y| !open(chunk.block(bx + lx, y, bz + lz)))
                .unwrap_or(min_y);
        }
    }
    heights
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generator(seed: i64) -> VanillaGenerator {
        let geometry = Geometry {
            min_y: -64,
            height: 384,
            sea_level: 63,
            biome: 0,
        };
        VanillaGenerator::new(seed, geometry).expect("embedded worldgen data")
    }

    #[test]
    fn spawn_is_dry_open_ground_and_chunks_are_deterministic() {
        let generator = generator(12345);
        let (x, y, z) = generator.find_spawn();
        let pos = ChunkPos::from_block(x, z);
        let chunk = generator.generate(pos);
        assert!(chunk.block(x, y, z).is_air(), "spawn block must be free");
        assert!(
            chunk.block(x, y + 1, z).is_air(),
            "spawn head room must be free"
        );
        let ground = chunk.block(x, y - 1, z);
        assert!(
            !ground.is_air() && ground != generator.water,
            "spawn needs ground"
        );
        assert!(
            chunk.sections == generator.generate(pos).sections,
            "not deterministic"
        );
    }

    #[test]
    fn land_has_surface_plants_and_trees_complete_across_borders() {
        let generator = generator(12345);
        let (x, _, z) = generator.find_spawn();
        let centre = ChunkPos::from_block(x, z);
        let name = |s: BlockState| s.block().name;
        let mut names = std::collections::HashSet::new();
        let mut chunks = HashMap::new();
        for dx in -1..=1 {
            for dz in -1..=1 {
                let pos = ChunkPos {
                    x: centre.x + dx,
                    z: centre.z + dz,
                };
                chunks.insert((dx, dz), generator.generate(pos));
            }
        }
        for chunk in chunks.values() {
            let (bx, bz) = (chunk.pos.x * 16, chunk.pos.z * 16);
            for y in -64..320 {
                for lz in 0..16 {
                    for lx in 0..16 {
                        names.insert(name(chunk.block(bx + lx, y, bz + lz)));
                    }
                }
            }
        }
        for expected in [
            "minecraft:grass_block",
            "minecraft:bedrock",
            "minecraft:deepslate",
        ] {
            assert!(names.contains(expected), "no {expected}");
        }
        assert!(names.iter().any(|n| n.ends_with("_log")), "no trees");
        assert!(names.iter().any(|n| n.ends_with("_ore")), "no ores");
        // Every log has wood or ground below it, also across chunk borders.
        let block = |x: i32, y: i32, z: i32| {
            let pos = ChunkPos::from_block(x, z);
            chunks[&(pos.x - centre.x, pos.z - centre.z)].block(x, y, z)
        };
        let centre_chunk = &chunks[&(0, 0)];
        let (bx, bz) = (centre_chunk.pos.x * 16, centre_chunk.pos.z * 16);
        for y in -63..320 {
            for lz in 0..16 {
                for lx in 0..16 {
                    let (x, z) = (bx + lx, bz + lz);
                    if name(block(x, y, z)).ends_with("_log") {
                        assert!(!block(x, y - 1, z).is_air(), "floating log at {x} {y} {z}");
                    }
                }
            }
        }
    }
}
