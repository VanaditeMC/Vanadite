//! Development check: compares Vanadite's vanilla noises and density functions value by value
//! with the official ones. Produce the reference with `cargo xtask noise-probe [seed]`, then run
//! `cargo run --release -p vanadite-world --example noise_check -- <noise-probe.json>`.

use serde_json::Value;
use vanadite_world::vanilla::density::{Graph, Sampler};
use vanadite_world::vanilla::noise::{NoiseParameters, NormalNoise};
use vanadite_world::vanilla::random::Xoroshiro;

fn bits(v: &Value) -> f32 {
    f32::from_bits(v.as_i64().expect("bits") as u32)
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: noise_check <noise-probe.json>");
    let probe: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("probe")).expect("json");
    let data: Value = serde_json::from_str(vanadite_data::worldgen::SOURCE).expect("json");
    let seed = probe["seed"].as_i64().expect("seed");
    let positional = Xoroshiro::from_seed(seed as u64).fork_positional();

    let points: Vec<[f64; 3]> = probe["noise_points"]
        .as_array()
        .expect("points")
        .iter()
        .map(|p| [0, 1, 2].map(|i| p[i].as_f64().expect("coordinate")))
        .collect();
    let (mut exact, mut total) = (0, 0);
    for (name, reference) in probe["noises"].as_object().expect("noises") {
        let params = NoiseParameters::parse(&data["noises"][name]).expect("noise");
        let noise = NormalNoise::named(&positional, name, &params);
        let mut local = 0;
        for (p, v) in points
            .iter()
            .zip(reference["values"].as_array().expect("values"))
        {
            total += 1;
            let got = noise.sample(p[0], p[1], p[2]);
            if got.to_bits() == bits(v).to_bits() {
                exact += 1;
                local += 1;
            } else {
                println!("  {name} at {p:?}: {got} vs {}", bits(v));
            }
        }
        if local != points.len() {
            println!("noise {name}: {local}/{} bit-exact", points.len());
        }
    }
    println!("noises: {exact}/{total} bit-exact");

    let blocks: Vec<[i32; 3]> = probe["block_points"]
        .as_array()
        .expect("points")
        .iter()
        .map(|p| [0, 1, 2].map(|i| p[i].as_i64().expect("coordinate") as i32))
        .collect();
    let functions = probe["functions"].as_object().expect("functions");
    let names: Vec<&str> = functions.keys().map(String::as_str).collect();
    let graph = Graph::parse(
        data["density_functions"].as_object().expect("functions"),
        data["noises"].as_object().expect("noises"),
        positional,
        &names,
    )
    .expect("graph");
    let (mut exact, mut total) = (0, 0);
    for (name, reference) in functions {
        let id = graph.named(name).expect("parsed");
        let mut local = 0;
        let mut worst = 0.0_f32;
        let mut example = None;
        for (p, v) in blocks.iter().zip(reference.as_array().expect("values")) {
            // A fresh sampler per point, like the uncached reference.
            let got = Sampler::new(&graph).sample(id, p[0], p[1], p[2]);
            let want = bits(v);
            total += 1;
            if got.to_bits() == want.to_bits() {
                exact += 1;
                local += 1;
            } else {
                let d = (got - want).abs();
                if d > worst || d.is_nan() {
                    worst = d;
                    example = Some((*p, got, want));
                }
            }
        }
        if local != blocks.len() {
            println!(
                "function {name}: {local}/{} bit-exact, worst {worst:e} {example:?}",
                blocks.len()
            );
        }
    }
    println!("density functions: {exact}/{total} bit-exact");

    let router = vanadite_world::vanilla::Router::new(seed).expect("router");
    let mut sampler = Sampler::new(&router.graph);
    let mut same = 0;
    for (p, want) in blocks
        .iter()
        .zip(probe["biomes"].as_array().expect("biomes"))
    {
        let got = router.biome(&mut sampler, p[0] >> 2, p[1] >> 2, p[2] >> 2);
        if got == want.as_str().expect("biome") {
            same += 1;
        } else {
            println!("  biome at {p:?}: {got} vs {want}");
        }
    }
    println!("biomes: {same}/{} identical", blocks.len());

    use vanadite_world::vanilla::aquifer::{Aquifer, Fluid, Substance};
    let mut surface = std::collections::HashMap::new();
    let (mut same, mut total, mut columns_exact) = (0, 0, 0);
    for column in probe["columns"].as_array().expect("columns") {
        let (x, z) = (
            column[0].as_i64().expect("coordinate") as i32,
            column[1].as_i64().expect("coordinate") as i32,
        );
        let want = column[2].as_str().expect("column").as_bytes();
        let mut aquifer = Aquifer::new(
            &mut sampler,
            router.aquifers,
            router.aquifer_positional(),
            router.sea_level,
            x >> 4,
            z >> 4,
            &mut surface,
        );
        let mut column_ok = true;
        let mut first_bad = None;
        for (i, y) in (-64..320).enumerate() {
            let density = sampler.sample(router.final_density, x, y, z);
            let got = match aquifer.substance(&mut sampler, x, y, z, density) {
                Substance::Solid => b's',
                Substance::Air => b'a',
                Substance::Fluid(Fluid::Water) => b'w',
                Substance::Fluid(Fluid::Lava) => b'l',
            };
            let w = match want[i] {
                b'?' | b'o' => b's',
                c => c,
            };
            total += 1;
            if got == w {
                same += 1
            } else {
                column_ok = false;
                first_bad.get_or_insert((y, got as char, w as char));
            }
        }
        if column_ok {
            columns_exact += 1
        } else {
            println!("  column {x} {z}: first difference {first_bad:?}");
        }
    }
    let start = std::time::Instant::now();
    let mut surface = std::collections::HashMap::new();
    for c in 0..16 {
        let mut sampler = Sampler::new(&router.graph);
        std::hint::black_box(vanadite_world::vanilla::fill_noise(
            &router,
            &mut sampler,
            c,
            3,
            -64,
            384,
            &mut surface,
        ));
    }
    println!(
        "noise stage: {:.1} ms per chunk",
        start.elapsed().as_secs_f64() * 1000.0 / 16.0
    );
    println!(
        "noise columns: {columns_exact}/{} identical, {same}/{total} blocks",
        probe["columns"].as_array().expect("columns").len()
    );
}
