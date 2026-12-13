//! A seed-exact implementation of the vanilla overworld noise generator. It interprets the
//! generated `worldgen` data (density functions, noises, material rules and biome parameter
//! points) with Vanadite's own evaluator, so that terrain follows the official generator for
//! the same seed. See `docs/worldgen-comparison.md` for the measured agreement.

pub mod aquifer;
pub mod climate;
pub mod density;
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
        Ok(Self {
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
