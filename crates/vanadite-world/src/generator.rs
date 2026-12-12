//! World generators. Generation is a pure function of seed and chunk position, so chunks can be
//! generated on any worker thread in parallel without coordination.
//!
//! The terrain generator is Vanadite's own simple height-field generator. It is *not* the vanilla
//! noise router; vanilla-identical generation is a later milestone (see COMPATIBILITY.md).

use vanadite_data::{BlockState, default_state};

use crate::chunk::{Chunk, ChunkPos};

/// Generates chunk columns. Implementations must be deterministic and thread-safe.
pub trait WorldGenerator: Send + Sync {
    fn generate(&self, pos: ChunkPos) -> Chunk;
    /// A safe spawn height (y of the first air block) at the given column.
    fn spawn_height(&self, x: i32, z: i32) -> i32;
    /// A suitable world spawn: x, the y of the first free block, z.
    fn find_spawn(&self) -> (i32, i32, i32) {
        (0, self.spawn_height(0, 0), 0)
    }
}

/// Dimension geometry shared by generators.
#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub min_y: i32,
    pub height: i32,
    pub sea_level: i32,
    pub biome: u32,
}

/// Classic superflat: bedrock, two dirt, grass.
#[derive(Debug)]
pub struct FlatGenerator {
    geometry: Geometry,
    layers: Vec<BlockState>,
}

impl FlatGenerator {
    pub fn new(geometry: Geometry) -> Self {
        let layers = vec![
            default_state("minecraft:bedrock"),
            default_state("minecraft:dirt"),
            default_state("minecraft:dirt"),
            default_state("minecraft:grass_block"),
        ];
        Self { geometry, layers }
    }
}

impl WorldGenerator for FlatGenerator {
    fn generate(&self, pos: ChunkPos) -> Chunk {
        let g = self.geometry;
        let mut chunk = Chunk::empty(pos, g.min_y, g.height, g.biome);
        for (i, &state) in self.layers.iter().enumerate() {
            for z in 0..16 {
                for x in 0..16 {
                    chunk.set_block(x, g.min_y + i as i32, z, state);
                }
            }
        }
        chunk
    }

    fn spawn_height(&self, _x: i32, _z: i32) -> i32 {
        self.geometry.min_y + self.layers.len() as i32
    }
}

/// Rolling hills with oceans and beaches from layered gradient noise.
#[derive(Debug)]
pub struct TerrainGenerator {
    geometry: Geometry,
    continental: Noise2d,
    hills: Noise2d,
    detail: Noise2d,
    states: TerrainStates,
}

#[derive(Debug)]
struct TerrainStates {
    bedrock: BlockState,
    deepslate: BlockState,
    stone: BlockState,
    dirt: BlockState,
    grass: BlockState,
    sand: BlockState,
    gravel: BlockState,
    water: BlockState,
}

impl TerrainGenerator {
    pub fn new(seed: i64, geometry: Geometry) -> Self {
        let s = seed as u64;
        Self {
            geometry,
            continental: Noise2d::new(s ^ 0x5a17_c0de),
            hills: Noise2d::new(s.wrapping_mul(31).wrapping_add(0x4111)),
            detail: Noise2d::new(s.rotate_left(17) ^ 0x00d3_7a11),
            states: TerrainStates {
                bedrock: default_state("minecraft:bedrock"),
                deepslate: default_state("minecraft:deepslate"),
                stone: default_state("minecraft:stone"),
                dirt: default_state("minecraft:dirt"),
                grass: default_state("minecraft:grass_block"),
                sand: default_state("minecraft:sand"),
                gravel: default_state("minecraft:gravel"),
                water: default_state("minecraft:water"),
            },
        }
    }

    /// Height of the topmost solid block in a column.
    pub fn surface(&self, x: i32, z: i32) -> i32 {
        let (fx, fz) = (f64::from(x), f64::from(z));
        let continent = self.continental.fbm(fx / 512.0, fz / 512.0, 3); // -1..1
        let hills = self.hills.fbm(fx / 128.0, fz / 128.0, 4);
        let detail = self.detail.fbm(fx / 24.0, fz / 24.0, 2);
        let base = f64::from(self.geometry.sea_level) + continent * 28.0;
        let hill_scale = ((continent + 0.2).max(0.0) * 1.6).min(1.0);
        (base + hills * 22.0 * hill_scale + detail * 2.5).round() as i32
    }
}

