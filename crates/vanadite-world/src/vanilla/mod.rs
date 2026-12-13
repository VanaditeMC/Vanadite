//! A seed-exact implementation of the vanilla overworld noise generator. It interprets the
//! generated `worldgen` data (density functions, noises, material rules and biome parameter
//! points) with Vanadite's own evaluator, so that terrain follows the official generator for
//! the same seed. See `docs/worldgen-comparison.md` for the measured agreement.

pub mod aquifer;
pub mod climate;
pub mod density;
pub mod generator;
pub mod material;
pub mod noise;
pub mod random;

use std::sync::OnceLock;

use serde_json::Value;

use aquifer::AquiferFunctions;
use climate::{BiomeTable, quantize};
use density::{Graph, NodeId, Sampler};
use random::{Positional, Xoroshiro};

/// The parsed `data/generated/worldgen.json`, shared by every world.
pub fn data() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| {
        serde_json::from_str(vanadite_data::worldgen::SOURCE)
            .expect("data/generated/worldgen.json is invalid; re-run `cargo xtask extract-data`")
    })
}

/// The climate router functions, in biome parameter order.
const CLIMATE: [&str; 6] = [
    "temperature",
    "vegetation",
    "continents",
    "erosion",
    "depth",
    "ridges",
];

/// The overworld noise router of one seed.
#[derive(Debug)]
pub struct Router {
    pub graph: Graph,
    pub positional: Positional,
    pub final_density: NodeId,
    pub chunk_surface_level: NodeId,
    climate: [NodeId; 6],
    pub biomes: BiomeTable,
    pub aquifers: AquiferFunctions,
    pub sea_level: i32,
    /// Climate ranges that make a good spawn, per climate dimension (unlisted: any).
    spawn_targets: Vec<[(i64, i64); 6]>,
}

fn object<'a>(data: &'a Value, key: &str) -> Result<&'a serde_json::Map<String, Value>, String> {
    data[key]
        .as_object()
        .ok_or_else(|| format!("worldgen data without {key}"))
}

impl Router {
    pub fn new(seed: i64) -> Result<Self, String> {
        let data = data();
        let positional = Xoroshiro::from_seed(seed as u64).fork_positional();
        let router = &data["settings"]["noise_router"];
        let name = |key: &str| {
            router[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("noise router without {key}"))
        };
        let mut roots = vec![name("final_density")?, name("chunk_surface_level")?];
        for key in CLIMATE {
            roots.push(name(key)?);
        }
        let refs: Vec<&str> = roots.iter().map(String::as_str).collect();
        let mut graph = Graph::parse(
            object(data, "density_functions")?,
            object(data, "noises")?,
            positional,
            &refs,
        )?;
        let aquifers = AquiferFunctions::parse(
            &mut graph,
            &data["settings"]["aquifers"],
            object(data, "density_functions")?,
            object(data, "noises")?,
            positional,
        )?;
        let id = |n: &str| graph.named(n).ok_or_else(|| format!("{n} not parsed"));
        let mut climate = [0; 6];
        for (slot, name) in climate.iter_mut().zip(&roots[2..]) {
            *slot = id(name)?;
        }
        let mut spawn_targets = Vec::new();
        for target in data["settings"]["spawn_target"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let mut ranges = [(i64::MIN / 4, i64::MAX / 4); 6];
            for (name, range) in target.as_object().ok_or("spawn target must be an object")? {
                let slot = roots[2..]
                    .iter()
                    .position(|r| r == name)
                    .ok_or_else(|| format!("spawn target on unknown climate function {name}"))?;
                let bound = |i: usize| {
                    range[i]
                        .as_f64()
                        .map(|v| quantize(v as f32))
                        .ok_or("spawn target range must be two numbers")
                };
                ranges[slot] = (bound(0)?, bound(1)?);
            }
            spawn_targets.push(ranges);
        }
        Ok(Self {
            spawn_targets,
            final_density: id(&roots[0])?,
            chunk_surface_level: id(&roots[1])?,
            climate,
            biomes: BiomeTable::parse(&data["biome_parameters"])?,
            aquifers,
            sea_level: data["settings"]["sea_level"]
                .as_i64()
                .ok_or("no sea level")? as i32,
            graph,
            positional,
        })
    }

