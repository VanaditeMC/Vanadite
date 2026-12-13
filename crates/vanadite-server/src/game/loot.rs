//! Evaluates block loot tables from the data pack (the 26.4 format with `modifier` lists and
//! predicate references).

use super::player::{Item, item_name};
use serde_json::Value;
use vanadite_data::BlockState;
use vanadite_data::gameplay::{block_loot, predicate};

/// What a block was broken with.
#[derive(Debug, Clone, Copy)]
pub struct LootContext {
    pub block: BlockState,
    pub tool: Option<Item>,
}

/// A small, fast random number generator (SplitMix64) for loot and other game randomness.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Uniform in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Item stacks dropped by breaking `ctx.block`: (item name, count).
pub fn block_drops(ctx: &LootContext, rng: &mut Rng) -> Vec<(String, i32)> {
    let Some(table) = block_loot(ctx.block.block().name) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for pool in table["pools"].as_array().into_iter().flatten() {
        if !conditions(&pool["condition"], ctx, rng) {
            continue;
        }
        let rolls = number(&pool["rolls"], rng).round().max(0.0) as i32;
        for _ in 0..rolls {
            let mut stacks = Vec::new();
            for entry in pool["entries"].as_array().into_iter().flatten() {
                expand(entry, ctx, rng, &mut stacks);
            }
            for (item, mut count) in stacks {
                count = modifiers(&pool["modifier"], ctx, rng, count);
                count = modifiers(&table["modifier"], ctx, rng, count);
                if count > 0 && item != "minecraft:air" {
                    out.push((item, count));
                }
            }
        }
    }
    out
}

