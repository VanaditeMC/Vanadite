//! Coalesced scheduled block updates, run after the region barrier. Queue positions
//! rather than speculative writes, so removing a source cancels its pending flow.
use super::{
    Game,
    blocks::{ALL, Dir, HORIZONTAL, step},
    player::{Outbox, Player, TickCtx, item_id, item_name},
};
use crate::config::GameMode;
use std::collections::{BTreeMap, HashSet, VecDeque};
use vanadite_data::{BlockState, Fluid, default_state};
use vanadite_world::BlockPos;

#[derive(Default)]
pub(super) struct Scheduled {
    queue: BTreeMap<i64, VecDeque<BlockPos>>,
    queued: HashSet<BlockPos>,
}

impl Scheduled {
    pub fn push(&mut self, at: i64, pos: BlockPos) {
        if self.queued.insert(pos) {
            self.queue.entry(at).or_default().push_back(pos);
        }
    }

    fn next(&mut self, now: i64) -> Option<BlockPos> {
        let mut first = self.queue.first_entry()?;
        if *first.key() > now {
            return None;
        }
        let pos = first.get_mut().pop_front()?;
        if first.get().is_empty() {
            first.remove();
        }
        self.queued.remove(&pos);
        Some(pos)
    }

    pub fn snapshot(&self) -> Vec<(i64, BlockPos)> {
        self.queue
            .iter()
            .flat_map(|(&tick, positions)| positions.iter().map(move |&pos| (tick, pos)))
            .collect()
    }
}

fn liquid(state: BlockState) -> Option<(&'static str, u8)> {
    let name = state.block().name;
    if !matches!(name, "minecraft:water" | "minecraft:lava") {
        return None;
    }
    Some((name, state.get("level")?.parse().ok()?))
}

fn falls(state: BlockState) -> bool {
    let name = state.block().name;
    matches!(
        name,
        "minecraft:sand"
            | "minecraft:red_sand"
            | "minecraft:gravel"
            | "minecraft:suspicious_sand"
            | "minecraft:suspicious_gravel"
            | "minecraft:anvil"
            | "minecraft:chipped_anvil"
            | "minecraft:damaged_anvil"
            | "minecraft:dragon_egg"
    ) || name.ends_with("_concrete_powder")
}

fn open(state: BlockState) -> bool {
    state.is_air() || state.is_replaceable() && state.fluid() == Fluid::None
}

impl Game {
    pub(super) fn schedule_near(&mut self, pos: BlockPos) {
        for p in std::iter::once(pos).chain(ALL.map(|dir| step(pos, dir))) {
            let Some(state) = self.world.block(p) else {
                continue;
            };
            let delay = match liquid(state) {
                Some(("minecraft:lava", _)) => 30,
                Some(_) => 5,
                None if falls(state) => 2,
                _ => continue,
            };
            self.scheduled.push(self.level.game_time + delay, p);
        }
    }

    pub(super) fn tick_scheduled(&mut self) {
        for _ in 0..1024 {
            let Some(pos) = self.scheduled.next(self.level.game_time) else {
                break;
            };
            let Some(state) = self.world.block(pos) else {
                self.scheduled.push(self.level.game_time + 100, pos);
                continue;
            };
            if let Some((name, level)) = liquid(state) {
                self.flow(pos, state, name, level);
            } else if falls(state) {
                self.fall_block(pos, state);
            }
        }
    }

    fn change_scheduled(&mut self, pos: BlockPos, old: BlockState, new: BlockState) {
        if !self.world.replace_block(pos, old, new) {
            return;
        }
        self.broadcast_block(pos, new);
        if !old.is_air() && liquid(old).is_none() && !falls(old) {
            self.drop_block_loot(pos, old, None);
        }
        self.after_block_changes(&[pos]);
    }

    fn fall_block(&mut self, pos: BlockPos, state: BlockState) {
        let below = step(pos, Dir::Down);
        let Some(old) = self.world.block(below) else {
            return;
        };
        if below.y < self.world.geometry.min_y {
            self.change_scheduled(pos, state, BlockState::AIR);
            return;
        }
        if let Some(color) = state.block().name.strip_suffix("_concrete_powder")
            && (old.fluid() == Fluid::Water
                || HORIZONTAL.iter().any(|&dir| {
                    self.world
                        .block(step(pos, dir))
                        .is_some_and(|s| s.fluid() == Fluid::Water)
                }))
        {
            self.change_scheduled(pos, state, default_state(&format!("{color}_concrete")));
            return;
        }
        if !open(old) && liquid(old).is_none() {
            return;
        }
        if !self.world.replace_block(pos, state, BlockState::AIR) {
            return;
        }
        if !self.world.replace_block(below, old, state) {
            self.world.replace_block(pos, BlockState::AIR, state);
            return;
        }
        if !old.is_air() && liquid(old).is_none() {
            self.drop_block_loot(below, old, None);
        }
        self.broadcast_block(pos, BlockState::AIR);
        self.broadcast_block(below, state);
        self.after_block_changes(&[pos, below]);
    }

