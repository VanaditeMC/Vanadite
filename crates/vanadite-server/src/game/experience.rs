//! Experience totals, level boundaries, collectible orbs and Mending.
use super::{
    Game,
    physics::{Aabb, collide},
    player::Player,
};
use crate::config::GameMode;
use std::collections::HashSet;
use vanadite_packets::play as p;
use vanadite_protocol::{LpVec3, Uuid, VarInt};
use vanadite_world::ChunkPos;

type Pos = (f64, f64, f64);

#[derive(Debug)]
pub(super) struct Orb {
    pub(super) id: i32,
    pub(super) uuid: Uuid,
    pub(super) value: u32,
    pub(super) age: u16,
    pub(super) pos: Pos,
    pub(super) velocity: [f64; 3],
    pub(super) viewers: HashSet<i32>,
}

/// Cumulative XP at the start of a level. The largest reachable level fits in u16.
pub(super) fn level_start(level: u32) -> u64 {
    let l = u64::from(level.min(65535));
    match l {
        0..=16 => l * (l + 6),
        17..=31 => (5 * l * l + 720 - 81 * l) / 2,
        _ => (9 * l * l + 4440 - 325 * l) / 2,
    }
}

pub(super) fn split(points: u32) -> (u32, u32, u32) {
    let (mut lo, mut hi) = (0, 65535);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if level_start(mid) <= u64::from(points) {
            lo = mid
        } else {
            hi = mid
        }
    }
    let base = level_start(lo);
    (
        lo,
        points - base as u32,
        (level_start(lo + 1) - base) as u32,
    )
}

impl Player {
    pub(super) fn send_experience(&mut self) {
        let (level, points, needed) = split(self.experience);
        self.send(&p::SetExperience {
            progress: points as f32 / needed as f32,
            level: VarInt(level as i32),
            total: VarInt(self.experience as i32),
        });
    }

    pub(super) fn add_experience(&mut self, points: u32) {
        self.experience = self.experience.saturating_add(points).min(i32::MAX as u32);
        self.send_experience();
    }

    fn collect_experience(&mut self, mut points: u32) {
        self.xp_cooldown = 2;
        let mut slots: Vec<_> = (5..=8)
            .chain([self.hand_slot(0), 45])
            .filter(|&slot| {
                self.inventory[slot]
                    .is_some_and(|(item, _)| item.damage > 0 && item.level("minecraft:mending") > 0)
            })
            .collect();
        while points > 0 && !slots.is_empty() {
            let at = self.wear_rng.next_u64() as usize % slots.len();
            let slot = slots.swap_remove(at);
            if let Some((item, _)) = &mut self.inventory[slot] {
                let repaired = item.damage.min(points.saturating_mul(2));
                item.damage -= repaired;
                points -= repaired / 2;
                self.send_slots(&[slot]);
            }
        }
        if points > 0 {
            self.add_experience(points)
        }
    }
}

impl Game {
    pub(super) fn drop_player_experience(&mut self, pi: usize) {
        let player = &mut self.players[pi];
        let value = (split(player.experience).0 * 7).min(100);
        player.experience = 0;
        player.send_experience();
        let pos = player.pos;
        self.spawn_experience(pos, value);
    }

    pub(super) fn spawn_experience(&mut self, pos: Pos, mut points: u32) {
        for value in [2477, 1237, 617, 307, 149, 73, 37, 17, 7, 3, 1] {
            while points >= value {
                points -= value;
                let id = self.allocate_entity_id();
                let uuid = self.new_uuid();
                let velocity = [
                    self.rng.next_f64() * 0.4 - 0.2,
                    self.rng.next_f64() * 0.4,
                    self.rng.next_f64() * 0.4 - 0.2,
                ];
                self.orbs.push(Orb {
                    id,
                    uuid,
                    value,
                    age: 0,
                    pos,
                    velocity,
                    viewers: HashSet::new(),
                });
            }
        }
    }

