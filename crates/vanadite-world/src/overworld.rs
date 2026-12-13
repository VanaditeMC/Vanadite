//! Vanadite's own overworld generator: climate-driven biomes, oceans, rivers, mountains, caves,
//! ores, trees and plants.
//!
//! This is an original design. It does not reproduce vanilla terrain for a given seed; it only
//! uses vanilla block and biome identifiers so that clients render it correctly. Like every
//! generator it is a pure function of the seed and the chunk position: features that cross chunk
//! borders (trees) are decided from world coordinates, so neighbouring chunks agree without
//! coordination and chunks can be generated in any order on any thread.

use vanadite_data::{BlockState, default_state};

use crate::chunk::{Chunk, ChunkPos};
use crate::generator::{Geometry, Noise2d, Noise3d, WorldGenerator, hash3};

/// Columns around a chunk evaluated for features that reach into it (largest tree radius).
const MARGIN: i32 = 4;
const GRID: i32 = 16 + 2 * MARGIN;
/// Cave noise is sampled on a grid aligned to world coordinates and interpolated in between.
const CELL_XZ: i32 = 4;
const CELL_Y: i32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Biome {
    Plains,
    Forest,
    BirchForest,
    Taiga,
    SnowyPlains,
    SnowyTaiga,
    Desert,
    Savanna,
    Jungle,
    Swamp,
    WindsweptHills,
    StonyPeaks,
    SnowySlopes,
    FrozenPeaks,
    Beach,
    SnowyBeach,
    River,
    FrozenRiver,
    Ocean,
    DeepOcean,
    ColdOcean,
    DeepColdOcean,
    FrozenOcean,
    DeepFrozenOcean,
    LukewarmOcean,
    DeepLukewarmOcean,
    WarmOcean,
}

impl Biome {
    const ALL: [Biome; 27] = [
        Biome::Plains,
        Biome::Forest,
        Biome::BirchForest,
        Biome::Taiga,
        Biome::SnowyPlains,
        Biome::SnowyTaiga,
        Biome::Desert,
        Biome::Savanna,
        Biome::Jungle,
        Biome::Swamp,
        Biome::WindsweptHills,
        Biome::StonyPeaks,
        Biome::SnowySlopes,
        Biome::FrozenPeaks,
        Biome::Beach,
        Biome::SnowyBeach,
        Biome::River,
        Biome::FrozenRiver,
        Biome::Ocean,
        Biome::DeepOcean,
        Biome::ColdOcean,
        Biome::DeepColdOcean,
        Biome::FrozenOcean,
        Biome::DeepFrozenOcean,
        Biome::LukewarmOcean,
        Biome::DeepLukewarmOcean,
        Biome::WarmOcean,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Biome::Plains => "minecraft:plains",
            Biome::Forest => "minecraft:forest",
            Biome::BirchForest => "minecraft:birch_forest",
            Biome::Taiga => "minecraft:taiga",
            Biome::SnowyPlains => "minecraft:snowy_plains",
            Biome::SnowyTaiga => "minecraft:snowy_taiga",
            Biome::Desert => "minecraft:desert",
            Biome::Savanna => "minecraft:savanna",
            Biome::Jungle => "minecraft:jungle",
            Biome::Swamp => "minecraft:swamp",
            Biome::WindsweptHills => "minecraft:windswept_hills",
            Biome::StonyPeaks => "minecraft:stony_peaks",
            Biome::SnowySlopes => "minecraft:snowy_slopes",
            Biome::FrozenPeaks => "minecraft:frozen_peaks",
            Biome::Beach => "minecraft:beach",
            Biome::SnowyBeach => "minecraft:snowy_beach",
            Biome::River => "minecraft:river",
            Biome::FrozenRiver => "minecraft:frozen_river",
            Biome::Ocean => "minecraft:ocean",
            Biome::DeepOcean => "minecraft:deep_ocean",
            Biome::ColdOcean => "minecraft:cold_ocean",
            Biome::DeepColdOcean => "minecraft:deep_cold_ocean",
            Biome::FrozenOcean => "minecraft:frozen_ocean",
            Biome::DeepFrozenOcean => "minecraft:deep_frozen_ocean",
            Biome::LukewarmOcean => "minecraft:lukewarm_ocean",
            Biome::DeepLukewarmOcean => "minecraft:deep_lukewarm_ocean",
            Biome::WarmOcean => "minecraft:warm_ocean",
        }
    }

    fn is_ocean(self) -> bool {
        matches!(
            self,
            Biome::Ocean
                | Biome::DeepOcean
                | Biome::ColdOcean
                | Biome::DeepColdOcean
                | Biome::FrozenOcean
                | Biome::DeepFrozenOcean
                | Biome::LukewarmOcean
                | Biome::DeepLukewarmOcean
                | Biome::WarmOcean
        )
    }

    fn is_frozen(self) -> bool {
        matches!(
            self,
            Biome::SnowyPlains
                | Biome::SnowyTaiga
                | Biome::SnowyBeach
                | Biome::FrozenRiver
                | Biome::FrozenOcean
                | Biome::DeepFrozenOcean
                | Biome::SnowySlopes
                | Biome::FrozenPeaks
        )
    }

    pub(crate) fn is_mountain(self) -> bool {
        matches!(
            self,
            Biome::WindsweptHills | Biome::StonyPeaks | Biome::SnowySlopes | Biome::FrozenPeaks
        )
    }

    /// Chance that a 3×3 cell holds a tree.
    fn tree_chance(self) -> f64 {
        match self {
            Biome::Forest | Biome::BirchForest => 0.55,
            Biome::Taiga => 0.5,
            Biome::SnowyTaiga => 0.4,
            Biome::Jungle => 0.8,
            Biome::Swamp => 0.2,
            Biome::Savanna => 0.07,
            Biome::WindsweptHills => 0.08,
            Biome::Plains => 0.012,
            Biome::SnowyPlains => 0.02,
            _ => 0.0,
        }
    }
}

/// What one column of terrain looks like.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Column {
    /// Y of the topmost terrain block.
    pub(crate) height: i32,
    pub(crate) biome: Biome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TreeKind {
    Oak,
    Birch,
    Spruce,
    Jungle,
    Acacia,
}

