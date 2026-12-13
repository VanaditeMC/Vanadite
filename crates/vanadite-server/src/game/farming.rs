//! Field work and random block ticks. A loaded section is sampled only once per tick,
//! even if several players are within simulation distance.
use super::{
    Game,
    blocks::{Dir, step},
    player::{Outbox, Player, TickCtx, item_name},
};
use crate::config::GameMode;
use vanadite_data::{BlockState, Fluid, default_state};
use vanadite_packets::play as p;
use vanadite_world::{BlockPos, World};

fn max_age(state: BlockState) -> Option<u8> {
    Some(match state.block().name {
        "minecraft:wheat" | "minecraft:potatoes" | "minecraft:carrots" => 7,
        "minecraft:beetroots" | "minecraft:sweet_berry_bush" | "minecraft:nether_wart" => 3,
        _ => return None,
    })
}

fn grow(state: BlockState, amount: u8) -> Option<BlockState> {
    let age = state.get("age")?.parse::<u8>().ok()?;
    let max = max_age(state)?;
    (age < max).then(|| state.with("age", &age.saturating_add(amount).min(max).to_string()))
}

fn tool_action(tool: &str, old: BlockState, clear: bool) -> Option<BlockState> {
    let name = old.block().name;
    if tool.ends_with("_hoe") && clear {
        match name {
            "minecraft:grass_block" | "minecraft:dirt" | "minecraft:dirt_path" => {
                return Some(default_state("minecraft:farmland"));
            }
            "minecraft:coarse_dirt" => return Some(default_state("minecraft:dirt")),
            _ => {}
        }
    }
    if tool.ends_with("_shovel")
        && clear
        && matches!(
            name,
            "minecraft:grass_block"
                | "minecraft:dirt"
                | "minecraft:coarse_dirt"
                | "minecraft:podzol"
                | "minecraft:mycelium"
                | "minecraft:rooted_dirt"
        )
    {
        return Some(default_state("minecraft:dirt_path"));
    }
    if tool.ends_with("_axe") {
        let stripped = vanadite_data::block_by_name(&format!(
            "minecraft:stripped_{}",
            name.strip_prefix("minecraft:")?
        ))?;
        return Some(stripped.default_state.with("axis", old.get("axis")?));
    }
    None
}

impl Player {
    pub(super) fn use_tool(
        &mut self,
        u: &p::UseItemOn,
        ctx: &TickCtx<'_>,
        out: &mut Outbox,
    ) -> bool {
        let pos = BlockPos::new(u.pos.x, u.pos.y, u.pos.z);
        if !matches!(self.game_mode, GameMode::Creative | GameMode::Survival)
            || !self.in_reach(u.pos)
            || !self.loaded.contains(&pos.chunk())
            || !matches!(u.hand.0, 0 | 1)
        {
            return false;
        }
        let slot = self.hand_slot(u.hand.0);
        let Some(tool) = self.inventory[slot].and_then(|s| item_name(s.0)) else {
            return false;
        };
        let Some(old) = ctx.world.block(pos) else {
            return false;
        };
        let meal = tool == "minecraft:bone_meal";
        let new = if meal && old.block().name != "minecraft:nether_wart" {
            let amount = 2 + (self.wear_rng.next_u64() % 4) as u8;
            grow(
                old,
                match old.block().name {
                    "minecraft:beetroots" => amount / 3,
                    "minecraft:sweet_berry_bush" => 1,
                    _ => amount,
                },
            )
        } else {
            let clear = u.face.0 != 0
                && ctx
                    .world
                    .block(step(pos, Dir::Up))
                    .is_some_and(|s| s.is_air());
            tool_action(tool, old, clear)
        };
        let Some(new) = new else { return false };
        if new != old && !ctx.world.replace_block(pos, old, new) {
            return false;
        }
        out.block_changes.push((pos, new));
        if self.game_mode == GameMode::Survival {
            if meal {
                self.take_from_slot(slot, 1);
                self.send_slots(&[slot]);
            } else {
                self.wear(slot, 1);
            }
        }
        true
    }
}

fn soil_speed(world: &World, pos: BlockPos, state: BlockState) -> f32 {
    let mut speed = 1.0;
    let (mut x_pair, mut z_pair, mut diagonal) = (false, false, false);
    for dx in -1..=1 {
        for dz in -1..=1 {
            let at = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
            if let Some(soil) = world.block(step(at, Dir::Down))
                && soil.block().name == "minecraft:farmland"
            {
                let fertility = if soil.get("moisture") == Some("0") {
                    1.0
                } else {
                    3.0
                };
                speed += if at == pos {
                    fertility
                } else {
                    fertility / 4.0
                };
            }
            if at != pos
                && world
                    .block(at)
                    .is_some_and(|s| s.block().name == state.block().name)
            {
                if dx == 0 {
                    z_pair = true
                } else if dz == 0 {
                    x_pair = true
                } else {
                    diagonal = true
                }
            }
        }
    }
    if diagonal || x_pair && z_pair {
        speed * 0.5
    } else {
        speed
    }
}

