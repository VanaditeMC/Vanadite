//! Multi-noise biome selection: the six climate values of a position are compared with the
//! parameter boxes of every overworld biome entry, and the closest entry wins.

use serde_json::Value;

/// Number of compared dimensions: temperature, humidity, continentalness, erosion, depth,
/// weirdness and the entry offset.
const DIMS: usize = 7;
/// Most entries or children per tree node.
const FANOUT: usize = 8;

/// Climate values are compared as fixed-point integers.
pub fn quantize(value: f32) -> i64 {
    (value * 10_000.0) as i64
}

#[derive(Debug, Clone, Copy)]
struct Bounds {
    min: [i64; DIMS],
    max: [i64; DIMS],
}

impl Bounds {
    /// Squared distance from `target` to the box (zero inside).
    fn distance(&self, target: &[i64; DIMS]) -> i64 {
        let mut sum = 0_i64;
        for i in 0..DIMS {
            let d = if target[i] < self.min[i] {
                self.min[i] - target[i]
            } else if target[i] > self.max[i] {
                target[i] - self.max[i]
            } else {
                0
            };
            sum += d * d;
        }
        sum
    }

    fn union(&self, other: &Bounds) -> Bounds {
        let mut out = *self;
        for i in 0..DIMS {
            out.min[i] = out.min[i].min(other.min[i]);
            out.max[i] = out.max[i].max(other.max[i]);
        }
        out
    }
}

#[derive(Debug)]
enum Tree {
    Leaf(Vec<usize>),
    Branch(Vec<(Bounds, Tree)>),
}

/// The biome parameter points of a dimension.
#[derive(Debug)]
pub struct BiomeTable {
    entries: Vec<(Bounds, usize)>,
    biomes: Vec<String>,
    tree: (Bounds, Tree),
}

fn span(value: &Value) -> Result<(i64, i64), String> {
    let as_f32 = |v: &Value| {
        v.as_f64()
            .map(|f| f as f32)
            .ok_or("climate value must be a number")
    };
    match value {
        Value::Array(pair) if pair.len() == 2 => {
            Ok((quantize(as_f32(&pair[0])?), quantize(as_f32(&pair[1])?)))
        }
        other => {
            let v = quantize(as_f32(other)?);
            Ok((v, v))
        }
    }
}

impl BiomeTable {
    /// Parses a `biome_parameters` report.
    pub fn parse(json: &Value) -> Result<Self, String> {
        let mut biomes: Vec<String> = Vec::new();
        let mut entries = Vec::new();
        for entry in json["biomes"].as_array().ok_or("no biome entries")? {
            let name = entry["biome"].as_str().ok_or("entry without biome")?;
            let biome = match biomes.iter().position(|b| b == name) {
                Some(i) => i,
                None => {
                    biomes.push(name.to_owned());
                    biomes.len() - 1
                }
            };
            let p = &entry["parameters"];
            let mut bounds = Bounds {
                min: [0; DIMS],
                max: [0; DIMS],
            };
            for (i, key) in [
                "temperature",
                "humidity",
                "continentalness",
                "erosion",
                "depth",
                "weirdness",
                "offset",
            ]
            .iter()
            .enumerate()
            {
                let (min, max) = span(&p[*key]).map_err(|e| format!("{name} {key}: {e}"))?;
                bounds.min[i] = min;
                bounds.max[i] = max;
            }
            entries.push((bounds, biome));
        }
        if entries.is_empty() {
            return Err("no biome entries".into());
        }
        let indices: Vec<usize> = (0..entries.len()).collect();
        let tree = Self::build(&entries, indices);
        Ok(Self {
            entries,
            biomes,
            tree,
        })
    }

    fn bounds_of(entries: &[(Bounds, usize)], indices: &[usize]) -> Bounds {
        indices[1..]
            .iter()
            .fold(entries[indices[0]].0, |b, &i| b.union(&entries[i].0))
    }

    /// Splits entries along their widest dimension until nodes are small.
    fn build(entries: &[(Bounds, usize)], mut indices: Vec<usize>) -> (Bounds, Tree) {
        let bounds = Self::bounds_of(entries, &indices);
        if indices.len() <= FANOUT {
            return (bounds, Tree::Leaf(indices));
        }
        let center = |i: usize, d: usize| entries[i].0.min[d] + entries[i].0.max[d];
        let dim = (0..DIMS)
            .max_by_key(|&d| {
                let (lo, hi) = indices.iter().fold((i64::MAX, i64::MIN), |(lo, hi), &i| {
                    (lo.min(center(i, d)), hi.max(center(i, d)))
                });
                hi - lo
            })
            .unwrap_or(0);
        indices.sort_by_key(|&i| (center(i, dim), i));
        let parts = FANOUT.min(indices.len().div_ceil(FANOUT)).max(2);
        let size = indices.len().div_ceil(parts);
        let children = indices
            .chunks(size)
            .map(|chunk| Self::build(entries, chunk.to_vec()))
            .collect();
        (bounds, Tree::Branch(children))
    }

    /// The closest entry's biome name for quantized climate values (the offset is zero).
    /// Ties go to the entry listed first.
    pub fn find(&self, climate: [i64; 6]) -> &str {
        &self.biomes[self.find_index(climate)]
    }

    /// Like [`Self::find`], as an index into [`Self::biomes`].
    pub fn find_index(&self, climate: [i64; 6]) -> usize {
        let mut target = [0; DIMS];
        target[..6].copy_from_slice(&climate);
        let mut best = (i64::MAX, usize::MAX);
        self.search(&self.tree.1, &target, &mut best);
        self.entries[best.1].1
    }

    fn search(&self, tree: &Tree, target: &[i64; DIMS], best: &mut (i64, usize)) {
        match tree {
            Tree::Leaf(indices) => {
                for &i in indices {
                    let d = self.entries[i].0.distance(target);
                    if (d, i) < *best {
                        *best = (d, i);
                    }
                }
            }
            Tree::Branch(children) => {
                let mut order: Vec<(i64, &Tree)> = children
                    .iter()
                    .map(|(b, t)| (b.distance(target), t))
                    .collect();
                order.sort_by_key(|(d, _)| *d);
                for (d, child) in order {
                    if d > best.0 {
                        break;
                    }
                    self.search(child, target, best);
                }
            }
        }
    }

    /// Every biome name the table can produce.
    pub fn biomes(&self) -> &[String] {
        &self.biomes
    }
}
