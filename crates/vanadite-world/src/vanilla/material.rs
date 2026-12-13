//! The material rules of the surface stage (`worldgen/material_rule`): bedrock, ore veins,
//! biome surfaces, deepslate and stone for every solid block, chosen top down per column.

use serde_json::Value;
use vanadite_data::{BlockState, default_state};

use super::density::{Graph, NodeId, Sampler};
use super::noise::{NoiseParameters, NormalNoise};
use super::random::{Positional, Xoroshiro};

#[derive(Debug)]
enum Condition {
    Biome(Vec<usize>),
    NoiseThreshold {
        noise: usize,
        min: f64,
        max: f64,
        three_d: bool,
    },
    VerticalGradient {
        true_at: i32,
        false_at: i32,
        random: Positional,
    },
    YAbove {
        anchor: i32,
        multiplier: i32,
        add_stone_depth: bool,
    },
    Water {
        offset: i32,
        multiplier: i32,
        add_stone_depth: bool,
    },
    StoneDepth {
        offset: i32,
        add_surface_depth: bool,
        secondary_range: i32,
        ceiling: bool,
    },
    Not(Box<Condition>),
    Hole,
    Steep,
    AbovePreliminarySurface,
}

#[derive(Debug)]
enum Rule {
    Sequence(Vec<Rule>),
    Condition(Condition, Box<Rule>),
    Block(BlockState),
    Bandlands,
    OreVein {
        density: NodeId,
        richness: NodeId,
        gap: NodeId,
        ore: BlockState,
        raw_ore: BlockState,
        raw_chance: f32,
        filler: BlockState,
    },
}

/// Everything a rule may ask about the block being decided.
#[allow(missing_debug_implementations)]
pub struct Context<'s, 'g> {
    pub sampler: &'s mut Sampler<'g>,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    /// Solid blocks from here up to the next open block above, this one included.
    pub stone_depth_above: i32,
    /// Solid blocks from here down to the next open block below, this one included.
    pub stone_depth_below: i32,
    /// One above the top of the fluid directly above the solid run, if any.
    pub fluid_height: Option<i32>,
    pub run_depth: i32,
    pub secondary_depth: f32,
    pub surface_min_y: i32,
    pub steep: bool,
    /// The (zoomed) biome of a block, as an index into the biome names given to
    /// [`Materials::parse`].
    pub biome: &'s dyn Fn(i32, i32, i32) -> usize,
}

/// The parsed material rules of a dimension.
#[derive(Debug)]
pub struct Materials {
    rule: Rule,
    noises: Vec<(String, NormalNoise)>,
    min_y: i32,
    height: i32,
    ore_random: Positional,
    bands: [BlockState; 192],
    band_offset: NormalNoise,
    surface_noise: NormalNoise,
    secondary_noise: NormalNoise,
    root: Positional,
    pub pillar: NormalNoise,
    pub pillar_roof: NormalNoise,
    pub pillar_surface: NormalNoise,
}

fn int(value: &Value, what: &str) -> Result<i32, String> {
    value
        .as_i64()
        .map(|v| v as i32)
        .ok_or_else(|| format!("{what} must be an integer"))
}

fn state(name: &Value) -> Result<BlockState, String> {
    let name = name.as_str().ok_or("result_state must be a block name")?;
    let state = default_state(name);
    if name != "minecraft:air" && state.is_air() {
        return Err(format!("unknown block {name}"));
    }
    Ok(state)
}

struct Parser<'a> {
    data: &'a Value,
    biomes: &'a [String],
    graph: &'a mut Graph,
    positional: Positional,
    noises: Vec<(String, NormalNoise)>,
    min_y: i32,
    height: i32,
}