impl WorldGenerator for TerrainGenerator {
    fn generate(&self, pos: ChunkPos) -> Chunk {
        let g = self.geometry;
        let st = &self.states;
        let mut chunk = Chunk::empty(pos, g.min_y, g.height, g.biome);
        let max_y = g.min_y + g.height - 1;
        for lz in 0..16 {
            for lx in 0..16 {
                let (wx, wz) = (pos.x * 16 + lx, pos.z * 16 + lz);
                let surface = self.surface(wx, wz).clamp(g.min_y + 5, max_y - 1);
                let underwater = surface < g.sea_level - 1;
                let beach = (g.sea_level - 2..=g.sea_level + 1).contains(&surface);
                for y in g.min_y..=surface {
                    let state = if y == g.min_y
                        || (y < g.min_y + 4 && hash3(wx, y, wz).is_multiple_of(4))
                    {
                        st.bedrock
                    } else if y < 0 {
                        st.deepslate
                    } else if y < surface - 3 {
                        st.stone
                    } else if underwater {
                        if surface < g.sea_level - 12 {
                            st.gravel
                        } else {
                            st.sand
                        }
                    } else if beach {
                        st.sand
                    } else if y == surface {
                        st.grass
                    } else {
                        st.dirt
                    };
                    chunk.set_block(lx, y, lz, state);
                }
                for y in surface + 1..g.sea_level {
                    chunk.set_block(lx, y, lz, st.water);
                }
            }
        }
        chunk
    }

    fn spawn_height(&self, x: i32, z: i32) -> i32 {
        (self.surface(x, z) + 1).max(self.geometry.sea_level)
    }
}

