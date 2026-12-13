//! Inventory values retain their components when moved, stored, dropped or equipped.
//! Only the wire representation uses numeric component and enchantment registry ids.
use super::player::{Player, item_id, item_name};
use crate::config::GameMode;
use vanadite_packets::play::{ItemStack, container_contents};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Item {
    pub id: i32,
    pub damage: u32,
    enchantments: [(u8, u8); 8],
    /// Contents of a shulker box item (`container_contents` id, 0 = none).
    pub contents: u32,
}

fn enchantments() -> &'static [&'static str] {
    vanadite_data::synchronized_registries()
        .iter()
        .find(|r| r.0 == "minecraft:enchantment")
        .map_or(&[], |r| r.1)
}

impl Item {
    pub fn new(id: i32) -> Self {
        Self {
            id,
            ..Self::default()
        }
    }

    pub fn stack(self, count: i32) -> ItemStack {
        ItemStack {
            item: self.id,
            count,
            damage: self.damage,
            enchantments: self.enchantments,
            contents: self.contents,
        }
    }

    pub fn from_stack(stack: ItemStack) -> Option<Self> {
        let mut item = Self::new(stack.item);
        if stack.damage > 0 {
            if stack.damage >= item.max_damage()? {
                return None;
            }
            item.damage = stack.damage;
        }
        for (id, lvl) in stack.enchantments {
            if lvl > 0 {
                item.enchant(enchantments().get(id as usize)?, lvl)?;
            }
        }
        if stack.contents != 0 {
            // Only shulker boxes carry contents, and never another shulker box.
            let slots = container_contents::get(stack.contents);
            let valid = is_shulker_box(item)
                && slots.len() <= 27
                && slots.iter().flatten().all(|s| {
                    Self::from_stack(*s).is_some_and(|inner| {
                        !is_shulker_box(inner)
                            && vanadite_data::item_max_stack(s.item)
                                .is_some_and(|max| s.count <= i32::from(max))
                    })
                });
            if !valid {
                return None;
            }
            item.contents = stack.contents;
        }
        Some(item)
    }

    pub fn max_damage(self) -> Option<u32> {
        vanadite_data::gameplay::item(item_name(self)?)?.max_damage
    }

    pub fn level(self, name: &str) -> u8 {
        if self.enchantments[0].1 == 0 {
            return 0;
        }
        self.enchantments
            .iter()
            .take_while(|e| e.1 != 0)
            .find(|e| enchantments().get(e.0 as usize).copied() == Some(name))
            .map_or(0, |e| e.1)
    }

    pub(super) fn apply_enchantment(&mut self, name: &str, level: u8) -> bool {
        use vanadite_data::gameplay::{enchantment, item_in_tag};
        let Some(def) = enchantment(name) else {
            return false;
        };
        let Some(base) = item_name(*self) else {
            return false;
        };
        let Some(supported) = def["supported_items"].as_str() else {
            return false;
        };
        if u64::from(level) > def["max_level"].as_u64().unwrap_or(1)
            || !supported
                .strip_prefix('#')
                .map_or(base == supported, |tag| item_in_tag(base, tag))
            || self.level(name) >= level
        {
            return false;
        }
        let mut next = *self;
        for (id, lvl) in &mut next.enchantments {
            if *lvl == 0 {
                break;
            }
            let existing = enchantments()[*id as usize];
            if existing == name {
                *lvl = level;
                continue;
            }
            if let Some(set) = def["exclusive_set"].as_str()
                && enchantment(existing).and_then(|d| d["exclusive_set"].as_str()) == Some(set)
            {
                return false;
            }
        }
        if next.level(name) == 0 && next.enchant(name, level).is_none() {
            return false;
        }
        *self = next;
        true
    }

    pub fn enchant(&mut self, name: &str, level: u8) -> Option<()> {
        let id = u8::try_from(vanadite_data::synchronized_registry_id(
            "minecraft:enchantment",
            name,
        )?)
        .ok()?;
        if level == 0 || self.level(name) != 0 {
            return None;
        }
        *self.enchantments.iter_mut().find(|e| e.1 == 0)? = (id, level);
        self.enchantments.sort_unstable_by_key(|e| (e.1 == 0, e.0));
        Some(())
    }

    /// Canonical item keys are shared between the VWF player and block entity codecs.
    pub fn saved_name(self) -> Option<String> {
        let mut name = item_name(self)?.to_owned();
        if self.damage != 0 || self.enchantments[0].1 != 0 || self.contents != 0 {
            let mut fields = Vec::new();
            if self.damage != 0 {
                fields.push(format!("damage={}", self.damage));
            }
            for (id, level) in self.enchantments {
                if level > 0 {
                    fields.push(format!("{}={level}", enchantments().get(id as usize)?));
                }
            }
            if self.contents != 0 {
                // container={slot:name*count;...}; names never contain braces or semicolons.
                let mut slots = Vec::new();
                for (i, s) in container_contents::get(self.contents).iter().enumerate() {
                    if let Some(s) = s {
                        let inner = Self::from_stack(*s)?.saved_name()?;
                        slots.push(format!("{i}:{inner}*{}", s.count));
                    }
                }
                fields.push(format!("container={{{}}}", slots.join(";")));
            }
            name.push('[');
            name.push_str(&fields.join(","));
            name.push(']');
        }
        Some(name)
    }

