//! Gradient noise for vanilla world generation: improved Perlin noise evaluated in single
//! precision, its vertically smeared variant, normalised fractal ("normal") noise built from
//! `worldgen/noise` definitions, and the blended terrain noise of `old_blended_noise`.

use serde_json::Value;

use super::random::{Positional, Xoroshiro};

/// The twelve edge gradients of the unit cube, padded to sixteen.
const GRADIENTS: [[f32; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

/// Second octave set frequency factor of normal noise.
const SECOND_SET_FACTOR: f64 = 1.018_126_888_217_522_7;
/// Expected deviation of one Perlin octave.
const OCTAVE_DEVIATION: f64 = 0.270_224_783_124_521_1;
const THIRD: f64 = 0.333_333_333_333_333_3;

pub fn lerp(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}

fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Keeps coordinates in a range where `f64` still has sub-block precision.
fn wrap(x: f64) -> f64 {
    const PERIOD: f64 = 33_554_432.0;
    x - (x / PERIOD + 0.5).floor() * PERIOD
}

fn floor(x: f64) -> i32 {
    x.floor() as i32
}

/// One octave of improved Perlin noise with its own permutation and offset.
#[derive(Debug, Clone)]
pub struct Perlin {
    perm: [u8; 256],
    offset: [f64; 3],
}

impl Perlin {
    pub fn new(random: &mut Xoroshiro) -> Self {
        let offset = [
            random.next_f64() * 256.0,
            random.next_f64() * 256.0,
            random.next_f64() * 256.0,
        ];
        let mut perm: [u8; 256] = std::array::from_fn(|i| i as u8);
        for i in 0..256 {
            let j = i + random.next_bounded(256 - i as u32) as usize;
            perm.swap(i, j);
        }
        Self { perm, offset }
    }

    fn hash(&self, i: i32) -> i32 {
        i32::from(self.perm[(i & 0xFF) as usize])
    }

    fn dot(&self, hash: i32, x: f32, y: f32, z: f32) -> f32 {
        let g = &GRADIENTS[(self.hash(hash) & 15) as usize];
        g[0] * x + g[1] * y + g[2] * z
    }

    /// Noise in the lattice cell `(ix, iy, iz)`: `fx`, `fy`, `fz` feed the gradient products,
    /// `ty` the vertical smoothing.
    #[allow(clippy::too_many_arguments)]
    fn cell(&self, ix: i32, iy: i32, iz: i32, fx: f32, fy: f32, fz: f32, ty: f32) -> f32 {
        let a = self.hash(ix);
        let b = self.hash(ix.wrapping_add(1));
        let aa = self.hash(a.wrapping_add(iy));
        let ab = self.hash(a.wrapping_add(iy).wrapping_add(1));
        let ba = self.hash(b.wrapping_add(iy));
        let bb = self.hash(b.wrapping_add(iy).wrapping_add(1));
        let z1 = iz.wrapping_add(1);
        let (gx, gy, gz) = (fx - 1.0, fy - 1.0, fz - 1.0);
        let n000 = self.dot(aa.wrapping_add(iz), fx, fy, fz);
        let n100 = self.dot(ba.wrapping_add(iz), gx, fy, fz);
        let n010 = self.dot(ab.wrapping_add(iz), fx, gy, fz);
        let n110 = self.dot(bb.wrapping_add(iz), gx, gy, fz);
        let n001 = self.dot(aa.wrapping_add(z1), fx, fy, gz);
        let n101 = self.dot(ba.wrapping_add(z1), gx, fy, gz);
        let n011 = self.dot(ab.wrapping_add(z1), fx, gy, gz);
        let n111 = self.dot(bb.wrapping_add(z1), gx, gy, gz);
        let (sx, sy, sz) = (fade(fx), fade(ty), fade(fz));
        let low = lerp(sy, lerp(sx, n000, n100), lerp(sx, n010, n110));
        let high = lerp(sy, lerp(sx, n001, n101), lerp(sx, n011, n111));
        lerp(sz, low, high)
    }

    fn shifted(&self, x: f64, y: f64, z: f64) -> [f64; 3] {
        [
            wrap(x) + self.offset[0],
            wrap(y) + self.offset[1],
            wrap(z) + self.offset[2],
        ]
    }

    pub fn sample(&self, x: f64, y: f64, z: f64) -> f32 {
        let [x, y, z] = self.shifted(x, y, z);
        let (ix, iy, iz) = (floor(x), floor(y), floor(z));
        let fx = (x - f64::from(ix)) as f32;
        let fy = (y - f64::from(iy)) as f32;
        let fz = (z - f64::from(iz)) as f32;
        self.cell(ix, iy, iz, fx, fy, fz, fy)
    }

    /// Samples with the vertical gradient input snapped to multiples of `smear`, which
    /// stretches features vertically; `y` is the unwrapped input.
    pub fn sample_smeared(&self, x: f64, y: f64, z: f64, smear: f64) -> f32 {
        let original_y = y;
        let [x, y, z] = self.shifted(x, y, z);
        let (ix, iy, iz) = (floor(x), floor(y), floor(z));
        let fx = (x - f64::from(ix)) as f32;
        let fy = y - f64::from(iy);
        let fz = (z - f64::from(iz)) as f32;
        let limit = if original_y >= 0.0 && original_y < fy {
            original_y
        } else {
            fy
        };
        let snapped = f64::from(floor(limit / smear + f64::from(1.0e-7_f32))) * smear;
        self.cell(ix, iy, iz, fx, (fy - snapped) as f32, fz, fy as f32)
    }
}

/// One layer of a fractal sum.
#[derive(Debug, Clone)]
struct Layer {
    perlin: Perlin,
    frequency: f64,
    amplitude: f32,
    /// Vertical smear of this layer; `0` for plain noise.
    smear: f64,
}

/// A sum of scaled Perlin octaves.
#[derive(Debug, Clone, Default)]
pub struct Fractal {
    layers: Vec<Layer>,
}

impl Fractal {
    pub fn sample(&self, x: f64, y: f64, z: f64) -> f32 {
        let mut value = 0.0_f32;
        for layer in &self.layers {
            let (fx, fy, fz) = (
                x * layer.frequency,
                y * layer.frequency,
                z * layer.frequency,
            );
            let noise = if layer.smear == 0.0 {
                layer.perlin.sample(fx, fy, fz)
            } else {
                layer.perlin.sample_smeared(fx, fy, fz, layer.smear)
            };
            value += layer.amplitude * noise;
        }
        value
    }
}

/// A `worldgen/noise` definition.
#[derive(Debug, Clone, PartialEq)]
pub struct NoiseParameters {
    pub base_octave: i32,
    pub base_amplitude: f64,
    pub modifiers: Vec<f64>,
    pub normalize: bool,
}

impl NoiseParameters {
    pub fn parse(json: &Value) -> Result<Self, String> {
        let base_octave = json["base_octave"]
            .as_i64()
            .ok_or("noise without base_octave")? as i32;
        let base_amplitude = json["base_amplitude"]
            .as_f64()
            .ok_or("noise without base_amplitude")?;
        let given: Option<Vec<f64>> = json["amplitude_modifiers"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_f64).collect());
        let count = json["octave_count"]
            .as_u64()
            .map(|c| c as usize)
            .or(given.as_ref().map(Vec::len))
            .unwrap_or(1);
        let modifiers = given.unwrap_or_else(|| vec![1.0; count]);
        if modifiers.len() != count || count == 0 {
            return Err("amplitude_modifiers must have one entry per octave".into());
        }
        let normalize = match &json["normalize"] {
            Value::Null => true,
            Value::Bool(b) => *b,
            other => return Err(format!("unsupported noise normalisation {other}")),
        };
        Ok(Self {
            base_octave,
            base_amplitude,
            modifiers,
            normalize,
        })
    }
}

/// Normalised fractal noise: two octave sets with slightly different frequencies, scaled so
/// that values are roughly normally distributed around zero.
#[derive(Debug, Clone)]
pub struct NormalNoise {
    sum: Fractal,
}

impl NormalNoise {
    /// Instantiates a definition from the source derived for its name.
    pub fn new(random: &mut Xoroshiro, params: &NoiseParameters) -> Self {
        let count = params.modifiers.len() as i32;
        let mut frequency = 2.0_f64.powi(params.base_octave);
        let mut amplitude = if params.normalize {
            params.base_amplitude * 2.0_f64.powi(count - 1) / (2.0_f64.powi(count) - 1.0)
        } else {
            params.base_amplitude
        };
        let mut octaves = Vec::new();
        for (i, modifier) in params.modifiers.iter().enumerate() {
            if *modifier != 0.0 {
                octaves.push((
                    params.base_octave + i as i32,
                    frequency,
                    amplitude * modifier,
                ));
            }
            frequency *= 2.0;
            amplitude *= 0.5;
        }
        let target: f64 = octaves.iter().map(|o| o.2.abs()).sum();
        let variance: f64 = octaves
            .iter()
            .map(|o| (OCTAVE_DEVIATION * o.2.abs()).powi(2))
            .sum();
        let deviation = variance.sqrt();
        let factor = if deviation == 0.0 {
            0.0
        } else {
            target * THIRD / (deviation * 2.0_f64.sqrt())
        };
        let first = random.fork_positional();
        let second = random.fork_positional();
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for (index, frequency, amplitude) in octaves {
            let name = format!("octave_{index}");
            let amplitude = (factor * amplitude) as f32;
            for (source, scale) in [(&first, 1.0), (&second, SECOND_SET_FACTOR)] {
                layers.push(Layer {
                    perlin: Perlin::new(&mut source.from_name(&name)),
                    frequency: frequency * scale,
                    amplitude,
                    smear: 0.0,
                });
            }
        }
        Self {
            sum: Fractal { layers },
        }
    }

    /// The noise registered under `name` for a world.
    pub fn named(positional: &Positional, name: &str, params: &NoiseParameters) -> Self {
        Self::new(&mut positional.from_name(name), params)
    }

    pub fn sample(&self, x: f64, y: f64, z: f64) -> f32 {
        self.sum.sample(x, y, z)
    }
}

/// `old_blended_noise`: two limit noises blended by a main noise, all vertically smeared.
#[derive(Debug, Clone)]
pub struct BlendedNoise {
    min_limit: Fractal,
    max_limit: Fractal,
    main: Fractal,
    xz: f64,
    y: f64,
    main_xz: f64,
    main_y: f64,
}

impl BlendedNoise {
    pub fn parse(json: &Value, positional: &Positional) -> Result<Self, String> {
        let field = |name: &str| {
            json[name]
                .as_f64()
                .ok_or_else(|| format!("old_blended_noise without {name}"))
        };
        let xz = 684.412 * field("xz_scale")?;
        let y = 684.412 * field("y_scale")?;
        let limit_smear = y * field("smear_scale_multiplier")?;
        let y_factor = field("y_factor")?;
        let main_smear = limit_smear / y_factor;
        let mut random = positional.from_name("minecraft:terrain");
        let limit_factor = f64::from(0.999_984_74_f32);
        let min_limit = Self::fractal(&mut random, 16, limit_smear, limit_factor);
        let max_limit = Self::fractal(&mut random, 16, limit_smear, limit_factor);
        let main = Self::fractal(&mut random, 8, main_smear, 12.75);
        Ok(Self {
            min_limit,
            max_limit,
            main,
            xz,
            y,
            main_xz: xz / field("xz_factor")?,
            main_y: y / y_factor,
        })
    }

    /// `octaves` smeared octaves at halving frequencies and doubling amplitudes, summing to
    /// `value_factor` at most.
    fn fractal(random: &mut Xoroshiro, octaves: i32, smear: f64, value_factor: f64) -> Fractal {
        let mut frequency = 1.0;
        let mut amplitude = value_factor / (2.0_f64.powi(octaves) - 1.0);
        let layers = (0..octaves)
            .map(|_| {
                let layer = Layer {
                    perlin: Perlin::new(random),
                    frequency,
                    amplitude: amplitude as f32,
                    smear: smear * frequency,
                };
                frequency /= 2.0;
                amplitude *= 2.0;
                layer
            })
            .collect();
        Fractal { layers }
    }

    pub fn sample(&self, x: i32, y: i32, z: i32) -> f32 {
        let (x, y, z) = (f64::from(x), f64::from(y), f64::from(z));
        let alpha = (self
            .main
            .sample(x * self.main_xz, y * self.main_y, z * self.main_xz)
            + 0.5)
            .clamp(0.0, 1.0);
        let (lx, ly, lz) = (x * self.xz, y * self.y, z * self.xz);
        if alpha == 0.0 {
            self.min_limit.sample(lx, ly, lz)
        } else if alpha == 1.0 {
            self.max_limit.sample(lx, ly, lz)
        } else {
            lerp(
                alpha,
                self.min_limit.sample(lx, ly, lz),
                self.max_limit.sample(lx, ly, lz),
            )
        }
    }
}