    pub(super) fn tick_experience(&mut self) {
        if self.orbs.is_empty() {
            return;
        }
        let Some(kind) =
            vanadite_data::static_registry_id("minecraft:entity_type", "minecraft:experience_orb")
        else {
            return;
        };
        self.orbs.retain_mut(|orb| {
            let (x, y, z) = orb.pos;
            let chunk = ChunkPos::from_block(x.floor() as i32, z.floor() as i32);
            let mut pickup = None;
            if self.world.loaded_chunk(chunk).is_some() {
                orb.age += 1;
                orb.velocity[1] -= 0.03;
                let nearest = self
                    .players
                    .iter()
                    .enumerate()
                    .filter(|(_, pl)| {
                        !pl.is_dead()
                            && pl.removed.is_none()
                            && pl.game_mode != GameMode::Spectator
                            && pl.loaded.contains(&chunk)
                    })
                    .map(|(i, pl)| {
                        let delta = [pl.pos.0 - x, pl.pos.1 + 0.8 - y, pl.pos.2 - z];
                        (i, delta, delta.iter().map(|d| d * d).sum::<f64>())
                    })
                    .filter(|e| e.2 < 64.0)
                    .min_by(|a, b| a.2.total_cmp(&b.2));
                if let Some((i, delta, d2)) = nearest {
                    let player = &mut self.players[i];
                    let distance = d2.sqrt().max(0.0001);
                    for (v, d) in orb.velocity.iter_mut().zip(delta) {
                        *v += d / distance * (1.0 - distance / 8.0).powi(2) * 0.1;
                    }
                    if orb.age > 1
                        && player.xp_cooldown == 0
                        && Aabb::at(player.pos, 0.6, 1.8)
                            .inflate(1.0, 0.5, 1.0)
                            .intersects(&Aabb::at(orb.pos, 0.5, 0.5))
                    {
                        player.collect_experience(orb.value);
                        pickup = Some(player.entity_id);
                    }
                }
                let (d, blocked) = collide(&*self.world, Aabb::at(orb.pos, 0.5, 0.5), orb.velocity);
                orb.pos = (x + d[0], y + d[1], z + d[2]);
                let friction = if blocked[1] { 0.588 } else { 0.98 };
                for axis in [0, 2] {
                    orb.velocity[axis] *= if blocked[axis] { 0.0 } else { friction };
                }
                orb.velocity[1] *= if blocked[1] { -0.9 } else { 0.98 };
            }
            let keep = pickup.is_none()
                && orb.age < 6000
                && y > f64::from(self.world.geometry.min_y) - 64.0;
            let (x, y, z) = orb.pos;
            for pl in &mut self.players {
                if !keep || !pl.loaded.contains(&chunk) {
                    if orb.viewers.remove(&pl.entity_id) {
                        if let Some(id) = pickup {
                            pl.send(&p::TakeItemEntity {
                                item_id: VarInt(orb.id),
                                collector_id: VarInt(id),
                                amount: VarInt(1),
                            });
                        }
                        pl.send(&p::RemoveEntities {
                            entity_ids: vec![VarInt(orb.id)],
                        });
                    }
                } else if orb.viewers.insert(pl.entity_id) {
                    let [vx, vy, vz] = orb.velocity;
                    pl.send(&p::AddEntity {
                        entity_id: VarInt(orb.id),
                        uuid: orb.uuid,
                        entity_type: VarInt(kind as i32),
                        x,
                        y,
                        z,
                        velocity: LpVec3(vx, vy, vz),
                        pitch: 0,
                        yaw: 0,
                        head_yaw: 0,
                        data: VarInt(0),
                    });
                    pl.send(&p::SetEntityData {
                        entity_id: VarInt(orb.id),
                        data: p::EntityData::default().var_int(8, p::data::INT, orb.value as i32),
                    });
                } else if orb.age.is_multiple_of(3) {
                    pl.send(&p::EntityPositionSync {
                        entity_id: VarInt(orb.id),
                        path_type: VarInt(0),
                        x,
                        y,
                        z,
                        yaw: 0.0,
                        pitch: 0.0,
                        head_yaw: 0.0,
                        on_ground: false,
                    });
                }
            }
            keep
        });
    }
}

/// Inclusive XP range from mining an ore with a suitable non-Silk-Touch tool.
pub(super) fn mining_xp(name: &str) -> (u32, u32) {
    let ore = name.strip_prefix("minecraft:").unwrap_or(name);
    match ore.strip_prefix("deepslate_").unwrap_or(ore) {
        "coal_ore" => (0, 2),
        "diamond_ore" | "emerald_ore" => (3, 7),
        "lapis_ore" | "nether_quartz_ore" => (2, 5),
        "redstone_ore" => (1, 5),
        "nether_gold_ore" => (0, 1),
        "sculk" => (1, 1),
        "sculk_catalyst" | "sculk_shrieker" | "sculk_sensor" => (5, 5),
        _ => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_level_boundaries_and_partial_levels() {
        for (lvl, total, needed) in [
            (0, 0, 7),
            (1, 7, 9),
            (15, 315, 37),
            (16, 352, 42),
            (17, 394, 47),
            (30, 1395, 112),
            (31, 1507, 121),
            (32, 1628, 130),
        ] {
            assert_eq!(split(total), (lvl, 0, needed));
            assert_eq!(split(total + needed - 1), (lvl, needed - 1, needed));
        }
        let (l, p, n) = split(i32::MAX as u32);
        assert!(p < n);
        assert_eq!(level_start(l) + u64::from(p), i32::MAX as u64);
    }
}