    /// The derivation source of aquifer cell centres.
    pub fn aquifer_positional(&self) -> Positional {
        self.positional
            .from_name("minecraft:aquifer")
            .fork_positional()
    }

    /// The quantized climate at a quart position (4×4×4 blocks).
    pub fn climate(&self, sampler: &mut Sampler, qx: i32, qy: i32, qz: i32) -> [i64; 6] {
        let (x, y, z) = (qx * 4, qy * 4, qz * 4);
        self.climate.map(|id| quantize(sampler.sample(id, x, y, z)))
    }

    /// The preliminary surface level function.
    pub fn aquifers_surface_level(&self) -> NodeId {
        self.aquifers.surface_level()
    }

    /// Spawn fitness at a block column: the climate distance to the closest spawn target
    /// (depth ignored), weighted far above the squared distance to the world origin.
    fn spawn_fitness(&self, sampler: &mut Sampler, x: i32, z: i32) -> i64 {
        let mut climate = self.climate(sampler, x >> 2, 0, z >> 2);
        climate[4] = 0;
        let distance = self
            .spawn_targets
            .iter()
            .map(|ranges| {
                climate
                    .iter()
                    .zip(ranges)
                    .map(|(&v, &(min, max))| {
                        let d = if v < min {
                            min - v
                        } else if v > max {
                            v - max
                        } else {
                            0
                        };
                        d * d
                    })
                    .sum::<i64>()
            })
            .min()
            .unwrap_or(0);
        distance * 2048 * 2048 + i64::from(x) * i64::from(x) + i64::from(z) * i64::from(z)
    }

    /// The block column around which the world spawn is placed: the best spawn fitness
    /// found by a coarse and a fine spiral search.
    pub fn spawn_column(&self, sampler: &mut Sampler) -> (i32, i32) {
        let mut best = ((0, 0), self.spawn_fitness(sampler, 0, 0));
        for (max_radius, step) in [(2048.0_f32, 512.0_f32), (512.0, 32.0)] {
            let origin = best.0;
            let mut angle = 0.0_f32;
            let mut radius = step;
            while radius <= max_radius {
                let x = origin.0 + (angle.sin() * radius) as i32;
                let z = origin.1 + (angle.cos() * radius) as i32;
                let fitness = self.spawn_fitness(sampler, x, z);
                if fitness < best.1 {
                    best = ((x, z), fitness);
                }
                angle += step / radius;
                if angle > std::f32::consts::TAU {
                    angle = 0.0;
                    radius += step;
                }
            }
        }
        best.0
    }

    /// The biome at a quart position.
    pub fn biome(&self, sampler: &mut Sampler, qx: i32, qy: i32, qz: i32) -> &str {
        self.biomes.find(self.climate(sampler, qx, qy, qz))
    }
}

/// The noise stage of one chunk: terrain and aquifer substances, indexed by
/// `((y - min_y) * 16 + z) * 16 + x`.
pub fn fill_noise(
    router: &Router,
    sampler: &mut Sampler,
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    height: i32,
    surface: &mut std::collections::HashMap<(i32, i32), i32>,
) -> Vec<aquifer::Substance> {
    let mut aquifer = aquifer::Aquifer::new(
        sampler,
        router.aquifers,
        router.aquifer_positional(),
        router.sea_level,
        chunk_x,
        chunk_z,
        surface,
    );
    let mut out = vec![aquifer::Substance::Air; (16 * 16 * height) as usize];
    for lx in 0..16 {
        for lz in 0..16 {
            let (x, z) = (chunk_x * 16 + lx, chunk_z * 16 + lz);
            for y in min_y..min_y + height {
                let density = sampler.sample(router.final_density, x, y, z);
                out[(((y - min_y) * 16 + lz) * 16 + lx) as usize] =
                    aquifer.substance(sampler, x, y, z, density);
            }
        }
    }
    out
}
