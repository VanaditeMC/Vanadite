//! Recipe matching for crafting grids and furnaces, from the data pack's recipes.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::Value;
use vanadite_data::gameplay::{item_in_tag, recipes};

use super::player::{item_id, item_name};

/// An item stack: (item id, count).
pub type Stack = (i32, i32);

/// One ingredient: an item, a tag or a list of items.
#[derive(Debug, Clone)]
enum Ingredient {
    Item(String),
    Tag(String),
    Any(Vec<String>),
}

impl Ingredient {
    fn parse(v: &Value) -> Option<Self> {
        match v {
            Value::String(s) => Some(match s.strip_prefix('#') {
                Some(tag) => Ingredient::Tag(tag.to_string()),
                None => Ingredient::Item(s.clone()),
            }),
            Value::Array(a) => Some(Ingredient::Any(
                a.iter()
                    .filter_map(|e| e.as_str().map(str::to_string))
                    .collect(),
            )),
            _ => None,
        }
    }

    fn matches(&self, item: &str) -> bool {
        match self {
            Ingredient::Item(i) => i == item,
            Ingredient::Tag(t) => item_in_tag(item, t),
            Ingredient::Any(list) => list.iter().any(|i| i == item),
        }
    }
}

#[derive(Debug)]
enum Recipe {
    Shaped {
        width: usize,
        height: usize,
        /// Row-major; `None` is an empty cell.
        cells: Vec<Option<Ingredient>>,
        result: Stack,
    },
    Shapeless {
        ingredients: Vec<Ingredient>,
        result: Stack,
    },
}

#[derive(Debug)]
struct Cooking {
    kind: String,
    ingredient: Ingredient,
    result: Stack,
    time: u32,
    experience: f32,
}

#[derive(Debug, Default)]
struct Book {
    crafting: Vec<Recipe>,
    cooking: Vec<Cooking>,
    stonecutting: Vec<(Ingredient, Stack)>,
}

fn result(v: &Value) -> Option<Stack> {
    let id = item_id(v["id"].as_str()?)?;
    Some((id, v["count"].as_i64().unwrap_or(1) as i32))
}

fn book() -> &'static Book {
    static BOOK: OnceLock<Book> = OnceLock::new();
    BOOK.get_or_init(|| {
        let mut book = Book::default();
        for (_, r) in recipes() {
            let Some(out) = result(&r["result"]) else {
                continue;
            };
            match r["type"].as_str().unwrap_or("") {
                "minecraft:crafting_shaped" => {
                    let rows: Vec<&str> = r["pattern"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    let height = rows.len();
                    let width = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0);
                    let keys: HashMap<char, Ingredient> = r["key"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter_map(|(k, v)| Some((k.chars().next()?, Ingredient::parse(v)?)))
                        .collect();
                    let mut cells = Vec::with_capacity(width * height);
                    for row in &rows {
                        let chars: Vec<char> = row.chars().collect();
                        for x in 0..width {
                            cells.push(chars.get(x).and_then(|c| keys.get(c).cloned()));
                        }
                    }
                    book.crafting.push(Recipe::Shaped {
                        width,
                        height,
                        cells,
                        result: out,
                    });
                }
                "minecraft:crafting_shapeless" => {
                    let ingredients = r["ingredients"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Ingredient::parse)
                        .collect();
                    book.crafting.push(Recipe::Shapeless {
                        ingredients,
                        result: out,
                    });
                }
                kind @ ("minecraft:smelting"
                | "minecraft:blasting"
                | "minecraft:smoking"
                | "minecraft:campfire_cooking") => {
                    if let Some(ingredient) = Ingredient::parse(&r["ingredient"]) {
                        let default_time = if kind == "minecraft:smelting" {
                            200
                        } else {
                            100
                        };
                        book.cooking.push(Cooking {
                            kind: kind.to_string(),
                            ingredient,
                            result: out,
                            time: r["cookingtime"].as_u64().unwrap_or(default_time) as u32,
                            experience: r["experience"].as_f64().unwrap_or(0.0) as f32,
                        });
                    }
                }
                "minecraft:stonecutting" => {
                    if let Some(ingredient) = Ingredient::parse(&r["ingredient"]) {
                        book.stonecutting.push((ingredient, out));
                    }
                }
                _ => {}
            }
        }
        book
    })
}

