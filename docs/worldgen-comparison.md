# Overworld generation compared with the official generator

Vanadite's default overworld generator (`normal`, `crates/vanadite-world/src/overworld.rs`) is an
original design. It uses the vanilla block and biome identifiers, so clients render its worlds
correctly, but **the same seed does not produce the vanilla world**. This page records how far
apart the two are, measured with reproducible tools rather than estimated.

## How the numbers were measured

```text
cargo xtask worldgen-reference 12345
cargo run --release -p vanadite-world --example worldgen_compare -- .mcdata/26.4/worldgen-12345.json
```

`worldgen-reference` runs a small development-time helper (`xtask/java/WorldgenReference.java`)
against the official 26.4 server jar. It starts no server and saves no world. It asks the official
overworld noise generator for 1089 columns on a 128-block grid between −2048 and 2048 on both axes.
For each column it records:

- the topmost terrain block (`OCEAN_FLOOR_WG`),
- the biome just above it,
- the share of open (non-solid) blocks between y −56 and eight blocks below the surface.

It also records the chunk where the official spawn search starts. The output stays in the local
data cache and is not committed. `worldgen_compare` computes the same measures with Vanadite's
generator for the same seed.

Limits of the reference:

- **Caves:** it comes from the noise stage. Its cave figure includes noise caves and aquifers but
  not the later carvers. Vanadite's figure is measured in fully generated chunks.
- **Spawn:** the official spawn is searched within and around the reported chunk, so that block is
  an approximation.
- **Surface:** the surface rules (grass, sand and so on) are not part of the reference. Heights and
  biomes are.

## Results (Minecraft 26.4, 1089 columns per seed)

| Measure | Seed 12345 official | Seed 12345 Vanadite | Seed 1 official | Seed 1 Vanadite |
|---|---|---|---|---|
| Spawn | chunk (6, −2), around (104, −24) | (−88, 68, 120) | chunk (10, 10), around (168, 168) | (104, 64, −56) |
| Mean terrain height | 72.3 | 68.2 | 60.7 | 69.0 |
| Mean absolute height difference | 21.7 blocks | | 18.7 blocks | |
| Highest sampled terrain | 197 | 186 | 162 | 187 |
| Columns below sea level | 34.5 % | 23.0 % | 52.6 % | 25.1 % |
| Same biome | 5.4 % | | 5.3 % | |
| Same category (ocean, river, shore, land) | 48.9 % | | 47.8 % | |
| Distinct biomes in the sample | 45 | 23 | 37 | 23 |
| Open space below the surface | 7.2 % | 8.3 % | 6.5 % | 8.3 % |

Category agreement near 50 % is what unrelated generators produce. Vanadite does not follow the
vanilla layout at all: spawn, coastlines, mountains and biome placement differ everywhere.
Averages such as the overall height and the amount of cave space are of a similar order.

## Structural differences

| Area | Official generator | Vanadite `normal` |
|---|---|---|
| Terrain shape | 3D density functions from the data-driven noise router (continentalness, erosion, peaks and valleys, jaggedness) | 2D height field from its own continental, erosion, hill and ridge noise |
| Biomes | about 54 overworld surface and cave biomes from six climate parameters (biome parameter points) | 27 surface biomes from its own temperature and humidity noise. No cave biomes, mushroom fields, badlands, dark forests, cherry groves, mangroves, meadows, groves or jagged peaks |
| Caves | cheese, spaghetti and noodle noise caves, aquifers, cave and canyon carvers | its own caverns and two tunnel noises with water below sea level; no aquifers, carvers or ravines |
| Ores | data-driven placed features with uniform and trapezoid height ranges, air-exposure discard and large ore veins | a fixed table of blobs with uniform heights (below) and no ore veins |
| Structures | villages, mineshafts, strongholds, monuments, ancient cities and more | none |
| Surface and features | surface rules, lakes, springs, many vegetation features | own grass, sand and snow surface, five tree shapes, flowers and grass |

### Ores

The official values come from the generated `worldgen/placed_feature/ore_*` data: count per chunk
and height range. Vein sizes are defined in code and do not appear in the data report, so they are
not compared. The Vanadite values come from the ore table in `overworld.rs`: tries per chunk, blob
size and uniform height.