impl Parser<'_> {
    fn anchor(&self, json: &Value) -> Result<i32, String> {
        if let Some(y) = json.get("absolute") {
            int(y, "absolute")
        } else if let Some(y) = json.get("above_bottom") {
            Ok(self.min_y + int(y, "above_bottom")?)
        } else if let Some(y) = json.get("below_top") {
            Ok(self.min_y + self.height - 1 - int(y, "below_top")?)
        } else {
            Err(format!("unknown vertical anchor {json}"))
        }
    }

    fn noise(&mut self, name: &Value) -> Result<usize, String> {
        let name = name.as_str().ok_or("noise must be a name")?;
        if let Some(i) = self.noises.iter().position(|(n, _)| n == name) {
            return Ok(i);
        }
        let params = NoiseParameters::parse(&self.data["noises"][name])
            .map_err(|e| format!("noise {name}: {e}"))?;
        self.noises.push((
            name.to_owned(),
            NormalNoise::named(&self.positional, name, &params),
        ));
        Ok(self.noises.len() - 1)
    }

    fn function(&mut self, json: &Value) -> Result<NodeId, String> {
        let functions = self.data["density_functions"]
            .as_object()
            .ok_or("no density functions")?;
        let noises = self.data["noises"].as_object().ok_or("no noises")?;
        self.graph.add(json, functions, noises, self.positional)
    }

    fn condition(&mut self, json: &Value) -> Result<Condition, String> {
        let json = match json {
            Value::String(name) => &self.data["material_conditions"][name.as_str()],
            other => other,
        };
        let kind = json["type"].as_str().ok_or("condition without type")?;
        Ok(match kind.strip_prefix("minecraft:").unwrap_or(kind) {
            "biome" => {
                let names: Vec<&str> = match &json["biome_is"] {
                    Value::String(b) => vec![b.as_str()],
                    Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
                    other => return Err(format!("biome_is must name biomes, got {other}")),
                };
                // Biomes this dimension cannot produce never match.
                Condition::Biome(
                    names
                        .iter()
                        .filter_map(|n| self.biomes.iter().position(|b| b == n))
                        .collect(),
                )
            }
            "noise_threshold" => Condition::NoiseThreshold {
                noise: self.noise(&json["noise"])?,
                min: json["min_threshold"].as_f64().ok_or("min_threshold")?,
                max: json["max_threshold"].as_f64().ok_or("max_threshold")?,
                three_d: json["is_3d"].as_bool().unwrap_or(false),
            },
            "vertical_gradient" => {
                let name = json["random_name"].as_str().ok_or("random_name")?;
                Condition::VerticalGradient {
                    true_at: self.anchor(&json["true_at_and_below"])?,
                    false_at: self.anchor(&json["false_at_and_above"])?,
                    random: self.positional.from_name(name).fork_positional(),
                }
            }
            "y_above" => Condition::YAbove {
                anchor: self.anchor(&json["anchor"])?,
                multiplier: int(
                    &json["surface_depth_multiplier"],
                    "surface_depth_multiplier",
                )?,
                add_stone_depth: json["add_stone_depth"].as_bool().unwrap_or(false),
            },
            "water" => Condition::Water {
                offset: int(&json["offset"], "offset")?,
                multiplier: int(
                    &json["surface_depth_multiplier"],
                    "surface_depth_multiplier",
                )?,
                add_stone_depth: json["add_stone_depth"].as_bool().unwrap_or(false),
            },
            "stone_depth" => Condition::StoneDepth {
                offset: int(&json["offset"], "offset")?,
                add_surface_depth: json["add_surface_depth"].as_bool().unwrap_or(false),
                secondary_range: int(&json["secondary_depth_range"], "secondary_depth_range")?,
                ceiling: match json["surface_type"].as_str() {
                    Some("ceiling") => true,
                    Some("floor") => false,
                    other => return Err(format!("unknown surface_type {other:?}")),
                },
            },
            "not" => Condition::Not(Box::new(self.condition(&json["invert"])?)),
            "hole" => Condition::Hole,
            "steep" => Condition::Steep,
            "above_preliminary_surface" => Condition::AbovePreliminarySurface,
            other => return Err(format!("unsupported material condition {other}")),
        })
    }

    fn rule(&mut self, json: &Value) -> Result<Rule, String> {
        let json = match json {
            Value::String(name) => {
                let rule = &self.data["material_rules"][name.as_str()];
                if rule.is_null() {
                    return Err(format!("unknown material rule {name}"));
                }
                return self.rule(rule).map_err(|e| format!("{name}: {e}"));
            }
            other => other,
        };
        let kind = json["type"].as_str().ok_or("rule without type")?;
        Ok(match kind.strip_prefix("minecraft:").unwrap_or(kind) {
            "sequence" => Rule::Sequence(
                json["sequence"]
                    .as_array()
                    .ok_or("sequence without rules")?
                    .iter()
                    .map(|r| self.rule(r))
                    .collect::<Result<_, _>>()?,
            ),
            "condition" => Rule::Condition(
                self.condition(&json["if_true"])?,
                Box::new(self.rule(&json["then_run"])?),
            ),
            "block" => Rule::Block(state(&json["result_state"])?),
            "bandlands" => Rule::Bandlands,
            "ore_vein" => Rule::OreVein {
                density: self.function(&json["density"])?,
                richness: self.function(&json["richness"])?,
                gap: self.function(&json["filler_gap"])?,
                ore: state(&json["ore_block"])?,
                raw_ore: state(&json["raw_ore_block"])?,
                raw_chance: json["raw_ore_chance"].as_f64().ok_or("raw_ore_chance")? as f32,
                filler: state(&json["filler_block"])?,
            },
            other => return Err(format!("unsupported material rule {other}")),
        })
    }
}

