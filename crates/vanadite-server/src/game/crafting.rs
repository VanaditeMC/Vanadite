//! Recipe matching for crafting grids and furnaces, from the data pack's recipes.

pub(super) mod display;
use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::Value;
use vanadite_data::gameplay::{item_in_tag, recipes};

use super::player::{Item, item_id, item_name};

/// One type of item, including its components, and a count.
pub type Stack = (Item, i32);

pub fn max_stack(item: Item) -> i32 {
    vanadite_data::item_max_stack(item.id)
        .map_or(64, i32::from)
        .max(1)
}

/// Resolve identifiers and item tags once when loading the recipes. Matching a grid
/// should not have to search the entire item registry on each click.
#[derive(Debug, Clone)]
struct Ingredient(Vec<i32>);

impl Ingredient {
    fn parse(v: &Value) -> Option<Self> {
        match v {
            Value::String(s) => Some(Self(match s.strip_prefix('#') {
                Some(tag) => vanadite_data::tags()
                    .iter()
                    .find(|(name, _)| *name == "minecraft:item")?
                    .1
                    .iter()
                    .find(|(name, _)| *name == tag)?
                    .1
                    .iter()
                    .map(|&id| id as i32)
                    .collect(),
                None => vec![item_id(s)?.id],
            })),
            Value::Array(a) => Some(Self(
                a.iter()
                    .map(Self::parse)
                    .collect::<Option<Vec<_>>>()?
                    .into_iter()
                    .flat_map(|i| i.0)
                    .collect(),
            )),
            _ => None,
        }
    }