pub(crate) fn hash3(x: i32, y: i32, z: i32) -> u64 {
    let mut h = (x as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (y as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
        ^ (z as u64).wrapping_mul(0x1656_67b1_9e37_79f9);
    h ^= h >> 31;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^ (h >> 29)
}

/// 2D gradient (Perlin-style) noise with a seeded permutation table.
#[derive(Debug, Clone)]
pub struct Noise2d {
    perm: [u8; 512],
}

impl Noise2d {
    pub fn new(seed: u64) -> Self {
        let mut p: [u8; 256] = std::array::from_fn(|i| i as u8);
        let mut state = seed ^ 0x2545_f491_4f6c_dd1d;
        for i in (1..256).rev() {
            // splitmix64
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            p.swap(i, (z % (i as u64 + 1)) as usize);
        }
        let mut perm = [0u8; 512];
        for i in 0..512 {
            perm[i] = p[i & 255];
        }
        Self { perm }
    }

    fn grad(hash: u8, x: f64, y: f64) -> f64 {
        match hash & 7 {
            0 => x + y,
            1 => -x + y,
            2 => x - y,
            3 => -x - y,
            4 => x,
            5 => -x,
            6 => y,
            _ => -y,
        }
    }

    /// Noise in roughly -1..1.
    pub fn sample(&self, x: f64, y: f64) -> f64 {
        let (xf, yf) = (x.floor(), y.floor());
        let (xi, yi) = ((xf as i64 & 255) as usize, (yf as i64 & 255) as usize);
        let (dx, dy) = (x - xf, y - yf);
        let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let (u, v) = (fade(dx), fade(dy));
        let p = &self.perm;
        let aa = p[p[xi] as usize + yi];
        let ab = p[p[xi] as usize + yi + 1];
        let ba = p[p[xi + 1] as usize + yi];
        let bb = p[p[xi + 1] as usize + yi + 1];
        let lerp = |a: f64, b: f64, t: f64| a + t * (b - a);
        let x1 = lerp(Self::grad(aa, dx, dy), Self::grad(ba, dx - 1.0, dy), u);
        let x2 = lerp(
            Self::grad(ab, dx, dy - 1.0),
            Self::grad(bb, dx - 1.0, dy - 1.0),
            u,
        );
        (lerp(x1, x2, v) * 0.7).clamp(-1.0, 1.0)
    }

    /// Fractal sum of `octaves` octaves, normalized to about -1..1.
    pub fn fbm(&self, x: f64, y: f64, octaves: u32) -> f64 {
        let (mut sum, mut amp, mut freq, mut norm) = (0.0, 1.0, 1.0, 0.0);
        for o in 0..octaves {
            let off = f64::from(o) * 17.31;
            sum += self.sample(x * freq + off, y * freq - off) * amp;
            norm += amp;
            amp *= 0.5;
            freq *= 2.0;
        }
        sum / norm
    }
}

/// 3D gradient (Perlin-style) noise with a seeded permutation table.
#[derive(Debug, Clone)]
pub struct Noise3d {
    perm: [u8; 512],
}

impl Noise3d {
    pub fn new(seed: u64) -> Self {
        Self {
            perm: Noise2d::new(seed).perm,
        }
    }

    fn grad(hash: u8, x: f64, y: f64, z: f64) -> f64 {
        // The twelve cube edge directions (four repeated to fill 16 entries).
        match hash & 15 {
            0 | 12 => x + y,
            1 | 14 => -x + y,
            2 => x - y,
            3 => -x - y,
            4 => x + z,
            5 => -x + z,
            6 => x - z,
            7 => -x - z,
            8 => y + z,
            9 | 13 => -y + z,
            10 => y - z,
            _ => -y - z,
        }
    }

    /// Noise in roughly -1..1.
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f64 {
        let (xf, yf, zf) = (x.floor(), y.floor(), z.floor());
        let xi = (xf as i64 & 255) as usize;
        let yi = (yf as i64 & 255) as usize;
        let zi = (zf as i64 & 255) as usize;
        let (dx, dy, dz) = (x - xf, y - yf, z - zf);
        let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let (u, v, w) = (fade(dx), fade(dy), fade(dz));
        let p = &self.perm;
        let a = p[xi] as usize + yi;
        let b = p[xi + 1] as usize + yi;
        let (aa, ab) = (p[a] as usize + zi, p[a + 1] as usize + zi);
        let (ba, bb) = (p[b] as usize + zi, p[b + 1] as usize + zi);
        let lerp = |a: f64, b: f64, t: f64| a + t * (b - a);
        let g = |h: usize, x: f64, y: f64, z: f64| Self::grad(p[h], x, y, z);
        let x1 = lerp(g(aa, dx, dy, dz), g(ba, dx - 1.0, dy, dz), u);
        let x2 = lerp(g(ab, dx, dy - 1.0, dz), g(bb, dx - 1.0, dy - 1.0, dz), u);
        let x3 = lerp(
            g(aa + 1, dx, dy, dz - 1.0),
            g(ba + 1, dx - 1.0, dy, dz - 1.0),
            u,
        );
        let x4 = lerp(
            g(ab + 1, dx, dy - 1.0, dz - 1.0),
            g(bb + 1, dx - 1.0, dy - 1.0, dz - 1.0),
            u,
        );
        lerp(lerp(x1, x2, v), lerp(x3, x4, v), w).clamp(-1.0, 1.0)
    }

    /// Fractal sum of `octaves` octaves, normalized to about -1..1.
    pub fn fbm(&self, x: f64, y: f64, z: f64, octaves: u32) -> f64 {
        let (mut sum, mut amp, mut freq, mut norm) = (0.0, 1.0, 1.0, 0.0);
        for o in 0..octaves {
            let off = f64::from(o) * 19.19;
            sum += self.sample(x * freq + off, y * freq, z * freq - off) * amp;
            norm += amp;
            amp *= 0.5;
            freq *= 2.0;
        }
        sum / norm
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
    fn generation_is_deterministic() {
        let a = TerrainGenerator::new(42, geometry());
        let b = TerrainGenerator::new(42, geometry());
        let c = TerrainGenerator::new(43, geometry());
        let pos = ChunkPos::new(5, -9);
        assert_eq!(a.generate(pos), b.generate(pos));
        assert_ne!(a.generate(pos), c.generate(pos));
    }

    #[test]
    fn terrain_has_bedrock_floor_and_spawnable_surface() {
        let g = TerrainGenerator::new(7, geometry());
        let chunk = g.generate(ChunkPos::new(0, 0));
        assert_eq!(chunk.block(0, -64, 0), default_state("minecraft:bedrock"));
        let y = g.spawn_height(8, 8);
        assert!(
            chunk.block(8, y, 8).is_air()
                || chunk.block(8, y, 8) == default_state("minecraft:water")
        );
        assert!(!chunk.block(8, y - 1, 8).is_air());
    }

    #[test]
    fn noise_is_bounded() {
        let n = Noise2d::new(1);
        for i in 0..10_000 {
            let v = n.fbm(f64::from(i) * 0.37, f64::from(i) * -0.11, 4);
            assert!((-1.0..=1.0).contains(&v));
        }
    }
}