/// The 192 terracotta bands of badlands, from the world's `minecraft:clay_bands` source.
fn terracotta_bands(random: &mut Xoroshiro) -> [BlockState; 192] {
    let terracotta = default_state("minecraft:terracotta");
    let mut bands = [terracotta; 192];
    let between =
        |random: &mut Xoroshiro, min: u32, max: u32| min + random.next_bounded(max - min + 1);
    let mut i = 0;
    while i < bands.len() {
        i += random.next_bounded(5) as usize + 1;
        if i < bands.len() {
            bands[i] = default_state("minecraft:orange_terracotta");
        }
        i += 1;
    }
    for (min_width, color) in [
        (1, "minecraft:yellow_terracotta"),
        (2, "minecraft:brown_terracotta"),
        (1, "minecraft:red_terracotta"),
    ] {
        let state = default_state(color);
        for _ in 0..between(random, 6, 15) {
            let width = min_width + random.next_bounded(3) as usize;
            let start = random.next_bounded(bands.len() as u32) as usize;
            for band in bands.iter_mut().skip(start).take(width) {
                *band = state;
            }
        }
    }
    let white = default_state("minecraft:white_terracotta");
    let light_gray = default_state("minecraft:light_gray_terracotta");
    let count = between(random, 9, 15);
    let mut index = 0;
    let mut placed = 0;
    while placed < count && index < bands.len() {
        bands[index] = white;
        if index > 1 && random.next_bool() {
            bands[index - 1] = light_gray;
        }
        if index + 1 < bands.len() && random.next_bool() {
            bands[index + 1] = light_gray;
        }
        index += random.next_bounded(16) as usize + 4;
        placed += 1;
    }
    bands
}

impl Materials {
    /// Parses the rule `name` with its functions added to `graph`.
    pub fn parse(
        data: &Value,
        name: &str,
        biomes: &[String],
        graph: &mut Graph,
        positional: Positional,
        min_y: i32,
        height: i32,
    ) -> Result<Self, String> {
        let mut parser = Parser {
            data,
            biomes,
            graph,
            positional,
            noises: Vec::new(),
            min_y,
            height,
        };
        let rule = parser.rule(&Value::String(name.to_owned()))?;
        let named = |noise: &str| -> Result<NormalNoise, String> {
            let params = NoiseParameters::parse(&data["noises"][noise])
                .map_err(|e| format!("noise {noise}: {e}"))?;
            Ok(NormalNoise::named(&positional, noise, &params))
        };
        Ok(Self {
            rule,
            noises: parser.noises,
            min_y,
            height,
            ore_random: positional.from_name("minecraft:ore").fork_positional(),
            bands: terracotta_bands(&mut positional.from_name("minecraft:clay_bands")),
            band_offset: named("minecraft:clay_bands_offset")?,
            surface_noise: named("minecraft:surface")?,
            secondary_noise: named("minecraft:surface_secondary")?,
            root: positional,
            pillar: named("minecraft:badlands_pillar")?,
            pillar_roof: named("minecraft:badlands_pillar_roof")?,
            pillar_surface: named("minecraft:badlands_surface")?,
        })
    }

    /// The surface depth of a column.
    pub fn run_depth(&self, x: i32, z: i32) -> i32 {
        let noise = f64::from(self.surface_noise.sample(f64::from(x), 0.0, f64::from(z)));
        let jitter = self.root.at(x, 0, z).next_f64();
        (noise * 2.75 + 3.0 + jitter * 0.25) as i32
    }