    pub fn from_saved_name(name: &str) -> Option<Self> {
        let Some((id, props)) = name.split_once('[') else {
            return item_id(name);
        };
        let mut item = item_id(id)?;
        for prop in split_top_level(props.strip_suffix(']')?) {
            let (key, value) = prop.split_once('=')?;
            if key == "container" {
                let mut slots = vec![None; 27];
                for entry in value.strip_prefix('{')?.strip_suffix('}')?.split(';') {
                    if entry.is_empty() {
                        continue;
                    }
                    let (slot, rest) = entry.split_once(':')?;
                    let (name, count) = rest.rsplit_once('*')?;
                    let inner = Self::from_saved_name(name)?;
                    *slots.get_mut(slot.parse::<usize>().ok()?)? =
                        Some(inner.stack(count.parse().ok()?));
                }
                item.contents = container_contents::intern(&slots);
                // Validates like a stack received from a client.
                item = Self::from_stack(item.stack(1))?;
            } else if key == "damage" {
                item.damage = value.parse().ok()?;
                if item.damage >= item.max_damage()? {
                    return None;
                }
            } else {
                item.enchant(key, value.parse().ok()?)?;
            }
        }
        Some(item)
    }
}

impl Player {
    pub(super) fn wear(&mut self, slot: usize, amount: u32) {
        if amount == 0 || !matches!(self.game_mode, GameMode::Survival | GameMode::Adventure) {
            return;
        }
        let Some((mut item, count)) = self.inventory[slot] else {
            return;
        };
        let Some(limit) = item.max_damage() else {
            return;
        };
        let unbreaking = u64::from(item.level("minecraft:unbreaking"));
        let loss = if unbreaking == 0 {
            amount
        } else {
            (0..amount)
                .filter(|_| {
                    ((5..=8).contains(&slot) && self.wear_rng.next_f32() < 0.6)
                        || self.wear_rng.next_u64().is_multiple_of(1 + unbreaking)
                })
                .count() as u32
        };
        if loss == 0 {
            return;
        }
        item.damage = item.damage.saturating_add(loss);
        self.inventory[slot] = (item.damage < limit).then_some((item, count));
        self.send_slots(&[slot]);
    }

    pub(super) fn protection(&self, kind: &str) -> f32 {
        if matches!(
            kind,
            "minecraft:out_of_world" | "minecraft:generic_kill" | "minecraft:starve"
        ) {
            return 1.0;
        }
        let mut points = 0u32;
        for &(piece, _) in self.inventory[5..9].iter().flatten() {
            points += u32::from(piece.level("minecraft:protection"));
            points += match kind {
                "minecraft:fall" => 3 * u32::from(piece.level("minecraft:feather_falling")),
                "minecraft:lava"
                | "minecraft:in_fire"
                | "minecraft:on_fire"
                | "minecraft:hot_floor"
                | "minecraft:campfire" => 2 * u32::from(piece.level("minecraft:fire_protection")),
                "minecraft:explosion" | "minecraft:player_explosion" => {
                    2 * u32::from(piece.level("minecraft:blast_protection"))
                }
                _ => 0,
            };
        }
        1.0 - points.min(20) as f32 / 25.0
    }
}

pub(super) fn is_shulker_box(item: Item) -> bool {
    item_name(item).is_some_and(|name| name.ends_with("shulker_box"))
}

/// Splits `a,b[c,d],e{f,g}` at the commas outside brackets and braces.
fn split_top_level(text: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (i, c) in text.char_indices() {
        match c {
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_protocol::{Decode, Encode, Reader};

    #[test]
    fn shulker_contents_survive_the_wire_and_saved_names() {
        let mut sword = item_id("minecraft:iron_sword").expect("sword");
        sword.damage = 3;
        sword.enchant("minecraft:sharpness", 2).expect("sharpness");
        let gems = item_id("minecraft:emerald").expect("emerald");
        let mut slots = vec![None; 27];
        slots[0] = Some(gems.stack(11));
        slots[5] = Some(sword.stack(1));
        let mut boxed = item_id("minecraft:red_shulker_box").expect("box");
        boxed.contents = container_contents::intern(&slots);
        assert_ne!(boxed.contents, 0);
        let key = boxed.saved_name().expect("key");
        assert!(key.contains("container={0:minecraft:emerald*11;5:minecraft:iron_sword["));
        assert_eq!(Item::from_saved_name(&key), Some(boxed));

        let mut raw = vec![];
        boxed.stack(1).encode(&mut raw);
        let decoded = ItemStack::decode(&mut Reader::new(&raw)).expect("stack");
        assert_eq!(Item::from_stack(decoded), Some(boxed));

        // No box inside a box, and no contents on other items.
        let mut nested = vec![None; 27];
        nested[0] = Some(boxed.stack(1));
        let mut outer = item_id("minecraft:blue_shulker_box").expect("box");
        outer.contents = container_contents::intern(&nested);
        assert_eq!(Item::from_stack(outer.stack(1)), None);
        let mut chest = item_id("minecraft:chest").expect("chest");
        chest.contents = boxed.contents;
        assert_eq!(Item::from_stack(chest.stack(1)), None);
    }

    #[test]
    fn component_round_trip_and_stack_identity() {
        let mut pick = item_id("minecraft:diamond_pickaxe").expect("pick");
        assert_eq!(pick.max_damage(), Some(1561));
        pick.damage = 389;
        pick.enchant("minecraft:unbreaking", 3).expect("unbreaking");
        pick.enchant("minecraft:efficiency", 5).expect("efficiency");
        let key = pick.saved_name().expect("key");
        assert_eq!(Item::from_saved_name(&key), Some(pick));
        let mut raw = vec![];
        pick.stack(1).encode(&mut raw);
        let mut r = Reader::new(&raw);
        let decoded = ItemStack::decode(&mut r).expect("stack");
        r.finish().expect("no trailing bytes");
        assert_eq!(Item::from_stack(decoded), Some(pick));
        assert_ne!(pick, Item::new(pick.id));
        assert_eq!(
            Item::from_saved_name("minecraft:diamond_pickaxe[damage=1561]"),
            None
        );
    }
}
