//! Renders a top-down map and a vertical slice of the overworld generator as PNG files, for
//! looking at generator changes without starting a server.
//!
//! `cargo run --release -p vanadite-world --example worldmap -- <seed> <radius-in-chunks> <out-dir> [pixel-step]`

use std::io::Write;

use vanadite_world::{ChunkPos, Geometry, OverworldGenerator, WorldGenerator};

fn colour(name: &str, depth_below_sea: i32) -> [u8; 3] {
    let n = name.trim_start_matches("minecraft:");
    match n {
        "water" | "seagrass" | "kelp" | "kelp_plant" | "lily_pad" => {
            let d = (depth_below_sea * 4).clamp(0, 120) as u8;
            [30, 70u8.saturating_sub(d / 3), 200u8.saturating_sub(d)]
        }
        "ice" => [160, 200, 255],
        "lava" => [230, 90, 10],
        "sand" | "sandstone" => [219, 207, 163],
        "gravel" => [130, 125, 120],
        "clay" => [160, 165, 180],
        "snow" | "snow_block" => [245, 250, 255],
        "grass_block" | "short_grass" | "tall_grass" | "fern" | "large_fern" => [90, 160, 60],
        "stone" | "andesite" | "diorite" | "granite" | "tuff" => [125, 125, 125],
        "deepslate" => [70, 70, 75],
        "dirt" => [134, 96, 67],
        "bedrock" => [20, 20, 20],
        "cactus" => [60, 130, 40],
        "air" => [200, 230, 255],
        n if n.ends_with("_leaves") => [40, 110, 30],
        n if n.ends_with("_log") => [100, 70, 40],
        n if n.ends_with("_ore") => [230, 40, 200],
        _ => [200, 60, 60],
    }
}

fn biome_colour(name: &str) -> [u8; 3] {
    match name.trim_start_matches("minecraft:") {
        "plains" => [140, 200, 90],
        "forest" => [40, 120, 40],
        "birch_forest" => [100, 170, 100],
        "taiga" => [50, 100, 80],
        "snowy_plains" => [240, 245, 255],
        "snowy_taiga" => [180, 210, 200],
        "desert" => [240, 220, 140],
        "savanna" => [190, 180, 80],
        "jungle" => [20, 160, 20],
        "swamp" => [70, 90, 50],
        "windswept_hills" => [130, 140, 130],
        "stony_peaks" => [160, 150, 140],
        "snowy_slopes" => [210, 220, 235],
        "frozen_peaks" => [255, 255, 255],
        "beach" | "snowy_beach" => [250, 235, 180],
        "river" | "frozen_river" => [60, 100, 240],
        n if n.contains("ocean") => {
            if n.contains("deep") {
                [10, 20, 120]
            } else {
                [30, 50, 190]
            }
        }
        _ => [255, 0, 0],
    }
}

fn write_png(path: &std::path::Path, w: u32, h: u32, rgb: &[u8]) -> std::io::Result<()> {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    let mut raw = Vec::with_capacity((w * 3 + 1) as usize * h as usize);
    for row in rgb.chunks((w * 3) as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    // zlib stream with stored (uncompressed) deflate blocks.
    let mut z = vec![0x78, 0x01];
    for (i, block) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(u8::from(last));
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    std::fs::File::create(path)?.write_all(&png)
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seed: i64 = args.first().and_then(|s| s.parse().ok()).unwrap_or(1);
    let radius: i32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(24);
    let out = std::path::PathBuf::from(args.get(2).map_or(".", String::as_str));
    let geometry = Geometry {
        min_y: -64,
        height: 384,
        sea_level: 63,
        biome: 0,
    };
    let generator = OverworldGenerator::new(seed, geometry);
    let step: i32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let size = (radius * 2 * 16 / step) as u32;
    let mut top = vec![0u8; (size * size * 3) as usize];
    let mut biomes = vec![0u8; (size * size * 3) as usize];
    let names = vanadite_data::synchronized_registries()
        .iter()
        .find(|(n, _)| *n == "minecraft:worldgen/biome")
        .map_or(&[][..], |(_, e)| *e);
    let slice_h = 384u32;
    let mut slice = vec![0u8; (size * slice_h * 3) as usize];
    for cz in -radius..radius {
        for cx in -radius..radius {
            let chunk = generator.generate(ChunkPos::new(cx, cz));
            for lz in 0..16 {
                for lx in 0..16 {
                    let (x, z) = (cx * 16 + lx, cz * 16 + lz);
                    if x.rem_euclid(step) != 0 || z.rem_euclid(step) != 0 {
                        continue;
                    }
                    let mut y = 319;
                    while y > -64 && chunk.block(x, y, z).is_air() {
                        y -= 1;
                    }
                    let mut c = colour(chunk.block(x, y, z).block().name, 63 - y);
                    // Shade by height so relief is visible.
                    let shade = (y - 63).clamp(-40, 120) as f32 / 300.0 + 1.0;
                    for v in &mut c {
                        *v = (f32::from(*v) * shade).min(255.0) as u8;
                    }
                    let px = (((z + radius * 16) / step) as u32 * size
                        + ((x + radius * 16) / step) as u32)
                        * 3;
                    top[px as usize..px as usize + 3].copy_from_slice(&c);
                    let biome = chunk
                        .biome(x, 64, z)
                        .and_then(|b| names.get(b as usize))
                        .copied()
                        .unwrap_or("");
                    biomes[px as usize..px as usize + 3].copy_from_slice(&biome_colour(biome));
                }
            }
            if cz == 0 && step == 1 {
                for lx in 0..16 {
                    let x = cx * 16 + lx;
                    for y in -64..320 {
                        let c = colour(chunk.block(x, y, 0).block().name, 63 - y);
                        let row = (319 - y) as u32;
                        let px = (row * size + (x + radius * 16) as u32) * 3;
                        slice[px as usize..px as usize + 3].copy_from_slice(&c);
                    }
                }
            }
        }
    }
    write_png(&out.join(format!("map-{seed}.png")), size, size, &top)?;
    write_png(&out.join(format!("biomes-{seed}.png")), size, size, &biomes)?;
    write_png(
        &out.join(format!("slice-{seed}.png")),
        size,
        slice_h,
        &slice,
    )?;
    println!("spawn: {:?}", generator.find_spawn());
    Ok(())
}