    fn matches(&self, item: Item) -> bool {
        self.0.contains(&item.id)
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
    id: usize,
    kind: String,
    ingredient: Ingredient,
    result: Stack,
    time: u32,
    experience: f32,
}

#[derive(Debug, Default)]
struct Book {
    crafting: Vec<(usize, Recipe)>,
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
        for (id, (_, r)) in recipes().iter().enumerate() {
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
                    let Some(keys): Option<HashMap<char, Ingredient>> = r["key"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, v)| Some((k.chars().next()?, Ingredient::parse(v)?)))
                        .collect()
                    else {
                        continue;
                    };
                    let mut cells = Vec::with_capacity(width * height);
                    for row in &rows {
                        let chars: Vec<char> = row.chars().collect();
                        for x in 0..width {
                            cells.push(chars.get(x).and_then(|c| keys.get(c).cloned()));
                        }
                    }
                    book.crafting.push((
                        id,
                        Recipe::Shaped {
                            width,
                            height,
                            cells,
                            result: out,
                        },
                    ));
                }
                "minecraft:crafting_shapeless" => {
                    let Some(ingredients) = r["ingredients"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(Ingredient::parse)
                        .collect::<Option<Vec<_>>>()
                    else {
                        continue;
                    };
                    book.crafting.push((
                        id,
                        Recipe::Shapeless {
                            ingredients,
                            result: out,
                        },
                    ));
                }
                "minecraft:crafting_transmute" => {
                    if let (Some(input), Some(material)) = (
                        Ingredient::parse(&r["input"]),
                        Ingredient::parse(&r["material"]),
                    ) {
                        book.crafting.push((
                            id,
                            Recipe::Shapeless {
                                ingredients: vec![input, material],
                                result: out,
                            },
                        ));
                    }
                }
                kind @ ("minecraft:smelting"
                | "minecraft:blasting"
                | "minecraft:smoking"
                | "minecraft:campfire_cooking") => {
                    if let Some(ingredient) = Ingredient::parse(&r["ingredient"]) {
                        book.cooking.push(Cooking {
                            id,
                            kind: kind.to_string(),
                            ingredient,
                            result: out,
                            time: r["cookingtime"].as_u64().unwrap_or(200) as u32,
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
    let items = grid.iter().flatten().copied().collect::<Vec<_>>();
    if let [(left, 1), (right, 1)] = items.as_slice()
        && left.id == right.id
        && let Some(max) = left.max_damage()
    {
        let mut repaired = Item::new(left.id);
        repaired.damage = (left.damage + right.damage).saturating_sub(max + max / 20);
        for curse in ["minecraft:binding_curse", "minecraft:vanishing_curse"] {
            let level = left.level(curse).max(right.level(curse));
            if level > 0 {
                repaired.enchant(curse, level)?;
            }
        }
        return Some((repaired, 1));
    }
    // Map cloning has no fixed result id. It preserves the input and adds one copy
    // per occupied blank-map cell.
    if items.len() >= 2
        && items
            .iter()
            .any(|&(i, _)| item_name(i) == Some("minecraft:map"))
    {
        let mut originals = items
            .iter()
            .filter(|(i, _)| item_name(*i) != Some("minecraft:map"));
        if let Some(&(original, _)) = originals.next()
            && originals.next().is_none()
            && item_in_tag(item_name(original)?, "minecraft:clonable_maps")
        {
            return Some((original, items.len() as i32));
        }
    }
    find_recipe(grid, size).map(|(_, result)| result)
}

fn find_recipe(grid: &[Option<Stack>], size: usize) -> Option<(usize, Stack)> {
    let items: Vec<Item> = grid.iter().flatten().map(|s| s.0).collect();
    if items.is_empty() || size * size != grid.len() {
        return None;
    }
    // Bounding box of the filled cells.
    let filled = |x: usize, y: usize| grid[y * size + x].is_some();
    let xs: Vec<usize> = (0..size)
        .filter(|&x| (0..size).any(|y| filled(x, y)))
        .collect();
    let ys: Vec<usize> = (0..size)
        .filter(|&y| (0..size).any(|x| filled(x, y)))
        .collect();
    let (x0, x1) = (*xs.first()?, *xs.last()?);
    let (y0, y1) = (*ys.first()?, *ys.last()?);
    let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
    for (id, recipe) in &book().crafting {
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
                            let item = grid[(y0 + y) * size + x0 + x];
                            match (cell, item) {
                                (None, None) => true,
                                (Some(ing), Some((item, _))) => ing.matches(item),
                                _ => false,
                            }
                        })
                    });
                    if ok {
                        return Some((*id, *result));
                    }
                }
            }
            Recipe::Shapeless {
                ingredients,
                result,
            } => {
                if items.len() != ingredients.len()
                    || !items.iter().any(|&item| ingredients[0].matches(item))
                {
                    continue;
                }
                let needs: Vec<_> = ingredients.iter().collect();
                if assign(&needs, &items).is_some() {
                    return Some((*id, *result));
                }
            }
        }
    }
    None
}