/// Adds the stacks an entry produces; returns whether the entry applied (for alternatives).
fn expand(entry: &Value, ctx: &LootContext, rng: &mut Rng, out: &mut Vec<(String, i32)>) -> bool {
    if !conditions(&entry["condition"], ctx, rng) {
        return false;
    }
    let children = entry["children"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    match entry["type"].as_str().unwrap_or("") {
        "minecraft:item" => {
            let Some(name) = entry["name"].as_str() else {
                return false;
            };
            let count = modifiers(&entry["modifier"], ctx, rng, 1);
            out.push((name.to_string(), count));
            true
        }
        "minecraft:alternatives" => children.iter().any(|c| expand(c, ctx, rng, out)),
        "minecraft:group" => {
            for c in children {
                expand(c, ctx, rng, out);
            }
            true
        }
        "minecraft:sequence" => {
            for c in children {
                if !expand(c, ctx, rng, out) {
                    break;
                }
            }
            true
        }
        "minecraft:empty" => true,
        // `dynamic` (block entity contents) and `tag` entries are not supported yet.
        _ => false,
    }
}

/// `condition` may be missing, one condition, a predicate reference or a list.
fn conditions(v: &Value, ctx: &LootContext, rng: &mut Rng) -> bool {
    match v {
        Value::Null => true,
        Value::Array(list) => list.iter().all(|c| condition(c, ctx, rng)),
        other => condition(other, ctx, rng),
    }
}

fn condition(c: &Value, ctx: &LootContext, rng: &mut Rng) -> bool {
    if let Some(reference) = c.as_str() {
        return predicate(reference).is_some_and(|p| condition(p, ctx, rng));
    }
    match c["type"].as_str().unwrap_or("") {
        "minecraft:survives_explosion" => true,
        "minecraft:inverted" => !condition(&c["term"], ctx, rng),
        "minecraft:any_of" => c["terms"]
            .as_array()
            .is_some_and(|t| t.iter().any(|t| condition(t, ctx, rng))),
        "minecraft:all_of" => c["terms"]
            .as_array()
            .is_none_or(|t| t.iter().all(|t| condition(t, ctx, rng))),
        "minecraft:random_chance" => rng.next_f32() < number(&c["chance"], rng) as f32,
        "minecraft:table_bonus" => {
            let level = ctx.tool.map_or(0, |t| {
                t.level(c["enchantment"].as_str().unwrap_or_default())
            });
            let Some(chances) = c["chances"].as_array() else {
                return false;
            };
            let chance = chances
                .get(usize::from(level))
                .or_else(|| chances.last())
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            f64::from(rng.next_f32()) < chance
        }
        "minecraft:match_block" => {
            let name = ctx.block.block().name;
            let blocks_ok = match &c["blocks"] {
                Value::String(s) => match s.strip_prefix('#') {
                    Some(tag) => vanadite_data::gameplay::block_in_tag(name, tag),
                    None => s == name,
                },
                Value::Array(a) => a.iter().any(|b| b.as_str() == Some(name)),
                _ => true,
            };
            let state_ok = c["state"].as_object().is_none_or(|props| {
                props.iter().all(|(k, v)| match v {
                    Value::String(s) => ctx.block.get(k) == Some(s.as_str()),
                    other => {
                        let value = ctx.block.get(k).and_then(|x| x.parse::<f64>().ok());
                        value.is_some_and(|x| {
                            other["min"].as_f64().is_none_or(|m| x >= m)
                                && other["max"].as_f64().is_none_or(|m| x <= m)
                        })
                    }
                })
            });
            blocks_ok && state_ok
        }
        "minecraft:match_tool" => tool_matches(&c["predicate"], ctx.tool),
        _ => false,
    }
}

fn tool_matches(predicate: &Value, tool: Option<Item>) -> bool {
    if let Some(requirements) = predicate["predicates"]["minecraft:enchantments"].as_array() {
        for req in requirements {
            let Some(name) = req["enchantments"].as_str() else {
                return false;
            };
            let level = u64::from(tool.map_or(0, |t| t.level(name)));
            let range = &req["levels"];
            if level == 0
                || range["min"].as_u64().is_some_and(|n| level < n)
                || range["max"].as_u64().is_some_and(|n| level > n)
                || range.as_u64().is_some_and(|n| level != n)
            {
                return false;
            }
        }
    }
    let tool = tool.and_then(item_name);
    match &predicate["items"] {
        Value::Null => true,
        Value::String(s) => tool.is_some_and(|t| match s.strip_prefix('#') {
            Some(tag) => vanadite_data::gameplay::item_in_tag(t, tag),
            None => s == t,
        }),
        Value::Array(a) => tool.is_some_and(|t| a.iter().any(|i| i.as_str() == Some(t))),
        _ => false,
    }
}

fn modifiers(v: &Value, ctx: &LootContext, rng: &mut Rng, mut count: i32) -> i32 {
    let list: Vec<&Value> = match v {
        Value::Null => return count,
        Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };
    for m in list {
        if !conditions(&m["condition"], ctx, rng) {
            continue;
        }
        match m["type"].as_str().unwrap_or("") {
            "minecraft:set_count" => {
                let spec = &m["count"];
                let n = if spec["type"] == "minecraft:uniform" {
                    let lo = number(&spec["min"], rng).floor() as i32;
                    let hi = number(&spec["max"], rng).floor() as i32;
                    lo + (rng.next_u64() % (hi - lo + 1).max(1) as u64) as i32
                } else {
                    number(spec, rng).floor() as i32
                };
                count = if m["add"].as_bool() == Some(true) {
                    count + n
                } else {
                    n
                };
            }
            "minecraft:apply_bonus" => {
                let level = i32::from(ctx.tool.map_or(0, |t| {
                    t.level(m["enchantment"].as_str().unwrap_or_default())
                }));
                match m["formula"].as_str() {
                    Some("minecraft:binomial_with_bonus_count") => {
                        let n = m["parameters"]["extra"].as_i64().unwrap_or(0) + i64::from(level);
                        let p = m["parameters"]["probability"].as_f64().unwrap_or(0.0);
                        count += (0..n).filter(|_| rng.next_f64() < p).count() as i32;
                    }
                    Some("minecraft:ore_drops") if level > 0 => {
                        count *= ((rng.next_u64() % (level + 2) as u64) as i32).max(1)
                    }
                    Some("minecraft:uniform_bonus_count") if level > 0 => {
                        let multiplier = m["parameters"]["bonusMultiplier"].as_u64().unwrap_or(1);
                        count += (rng.next_u64() % (multiplier * level as u64 + 1)) as i32;
                    }
                    _ => {}
                }
            }
            "minecraft:limit_count" => {
                let limit = &m["limit"];
                if let Some(min) = limit["min"].as_f64() {
                    count = count.max(min as i32);
                }
                if let Some(max) = limit["max"].as_f64() {
                    count = count.min(max as i32);
                }
                if let Some(exact) = limit.as_f64() {
                    count = count.min(exact as i32);
                }
            }
            _ => {}
        }
    }
    count
}

/// A number provider: a constant or a uniform, binomial or constant distribution.
fn number(v: &Value, rng: &mut Rng) -> f64 {
    if let Some(n) = v.as_f64() {
        return n;
    }
    match v["type"].as_str().unwrap_or("minecraft:constant") {
        "minecraft:uniform" => {
            let min = number(&v["min"], rng);
            let max = number(&v["max"], rng);
            min + rng.next_f64() * (max - min)
        }
        "minecraft:binomial" => {
            let n = number(&v["n"], rng) as i64;
            let p = number(&v["p"], rng);
            (0..n).filter(|_| rng.next_f64() < p).count() as f64
        }
        _ => v["value"].as_f64().unwrap_or(1.0),
    }
}

#[cfg(test)]
mod tests {
    use vanadite_data::default_state;

    use super::*;

    fn drops(block: BlockState, tool: Option<&str>) -> Vec<(String, i32)> {
        block_drops(
            &LootContext {
                block,
                tool: tool.and_then(super::super::player::item_id),
            },
            &mut Rng::new(7),
        )
    }

    #[test]
    fn silk_touch_fortune_and_inclusive_uniform_counts() {
        let block = default_state("minecraft:diamond_ore");
        let mut pick = super::super::player::item_id("minecraft:iron_pickaxe").expect("pick");
        assert!(pick.apply_enchantment("minecraft:silk_touch", 1));
        assert!(!pick.apply_enchantment("minecraft:fortune", 3));
        let mut rng = Rng::new(10);
        assert_eq!(
            block_drops(
                &LootContext {
                    block,
                    tool: Some(pick)
                },
                &mut rng
            ),
            [("minecraft:diamond_ore".into(), 1)]
        );
        let mut pick = Item::new(pick.id);
        assert!(pick.apply_enchantment("minecraft:fortune", 3));
        for (ore, tool, range) in [
            (block, Some(pick), 1..=4),
            (default_state("minecraft:redstone_ore"), None, 4..=5),
        ] {
            let counts: std::collections::BTreeSet<_> = (0..128)
                .map(|_| block_drops(&LootContext { block: ore, tool }, &mut rng)[0].1)
                .collect();
            assert_eq!(counts, range.collect());
        }
    }

    #[test]
    fn vanilla_block_drops() {
        assert_eq!(
            drops(default_state("minecraft:stone"), None),
            [("minecraft:cobblestone".into(), 1)]
        );
        assert_eq!(
            drops(default_state("minecraft:grass_block"), None),
            [("minecraft:dirt".into(), 1)]
        );
        let double = default_state("minecraft:oak_slab").with("type", "double");
        assert_eq!(drops(double, None), [("minecraft:oak_slab".into(), 2)]);
        let redstone = drops(default_state("minecraft:redstone_ore"), None);
        assert_eq!(redstone[0].0, "minecraft:redstone");
        assert!((4..=5).contains(&redstone[0].1));
        // Leaves only drop themselves with shears.
        let leaves = default_state("minecraft:oak_leaves");
        assert_eq!(
            drops(leaves, Some("minecraft:shears")),
            [("minecraft:oak_leaves".into(), 1)]
        );
        assert!(
            drops(leaves, None)
                .iter()
                .all(|(i, _)| i != "minecraft:oak_leaves")
        );
        // Ripe wheat drops wheat and seeds.
        let ripe = drops(default_state("minecraft:wheat").with("age", "7"), None);
        assert!(ripe.iter().any(|(i, _)| i == "minecraft:wheat"));
        assert!(
            drops(default_state("minecraft:wheat"), None)
                .iter()
                .all(|(i, _)| i == "minecraft:wheat_seeds")
        );
    }
}
