//! Run transfers after all player actions, before dropped-item pickup. Each move
//! has exclusive access to both containers. A rejected insertion leaves both intact.
use super::{Container, Game, double_chest_partner, insert_stack, item_name};
use crate::game::{
    blocks::{Dir, step},
    crafting::fuel_ticks,
};
use vanadite_world::BlockPos;

fn size(block: &str) -> Option<usize> {
    Some(match block {
        "minecraft:hopper" => 5,
        "minecraft:furnace" | "minecraft:smoker" | "minecraft:blast_furnace" => 3,
        "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:barrel" => 27,
        name if name.ends_with("shulker_box") => 27,
        _ => return None,
    })
}

fn transfer(src: &mut Container, dst: &mut Container, dest: &str, face: Dir) -> bool {
    for slot in 0..src.slots.len() {
        let Some((item, n)) = src.slots[slot] else {
            continue;
        };
        let name = item_name(item).unwrap_or_default();
        if src.slots.len() == 3
            && !(slot == 2
                || slot == 1 && matches!(name, "minecraft:bucket" | "minecraft:water_bucket"))
        {
            continue;
        }
        if dest.ends_with("shulker_box") && name.ends_with("shulker_box") {
            continue;
        }
        let empty_hopper = dst.slots.len() == 5 && dst.slots.iter().all(Option::is_none);
        let target = if dst.slots.len() == 3 {
            if face == Dir::Down {
                &mut dst.slots[..1]
            } else if fuel_ticks(item).is_some() || name == "minecraft:bucket" {
                &mut dst.slots[1..2]
            } else {
                continue;
            }
        } else {
            &mut dst.slots[..]
        };
        if insert_stack(target, item, 1) == 0 {
            src.slots[slot] = (n > 1).then_some((item, n - 1));
            if empty_hopper {
                dst.cooldown = 8;
            }
            return true;
        }
    }
    false
}

impl Game {
    fn hopper_exchange(&mut self, pos: BlockPos, dir: Dir) -> bool {
        let other = step(pos, dir);
        let Some(_pin) = self.world.loaded_chunk(other.chunk()) else {
            return false;
        };
        let Some(state) = self.world.block(other) else {
            return false;
        };
        let name = state.block().name;
        let pull = dir == Dir::Up;
        let Some(slots) = size(name) else {
            if pull
                && !state.is_full_cube()
                && let Some(h) = self.containers.get_mut(&pos)
            {
                for entity in &mut self.items {
                    let (x, y, z) = entity.pos;
                    if entity.count > 0
                        && (x - pos.x as f64 - 0.5).abs() < 0.625
                        && (z - pos.z as f64 - 0.5).abs() < 0.625
                        && (0.5..2.).contains(&(y - pos.y as f64))
                    {
                        let left = insert_stack(&mut h.slots, entity.item, entity.count);
                        if left < entity.count {
                            entity.count = left;
                            entity.count_dirty = true;
                            return true;
                        }
                    }
                }
            }
            return false;
        };
        let partner = double_chest_partner(&*self.world, other, state);
        let mut halves = [Some(other), partner];
        if partner.is_some() && state.get("type") == Some("left") {
            halves.swap(0, 1)
        }
        for at in halves.into_iter().flatten() {
            let Some(_half) = self.world.loaded_chunk(at.chunk()) else {
                continue;
            };
            self.load_container(at, slots);
            let [Some(h), Some(c)] = self.containers.get_disjoint_mut([&pos, &at]) else {
                continue;
            };
            let moved = if pull {
                transfer(c, h, "minecraft:hopper", Dir::Down)
            } else {
                transfer(h, c, name, dir)
            };
            if moved {
                self.notify_transfer(at);
                return true;
            }
        }
        false
    }

    fn notify_transfer(&mut self, pos: BlockPos) {
        self.store_container(pos);
        for i in 0..self.players.len() {
            if self.players[i]
                .menu
                .as_ref()
                .is_some_and(|m| m.pos == pos || m.second == Some(pos))
            {
                self.send_window(i);
            }
        }
    }

    pub(in crate::game) fn tick_hoppers(&mut self) {
        let mut active = Vec::new();
        let range = i32::from(self.shared.config.server.simulation_distance);
        self.containers.retain(|pos, c| {
            if self.world.loaded_chunk(pos.chunk()).is_none() {
                return false;
            }
            if c.slots.len() == 5
                && self
                    .players
                    .iter()
                    .any(|p| p.chunk().distance(pos.chunk()) <= range)
            {
                c.cooldown = c.cooldown.saturating_sub(1);
                if c.cooldown == 0 {
                    active.push(*pos);
                }
            }
            true
        });
        // Stable ordering, including when a chain crosses a region boundary.
        active.sort_unstable_by_key(|p| (p.y, p.x, p.z));
        for pos in active {
            let Some(_pin) = self.world.loaded_chunk(pos.chunk()) else {
                continue;
            };
            let Some(state) = self.world.block(pos) else {
                continue;
            };
            if state.block().name != "minecraft:hopper"
                || state.get("enabled") == Some("false")
                || self.containers[&pos].cooldown != 0
            {
                continue;
            }
            let Some(dir) = state.get("facing").and_then(Dir::from_name) else {
                continue;
            };
            let pushed = self.containers[&pos].slots.iter().any(Option::is_some)
                && self.hopper_exchange(pos, dir);
            let pulled = self.hopper_exchange(pos, Dir::Up);
            if pushed || pulled {
                if let Some(h) = self.containers.get_mut(&pos) {
                    h.cooldown = 8;
                }
                self.notify_transfer(pos);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::player::item_id;
    fn container(n: usize) -> Container {
        Container {
            slots: vec![None; n],
            ..Default::default()
        }
    }
    #[test]
    fn sided_smelt_and_refused_transfer_conserve_items() {
        let mut source = container(5);
        let mut furnace = container(3);
        let mut sink = container(5);
        let coal = item_id("minecraft:coal").expect("coal");
        let raw = item_id("minecraft:raw_iron").expect("raw");
        let ingot = item_id("minecraft:iron_ingot").expect("ingot");
        source.slots[0] = Some((raw, 2));
        source.slots[1] = Some((coal, 1));
        assert!(transfer(
            &mut source,
            &mut furnace,
            "minecraft:blast_furnace",
            Dir::North
        ));
        assert!(!transfer(
            &mut source,
            &mut furnace,
            "minecraft:blast_furnace",
            Dir::North
        ));
        assert_eq!(source.slots[0], Some((raw, 2)));
        assert!(transfer(
            &mut source,
            &mut furnace,
            "minecraft:blast_furnace",
            Dir::Down
        ));
        assert!(!transfer(
            &mut furnace,
            &mut sink,
            "minecraft:hopper",
            Dir::Down
        ));
        for _ in 0..100 {
            furnace.advance_furnace("minecraft:blasting");
        }
        sink.slots.fill(Some((ingot, 64)));
        assert!(!transfer(
            &mut furnace,
            &mut sink,
            "minecraft:hopper",
            Dir::Down
        ));
        assert_eq!(furnace.slots[2], Some((ingot, 1)));
        sink.slots[4] = None;
        assert!(transfer(
            &mut furnace,
            &mut sink,
            "minecraft:hopper",
            Dir::Down
        ));
        assert_eq!(sink.slots[4], Some((ingot, 1)));
        assert_eq!(furnace.experience, 700);
        assert_eq!(source.slots[0], Some((raw, 1)));
        assert_eq!(furnace.slots[2], None);
    }
}
