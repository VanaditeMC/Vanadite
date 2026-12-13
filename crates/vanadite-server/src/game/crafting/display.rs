//! Recipe book entries are built once from the same resolved recipes used by the
//! authoritative crafting grid. A display ID is an index in the generated recipe table.
use super::{Ingredient, Recipe, Stack, book, item_id, recipes};
use std::collections::HashMap;
use std::sync::OnceLock;
use vanadite_packets::ids::play::clientbound as cb;
use vanadite_protocol::codec::write_var_int as var;

fn registry(reg: &str, name: &str) -> i32 {
    vanadite_data::static_registry_id(reg, name).expect("recipe registry entry") as i32
}

fn slot(out: &mut Vec<u8>, name: &str) {
    var(out, registry("minecraft:slot_display", name));
}

fn item(out: &mut Vec<u8>, id: i32) {
    slot(out, "minecraft:item");
    var(out, id);
}

fn ingredient(out: &mut Vec<u8>, ing: Option<&Ingredient>) {
    match ing.map(|i| i.0.as_slice()) {
        None | Some([]) => slot(out, "minecraft:empty"),
        Some([id]) => item(out, *id),
        Some(ids) => {
            slot(out, "minecraft:composite");
            var(out, ids.len() as i32);
            for &id in ids {
                item(out, id)
            }
        }
    }
}

fn output(out: &mut Vec<u8>, result: Stack, station: &str) {
    // ItemStackTemplate is holder, count, component patch (unlike a regular stack).
    slot(out, "minecraft:item_stack");
    var(out, result.0.id);
    var(out, result.1);
    out.extend([0, 0]);
    item(out, item_id(station).expect("station").id);
}

struct DisplayBook {
    payload: Vec<u8>,
    displays: HashMap<usize, Vec<u8>>,
}

impl DisplayBook {
    fn build() -> Self {
        let mut displays = HashMap::new();
        let mut entries = Vec::new();
        let mut groups = HashMap::new();
        let mut add =
            |id: usize, category: &str, display: Vec<u8>, requirements: Vec<&Ingredient>| {
                if requirements.iter().any(|i| i.0.is_empty()) {
                    return;
                }
                var(&mut entries, id as i32);
                entries.extend_from_slice(&display);
                displays.insert(id, display);
                let group = recipes()[id].1["group"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map_or(0, |group| {
                        let next = groups.len() as i32 + 1;
                        *groups.entry((category.to_owned(), group)).or_insert(next)
                    });
                var(&mut entries, group);
                var(
                    &mut entries,
                    registry("minecraft:recipe_book_category", category),
                );
                entries.push(1); // crafting requirements present
                var(&mut entries, requirements.len() as i32);
                for req in requirements {
                    // A direct holder set is prefixed by size + 1 (0 denotes a tag).
                    var(&mut entries, req.0.len() as i32 + 1);
                    for &id in &req.0 {
                        var(&mut entries, id)
                    }
                }
                entries.push(0); // silent, no notification
            };
        for (id, recipe) in &book().crafting {
            let category = match recipes()[*id].1["category"].as_str() {
                Some("building") => "minecraft:crafting_building_blocks",
                Some("equipment") => "minecraft:crafting_equipment",
                Some("redstone") => "minecraft:crafting_redstone",
                _ => "minecraft:crafting_misc",
            };
            let mut display = vec![];
            let (cells, result): (Vec<_>, _) = match recipe {
                Recipe::Shaped {
                    width,
                    height,
                    cells,
                    result,
                } => {
                    var(
                        &mut display,
                        registry("minecraft:recipe_display", "minecraft:crafting_shaped"),
                    );
                    var(&mut display, *width as i32);
                    var(&mut display, *height as i32);
                    (cells.iter().map(Option::as_ref).collect(), *result)
                }
                Recipe::Shapeless {
                    ingredients,
                    result,
                } => {
                    var(
                        &mut display,
                        registry("minecraft:recipe_display", "minecraft:crafting_shapeless"),
                    );
                    (ingredients.iter().map(Some).collect(), *result)
                }
            };
            var(&mut display, cells.len() as i32);
            for &ing in &cells {
                ingredient(&mut display, ing)
            }
            output(&mut display, result, "minecraft:crafting_table");
            add(
                *id,
                category,
                display,
                cells.into_iter().flatten().collect(),
            );
        }
        for cooking in &book().cooking {
            let category = recipes()[cooking.id].1["category"].as_str();
            let (station, category) = match cooking.kind.as_str() {
                "minecraft:smelting" => (
                    "minecraft:furnace",
                    match category {
                        Some("food") => "minecraft:furnace_food",
                        Some("blocks") => "minecraft:furnace_blocks",
                        _ => "minecraft:furnace_misc",
                    },
                ),
                "minecraft:smoking" => ("minecraft:smoker", "minecraft:smoker_food"),
                "minecraft:blasting" => (
                    "minecraft:blast_furnace",
                    if category == Some("blocks") {
                        "minecraft:blast_furnace_blocks"
                    } else {
                        "minecraft:blast_furnace_misc"
                    },
                ),
                _ => continue,
            };
            let mut display = vec![];
            var(
                &mut display,
                registry("minecraft:recipe_display", "minecraft:furnace"),
            );
            ingredient(&mut display, Some(&cooking.ingredient));
            slot(&mut display, "minecraft:any_fuel");
            output(&mut display, cooking.result, station);
            var(&mut display, cooking.time as i32);
            display.extend(cooking.experience.to_be_bytes());
            add(cooking.id, category, display, vec![&cooking.ingredient]);
        }
        let mut payload = Vec::with_capacity(entries.len() + 10);
        var(&mut payload, cb::RECIPE_BOOK_ADD);
        var(&mut payload, displays.len() as i32);
        payload.extend(entries);
        payload.push(1); // replace previous server's recipes
        Self { payload, displays }
    }
}

fn displays() -> &'static DisplayBook {
    static DATA: OnceLock<DisplayBook> = OnceLock::new();
    DATA.get_or_init(DisplayBook::build)
}