| Ore | Official placements per chunk (height distribution) | Vanadite |
|---|---|---|
| Coal | 30 uniform 136..top, 20 trapezoid 0..192 | 20 × 14, 0..192 |
| Iron | 90 trapezoid 80..384, 10 trapezoid −24..56, 10 uniform bottom..72 | 12 × 9, −24..72; 10 × 9, 80..320 in mountains |
| Copper | 16 trapezoid −16..112, plus 16 large in dripstone caves | 8 × 10, −16..112 |
| Gold | 4 trapezoid −64..32, extra lower placements, 50 uniform 32..256 in badlands | 4 × 8, −64..32 |
| Redstone | 4 uniform bottom..15, 8 trapezoid around the bottom | 6 × 7, −64..16 |
| Lapis | 2 trapezoid −32..32, 4 uniform bottom..64 (buried) | 2 × 6, −64..64 |
| Diamond | 7 trapezoid around the bottom, 2 medium −64..−4, large 1 in 9, 4 buried | 4 × 5, −64..16 |
| Emerald | 100 trapezoid −16..480 in mountain biomes | 4 × 1, −16..320 in mountains |

The official triangular ("trapezoid") ranges concentrate ores around a peak height. Vanadite
spreads them evenly. Amounts per chunk are of a similar order for the common ores, but the height
profile differs.

## Protecting existing worlds

The generator name is saved in each VWF world (`level.generator`). A world keeps the generator
it was created with, even if `world.generator` in `vanadite.toml` changes. Any change that alters
the output of an existing generator must ship under a new generator name, with the previous
algorithm kept for existing worlds. Otherwise new chunks would no longer fit the old ones.
Diagnostic additions such as `OverworldGenerator::surface` do not change any output.

## The `vanilla` generator

The `vanilla` generator (`crates/vanadite-world/src/vanilla/`, selected with
`generator = "vanilla"` in `[world]`) is an independently written Rust interpreter for the
generated noise router, noises, biome parameter points and material rules. It has its own
implementations of the random number generators (Xoroshiro128++, MD5 and SHA-256 seeding) and the
noise functions. It covers the noise stage (terrain, noise caves, aquifers), biomes, the surface
rules, eroded badlands pillars and the spawn search.

Plants, ores outside the ore veins and trees come from Vanadite's own feature placement (shared
with `normal`, vanilla biomes mapped to the closest `normal` biome). They are **not**
vanilla-identical. Carvers (canyons and the older cave carvers), frozen-ocean icebergs, the
vanilla features and structures are not generated yet.

Development-time checks against the official 26.4 jar (`cargo xtask noise-probe SEED`, then
`cargo run --release -p vanadite-world --example noise_check -- .mcdata/26.4/noise-probe-SEED.json`):

| Check | Seed 1 (600 points) | Seed 12345 (120 points) |
|---|---|---|
| Noise values bit-identical | 39000 / 39000 | 7800 / 7800 |
| Density function values bit-identical | 18600 / 18600 | 3720 / 3720 |
| Biomes identical | 600 / 600 | 120 / 120 |
| Noise-stage columns identical (air, water, lava, solid) | 24576 / 24576 blocks | 24576 / 24576 blocks |

The column comparison above, run with
`worldgen_compare .mcdata/26.4/worldgen-SEED.json vanilla`:

| Measure | Seed 12345 official | Seed 12345 `vanilla` | Seed 1 official | Seed 1 `vanilla` |
|---|---|---|---|---|
| Spawn | chunk (6, −2), around (104, −24) | (104, 136, −24) | chunk (10, 10), around (168, 168) | (168, 70, 168) |
| Mean terrain height | 72.3 | 71.7 | 60.7 | 60.1 |
| Mean absolute height difference | 0.6 blocks | | 0.6 blocks | |
| Highest sampled terrain | 197 | 197 | 162 | 162 |
| Columns below sea level | 34.5 % | 35.3 % | 52.6 % | 53.2 % |
| Same biome | 99.6 % | | 99.8 % | |
| Open space below the surface | 7.2 % | 7.2 % | 6.5 % | 6.5 % |

The remaining height difference comes from how the topmost block is found: the reference uses
the official `OCEAN_FLOOR_WG` heightmap, `vanilla` searches the final density around the
preliminary surface. The biome differences come from sampling the biome one block above that
height. The surface rules have no automated comparison yet. Tests cover determinism, a dry spawn
and trees across chunk borders. `normal` remains the default for new worlds.