/// The result of a crafting grid of `size` × `size` cells (row-major), if any recipe matches.
pub fn craft(grid: &[Option<Stack>], size: usize) -> Option<Stack> {
    let names: Vec<Option<&str>> = grid
        .iter()
        .map(|s| s.and_then(|(item, _)| item_name(item)))
        .collect();
    if names.iter().all(Option::is_none) {
        return None;
    }
    // Bounding box of the filled cells.
    let filled = |x: usize, y: usize| names[y * size + x].is_some();
    let xs: Vec<usize> = (0..size)
        .filter(|&x| (0..size).any(|y| filled(x, y)))
        .collect();
    let ys: Vec<usize> = (0..size)
        .filter(|&y| (0..size).any(|x| filled(x, y)))
        .collect();
    let (x0, x1) = (*xs.first()?, *xs.last()?);
    let (y0, y1) = (*ys.first()?, *ys.last()?);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
    for recipe in &book().crafting {
        match recipe {
            Recipe::Shaped {
                width,
                height,
                cells,
                result,
            } => {
                if *width != w || *height != h {
                    continue;
                }
                for mirrored in [false, true] {
                    let ok = (0..h).all(|y| {
                        (0..w).all(|x| {
                            let rx = if mirrored { w - 1 - x } else { x };
                            let cell = &cells[y * w + rx];
                            let item = names[(y0 + y) * size + x0 + x];
                            match (cell, item) {
                                (None, None) => true,
                                (Some(ing), Some(item)) => ing.matches(item),
                                _ => false,
                            }
                        })
                    });
                    if ok {
                        return Some(*result);
                    }
                }
            }
            Recipe::Shapeless {
                ingredients,
                result,
            } => {
                let items: Vec<&str> = names.iter().flatten().copied().collect();
                if items.len() != ingredients.len() {
                    continue;
                }
                let mut used = vec![false; items.len()];
                let all = ingredients.iter().all(|ing| {
                    let found = items
                        .iter()
                        .enumerate()
                        .find(|(i, item)| !used[*i] && ing.matches(item));
                    match found {
                        Some((i, _)) => {
                            used[i] = true;
                            true
                        }
                        None => false,
                    }
                });
                if all {
                    return Some(*result);
                }
            }
        }
    }
    None
}

/// The item left in a crafting cell after its item was used (milk buckets leave buckets).
pub fn crafting_remainder(item: i32) -> Option<i32> {
    let name = item_name(item)?;
    let remainder = match name {
        "minecraft:milk_bucket"
        | "minecraft:water_bucket"
        | "minecraft:lava_bucket"
        | "minecraft:powder_snow_bucket" => "minecraft:bucket",
        "minecraft:honey_bottle" | "minecraft:dragon_breath" => "minecraft:glass_bottle",
        _ => return None,
    };
    item_id(remainder)
}

/// A furnace recipe for `item`: (result, cooking ticks, experience). `kind` is
/// `minecraft:smelting`, `minecraft:blasting` or `minecraft:smoking`.
pub fn cooking(kind: &str, item: i32) -> Option<(Stack, u32, f32)> {
    let name = item_name(item)?;
    book()
        .cooking
        .iter()
        .find(|c| c.kind == kind && c.ingredient.matches(name))
        .map(|c| (c.result, c.time, c.experience))
}

/// Burn time of a furnace fuel in ticks.
pub fn fuel_ticks(item: i32) -> Option<u32> {
    let name = item_name(item)?;
    let short = name.trim_start_matches("minecraft:");
    Some(match short {
        "lava_bucket" => 20000,
        "coal_block" => 16000,
        "dried_kelp_block" => 4001,
        "blaze_rod" => 2400,
        "coal" | "charcoal" => 1600,
        "bamboo" | "scaffolding" => 50,
        "stick" => 100,
        "bowl" => 100,
        _ if item_in_tag(name, "minecraft:logs_that_burn") => 300,
        _ if item_in_tag(name, "minecraft:planks") => 300,
        _ if item_in_tag(name, "minecraft:wooden_slabs") => 150,
        _ if item_in_tag(name, "minecraft:wooden_stairs") => 300,
        _ if item_in_tag(name, "minecraft:wool") => 100,
        _ if item_in_tag(name, "minecraft:saplings") => 100,
        _ if item_in_tag(name, "minecraft:wooden_fences") => 300,
        _ if item_in_tag(name, "minecraft:boats") => 1200,
        _ if short.starts_with("wooden_") => 200,
        _ if short == "crafting_table" || short == "chest" || short == "barrel" => 300,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> i32 {
        item_id(name).expect(name)
    }

    #[test]
    fn shaped_shapeless_and_cooking() {
        // A log anywhere in the 2×2 grid gives four planks.
        let mut grid = vec![None; 4];
        grid[3] = Some((id("minecraft:oak_log"), 1));
        assert_eq!(craft(&grid, 2), Some((id("minecraft:oak_planks"), 4)));

        // Sticks: two planks stacked vertically, in any column.
        let mut grid = vec![None; 9];
        grid[2] = Some((id("minecraft:birch_planks"), 1));
        grid[5] = Some((id("minecraft:birch_planks"), 1));
        assert_eq!(craft(&grid, 3), Some((id("minecraft:stick"), 4)));

        // A pickaxe needs the full pattern.
        let planks = Some((id("minecraft:oak_planks"), 1));
        let stick = Some((id("minecraft:stick"), 1));
        let mut grid = vec![planks, planks, planks, None, stick, None, None, stick, None];
        assert_eq!(craft(&grid, 3), Some((id("minecraft:wooden_pickaxe"), 1)));
        grid[7] = None;
        assert_eq!(craft(&grid, 3), None);

        let (out, time, _) = cooking("minecraft:smelting", id("minecraft:raw_iron")).expect("iron");
        assert_eq!(out.0, id("minecraft:iron_ingot"));
        assert_eq!(time, 200);
        assert_eq!(fuel_ticks(id("minecraft:coal")), Some(1600));
    }
}