#[derive(Debug)]
struct Blocks {
    bedrock: BlockState,
    stone: BlockState,
    deepslate: BlockState,
    dirt: BlockState,
    grass: BlockState,
    snowy_grass: BlockState,
    sand: BlockState,
    sandstone: BlockState,
    gravel: BlockState,
    clay: BlockState,
    snow_block: BlockState,
    snow: BlockState,
    water: BlockState,
    ice: BlockState,
    lava: BlockState,
    short_grass: BlockState,
    tall_grass: [BlockState; 2],
    fern: BlockState,
    large_fern: [BlockState; 2],
    dead_bush: BlockState,
    cactus: BlockState,
    sugar_cane: BlockState,
    lily_pad: BlockState,
    seagrass: BlockState,
    kelp: BlockState,
    kelp_plant: BlockState,
    flowers: [BlockState; 6],
    blue_orchid: BlockState,
    lily_of_the_valley: BlockState,
    /// Log and leaves (by distance 1..=7, index 0 unused) per tree kind.
    trees: [(BlockState, [BlockState; 8]); 5],
    ores: Vec<Ore>,
}

#[derive(Debug, Clone, Copy)]
struct Ore {
    stone: BlockState,
    deep: BlockState,
    tries: u32,
    size: u32,
    min_y: i32,
    max_y: i32,
    mountains_only: bool,
}

fn state(text: &str) -> BlockState {
    BlockState::from_canonical_string(text).unwrap_or_else(|| panic!("unknown block state {text}"))
}

fn half(name: &str) -> [BlockState; 2] {
    [
        state(&format!("{name}[half=lower]")),
        state(&format!("{name}[half=upper]")),
    ]
}

fn tree_blocks(wood: &str) -> (BlockState, [BlockState; 8]) {
    let log = default_state(&format!("minecraft:{wood}_log"));
    let mut leaves = [BlockState::AIR; 8];
    for (d, slot) in leaves.iter_mut().enumerate().skip(1) {
        *slot = state(&format!(
            "minecraft:{wood}_leaves[distance={d},persistent=false,waterlogged=false]"
        ));
    }
    (log, leaves)
}

impl Blocks {
    fn new() -> Self {
        let ore = |name: &str, tries, size, min_y, max_y, mountains_only| Ore {
            stone: default_state(&format!("minecraft:{name}")),
            deep: if name.ends_with("_ore") {
                default_state(&format!("minecraft:deepslate_{name}"))
            } else {
                default_state(&format!("minecraft:{name}"))
            },
            tries,
            size,
            min_y,
            max_y,
            mountains_only,
        };
        Self {
            bedrock: default_state("minecraft:bedrock"),
            stone: default_state("minecraft:stone"),
            deepslate: default_state("minecraft:deepslate"),
            dirt: default_state("minecraft:dirt"),
            grass: state("minecraft:grass_block[snowy=false]"),
            snowy_grass: state("minecraft:grass_block[snowy=true]"),
            sand: default_state("minecraft:sand"),
            sandstone: default_state("minecraft:sandstone"),
            gravel: default_state("minecraft:gravel"),
            clay: default_state("minecraft:clay"),
            snow_block: default_state("minecraft:snow_block"),
            snow: state("minecraft:snow[layers=1]"),
            water: default_state("minecraft:water"),
            ice: default_state("minecraft:ice"),
            lava: default_state("minecraft:lava"),
            short_grass: default_state("minecraft:short_grass"),
            tall_grass: half("minecraft:tall_grass"),
            fern: default_state("minecraft:fern"),
            large_fern: half("minecraft:large_fern"),
            dead_bush: default_state("minecraft:dead_bush"),
            cactus: default_state("minecraft:cactus"),
            sugar_cane: default_state("minecraft:sugar_cane"),
            lily_pad: default_state("minecraft:lily_pad"),
            seagrass: default_state("minecraft:seagrass"),
            kelp: default_state("minecraft:kelp"),
            kelp_plant: default_state("minecraft:kelp_plant"),
            flowers: [
                default_state("minecraft:dandelion"),
                default_state("minecraft:poppy"),
                default_state("minecraft:oxeye_daisy"),
                default_state("minecraft:azure_bluet"),
                default_state("minecraft:cornflower"),
                default_state("minecraft:allium"),
            ],
            blue_orchid: default_state("minecraft:blue_orchid"),
            lily_of_the_valley: default_state("minecraft:lily_of_the_valley"),
            trees: [
                tree_blocks("oak"),
                tree_blocks("birch"),
                tree_blocks("spruce"),
                tree_blocks("jungle"),
                tree_blocks("acacia"),
            ],
            ores: vec![
                ore("dirt", 6, 28, 0, 160, false),
                ore("gravel", 6, 28, -64, 160, false),
                ore("granite", 4, 40, 0, 128, false),
                ore("diorite", 4, 40, 0, 128, false),
                ore("andesite", 4, 40, 0, 128, false),
                ore("tuff", 4, 40, -64, 0, false),
                ore("coal_ore", 20, 14, 0, 192, false),
                ore("iron_ore", 12, 9, -24, 72, false),
                ore("iron_ore", 10, 9, 80, 320, true),
                ore("copper_ore", 8, 10, -16, 112, false),
                ore("gold_ore", 4, 8, -64, 32, false),
                ore("redstone_ore", 6, 7, -64, 16, false),
                ore("lapis_ore", 2, 6, -64, 64, false),
                ore("diamond_ore", 4, 5, -64, 16, false),
                ore("emerald_ore", 4, 1, -16, 320, true),
            ],
        }
    }

    fn tree(&self, kind: TreeKind) -> &(BlockState, [BlockState; 8]) {
        &self.trees[kind as usize]
    }

    fn is_plant(&self, s: BlockState) -> bool {
        s == self.short_grass
            || s == self.fern
            || s == self.dead_bush
            || self.tall_grass.contains(&s)
            || self.large_fern.contains(&s)
            || self.flowers.contains(&s)
            || s == self.blue_orchid
            || s == self.lily_of_the_valley
            || s == self.snow
    }

    fn is_leaves(&self, s: BlockState) -> bool {
        self.trees.iter().any(|(_, l)| l[1..].contains(&s))
    }
}

