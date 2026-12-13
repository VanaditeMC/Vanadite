//! Compares Vanadite's overworld generator with samples of the official generator.
//!
//! ```text
//! cargo xtask worldgen-reference 12345
//! cargo run --release -p vanadite-world --example worldgen_compare -- .mcdata/26.4/worldgen-12345.json
//! ```
//!
//! The reference holds, per sampled column, the topmost terrain block, the surface biome and the
//! open (non-solid) share of the column between y -56 and eight blocks below the surface, taken
//! from the official noise stage: caves from noise and aquifers, without carvers.

use std::collections::HashMap;

use vanadite_data::Fluid;
use vanadite_world::vanilla::generator::VanillaGenerator;
use vanadite_world::{ChunkPos, Geometry, OverworldGenerator, WorldGenerator};

struct Sample {
    x: i32,
    z: i32,
    height: i32,
    biome: String,
    open: u32,
    total: u32,
}

fn category(biome: &str) -> &'static str {
    if biome.contains("ocean") {
        "ocean"
    } else if biome.contains("river") {
        "river"
    } else if biome.contains("beach") || biome.contains("shore") {
        "shore"
    } else {
        "land"
    }
}

fn top(counts: &HashMap<String, u32>, n: usize, total: usize) -> String {
    let mut v: Vec<_> = counts.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    v.iter()
        .take(n)
        .map(|(k, c)| {
            format!(
                "{} {:.1}%",
                k.trim_start_matches("minecraft:"),
                f64::from(**c) * 100.0 / total as f64
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: worldgen_compare <worldgen-SEED.json> [normal|vanilla]")?;
    let vanilla = std::env::args().nth(2).as_deref() == Some("vanilla");
    let reference: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    let seed = reference["seed"].as_i64().ok_or("seed")?;
    let samples: Vec<Sample> = reference["samples"]
        .as_array()
        .ok_or("samples")?
        .iter()
        .map(|s| Sample {
            x: s[0].as_i64().unwrap_or(0) as i32,
            z: s[1].as_i64().unwrap_or(0) as i32,
            height: s[2].as_i64().unwrap_or(0) as i32,
            biome: s[3].as_str().unwrap_or("?").to_string(),
            open: s[4].as_u64().unwrap_or(0) as u32,
            total: s[5].as_u64().unwrap_or(0) as u32,
        })
        .collect();
    let n = samples.len();
    let geometry = Geometry {
        min_y: -64,
        height: 384,
        sea_level: 63,
        biome: vanadite_data::synchronized_registry_id(
            "minecraft:worldgen/biome",
            "minecraft:plains",
        )
        .unwrap_or(0),
    };
    let normal = OverworldGenerator::new(seed, geometry);
    let exact_generator = if vanilla {
        Some(VanillaGenerator::new(seed, geometry)?)
    } else {
        None
    };
    let ours: &dyn WorldGenerator = match &exact_generator {
        Some(g) => g,
        None => &normal,
    };
    let surface = |x: i32, z: i32| match &exact_generator {
        Some(g) => g.surface(x, z),
        None => normal.surface(x, z),
    };

    let (mut diff, mut theirs_sum, mut ours_sum) = (0i64, 0i64, 0i64);
    let (mut theirs_max, mut ours_max) = (i32::MIN, i32::MIN);
    let (mut theirs_wet, mut ours_wet) = (0, 0);
    let (mut exact, mut same_category) = (0, 0);
    let (mut theirs_biomes, mut ours_biomes) = (HashMap::new(), HashMap::new());
    let (mut theirs_open, mut theirs_total, mut ours_open, mut ours_total) =
        (0u64, 0u64, 0u64, 0u64);
    for s in &samples {
        let (height, biome) = surface(s.x, s.z);
        diff += i64::from((height - s.height).abs());
        theirs_sum += i64::from(s.height);
        ours_sum += i64::from(height);
        theirs_max = theirs_max.max(s.height);
        ours_max = ours_max.max(height);
        theirs_wet += i32::from(s.height < geometry.sea_level - 1);
        ours_wet += i32::from(height < geometry.sea_level - 1);
        exact += i32::from(biome == s.biome);
        same_category += i32::from(category(biome) == category(&s.biome));
        *theirs_biomes.entry(s.biome.clone()).or_insert(0) += 1;
        *ours_biomes.entry(biome.to_string()).or_insert(0) += 1;
        theirs_open += u64::from(s.open);
        theirs_total += u64::from(s.total);
        // The same open-space measure in the generated chunk, including our caves and lakes.
        let chunk = ours.generate(ChunkPos::new(s.x >> 4, s.z >> 4));
        for y in -56..height - 8 {
            let state = chunk.block(s.x, y, s.z);
            ours_total += 1;
            ours_open += u64::from(state.is_air() || state.fluid() != Fluid::None);
        }
    }
    let pct = |a: i32| f64::from(a) * 100.0 / n as f64;
    let origin = &reference["origin"];
    let (cx, cz) = (
        origin[0].as_i64().unwrap_or(0) as i32,
        origin[1].as_i64().unwrap_or(0) as i32,
    );
    let spawn = ours.find_spawn();
    println!("Seed {seed}, {n} columns from the reference file {path}");
    println!(
        "Spawn: official search starts in chunk ({cx}, {cz}), block ({}, {}); Vanadite spawns at ({}, {}, {}), {:.0} blocks away",
        cx * 16 + 8,
        cz * 16 + 8,
        spawn.0,
        spawn.1,
        spawn.2,
        f64::from(spawn.0 - (cx * 16 + 8)).hypot(f64::from(spawn.2 - (cz * 16 + 8)))
    );
    println!(
        "Terrain height: mean |difference| {:.1} blocks; mean {:.1} official vs {:.1} Vanadite; highest {theirs_max} vs {ours_max}",
        diff as f64 / n as f64,
        theirs_sum as f64 / n as f64,
        ours_sum as f64 / n as f64
    );
    println!(
        "Below sea level: {:.1}% official vs {:.1}% Vanadite",
        pct(theirs_wet),
        pct(ours_wet)
    );
    println!(
        "Biomes: same biome {:.1}%, same category (ocean, river, shore, land) {:.1}%; {} official vs {} Vanadite biomes seen",
        pct(exact),
        pct(same_category),
        theirs_biomes.len(),
        ours_biomes.len()
    );
    println!("Official biomes: {}", top(&theirs_biomes, 10, n));
    println!("Vanadite biomes: {}", top(&ours_biomes, 10, n));
    println!(
        "Open space below the surface: {:.1}% official (noise caves and aquifers, no carvers) vs {:.1}% Vanadite",
        theirs_open as f64 * 100.0 / theirs_total.max(1) as f64,
        ours_open as f64 * 100.0 / ours_total.max(1) as f64
    );
    Ok(())
}