    fn flow(&mut self, pos: BlockPos, state: BlockState, name: &str, level: u8) {
        let lava = name == "minecraft:lava";
        let below = step(pos, Dir::Down);
        let Some(floor) = self.world.block(below) else {
            return;
        };
        let neighbors = HORIZONTAL.map(|dir| step(pos, dir));
        let above = self.world.block(step(pos, Dir::Up));
        if lava
            && neighbors
                .iter()
                .filter_map(|&p| self.world.block(p))
                .chain(above)
                .any(|s| s.fluid() == Fluid::Water)
        {
            self.change_scheduled(
                pos,
                state,
                default_state(if level == 0 {
                    "minecraft:obsidian"
                } else {
                    "minecraft:cobblestone"
                }),
            );
            return;
        }
        let cost = if lava { 2 } else { 1 };
        if level != 0 {
            let mut sources = 0;
            let mut incoming = 8;
            for p in neighbors {
                if let Some((kind, n)) = self.world.block(p).and_then(liquid)
                    && name == kind
                {
                    if n == 0 {
                        sources += 1;
                    }
                    incoming = incoming.min((n % 8) + cost);
                }
            }
            let want = if !lava
                && sources >= 2
                && (floor.is_full_cube() || liquid(floor) == Some((name, 0)))
            {
                Some(0)
            } else if above.and_then(liquid).is_some_and(|v| v.0 == name) {
                Some(8)
            } else if incoming < 8 {
                Some(incoming)
            } else {
                None
            };
            if want != Some(level) {
                self.change_scheduled(
                    pos,
                    state,
                    want.map_or(BlockState::AIR, |l| state.with("level", &l.to_string())),
                );
                return;
            }
        }
        if lava && floor.fluid() == Fluid::Water && liquid(floor).is_some() {
            self.change_scheduled(below, floor, default_state("minecraft:stone"));
            return;
        }
        let downward = open(floor) || liquid(floor).is_some_and(|(n, l)| n == name && l != 0);
        if downward && below.y >= self.world.geometry.min_y {
            self.change_scheduled(below, floor, state.with("level", "8"));
            if level != 0 {
                return;
            }
        }
        let next = level % 8 + cost;
        if next >= 8 {
            return;
        }
        let flowing = state.with("level", &next.to_string());
        for p in neighbors {
            let Some(old) = self.world.block(p) else {
                continue;
            };
            if open(old) || liquid(old).is_some_and(|(n, l)| n == name && l < 8 && next < l) {
                self.change_scheduled(p, old, flowing);
            }
        }
    }
}

impl Player {
    /// Empty buckets target a source along the view ray. The 26.4 client sends
    /// UseItem (no block position) for this action.
    pub(super) fn fill_bucket(&mut self, hand: i32, ctx: &TickCtx<'_>, out: &mut Outbox) -> bool {
        let slot = self.hand_slot(hand);
        if self.inventory[slot].and_then(|s| item_name(s.0)) != Some("minecraft:bucket")
            || !matches!(self.game_mode, GameMode::Creative | GameMode::Survival)
        {
            return false;
        }
        let (yaw, pitch) = (
            f64::from(self.rot.0).to_radians(),
            f64::from(self.rot.1).to_radians(),
        );
        let eye = if self.look.pose == vanadite_packets::play::data::pose::CROUCHING {
            1.27
        } else {
            1.62
        };
        let mut last = None;
        for i in 0..=90 {
            let d = f64::from(i) * 0.05;
            let pos = BlockPos::new(
                (self.pos.0 - d * yaw.sin() * pitch.cos()).floor() as i32,
                (self.pos.1 + eye - d * pitch.sin()).floor() as i32,
                (self.pos.2 + d * yaw.cos() * pitch.cos()).floor() as i32,
            );
            if last == Some(pos) {
                continue;
            }
            last = Some(pos);
            let Some(state) = ctx.world.block(pos) else {
                return false;
            };
            if let Some((kind, 0)) = liquid(state) {
                let Some(filled) = item_id(&format!("{kind}_bucket")) else {
                    return false;
                };
                if !self.loaded.contains(&pos.chunk())
                    || !ctx.world.replace_block(pos, state, BlockState::AIR)
                {
                    return false;
                }
                out.block_changes.push((pos, BlockState::AIR));
                if self.game_mode == GameMode::Survival {
                    self.take_from_slot(slot, 1);
                    if self.inventory[slot].is_none() {
                        self.inventory[slot] = Some((filled, 1))
                    } else if self.give(filled, 1, 1) > 0 {
                        self.pending_drops.push((filled, 1));
                    }
                    self.send_slots(&[slot]);
                }
                return true;
            }
            if !state.collision_boxes().is_empty() {
                break;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn positions_are_coalesced_and_processed_in_tick_order() {
        let mut ticks = Scheduled::default();
        let p = BlockPos::new(-1, 40, 0);
        ticks.push(15, p);
        ticks.push(25, p);
        ticks.push(9, step(p, Dir::Up));
        assert_eq!(ticks.next(8), None);
        assert_eq!(ticks.next(15), Some(step(p, Dir::Up)));
        assert_eq!(ticks.snapshot(), [(15, p)]);
        assert_eq!(ticks.next(15), Some(p));
        assert_eq!(ticks.next(50), None);
        assert_eq!(
            liquid(default_state("minecraft:water")),
            Some(("minecraft:water", 0))
        );
    }
}