/// Small deterministic random number generator (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u32) -> i32 {
        (self.next() % u64::from(n.max(1))) as i32
    }

    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1).max(1) as u32)
    }
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Cave noise values at one grid corner: cavern, and the two tunnel fields.
type CaveSample = [f64; 3];

fn trilinear(c: &[CaveSample; 8], fx: f64, fy: f64, fz: f64) -> CaveSample {
    std::array::from_fn(|i| {
        let x00 = lerp(c[0][i], c[1][i], fx);
        let x10 = lerp(c[2][i], c[3][i], fx);
        let x01 = lerp(c[4][i], c[5][i], fx);
        let x11 = lerp(c[6][i], c[7][i], fx);
        lerp(lerp(x00, x10, fy), lerp(x01, x11, fy), fz)
    })
}

/// Vanadite's biome overworld generator.
#[derive(Debug)]
pub struct OverworldGenerator {
    geometry: Geometry,
    seed: u64,
    continental: Noise2d,
    erosion: Noise2d,
    temperature: Noise2d,
    humidity: Noise2d,
    ridges: Noise2d,
    hills: Noise2d,
    detail: Noise2d,
    rivers: Noise2d,
    caverns: Noise3d,
    tunnel_a: Noise3d,
    tunnel_b: Noise3d,
    biome_ids: [u32; 27],
    blocks: Blocks,
}

impl OverworldGenerator {
    pub fn new(seed: i64, geometry: Geometry) -> Self {
        let s = seed as u64;
        let mix = |salt: u64| Rng(s ^ salt.wrapping_mul(0x9e37_79b9_7f4a_7c15)).next();
        let biome_ids = Biome::ALL.map(|b| {
            vanadite_data::synchronized_registry_id("minecraft:worldgen/biome", b.name())
                .unwrap_or(geometry.biome)
        });
        Self {
            geometry,
            seed: s,
            continental: Noise2d::new(mix(1)),
            erosion: Noise2d::new(mix(2)),
            temperature: Noise2d::new(mix(3)),
            humidity: Noise2d::new(mix(4)),
            ridges: Noise2d::new(mix(5)),
            hills: Noise2d::new(mix(6)),
            detail: Noise2d::new(mix(7)),
            rivers: Noise2d::new(mix(8)),
            caverns: Noise3d::new(mix(9)),
            tunnel_a: Noise3d::new(mix(10)),
            tunnel_b: Noise3d::new(mix(11)),
            biome_ids,
            blocks: Blocks::new(),
        }
    }

    /// The topmost terrain block and the biome of a column, for comparisons with other
    /// generators.
    pub fn surface(&self, x: i32, z: i32) -> (i32, &'static str) {
        let column = self.column(x, z);
        (column.height, column.biome.name())
    }

    fn biome_id(&self, biome: Biome) -> u32 {
        self.biome_ids[Biome::ALL.iter().position(|&b| b == biome).unwrap_or(0)]
    }

    fn hash(&self, x: i32, y: i32, z: i32) -> u64 {
        hash3(x, y, z) ^ self.seed.wrapping_mul(0xd6e8_feb8_6659_fd93)
    }