pub(crate) fn recipe_book() -> Vec<u8> {
    displays().payload.clone()
}

pub(crate) fn ghost(container: i32, id: i32) -> Option<Vec<u8>> {
    let display = displays().displays.get(&usize::try_from(id).ok()?)?;
    let mut payload = vec![];
    var(&mut payload, cb::PLACE_GHOST_RECIPE);
    var(&mut payload, container);
    payload.extend_from_slice(display);
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_protocol::Reader;

    #[test]
    fn recipe_ids_and_template_counts_match_the_grid() {
        let bytes = recipe_book();
        let mut r = Reader::new(&bytes);
        assert_eq!(r.var_int().expect("packet"), cb::RECIPE_BOOK_ADD);
        let count = r.var_int().expect("count") as usize;
        assert_eq!(
            count,
            book().crafting.len()
                + book()
                    .cooking
                    .iter()
                    .filter(|c| c.kind != "minecraft:campfire_cooking")
                    .count()
        );
        let index = recipes()
            .iter()
            .position(|(id, _)| id == "minecraft:oak_planks")
            .expect("oak");
        let ghost = ghost(0, index as i32).expect("ghost");
        let mut r = Reader::new(&ghost);
        for id in [
            cb::PLACE_GHOST_RECIPE,
            0,
            registry("minecraft:recipe_display", "minecraft:crafting_shapeless"),
            1,
            registry("minecraft:slot_display", "minecraft:composite"),
        ] {
            assert_eq!(r.var_int().expect("field"), id);
        }
        let n = r.var_int().expect("options");
        assert!(n > 1);
        for _ in 0..n {
            assert_eq!(
                r.var_int().expect("type"),
                registry("minecraft:slot_display", "minecraft:item")
            );
            r.var_int().expect("item");
        }
        for id in [
            registry("minecraft:slot_display", "minecraft:item_stack"),
            item_id("minecraft:oak_planks").expect("planks").id,
            4,
            0,
            0,
            registry("minecraft:slot_display", "minecraft:item"),
            item_id("minecraft:crafting_table").expect("table").id,
        ] {
            assert_eq!(r.var_int().expect("field"), id);
        }
        r.finish().expect("end");
    }
}