    pub fn secondary_depth(&self, x: i32, z: i32) -> f32 {
        self.secondary_noise.sample(f64::from(x), 0.0, f64::from(z))
    }

    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// The block for a solid position.
    pub fn apply(&self, ctx: &mut Context) -> Option<BlockState> {
        self.run(&self.rule, ctx)
    }

    fn run(&self, rule: &Rule, ctx: &mut Context) -> Option<BlockState> {
        match rule {
            Rule::Sequence(rules) => rules.iter().find_map(|r| self.run(r, ctx)),
            Rule::Condition(condition, then) => {
                if self.test(condition, ctx) {
                    self.run(then, ctx)
                } else {
                    None
                }
            }
            Rule::Block(state) => Some(*state),
            Rule::Bandlands => {
                let offset = (self
                    .band_offset
                    .sample(f64::from(ctx.x), 0.0, f64::from(ctx.z))
                    * 4.0)
                    .round() as i32;
                Some(self.bands[(ctx.y + offset).rem_euclid(192) as usize])
            }
            Rule::OreVein {
                density,
                richness,
                gap,
                ore,
                raw_ore,
                raw_chance,
                filler,
            } => {
                let (x, y, z) = (ctx.x, ctx.y, ctx.z);
                let density = ctx.sampler.sample(*density, x, y, z);
                if density <= 0.0 {
                    return None;
                }
                let mut random = self.ore_random.at(x, y, z);
                if random.next_f32() > density {
                    return None;
                }
                let richness = ctx.sampler.sample(*richness, x, y, z);
                if random.next_f32() < richness && ctx.sampler.sample(*gap, x, y, z) < 0.0 {
                    Some(if random.next_f32() < *raw_chance {
                        *raw_ore
                    } else {
                        *ore
                    })
                } else {
                    Some(*filler)
                }
            }
        }
    }

    fn test(&self, condition: &Condition, ctx: &mut Context) -> bool {
        match condition {
            Condition::Biome(biomes) => {
                let biome = (ctx.biome)(ctx.x, ctx.y, ctx.z);
                biomes.contains(&biome)
            }
            Condition::NoiseThreshold {
                noise,
                min,
                max,
                three_d,
            } => {
                let y = if *three_d { f64::from(ctx.y) } else { 0.0 };
                let v = f64::from(self.noises[*noise].1.sample(
                    f64::from(ctx.x),
                    y,
                    f64::from(ctx.z),
                ));
                v >= *min && v <= *max
            }
            Condition::VerticalGradient {
                true_at,
                false_at,
                random,
            } => {
                if ctx.y <= *true_at {
                    return true;
                }
                if ctx.y >= *false_at {
                    return false;
                }
                let chance = 1.0 - (ctx.y - true_at) as f32 / (false_at - true_at) as f32;
                random.at(ctx.x, ctx.y, ctx.z).next_f32() < chance
            }
            Condition::YAbove {
                anchor,
                multiplier,
                add_stone_depth,
            } => {
                let stone = if *add_stone_depth {
                    ctx.stone_depth_above
                } else {
                    0
                };
                ctx.y + stone >= anchor + ctx.run_depth * multiplier
            }
            Condition::Water {
                offset,
                multiplier,
                add_stone_depth,
            } => match ctx.fluid_height {
                None => true,
                Some(height) => {
                    let stone = if *add_stone_depth {
                        ctx.stone_depth_above
                    } else {
                        0
                    };
                    ctx.y + stone >= height + offset + ctx.run_depth * multiplier
                }
            },
            Condition::StoneDepth {
                offset,
                add_surface_depth,
                secondary_range,
                ceiling,
            } => {
                let depth = if *ceiling {
                    ctx.stone_depth_below
                } else {
                    ctx.stone_depth_above
                };
                let surface = if *add_surface_depth { ctx.run_depth } else { 0 };
                let secondary = if *secondary_range == 0 {
                    0
                } else {
                    ((f64::from(ctx.secondary_depth) + 1.0) / 2.0 * f64::from(*secondary_range))
                        as i32
                };
                depth <= 1 + offset + surface + secondary
            }
            Condition::Not(inner) => !self.test(inner, ctx),
            Condition::Hole => ctx.run_depth <= 0,
            Condition::Steep => ctx.steep,
            Condition::AbovePreliminarySurface => ctx.y >= ctx.surface_min_y,
        }
    }
}