    /// Uniform value in 0..1 for a position and purpose.
    fn chance(&self, x: i32, z: i32, salt: i32) -> f64 {
        (self.hash(x, salt, z) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Terrain height and biome of a column.
    fn column(&self, x: i32, z: i32) -> Column {
        let (fx, fz) = (f64::from(x), f64::from(z));
        let sea = f64::from(self.geometry.sea_level);
        let c = (self.continental.fbm(fx / 1100.0, fz / 1100.0, 4) * 1.5).clamp(-1.0, 1.0);
        let e = (self.erosion.fbm(fx / 700.0, fz / 700.0, 3) * 2.2).clamp(-1.0, 1.0);
        let t = (self.temperature.fbm(fx / 1000.0, fz / 1000.0, 3) * 2.4).clamp(-1.0, 1.0);
        let h = (self.humidity.fbm(fx / 800.0, fz / 800.0, 3) * 2.4).clamp(-1.0, 1.0);
        let hills = self.hills.fbm(fx / 160.0, fz / 160.0, 4);
        let detail = self.detail.fbm(fx / 32.0, fz / 32.0, 2);

        // Oceans where continentalness is low, land above, with a short shelf in between.
        let land = smoothstep(-0.32, -0.12, c);
        let ocean_floor = sea - 8.0 - ((-c - 0.3).max(0.0) * 60.0).min(26.0);
        let inland = smoothstep(-0.12, 0.6, c);
        // Mountains where erosion is low; ridged noise gives them sharp crests.
        let mountain = smoothstep(-0.15, -0.6, e) * smoothstep(-0.1, 0.15, c);
        let ridge = 1.0 - self.ridges.fbm(fx / 260.0, fz / 260.0, 4).abs();
        let land_height = sea
            + 2.0
            + inland * 14.0
            + hills * (9.0 + inland * 8.0) * (1.0 - mountain)
            + mountain * (18.0 + ridge * ridge * 100.0 + hills * 10.0);
        let mut height = lerp(ocean_floor, land_height, land) + detail * 1.5;

        // Rivers follow the zero line of their noise and cut down to below sea level.
        let river_noise = self.rivers.fbm(fx / 900.0, fz / 900.0, 3).abs();
        let width = 0.028 * (1.0 - mountain * 0.5);
        let river = smoothstep(width * 2.2, width * 0.6, river_noise) * smoothstep(-0.2, 0.0, c);
        let river_floor = sea - 4.0;
        if height > river_floor {
            height = lerp(height, river_floor, river);
        }
        let height = height.round() as i32;
        let sea_level = self.geometry.sea_level;

        let biome = if river > 0.6 && height < sea_level {
            if t < -0.45 {
                Biome::FrozenRiver
            } else {
                Biome::River
            }
        } else if height < sea_level - 1 {
            let deep = height < sea_level - 18;
            match (t, deep) {
                (t, false) if t < -0.45 => Biome::FrozenOcean,
                (t, true) if t < -0.45 => Biome::DeepFrozenOcean,
                (t, false) if t < -0.15 => Biome::ColdOcean,
                (t, true) if t < -0.15 => Biome::DeepColdOcean,
                (t, false) if t < 0.25 => Biome::Ocean,
                (t, true) if t < 0.25 => Biome::DeepOcean,
                (t, true) if t < 0.5 => Biome::DeepLukewarmOcean,
                (t, false) if t < 0.5 => Biome::LukewarmOcean,
                _ => Biome::WarmOcean,
            }
        } else if height <= sea_level + 1 && land < 0.995 && mountain < 0.3 {
            if t < -0.45 {
                Biome::SnowyBeach
            } else if t > 0.5 && h < 0.1 {
                Biome::Desert
            } else {
                Biome::Beach
            }
        } else if mountain > 0.45 && height > sea_level + 45 {
            if height > sea_level + 100 {
                if t < 0.2 {
                    Biome::FrozenPeaks
                } else {
                    Biome::StonyPeaks
                }
            } else if t < -0.1 {
                Biome::SnowySlopes
            } else {
                Biome::WindsweptHills
            }
        } else if t < -0.45 {
            if h < 0.15 {
                Biome::SnowyPlains
            } else {
                Biome::SnowyTaiga
            }
        } else if t < -0.15 {
            if h < -0.3 {
                Biome::Plains
            } else {
                Biome::Taiga
            }
        } else if t < 0.25 {
            if h < -0.25 {
                Biome::Plains
            } else if h < 0.1 {
                Biome::Forest
            } else if h < 0.4 || height > sea_level + 6 {
                Biome::BirchForest
            } else {
                Biome::Swamp
            }
        } else if t < 0.5 {
            if h < -0.15 {
                Biome::Savanna
            } else if h < 0.3 {
                Biome::Plains
            } else {
                Biome::Jungle
            }
        } else if h < 0.25 {
            Biome::Desert
        } else {
            Biome::Jungle
        };
        // Swamps are flat and wet.
        let height = if biome == Biome::Swamp {
            height.min(sea_level + 1)
        } else {
            height
        };
        Column { height, biome }
    }

    fn cave_corner(&self, x: i32, y: i32, z: i32) -> CaveSample {
        let (fx, fy, fz) = (f64::from(x), f64::from(y), f64::from(z));
        [
            self.caverns.fbm(fx / 80.0, fy / 44.0, fz / 80.0, 2),
            self.tunnel_a.sample(fx / 52.0, fy / 34.0, fz / 52.0),
            self.tunnel_b.sample(fx / 52.0, fy / 34.0, fz / 52.0),
        ]
    }

    /// Whether the interpolated cave fields carve this block, given the column height.
    fn carves(&self, v: CaveSample, y: i32, height: i32, underwater: bool) -> bool {
        let g = self.geometry;
        if y <= g.min_y + 4 {
            return false;
        }
        let depth = height - y;
        if underwater && depth < 5 {
            return false;
        }
        // Tunnels reach the surface only in a few places.
        let tunnel = v[1] * v[1] + v[2] * v[2] < 0.0045 && (depth > 6 || v[0] > 0.2);
        // Caverns stay below the surface and grow rarer towards it.
        let cavern = depth > 10 && v[0] > 0.30 + (40 - depth.min(40)) as f64 * 0.004;
        tunnel || cavern
    }

    /// Cave decision for a single block anywhere (same values as the per-chunk grid).
    fn carves_at(&self, x: i32, y: i32, z: i32, height: i32, underwater: bool) -> bool {
        let (cx, cy, cz) = (
            x.div_euclid(CELL_XZ) * CELL_XZ,
            y.div_euclid(CELL_Y) * CELL_Y,
            z.div_euclid(CELL_XZ) * CELL_XZ,
        );
        let corners: [CaveSample; 8] = std::array::from_fn(|i| {
            self.cave_corner(
                cx + (i as i32 & 1) * CELL_XZ,
                cy + ((i as i32 >> 1) & 1) * CELL_Y,
                cz + ((i as i32 >> 2) & 1) * CELL_XZ,
            )
        });
        let v = trilinear(
            &corners,
            f64::from(x - cx) / f64::from(CELL_XZ),
            f64::from(y - cy) / f64::from(CELL_Y),
            f64::from(z - cz) / f64::from(CELL_XZ),
        );
        self.carves(v, y, height, underwater)
    }

    /// The tree growing from this column, if any. At most one per 3×3 cell.
    fn tree_at(&self, x: i32, z: i32, col: Column, slope: i32) -> Option<TreeKind> {
        // Trees only grow on intact ground.
        if !self.is_tree_cell(x, z, col.biome)
            || self.carves_at(x, col.height, z, col.height, false)
        {
            return None;
        }
        self.tree_on_ground(x, z, col, slope)
    }

    /// Whether this column is its 3×3 cell's tree candidate and the cell has a tree in this
    /// biome (cheap; needs no terrain height).
    pub(crate) fn is_tree_cell(&self, x: i32, z: i32, biome: Biome) -> bool {
        let (cx, cz) = (x.div_euclid(3), z.div_euclid(3));
        let pick = self.hash(cx, 7001, cz);
        (x.rem_euclid(3), z.rem_euclid(3)) == ((pick % 3) as i32, ((pick / 3) % 3) as i32)
            && self.chance(cx, cz, 7002) < biome.tree_chance()
    }

    /// The tree of a tree cell candidate on dry, gentle ground.
    pub(crate) fn tree_on_ground(
        &self,
        x: i32,
        z: i32,
        col: Column,
        slope: i32,
    ) -> Option<TreeKind> {
        let biome = col.biome;
        if col.height < self.geometry.sea_level || slope > 2 {
            return None;
        }
        let roll = self.chance(x, z, 7003);
        Some(match biome {
            Biome::Taiga | Biome::SnowyTaiga | Biome::SnowyPlains => TreeKind::Spruce,
            Biome::WindsweptHills if roll < 0.6 => TreeKind::Spruce,
            Biome::BirchForest => TreeKind::Birch,
            Biome::Forest if roll < 0.25 => TreeKind::Birch,
            Biome::Jungle if roll < 0.7 => TreeKind::Jungle,
            Biome::Savanna if roll < 0.8 => TreeKind::Acacia,
            _ => TreeKind::Oak,
        })
    }

    /// Blocks of one tree, as (dx, dy, dz, is_log) relative to the ground block.
    fn tree_shape(&self, kind: TreeKind, x: i32, z: i32) -> Vec<(i32, i32, i32, bool)> {
        let mut rng = Rng(self.hash(x, 7004, z));
        let mut out = Vec::new();
        let leaf_layer = |out: &mut Vec<_>, y: i32, r: i32, cx: i32, cz: i32, rng: &mut Rng| {
            for dx in -r..=r {
                for dz in -r..=r {
                    let corner = dx.abs() == r && dz.abs() == r;
                    if corner && (r <= 1 || rng.below(2) == 0) {
                        continue;
                    }
                    out.push((cx + dx, y, cz + dz, false));
                }
            }
        };
        match kind {
            TreeKind::Oak | TreeKind::Birch | TreeKind::Jungle => {
                let trunk = match kind {
                    TreeKind::Oak => rng.range(4, 6),
                    TreeKind::Birch => rng.range(5, 7),
                    _ => rng.range(6, 9),
                };
                let wide = if kind == TreeKind::Jungle { 3 } else { 2 };
                for y in trunk - 3..=trunk - 2 {
                    leaf_layer(&mut out, y, wide, 0, 0, &mut rng);
                }
                leaf_layer(&mut out, trunk - 1, 1, 0, 0, &mut rng);
                leaf_layer(&mut out, trunk, 1, 0, 0, &mut rng);
                for y in 1..trunk {
                    out.push((0, y, 0, true));
                }
            }
            TreeKind::Spruce => {
                let trunk = rng.range(6, 9);
                let bare = rng.range(1, 2);
                out.push((0, trunk + 1, 0, false));
                leaf_layer(&mut out, trunk, 1, 0, 0, &mut rng);
                let mut r = 0;
                for y in (bare + 1..trunk).rev() {
                    r = if r >= 2 || (r == 1 && rng.below(2) == 0) {
                        1
                    } else {
                        r + 1
                    };
                    leaf_layer(&mut out, y, r.min(2), 0, 0, &mut rng);
                }
                for y in 1..=trunk {
                    out.push((0, y, 0, true));
                }
            }
            TreeKind::Acacia => {
                let trunk = rng.range(5, 6);
                let (sx, sz) = [(1, 0), (-1, 0), (0, 1), (0, -1)][rng.below(4) as usize];
                let bend = rng.range(2, 3);
                let (mut tx, mut tz) = (0i32, 0i32);
                for y in 1..=trunk {
                    if y > bend + 1 && (tx.abs() + tz.abs()) < 4 {
                        tx += sx;
                        tz += sz;
                    }
                    out.push((tx, y, tz, true));
                }
                leaf_layer(&mut out, trunk + 1, 3, tx, tz, &mut rng);
                leaf_layer(&mut out, trunk + 2, 1, tx, tz, &mut rng);
            }
        }
        out
    }

    pub(crate) fn place_tree(
        &self,
        chunk: &mut Chunk,
        kind: TreeKind,
        x: i32,
        ground: i32,
        z: i32,
    ) {
        let (log, leaves) = *self.blocks.tree(kind);
        let shape = self.tree_shape(kind, x, z);
        let logs: Vec<(i32, i32, i32)> = shape
            .iter()
            .filter(|b| b.3)
            .map(|&(dx, dy, dz, _)| (dx, dy, dz))
            .collect();
        let (bx, bz) = (chunk.pos.x * 16, chunk.pos.z * 16);
        let inside = |wx: i32, wz: i32| (bx..bx + 16).contains(&wx) && (bz..bz + 16).contains(&wz);
        if inside(x, z) {
            chunk.set_block(x, ground, z, self.blocks.dirt);
        }
        for &(dx, dy, dz, is_log) in &shape {
            let (wx, wy, wz) = (x + dx, ground + dy, z + dz);
            if !inside(wx, wz) {
                continue;
            }
            let current = chunk.block(wx, wy, wz);
            let free = current.is_air() || self.blocks.is_plant(current);
            if is_log {
                if free || self.blocks.is_leaves(current) {
                    chunk.set_block(wx, wy, wz, log);
                }
            } else if free {
                let distance = logs
                    .iter()
                    .map(|&(lx, ly, lz)| (lx - dx).abs() + (ly - dy).abs() + (lz - dz).abs())
                    .min()
                    .unwrap_or(7)
                    .clamp(1, 7);
                chunk.set_block(wx, wy, wz, leaves[distance as usize]);
            }
        }
    }

    /// Plants on one column of the chunk (column-local; trees come later and may replace them).
    pub(crate) fn decorate_column(
        &self,
        chunk: &mut Chunk,
        x: i32,
        z: i32,
        col: Column,
        neighbour: &dyn Fn(i32, i32) -> Column,
    ) {
        let b = &self.blocks;
        let sea = self.geometry.sea_level;
        let top = chunk.block(x, col.height, z);
        let above = col.height + 1;
        if !chunk.block(x, above, z).is_air() && col.height >= sea {
            return;
        }
        let roll = self.chance(x, z, 9001);
        let pick = self.hash(x, 9002, z);
        if col.height < sea - 1 {
            // Under water.
            if !matches!(col.biome, Biome::FrozenOcean | Biome::DeepFrozenOcean) && top != b.water {
                let depth = sea - 1 - col.height;
                if roll < 0.06 && depth > 3 && !matches!(col.biome, Biome::WarmOcean | Biome::River)
                {
                    let length = 1 + (pick % (depth as u64 - 2).min(12)) as i32;
                    for y in above..above + length - 1 {
                        chunk.set_block(x, y, z, b.kelp_plant);
                    }
                    chunk.set_block(x, above + length - 1, z, b.kelp);
                } else if roll < 0.35 {
                    chunk.set_block(x, above, z, b.seagrass);
                }
            } else if col.biome == Biome::Swamp && roll < 0.08 {
                chunk.set_block(x, sea, z, b.lily_pad);
            }
            return;
        }
        if col.height == sea - 1 && col.biome == Biome::Swamp && top == b.water {
            if roll < 0.08 {
                chunk.set_block(x, sea, z, b.lily_pad);
            }
            return;
        }
        // Sugar cane beside water.
        if col.height == sea - 1 && (top == b.grass || top == b.sand) && roll < 0.15 {
            let wet = [(1, 0), (-1, 0), (0, 1), (0, -1)].iter().any(|&(dx, dz)| {
                let n = neighbour(x + dx, z + dz);
                n.height < sea - 1 && !n.biome.is_frozen()
            });
            if wet {
                for y in above..above + 1 + (pick % 3) as i32 {
                    chunk.set_block(x, y, z, b.sugar_cane);
                }
                return;
            }
        }
        if top == b.snowy_grass || top == b.snow_block {
            chunk.set_block(x, above, z, b.snow);
            return;
        }
        if top == b.sand && col.biome == Biome::Desert {
            if roll < 0.008 && x.rem_euclid(2) == 0 && z.rem_euclid(2) == 0 {
                for y in above..above + 1 + (pick % 3) as i32 {
                    chunk.set_block(x, y, z, b.cactus);
                }
            } else if roll < 0.02 {
                chunk.set_block(x, above, z, b.dead_bush);
            }
            return;
        }
        if top != b.grass {
            return;
        }
        let flowers = &b.flowers;
        let plant = match col.biome {
            Biome::Plains => match roll {
                r if r < 0.03 => Some(flowers[(pick % flowers.len() as u64) as usize]),
                r if r < 0.06 => {
                    set_tall(chunk, x, above, z, b.tall_grass);
                    None
                }
                r if r < 0.3 => Some(b.short_grass),
                _ => None,
            },
            Biome::Forest | Biome::BirchForest => match roll {
                r if r < 0.015 => Some(flowers[(pick % 2) as usize]),
                r if r < 0.02 => Some(b.lily_of_the_valley),
                r if r < 0.15 => Some(b.short_grass),
                _ => None,
            },
            Biome::Taiga => match roll {
                r if r < 0.02 => {
                    set_tall(chunk, x, above, z, b.large_fern);
                    None
                }
                r if r < 0.12 => Some(b.fern),
                r if r < 0.18 => Some(b.short_grass),
                _ => None,
            },
            Biome::Jungle => match roll {
                r if r < 0.08 => Some(b.fern),
                r if r < 0.12 => {
                    set_tall(chunk, x, above, z, b.tall_grass);
                    None
                }
                r if r < 0.4 => Some(b.short_grass),
                _ => None,
            },
            Biome::Savanna => match roll {
                r if r < 0.05 => {
                    set_tall(chunk, x, above, z, b.tall_grass);
                    None
                }
                r if r < 0.35 => Some(b.short_grass),
                _ => None,
            },
            Biome::Swamp => match roll {
                r if r < 0.02 => Some(b.blue_orchid),
                r if r < 0.12 => Some(b.short_grass),
                _ => None,
            },
            Biome::WindsweptHills => (roll < 0.08).then_some(b.short_grass),
            _ => None,
        };
        if let Some(p) = plant {
            chunk.set_block(x, above, z, p);
        }
    }

    pub(crate) fn place_ores(&self, chunk: &mut Chunk, mountains: bool) {
        let b = &self.blocks;
        let g = self.geometry;
        let (bx, bz) = (chunk.pos.x * 16, chunk.pos.z * 16);
        let mut rng = Rng(self.hash(chunk.pos.x, 8001, chunk.pos.z));
        for ore in &b.ores {
            if ore.mountains_only && !mountains {
                continue;
            }
            let lo = ore.min_y.max(g.min_y + 1);
            let hi = ore.max_y.min(g.min_y + g.height - 1);
            if lo > hi {
                continue;
            }
            for _ in 0..ore.tries {
                let (mut x, mut y, mut z) = (rng.below(16), rng.range(lo, hi), rng.below(16));
                for _ in 0..ore.size {
                    let current = chunk.block(bx + x, y, bz + z);
                    if current == b.stone {
                        chunk.set_block(bx + x, y, bz + z, ore.stone);
                    } else if current == b.deepslate {
                        chunk.set_block(bx + x, y, bz + z, ore.deep);
                    }
                    match rng.below(6) {
                        0 => x = (x + 1).min(15),
                        1 => x = (x - 1).max(0),
                        2 => y += 1,
                        3 => y -= 1,
                        4 => z = (z + 1).min(15),
                        _ => z = (z - 1).max(0),
                    }
                }
            }
        }
    }
}

/// Column data for a chunk and the margin around it.
struct ColumnGrid {
    origin: (i32, i32),
    columns: Vec<Column>,
}

impl ColumnGrid {
    fn new(generator: &OverworldGenerator, pos: ChunkPos) -> Self {
        let origin = (pos.x * 16 - MARGIN, pos.z * 16 - MARGIN);
        let mut columns = Vec::with_capacity((GRID * GRID) as usize);
        for gz in 0..GRID {
            for gx in 0..GRID {
                columns.push(generator.column(origin.0 + gx, origin.1 + gz));
            }
        }
        Self { origin, columns }
    }

    fn get(&self, x: i32, z: i32) -> Column {
        let (gx, gz) = (x - self.origin.0, z - self.origin.1);
        debug_assert!((0..GRID).contains(&gx) && (0..GRID).contains(&gz));
        self.columns[(gz.clamp(0, GRID - 1) * GRID + gx.clamp(0, GRID - 1)) as usize]
    }

    /// Largest height difference to a direct neighbour (needs a one-column border).
    fn slope(&self, x: i32, z: i32) -> i32 {
        let h = self.get(x, z).height;
        [(1, 0), (-1, 0), (0, 1), (0, -1)]
            .iter()
            .map(|&(dx, dz)| (self.get(x + dx, z + dz).height - h).abs())
            .max()
            .unwrap_or(0)
    }
}

fn set_tall(chunk: &mut Chunk, x: i32, y: i32, z: i32, plant: [BlockState; 2]) {
    if chunk.block(x, y + 1, z).is_air() {
        chunk.set_block(x, y, z, plant[0]);
        chunk.set_block(x, y + 1, z, plant[1]);
    }
}

impl WorldGenerator for OverworldGenerator {
    fn generate(&self, pos: ChunkPos) -> Chunk {
        let g = self.geometry;
        let b = &self.blocks;
        let sea = g.sea_level;
        let max_y = g.min_y + g.height - 1;
        let mut chunk = Chunk::empty(pos, g.min_y, g.height, g.biome);
        let grid = ColumnGrid::new(self, pos);
        let (bx, bz) = (pos.x * 16, pos.z * 16);

        // Cave noise on the world-aligned grid covering this chunk.
        let top = grid
            .columns
            .iter()
            .map(|c| c.height)
            .max()
            .unwrap_or(sea)
            .clamp(g.min_y, max_y);
        let cells_y = (top - g.min_y) / CELL_Y + 2;
        let nx = 16 / CELL_XZ + 1;
        let mut corners = Vec::with_capacity((nx * nx * cells_y) as usize);
        for iz in 0..nx {
            for iy in 0..cells_y {
                for ix in 0..nx {
                    corners.push(self.cave_corner(
                        bx + ix * CELL_XZ,
                        g.min_y + iy * CELL_Y,
                        bz + iz * CELL_XZ,
                    ));
                }
            }
        }
        let corner = |ix: i32, iy: i32, iz: i32| corners[((iz * cells_y + iy) * nx + ix) as usize];

        let mut mountains = false;
        for lz in 0..16 {
            for lx in 0..16 {
                let (x, z) = (bx + lx, bz + lz);
                let col = grid.get(x, z);
                mountains |= col.biome.is_mountain();
                let height = col.height.clamp(g.min_y + 5, max_y - 1);
                let slope = grid.slope(x, z);
                let underwater = height < sea - 1;
                let snowy_top = col.biome.is_frozen() || height > sea + 115;
                let filler_depth = 3 + (self.hash(x, 1, z) % 2) as i32;
                let (surface, filler) = match col.biome {
                    _ if underwater => {
                        let warm = matches!(col.biome, Biome::WarmOcean | Biome::LukewarmOcean);
                        if col.biome == Biome::River || warm {
                            (b.sand, b.sand)
                        } else if height < sea - 18 {
                            (b.gravel, b.gravel)
                        } else if self.chance(x, z, 2) < 0.15 {
                            (b.clay, b.clay)
                        } else {
                            (b.sand, b.sand)
                        }
                    }
                    Biome::Desert => (b.sand, b.sand),
                    Biome::Beach | Biome::SnowyBeach => (b.sand, b.sand),
                    Biome::River | Biome::FrozenRiver => (b.sand, b.sand),
                    Biome::StonyPeaks => (b.stone, b.stone),
                    Biome::FrozenPeaks | Biome::SnowySlopes if slope < 3 => {
                        (b.snow_block, b.snow_block)
                    }
                    _ if col.biome.is_mountain() && slope >= 3 => (b.stone, b.stone),
                    Biome::WindsweptHills if self.chance(x, z, 3) < 0.25 => (b.gravel, b.stone),
                    _ if snowy_top => (b.snowy_grass, b.dirt),
                    _ => (b.grass, b.dirt),
                };
                let sandy = surface == b.sand && !underwater;
                for y in g.min_y..=height {
                    let s = if y == g.min_y
                        || (y < g.min_y + 5 && (self.hash(x, y, z) % 5) < (g.min_y + 5 - y) as u64)
                    {
                        b.bedrock
                    } else if y < 0 || (y < 8 && (self.hash(x, y, z) % 8) as i32 >= y) {
                        b.deepslate
                    } else if y == height {
                        surface
                    } else if y > height - filler_depth {
                        filler
                    } else if sandy && y > height - filler_depth - 3 {
                        b.sandstone
                    } else {
                        b.stone
                    };
                    chunk.set_block(x, y, z, s);
                }
                for y in height + 1..sea {
                    let frozen_top = y == sea - 1 && col.biome.is_frozen();
                    chunk.set_block(x, y, z, if frozen_top { b.ice } else { b.water });
                }

                // Caves.
                let (cx, cz) = (lx / CELL_XZ, lz / CELL_XZ);
                let (fx, fz) = (
                    f64::from(lx % CELL_XZ) / f64::from(CELL_XZ),
                    f64::from(lz % CELL_XZ) / f64::from(CELL_XZ),
                );
                for y in g.min_y + 1..=height {
                    let iy = (y - g.min_y) / CELL_Y;
                    let fy = f64::from((y - g.min_y) % CELL_Y) / f64::from(CELL_Y);
                    let c: [CaveSample; 8] = std::array::from_fn(|i| {
                        let i = i as i32;
                        corner(cx + (i & 1), iy + ((i >> 1) & 1), cz + ((i >> 2) & 1))
                    });
                    let v = trilinear(&c, fx, fy, fz);
                    if self.carves(v, y, height, height < sea) {
                        let current = chunk.block(x, y, z);
                        if current != b.bedrock && current != b.water && current != b.ice {
                            let fill = if y <= g.min_y + 10 {
                                b.lava
                            } else {
                                BlockState::AIR
                            };
                            chunk.set_block(x, y, z, fill);
                        }
                    }
                }
            }
        }

        // Biomes: one per 4×4 column cell, the same at every height.
        for qz in 0..4 {
            for qx in 0..4 {
                let (x, z) = (bx + qx * 4 + 2, bz + qz * 4 + 2);
                let id = self.biome_id(grid.get(x, z).biome);
                for y in (g.min_y..=max_y).step_by(4) {
                    chunk.set_biome(x, y, z, id);
                }
            }
        }

        self.place_ores(&mut chunk, mountains);

        for lz in 0..16 {
            for lx in 0..16 {
                let (x, z) = (bx + lx, bz + lz);
                self.decorate_column(&mut chunk, x, z, grid.get(x, z), &|x, z| grid.get(x, z));
            }
        }

        // Trees rooted in this chunk or close enough to reach into it, in a fixed global order.
        for gz in 1..GRID - 1 {
            for gx in 1..GRID - 1 {
                let (x, z) = (grid.origin.0 + gx, grid.origin.1 + gz);
                let col = grid.get(x, z);
                if let Some(kind) = self.tree_at(x, z, col, grid.slope(x, z)) {
                    self.place_tree(&mut chunk, kind, x, col.height, z);
                }
            }
        }
        chunk
    }

    fn spawn_height(&self, x: i32, z: i32) -> i32 {
        (self.column(x, z).height + 1).max(self.geometry.sea_level)
    }

    fn find_spawn(&self) -> (i32, i32, i32) {
        let sea = self.geometry.sea_level;
        // Spiral outwards in steps of 16 blocks looking for dry, fairly flat land.
        for ring in 0..128 {
            for i in -ring..=ring {
                for (x, z) in [(i, -ring), (i, ring), (-ring, i), (ring, i)] {
                    let (x, z) = (x * 16 + 8, z * 16 + 8);
                    let col = self.column(x, z);
                    let dry = !col.biome.is_ocean()
                        && !matches!(col.biome, Biome::River | Biome::FrozenRiver)
                        && (sea..sea + 40).contains(&col.height);
                    // No tree may reach the spawn point.
                    let clear = || {
                        (-MARGIN..=MARGIN).all(|dx| {
                            (-MARGIN..=MARGIN).all(|dz| {
                                let (tx, tz) = (x + dx, z + dz);
                                let c = self.column(tx, tz);
                                let slope = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                                    .iter()
                                    .map(|&(sx, sz)| {
                                        (self.column(tx + sx, tz + sz).height - c.height).abs()
                                    })
                                    .max()
                                    .unwrap_or(0);
                                self.tree_at(tx, tz, c, slope).is_none()
                            })
                        })
                    };
                    if dry && !self.carves_at(x, col.height, z, col.height, false) && clear() {
                        return (x, col.height + 1, z);
                    }
                }
            }
        }
        (0, self.spawn_height(0, 0), 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> Geometry {
        Geometry {
            min_y: -64,
            height: 384,
            sea_level: 63,
            biome: 0,
        }
    }

    #[test]
    fn all_blocks_and_biomes_exist() {
        let _ = Blocks::new();
        for b in Biome::ALL {
            assert!(
                vanadite_data::synchronized_registry_id("minecraft:worldgen/biome", b.name())
                    .is_some(),
                "{}",
                b.name()
            );
        }
    }

    #[test]
    fn generation_is_deterministic_and_seed_dependent() {
        let a = OverworldGenerator::new(42, geometry());
        let b = OverworldGenerator::new(42, geometry());
        let c = OverworldGenerator::new(43, geometry());
        for pos in [
            ChunkPos::new(0, 0),
            ChunkPos::new(-7, 12),
            ChunkPos::new(300, -41),
        ] {
            assert_eq!(a.generate(pos), b.generate(pos));
        }
        assert_ne!(
            a.generate(ChunkPos::new(5, 5)),
            c.generate(ChunkPos::new(5, 5))
        );
    }

    #[test]
    fn trees_crossing_chunk_borders_are_complete() {
        let wg = OverworldGenerator::new(7, geometry());
        let mut crossing = 0;
        for cx in 0..6 {
            for cz in 0..6 {
                let pos = ChunkPos::new(cx, cz);
                let chunk = wg.generate(pos);
                let grid = ColumnGrid::new(&wg, pos);
                for gz in 1..GRID - 1 {
                    for gx in 1..GRID - 1 {
                        let (x, z) = (grid.origin.0 + gx, grid.origin.1 + gz);
                        let col = grid.get(x, z);
                        let Some(kind) = wg.tree_at(x, z, col, grid.slope(x, z)) else {
                            continue;
                        };
                        let rooted_here = ChunkPos::from_block(x, z) == pos;
                        for (dx, dy, dz, is_log) in wg.tree_shape(kind, x, z) {
                            let (wx, wy, wz) = (x + dx, col.height + dy, z + dz);
                            if ChunkPos::from_block(wx, wz) != pos {
                                continue;
                            }
                            crossing += usize::from(!rooted_here);
                            let s = chunk.block(wx, wy, wz);
                            let ok = if is_log {
                                s.block().name.ends_with("_log")
                                    || !(s.is_air() || wg.blocks.is_leaves(s))
                            } else {
                                !s.is_air()
                            };
                            assert!(ok, "missing tree block at {wx} {wy} {wz} in {pos:?}");
                        }
                    }
                }
            }
        }
        assert!(crossing > 0, "no tree crossed a chunk border");
    }

    #[test]
    fn worlds_have_oceans_land_trees_caves_and_ores() {
        let wg = OverworldGenerator::new(12345, geometry());
        let mut biomes = std::collections::HashSet::new();
        let (mut logs, mut caves, mut diamonds, mut coal) = (0, 0, 0, 0);
        for cx in (-40..40).step_by(4) {
            for cz in (-40..40).step_by(4) {
                let chunk = wg.generate(ChunkPos::new(cx, cz));
                for x in 0..16 {
                    for z in 0..16 {
                        biomes.insert(wg.column(cx * 16 + x, cz * 16 + z).biome);
                    }
                }
                for y in -60..200 {
                    for x in 0..16 {
                        for z in 0..16 {
                            let name = chunk.block(x, y, z).block().name;
                            match name {
                                n if n.ends_with("_log") => logs += 1,
                                "minecraft:air" | "minecraft:lava" if y < 40 => caves += 1,
                                "minecraft:diamond_ore" | "minecraft:deepslate_diamond_ore" => {
                                    diamonds += 1
                                }
                                "minecraft:coal_ore" => coal += 1,
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        assert!(biomes.iter().any(|b| b.is_ocean()), "{biomes:?}");
        assert!(biomes.len() >= 6, "{biomes:?}");
        assert!(
            logs > 0 && caves > 0 && diamonds > 0 && coal > 0,
            "{logs} {caves} {diamonds} {coal}"
        );
    }

    #[test]
    fn spawn_is_on_dry_land() {
        for seed in [1, 2, 3, 99, -5] {
            let wg = OverworldGenerator::new(seed, geometry());
            let (x, y, z) = wg.find_spawn();
            let chunk = wg.generate(ChunkPos::from_block(x, z));
            assert!(chunk.block(x, y, z).is_air() || wg.blocks.is_plant(chunk.block(x, y, z)));
            assert!(!chunk.block(x, y - 1, z).is_air(), "seed {seed}");
            assert!(
                chunk.block(x, y - 1, z).fluid() == vanadite_data::Fluid::None,
                "seed {seed}"
            );
        }
    }
}