/// Match each ingredient to a different candidate. Reassign an earlier match when
/// ranges overlap (a generic plank must not take the only required oak plank).
fn assign(needs: &[&Ingredient], candidates: &[Item]) -> Option<Vec<Item>> {
    fn claim(
        need: usize,
        needs: &[&Ingredient],
        items: &[Item],
        owners: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> bool {
        for (i, &item) in items.iter().enumerate() {
            if seen[i] || !needs[need].matches(item) {
                continue;
            }
            seen[i] = true;
            if owners[i].is_none_or(|old| claim(old, needs, items, owners, seen)) {
                owners[i] = Some(need);
                return true;
            }
        }
        false
    }
    if needs.is_empty() || needs.len() > candidates.len() {
        return None;
    }
    let mut owners = vec![None; candidates.len()];
    let mut seen = vec![false; candidates.len()];
    for i in 0..needs.len() {
        seen.fill(false);
        if !claim(i, needs, candidates, &mut owners, &mut seen) {
            return None;
        }
    }
    let mut result = vec![candidates[0]; needs.len()];
    for (owner, &item) in owners.into_iter().zip(candidates) {
        if let Some(i) = owner {
            result[i] = item;
        }
    }
    Some(result)
}

/// Build a new grid and inventory together. Failure leaves both untouched, including
/// partially consumed stacks when there is no space to return the previous grid.
pub fn place_recipe(
    id: usize,
    furnace: Option<&str>,
    size: usize,
    current: &[Option<Stack>],
    inventory: &mut [Option<Stack>],
    maximize: bool,
) -> Option<Vec<Option<Stack>>> {
    let mut layout = vec![None; size * size];
    let matches = if let Some(kind) = furnace {
        let recipe = book()
            .cooking
            .iter()
            .find(|r| r.id == id && r.kind == kind)?;
        layout[0] = Some(&recipe.ingredient);
        current[0].is_some_and(|(item, _)| recipe.ingredient.matches(item))
    } else {
        let (_, recipe) = book().crafting.iter().find(|(i, _)| *i == id)?;
        match recipe {
            Recipe::Shaped {
                width,
                height,
                cells,
                ..
            } => {
                if *width > size || *height > size {
                    return None;
                }
                let x = (size - width) / 2;
                let y = (size - height) / 2;
                for (i, cell) in cells.iter().enumerate() {
                    layout[(y + i / width) * size + x + i % width] = cell.as_ref();
                }
            }
            Recipe::Shapeless { ingredients, .. } => {
                if ingredients.len() > layout.len() {
                    return None;
                }
                for (slot, ingredient) in layout.iter_mut().zip(ingredients) {
                    *slot = Some(ingredient);
                }
            }
        }
        find_recipe(current, size).is_some_and(|(i, _)| i == id)
    };
    let needs: Vec<_> = layout.iter().flatten().copied().collect();
    let mut available: Vec<Stack> = Vec::new();
    let plain = inventory
        .iter()
        .flatten()
        .filter(|(item, _)| *item == Item::new(item.id));
    for &(item, n) in current.iter().flatten().chain(plain) {
        if let Some(stack) = available.iter_mut().find(|s| s.0 == item) {
            stack.1 += n;
        } else if needs.iter().any(|ingredient| ingredient.matches(item)) {
            available.push((item, n));
        }
    }
    let plan = |count: i32| {
        let mut candidates = Vec::new();
        for &(item, n) in &available {
            if count <= max_stack(item) {
                candidates.extend(std::iter::repeat_n(
                    item,
                    ((n / count) as usize).min(needs.len()),
                ));
            }
        }
        assign(&needs, &candidates)
    };
    let min = if matches {
        current.iter().flatten().map(|s| s.1).min()? + 1
    } else {
        1
    };
    let mut count = min;
    let mut selected = plan(count)?;
    if maximize {
        let mut ceiling = available.iter().map(|s| max_stack(s.0)).max()?;
        while ceiling > count {
            let mid = (count + ceiling + 1) / 2;
            if let Some(items) = plan(mid) {
                count = mid;
                selected = items;
            } else {
                ceiling = mid - 1;
            }
        }
    }
    let mut grid = current.to_vec();
    let mut bag = inventory.to_vec();
    for item in &selected {
        let mut missing = count;
        for slot in grid.iter_mut().chain(&mut bag) {
            if let Some((id, n)) = *slot
                && id == *item
            {
                let take = n.min(missing);
                *slot = (n > take).then_some((id, n - take));
                missing -= take;
                if missing == 0 {
                    break;
                }
            }
        }
        debug_assert_eq!(missing, 0);
    }
    for (item, n) in grid.into_iter().flatten() {
        if insert_stack(&mut bag, item, n) != 0 {
            return None;
        }
    }
    let mut items = selected.into_iter();
    let placed = layout
        .iter()
        .map(|cell| cell.and_then(|_| items.next()).map(|item| (item, count)))
        .collect();
    inventory.copy_from_slice(&bag);
    Some(placed)
}

/// Merge into equal stacks first, then fill empty slots. Return the overflow count.
pub fn insert_stack(slots: &mut [Option<Stack>], item: Item, mut count: i32) -> i32 {
    let max = max_stack(item);
    for empty in [false, true] {
        for slot in &mut *slots {
            let n = match *slot {
                Some((other, n)) if !empty && other == item && n < max => n,
                None if empty => 0,
                _ => continue,
            };
            let add = count.min(max - n);
            *slot = Some((item, n + add));
            count -= add;
            if count == 0 {
                return 0;
            }
        }
    }
    count
}

/// The item left in a crafting cell after its item was used (milk buckets leave buckets).
pub fn crafting_remainder(item: Item) -> Option<Item> {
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
pub fn cooking(kind: &str, item: Item) -> Option<(Stack, u32, f32)> {
    book()
        .cooking
        .iter()
        .find(|c| c.kind == kind && c.ingredient.matches(item))
        .map(|c| (c.result, c.time, c.experience))
}

/// Burn time of a furnace fuel in ticks.
pub fn fuel_ticks(item: Item) -> Option<u32> {
    let name = item_name(item)?;
    let short = name.trim_start_matches("minecraft:");
    Some(match short {
        "lava_bucket" => 20000,
        "coal_block" => 16000,
        "dried_kelp_block" => 4001,
        "blaze_rod" => 2400,
        "coal" | "charcoal" => 1600,
        "bamboo" | "scaffolding" => 50,
        "stick" | "bowl" | "dead_bush" | "azalea" | "flowering_azalea" => 100,
        "bow"
        | "crossbow"
        | "fishing_rod"
        | "ladder"
        | "loom"
        | "cartography_table"
        | "fletching_table"
        | "smithing_table"
        | "composter"
        | "note_block"
        | "jukebox"
        | "bookshelf"
        | "chiseled_bookshelf"
        | "lectern"
        | "trapped_chest"
        | "daylight_detector"
        | "beehive"
        | "bee_nest"
        | "bamboo_mosaic"
        | "bamboo_mosaic_stairs" => 300,
        "bamboo_mosaic_slab" => 150,
        _ if item_in_tag(name, "minecraft:non_flammable_wood") => return None,
        _ if item_in_tag(name, "minecraft:logs_that_burn") => 300,
        _ if item_in_tag(name, "minecraft:planks") => 300,
        _ if item_in_tag(name, "minecraft:wooden_slabs") => 150,
        _ if item_in_tag(name, "minecraft:wooden_stairs") => 300,
        _ if item_in_tag(name, "minecraft:wool") => 100,
        _ if item_in_tag(name, "minecraft:saplings") => 100,
        _ if item_in_tag(name, "minecraft:wooden_fences") => 300,
        _ if item_in_tag(name, "minecraft:wooden_doors") => 200,
        _ if item_in_tag(name, "minecraft:wooden_trapdoors") => 300,
        _ if item_in_tag(name, "minecraft:wooden_buttons") => 100,
        _ if item_in_tag(name, "minecraft:wooden_pressure_plates") => 300,
        _ if item_in_tag(name, "minecraft:wool_carpets") => 67,
        _ if item_in_tag(name, "minecraft:signs") => 200,
        _ if item_in_tag(name, "minecraft:hanging_signs") => 800,
        _ if item_in_tag(name, "minecraft:banners") => 300,
        _ if item_in_tag(name, "minecraft:fence_gates") => 300,
        _ if item_in_tag(name, "minecraft:boats") => 1200,
        _ if short.starts_with("wooden_") => 200,
        _ if short == "crafting_table" || short == "chest" || short == "barrel" => 300,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> Item {
        item_id(name).expect(name)
    }

    fn recipe(name: &str) -> usize {
        recipes().iter().position(|(id, _)| id == name).expect(name)
    }

    #[test]
    fn recipe_placement_reuses_the_grid_and_rolls_back_if_items_do_not_fit() {
        let planks = id("minecraft:oak_planks");
        let sticks = recipe("minecraft:stick");
        let mut bag = [Some((planks, 13)), None];
        let grid = place_recipe(sticks, None, 2, &[None; 4], &mut bag, false).expect("one batch");
        assert_eq!(grid, [Some((planks, 1)), None, Some((planks, 1)), None]);
        let grid = place_recipe(sticks, None, 2, &grid, &mut bag, false).expect("another batch");
        assert_eq!(grid[0], Some((planks, 2)));
        assert_eq!(bag[0], Some((planks, 9)));
        let grid = place_recipe(sticks, None, 2, &grid, &mut bag, true).expect("maximum");
        assert_eq!(grid, [Some((planks, 6)), None, Some((planks, 6)), None]);
        assert_eq!(bag[0], Some((planks, 1)));
        assert_eq!(craft(&grid, 2), Some((id("minecraft:stick"), 4)));
        let mut full = [Some((planks, 64))];
        let grid = [Some((id("minecraft:gold_ingot"), 1)), None, None, None];
        assert_eq!(place_recipe(sticks, None, 2, &grid, &mut full, false), None);
        assert_eq!(full, [Some((planks, 64))]);
        assert!(
            place_recipe(
                recipe("minecraft:wooden_pickaxe"),
                None,
                2,
                &grid,
                &mut full,
                true
            )
            .is_none()
        );
    }

    #[test]
    fn place_furnace_recipe_only_in_the_right_furnace() {
        let id_iron = recipe("minecraft:iron_ingot_from_blasting_raw_iron");
        let input = Some((id("minecraft:raw_iron"), 17));
        let mut bag = [input];
        assert!(
            place_recipe(
                id_iron,
                Some("minecraft:smelting"),
                1,
                &[None],
                &mut bag,
                true
            )
            .is_none()
        );
        assert!(place_recipe(id_iron, None, 3, &[None; 9], &mut bag, true).is_none());
        assert_eq!(bag, [input]);
        let grid = place_recipe(
            id_iron,
            Some("minecraft:blasting"),
            1,
            &[None],
            &mut bag,
            true,
        )
        .expect("blast furnace");
        assert_eq!(grid, [input]);
        assert_eq!(bag, [None]);
    }

    #[test]
    fn overlapping_ingredients_can_reassign_a_generic_match() {
        let oak = id("minecraft:oak_planks");
        let birch = id("minecraft:birch_planks");
        let planks = Ingredient(vec![oak.id, birch.id]);
        let specific = Ingredient(vec![oak.id]);
        assert_eq!(
            assign(&[&planks, &specific], &[oak, birch]),
            Some(vec![birch, oak])
        );
        assert_eq!(assign(&[&planks, &specific], &[birch, birch]), None);
    }

    #[test]
    fn dye_transmutation_and_repair_with_curses() {
        let grid = [
            Some((id("minecraft:red_dye"), 3)),
            None,
            None,
            Some((id("minecraft:bundle"), 1)),
        ];
        assert_eq!(craft(&grid, 2), Some((id("minecraft:red_bundle"), 1)));
        let mut a = id("minecraft:iron_pickaxe");
        let mut b = a;
        a.damage = 180;
        b.damage = 200;
        a.enchant("minecraft:efficiency", 2).expect("efficiency");
        b.enchant("minecraft:vanishing_curse", 1).expect("curse");
        let (tool, count) = craft(&[None, Some((a, 1)), Some((b, 1)), None], 2).expect("repair");
        assert_eq!(count, 1);
        assert_eq!(tool.damage, 118);
        assert_eq!(tool.level("minecraft:efficiency"), 0);
        assert_eq!(tool.level("minecraft:vanishing_curse"), 1);
    }

    #[test]
    fn every_generated_recipe_with_fixed_crafting_output_resolves() {
        let ids = &book().crafting;
        for (i, (name, recipe)) in recipes().iter().enumerate() {
            if recipe["type"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("minecraft:crafting_"))
                && recipe["result"]["id"].is_string()
            {
                assert!(ids.iter().any(|(id, _)| *id == i), "missing {name}");
            }
        }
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
