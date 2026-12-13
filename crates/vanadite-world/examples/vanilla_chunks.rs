//! Generates chunks with the `vanilla` generator and prints timing and a block census.
use std::collections::BTreeMap;
use std::time::Instant;

use vanadite_world::vanilla::generator::VanillaGenerator;
use vanadite_world::{ChunkPos, Geometry, WorldGenerator};

fn main() {
    let seed: i64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(12345);
    let geometry = Geometry {
        min_y: -64,
        height: 384,
        sea_level: 63,
        biome: 0,
    };
    let start = Instant::now();
    let generator = VanillaGenerator::new(seed, geometry).expect("generator");
    println!("setup {:?}", start.elapsed());
    let start = Instant::now();
    let spawn = generator.find_spawn();
    println!("spawn {spawn:?} in {:?}", start.elapsed());
    let (sx, sz) = (spawn.0 >> 4, spawn.2 >> 4);
    let mut census: BTreeMap<String, u64> = BTreeMap::new();
    let start = Instant::now();
    let mut n = 0;
    for cx in sx - 2..sx + 2 {
        for cz in sz - 2..sz + 2 {
            let chunk = generator.generate(ChunkPos { x: cx, z: cz });
            n += 1;
            for x in 0..16 {
                for z in 0..16 {
                    for y in -64..320 {
                        let b = chunk.block(cx * 16 + x, y, cz * 16 + z);
                        *census.entry(b.block().name.to_owned()).or_default() += 1;
                    }
                }
            }
        }
    }
    println!("{n} chunks in {:?}", start.elapsed());
    for (k, v) in census {
        println!("{v:>9} {k}");
    }
}