fn farmland(world: &World, pos: BlockPos, state: BlockState, rain: bool) -> Option<BlockState> {
    let above = world.block(step(pos, Dir::Up))?;
    if above.is_full_cube() {
        return Some(default_state("minecraft:dirt"));
    }
    let mut moisture = state.get("moisture")?.parse::<u8>().ok()?;
    let exposed = rain
        && world.loaded_chunk(pos.chunk())?.light().sky(
            pos.x,
            pos.y + 1 - world.geometry.min_y,
            pos.z,
        ) == 15;
    let water = exposed
        || (-4..=4).any(|x| {
            (-4..=4).any(|z| {
                (0..=1).any(|y| {
                    world
                        .block(BlockPos::new(pos.x + x, pos.y + y, pos.z + z))
                        .is_some_and(|s| s.fluid() == Fluid::Water)
                })
            })
        });
    if water {
        moisture = 7
    } else if moisture > 0 {
        moisture -= 1
    } else if above.is_air() {
        return Some(default_state("minecraft:dirt"));
    }
    Some(state.with("moisture", &moisture.to_string()))
}

impl Game {
    pub(super) fn tick_crops(&mut self) {
        if self.players.is_empty() {
            return;
        }
        let radius = i32::from(self.shared.config.server.simulation_distance);
        let mut selected = vec![];
        let day = self.level.day_time.rem_euclid(24000);
        let dark = match day {
            12000..=13999 => ((day - 12000) * 11 / 2000) as u8,
            14000..=22000 => 11,
            22001.. => ((24000 - day) * 11 / 2000) as u8,
            _ => 0,
        };
        let dark = dark.max([0, 3, 7][usize::from(self.level.weather)]);
        for (pos, entry) in self.world.chunks().entries() {
            if !self
                .players
                .iter()
                .any(|pl| pl.game_mode != GameMode::Spectator && pl.chunk().distance(pos) <= radius)
            {
                continue;
            }
            let chunk = entry.read();
            for (si, section) in chunk.sections.iter().enumerate() {
                if section.is_empty() {
                    continue;
                }
                for _ in 0..self.level.random_tick_speed {
                    let random = self.rng.next_u64() as usize;
                    let (x, y, z) = (random & 15, (random >> 4) & 15, (random >> 8) & 15);
                    let block = section.get(x, y, z);
                    let soil = block.block().name == "minecraft:farmland";
                    if !soil && max_age(block).is_none() {
                        continue;
                    }
                    let at = BlockPos::new(
                        pos.x * 16 + x as i32,
                        chunk.min_y + (si * 16 + y) as i32,
                        pos.z * 16 + z as i32,
                    );
                    if !soil
                        && block.block().name != "minecraft:nether_wart"
                        && entry
                            .light()
                            .brightness(at.x, at.y - chunk.min_y, at.z, dark)
                            < 9
                    {
                        continue;
                    }
                    selected.push((at, block));
                }
            }
        }
        for (at, old) in selected {
            let next = if old.block().name == "minecraft:farmland" {
                farmland(&self.world, at, old, self.level.weather != 0)
            } else {
                let odds = match old.block().name {
                    "minecraft:nether_wart" => 10,
                    "minecraft:sweet_berry_bush" => 5,
                    "minecraft:beetroots" if self.rng.next_u64().is_multiple_of(3) => continue,
                    _ => (25.0 / soil_speed(&self.world, at, old)) as u64 + 1,
                };
                if !self.rng.next_u64().is_multiple_of(odds) {
                    continue;
                }
                grow(old, 1)
            };
            if let Some(next) = next
                && self.world.replace_block(at, old, next)
            {
                self.broadcast_block(at, next);
                if old.block().name != next.block().name {
                    self.after_block_changes(&[at]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tools_keep_log_axis_and_growth_stops_at_maturity() {
        let log = default_state("minecraft:oak_log").with("axis", "x");
        let stripped = tool_action("minecraft:stone_axe", log, false).expect("strip");
        assert_eq!(stripped.block().name, "minecraft:stripped_oak_log");
        assert_eq!(stripped.get("axis"), Some("x"));
        let dirt = default_state("minecraft:dirt");
        assert!(tool_action("minecraft:iron_hoe", dirt, false).is_none());
        assert_eq!(
            tool_action("minecraft:iron_hoe", dirt, true),
            Some(default_state("minecraft:farmland"))
        );
        for (name, max) in [
            ("minecraft:wheat", "7"),
            ("minecraft:beetroots", "3"),
            ("minecraft:nether_wart", "3"),
        ] {
            let mature = grow(default_state(name), 10).expect("crop");
            assert_eq!(mature.get("age"), Some(max));
            assert_eq!(grow(mature, 1), None);
        }
    }
}
