//! Overworld mobs. Players submit intents from their regions. The game thread
//! resolves each hit, pair and drop once, using the completed movement snapshot.
mod navigation;

use super::{
    Game,
    loot::Rng,
    physics::{Aabb, collide},
    player::{Player, item_id, item_name},
};
use crate::config::{Difficulty, GameMode};
use std::collections::{HashSet, VecDeque};
use vanadite_packets::play as p;
use vanadite_protocol::{LpVec3, Uuid, VarInt};
use vanadite_vwf::MobData;
use vanadite_world::{BlockPos, World};

type Pos = (f64, f64, f64);
pub(super) const SPECIES: [&str; 5] = [
    "minecraft:cow",
    "minecraft:sheep",
    "minecraft:pig",
    "minecraft:chicken",
    "minecraft:zombie",
];

fn block(p: Pos) -> BlockPos {
    BlockPos::new(p.0.floor() as i32, p.1.floor() as i32, p.2.floor() as i32)
}
fn center(p: BlockPos) -> Pos {
    (p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5)
}
fn distance(a: Pos, b: Pos) -> f64 {
    (a.0 - b.0).powi(2) + (a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)
}
fn health(kind: &str) -> f32 {
    match kind {
        "minecraft:zombie" => 20.0,
        "minecraft:chicken" => 4.0,
        "minecraft:sheep" => 8.0,
        _ => 10.0,
    }
}

#[derive(Debug)]
pub(super) struct Mob {
    data: MobData,
    id: i32,
    uuid: Uuid,
    registry: i32,
    pub(super) viewers: HashSet<i32>,
    path: VecDeque<Pos>,
    cooldown: u8,
    hurt: u8,
    contact: u8,
    fire: u16,
    velocity: [f64; 3],
    on_ground: bool,
    dirty: bool,
    yaw: f32,
    sent: Pos,
    last_hit: u16,
    panic: u8,
}

impl Mob {
    fn hostile(&self) -> bool {
        self.data.kind == "minecraft:zombie"
    }
    fn bounds(&self) -> Aabb {
        let (w, h) = match self.data.kind.as_str() {
            "minecraft:zombie" => (0.6, 1.95),
            "minecraft:chicken" => (0.4, 0.7),
            "minecraft:pig" => (0.9, 0.9),
            "minecraft:sheep" => (0.9, 1.3),
            _ => (0.9, 1.4),
        };
        let scale = if self.data.age < 0 { 0.5 } else { 1.0 };
        Aabb::at(self.data.pos, w * scale, h * scale)
    }
    fn eats(&self, player: &Player, slot: usize) -> bool {
        let Some(food) = player.inventory[slot].and_then(|s| item_name(s.0)) else {
            return false;
        };
        let tag = match self.data.kind.as_str() {
            "minecraft:cow" => "minecraft:cow_food",
            "minecraft:sheep" => "minecraft:sheep_food",
            "minecraft:chicken" => "minecraft:chicken_food",
            "minecraft:pig" => "minecraft:pig_food",
            _ => return false,
        };
        vanadite_data::gameplay::item_in_tag(food, tag)
    }

    fn movement(&mut self, world: &World) {
        let pos = self.data.pos;
        let mut v = self.velocity;
        if let Some(&next) = self.path.front() {
            let (dx, dz) = (next.0 - pos.0, next.2 - pos.2);
            let d = dx.hypot(dz);
            if d < 0.09 && (next.1 - pos.1).abs() < 0.6 {
                self.path.pop_front();
            } else if d > 0.001 {
                let speed = d.min(if self.panic > 0 {
                    0.22
                } else if self.hostile() {
                    0.115
                } else {
                    0.098
                });
                self.yaw = (-dx).atan2(dz).to_degrees() as f32;
                v[0] += dx * speed / d;
                v[2] += dz * speed / d;
                if self.on_ground && next.1 - pos.1 > 0.4 {
                    v[1] = 0.42;
                }
            }
        }
        let in_water = world
            .block(block(pos))
            .is_some_and(|s| s.fluid() == vanadite_data::Fluid::Water);
        if in_water {
            v[1] = 0.04;
            self.fire = 0
        }
        let (delta, stopped) = collide(world, self.bounds(), v);
        self.on_ground = stopped[1] && v[1] <= 0.0;
        self.data.pos = (pos.0 + delta[0], pos.1 + delta[1], pos.2 + delta[2]);
        for axis in [0, 2] {
            self.velocity[axis] *= if stopped[axis] { 0.0 } else { 0.65 };
        }
        self.velocity[1] = ((if stopped[1] { 0.0 } else { v[1] }) - 0.08) * 0.98;
        if self.data.kind == "minecraft:chicken" {
            self.velocity[1] = self.velocity[1].max(-0.15);
        }
    }

    fn sync(&mut self, players: &mut [Player], tick: i64) {
        let alive = self.data.health > 0.0;
        let (x, y, z) = self.data.pos;
        let pos = block(self.data.pos);
        let moved = self.sent != self.data.pos && tick % 3 == 0;
        for player in players {
            if !alive
                || !player.loaded.contains(&pos.chunk())
                || distance(player.pos, self.data.pos) > 80.0 * 80.0
            {
                if self.viewers.remove(&player.entity_id) {
                    if !alive {
                        player.send(&p::EntityEvent {
                            entity_id: self.id,
                            event: p::entity_event::DEATH,
                        });
                    }
                    player.send(&p::RemoveEntities {
                        entity_ids: vec![VarInt(self.id)],
                    });
                }
                continue;
            }
            let new = self.viewers.insert(player.entity_id);
            if new {
                player.send(&p::AddEntity {
                    entity_id: VarInt(self.id),
                    uuid: self.uuid,
                    entity_type: VarInt(self.registry),
                    x,
                    y,
                    z,
                    velocity: LpVec3::default(),
                    pitch: 0,
                    yaw: p::angle(self.yaw),
                    head_yaw: p::angle(self.yaw),
                    data: VarInt(0),
                });
            } else if moved {
                player.send(&p::EntityPositionSync {
                    entity_id: VarInt(self.id),
                    path_type: VarInt(0),
                    x,
                    y,
                    z,
                    yaw: self.yaw,
                    pitch: 0.0,
                    head_yaw: self.yaw,
                    on_ground: self.on_ground,
                });
                player.send(&p::RotateHead {
                    entity_id: VarInt(self.id),
                    head_yaw: p::angle(self.yaw),
                });
            }
            if self.dirty || new {
                let mut data = p::EntityData::default()
                    .float(p::data::HEALTH, self.data.health)
                    .byte(p::data::SHARED_FLAGS, u8::from(self.fire > 0));
                if !self.hostile() {
                    data.0
                        .extend([16, p::data::BOOLEAN as u8, u8::from(self.data.age < 0)]);
                }
                player.send(&p::SetEntityData {
                    entity_id: VarInt(self.id),
                    data,
                });
            }
        }
        if moved {
            self.sent = self.data.pos
        }
        self.dirty = false;
    }

    fn ai(
        &mut self,
        players: &[Player],
        world: &World,
        goal: Option<Pos>,
        rng: &mut Rng,
        tick: i64,
    ) {
        if (tick + i64::from(self.id)) % 10 != 0 || !self.on_ground {
            return;
        }
        let pos = self.data.pos;
        let target = goal.or_else(|| {
            players
                .iter()
                .filter(|p| {
                    if p.removed.is_some() || p.is_dead() || p.game_mode == GameMode::Spectator {
                        return false;
                    }
                    if self.hostile() {
                        p.game_mode != GameMode::Creative && distance(p.pos, pos) < 35.0 * 35.0
                    } else {
                        distance(p.pos, pos) < 100.0
                            && (self.eats(p, p.hand_slot(0)) || self.eats(p, 45))
                    }
                })
                .min_by(|a, b| distance(a.pos, pos).total_cmp(&distance(b.pos, pos)))
                .map(|p| p.pos)
        });
        if self.panic == 0
            && let Some(dest) = target
        {
            if distance(pos, dest) > 2.0 {
                self.path = navigation::path(world, block(pos), block(dest));
            } else {
                self.path.clear();
            }
        } else if self.path.is_empty() && (self.panic > 0 || rng.next_u64().is_multiple_of(9)) {
            let mut dest = block(pos);
            dest.x += (rng.next_u64() % 13) as i32 - 6;
            dest.z += (rng.next_u64() % 13) as i32 - 6;
            self.path = navigation::path(world, block(pos), dest);
        }
    }
}
impl Game {
    fn natural_spawns(&mut self) {
        if !self.level.spawn_mobs || self.level.game_time % 20 != 0 {
            return;
        }
        let dark = matches!(self.level.day_time.rem_euclid(24000), 13000..=23000);
        let spawn_animals = self.level.game_time % 400 == 0;
        if !dark && !spawn_animals {
            return;
        }
        let origins: Vec<_> = self
            .players
            .iter()
            .filter(|p| p.game_mode != GameMode::Spectator && !p.is_dead())
            .map(|p| p.pos)
            .collect();
        for origin in &origins {
            let count = self
                .mobs
                .iter()
                .filter(|m| m.hostile() == dark && distance(m.data.pos, *origin) < 128. * 128.)
                .count();
            if count >= if dark { 20 } else { 10 }
                || dark && self.shared.config.server.difficulty == Difficulty::Peaceful
            {
                continue;
            }
            let kind = if dark {
                "minecraft:zombie"
            } else {
                SPECIES[(self.rng.next_u64() % 4) as usize]
            };
            for _ in 0..8 {
                let x = origin.0.floor() as i32 + (self.rng.next_u64() % 97) as i32 - 48;
                let z = origin.2.floor() as i32 + (self.rng.next_u64() % 97) as i32 - 48;
                let mut at = BlockPos::new(x, self.world.geometry.min_y, z);
                let Some(entry) = self.world.loaded_chunk(at.chunk()) else {
                    continue;
                };
                if at.chunk().distance(block(*origin).chunk())
                    > i32::from(self.shared.config.server.simulation_distance)
                {
                    continue;
                }
                let c = entry.read();
                let Some(y) = (c.min_y..c.max_y())
                    .rev()
                    .find(|&y| !c.block(x, y, z).is_air())
                else {
                    continue;
                };
                let support = c.block(x, y, z);
                drop(c);
                if !dark && support.block().name != "minecraft:grass_block" {
                    continue;
                }
                at.y = y + 1;
                let light = entry.light().brightness(
                    x,
                    at.y - self.world.geometry.min_y,
                    z,
                    if dark { 15 } else { 0 },
                );
                if (dark && light != 0)
                    || (!dark && light < 9)
                    || !navigation::stands(&*self.world, at)
                {
                    continue;
                }
                let mut spawned = false;
                for i in 0..if dark { 1 } else { 3 } {
                    let p = BlockPos::new(x + i, at.y, z);
                    let pos = center(p);
                    if !navigation::stands(&*self.world, p)
                        || origins.iter().any(|&v| distance(v, pos) <= 24. * 24.)
                        || self.mobs.iter().any(|m| distance(m.data.pos, pos) < 1.)
                    {
                        continue;
                    }
                    spawned |= self.summon_mob(kind, pos);
                }
                if spawned {
                    break;
                }
            }
        }
    }

    fn mob_drops(&mut self, m: &Mob) {
        if m.data.age < 0 || m.data.pos.1 < f64::from(self.world.geometry.min_y) - 64.0 {
            return;
        }
        let cooked = m.fire > 0;
        let mut loot = vec![];
        match m.data.kind.as_str() {
            "minecraft:cow" => {
                loot.push(("minecraft:leather", 0, 2));
                loot.push((
                    if cooked {
                        "minecraft:cooked_beef"
                    } else {
                        "minecraft:beef"
                    },
                    1,
                    3,
                ));
            }
            "minecraft:pig" => loot.push((
                if cooked {
                    "minecraft:cooked_porkchop"
                } else {
                    "minecraft:porkchop"
                },
                1,
                3,
            )),
            "minecraft:sheep" => {
                loot.push(("minecraft:white_wool", 1, 1));
                loot.push((
                    if cooked {
                        "minecraft:cooked_mutton"
                    } else {
                        "minecraft:mutton"
                    },
                    1,
                    2,
                ));
            }
            "minecraft:chicken" => {
                loot.push(("minecraft:feather", 0, 2));
                loot.push((
                    if cooked {
                        "minecraft:cooked_chicken"
                    } else {
                        "minecraft:chicken"
                    },
                    1,
                    1,
                ));
            }
            "minecraft:zombie" => loot.push(("minecraft:rotten_flesh", 0, 2)),
            _ => {}
        }
        for (name, min, max) in loot {
            let n = min + (self.rng.next_u64() % (max - min + 1) as u64) as i32;
            if n > 0
                && let Some(item) = item_id(name)
            {
                self.drop_at_block(block(m.data.pos), item, n);
            }
        }
        if m.last_hit > 0 {
            let xp = if m.hostile() {
                5
            } else {
                1 + (self.rng.next_u64() % 3) as u32
            };
            self.spawn_experience(m.data.pos, xp);
        }
    }

    pub(super) fn tick_mobs(&mut self) {
        if self.players.is_empty() {
            return;
        }
        self.natural_spawns();
        let tick = self.level.game_time;
        let difficulty = self.shared.config.server.difficulty;
        let mut herd = std::mem::take(&mut self.mobs);
        herd.retain_mut(|m| {
            if m.hostile()
                && (difficulty == Difficulty::Peaceful
                    || self
                        .players
                        .iter()
                        .all(|p| distance(p.pos, m.data.pos) > 128. * 128.))
            {
                for player in &mut self.players {
                    if m.viewers.remove(&player.entity_id) {
                        player.send(&p::RemoveEntities {
                            entity_ids: vec![VarInt(m.id)],
                        });
                    }
                }
                return false;
            }
            true
        });
        let mut births = vec![];
        for i in 0..herd.len() {
            if herd[i].data.health <= 0.0 {
                continue;
            }
            let pos = herd[i].data.pos;
            let at = block(pos);
            let Some(entry) = self.world.loaded_chunk(at.chunk()) else {
                continue;
            };
            let active = self.players.iter().any(|p| {
                at.chunk().distance(p.chunk())
                    <= i32::from(self.shared.config.server.simulation_distance)
            });
            if !active {
                continue;
            }
            let mut mate = None;
            if herd[i].data.love > 0 {
                let other = herd
                    .iter()
                    .enumerate()
                    .find(|(j, m)| {
                        i != *j
                            && m.data.love > 0
                            && m.data.health > 0.0
                            && m.data.kind == herd[i].data.kind
                            && distance(m.data.pos, pos) < 64.0
                    })
                    .map(|p| p.0);
                if let Some(j) = other {
                    mate = Some(herd[j].data.pos);
                    if distance(herd[j].data.pos, pos) < 9.0 {
                        herd[i].contact += 1;
                    } else {
                        herd[i].contact = 0;
                    }
                    if herd[i].contact >= 60 {
                        for k in [i, j] {
                            herd[k].data.love = 0;
                            herd[k].data.age = 6000;
                            herd[k].contact = 0;
                        }
                        births.push(MobData {
                            age: -24000,
                            health: health(&herd[i].data.kind),
                            ..herd[i].data.clone()
                        });
                    }
                } else {
                    herd[i].contact = 0;
                }
            }
            let m = &mut herd[i];
            m.hurt = m.hurt.saturating_sub(1);
            m.panic = m.panic.saturating_sub(1);
            m.last_hit = m.last_hit.saturating_sub(1);
            m.cooldown = m.cooldown.saturating_sub(1);
            if m.data.age != 0 {
                m.data.age -= m.data.age.signum();
                m.dirty |= m.data.age == 0;
            }
            m.data.love = (m.data.love - 1).max(0);
            let burning = m.fire > 0;
            if m.hostile() {
                if !burning
                    && self.level.weather == 0
                    && !matches!(self.level.day_time.rem_euclid(24000), 12000..=23500)
                    && entry
                        .light()
                        .sky(at.x, at.y - self.world.geometry.min_y, at.z)
                        == 15
                {
                    m.fire = m.fire.max(160);
                }
                if m.cooldown == 0
                    && let Some(pl) = self.players.iter().position(|p| {
                        matches!(p.game_mode, GameMode::Survival | GameMode::Adventure)
                            && !p.is_dead()
                            && distance(p.pos, pos) < 3.0
                            && self.can_reach_entity(p, m.bounds())
                    })
                {
                    let damage = match difficulty {
                        Difficulty::Easy => 2.5,
                        Difficulty::Normal => 3.,
                        Difficulty::Hard => 4.5,
                        Difficulty::Peaceful => 0.,
                    };
                    self.players[pl].hurt(damage, "minecraft:mob_attack", Some(m.id));
                    m.cooldown = 20;
                }
            }
            if !burning
                && self
                    .world
                    .block(at)
                    .is_some_and(|s| s.fluid() == vanadite_data::Fluid::Lava)
            {
                m.fire = 300;
            }
            if m.fire > 0 {
                m.fire -= 1;
                if m.fire.is_multiple_of(20) && m.hurt == 0 {
                    m.data.health -= 1.;
                    m.dirty = true;
                    m.hurt = 10;
                }
            }
            m.ai(&self.players, &self.world, mate, &mut self.rng, tick);
            m.movement(&self.world);
            m.dirty |= burning != (m.fire > 0);
            if m.data.pos.1 < f64::from(self.world.geometry.min_y) - 64.0 {
                m.data.health = 0.;
            }
        }
        for mut mob in herd {
            mob.sync(&mut self.players, tick);
            if mob.data.health > 0.0 {
                self.mobs.push(mob)
            } else {
                self.mob_drops(&mob);
            }
        }
        for data in births {
            let xp = (self.rng.next_u64() % 7) as u32 + 1;
            self.spawn_experience(data.pos, xp);
            if let Err(e) = self.restore_mob(data) {
                tracing::error!("failed to spawn offspring: {e}");
            }
        }
    }
}

impl Game {
    pub(super) fn restore_mob(&mut self, data: MobData) -> std::io::Result<()> {
        if !SPECIES.contains(&data.kind.as_str())
            || ![data.pos.0, data.pos.1, data.pos.2]
                .iter()
                .all(|v| v.abs() < 3.1e7)
            || !(data.health > 0.0 && data.health <= health(&data.kind))
            || !(-24000..=6000).contains(&data.age)
            || !(0..=600).contains(&data.love)
        {
            return Err(std::io::Error::other("invalid stored mob"));
        }
        let registry = vanadite_data::static_registry_id("minecraft:entity_type", &data.kind)
            .ok_or_else(|| std::io::Error::other("missing entity registry entry"))?
            as i32;
        let id = self.allocate_entity_id();
        let uuid = self.new_uuid();
        self.mobs.push(Mob {
            sent: data.pos,
            data,
            id,
            uuid,
            registry,
            viewers: HashSet::new(),
            path: VecDeque::new(),
            cooldown: 0,
            hurt: 0,
            contact: 0,
            fire: 0,
            velocity: [0.; 3],
            on_ground: false,
            dirty: true,
            yaw: 0.0,
            last_hit: 0,
            panic: 0,
        });
        Ok(())
    }

    pub(super) fn saved_mobs(&self) -> Vec<MobData> {
        self.mobs
            .iter()
            .filter(|m| m.data.health > 0.0)
            .map(|m| m.data.clone())
            .collect()
    }

    pub(super) fn summon_mob(&mut self, name: &str, pos: Pos) -> bool {
        if self.world.loaded_chunk(block(pos).chunk()).is_none()
            || pos.1 < f64::from(self.world.geometry.min_y)
            || pos.1 >= f64::from(self.world.geometry.min_y + self.world.geometry.height)
        {
            return false;
        }
        self.restore_mob(MobData {
            kind: name.to_owned(),
            pos,
            health: health(name),
            age: 0,
            love: 0,
        })
        .is_ok()
    }

    pub(super) fn hit_mob(&mut self, attacker: i32, target: i32) -> bool {
        let Some(t) = self.mobs.iter().position(|m| m.id == target) else {
            return false;
        };
        let Some(a) = self.players.iter().position(|p| p.entity_id == attacker) else {
            return true;
        };
        let mob = &self.mobs[t];
        let pl = &self.players[a];
        if mob.data.health <= 0.0
            || mob.hurt > 0
            || !mob.viewers.contains(&attacker)
            || pl.is_dead()
            || pl.vitals.since_attack == 0
            || pl.removed.is_some()
            || pl.game_mode == GameMode::Spectator
            || pl.menu.is_some()
            || pl.is_using_item()
            || !self.can_reach_entity(pl, mob.bounds())
        {
            return true;
        }
        let pl = &mut self.players[a];
        let (damage, sprint, crit) = pl.attack_strength();
        let slot = pl.hand_slot(0);
        let tool = pl.inventory[slot].map(|s| s.0);
        let wear = tool
            .and_then(item_name)
            .and_then(vanadite_data::gameplay::item)
            .map_or(0, |i| i.damage_per_attack);
        pl.wear(slot, wear);
        if pl.game_mode != GameMode::Creative {
            pl.vitals.exhaustion = (pl.vitals.exhaustion + 0.1).min(40.0)
        }
        let mob = &mut self.mobs[t];
        mob.data.health -= if mob.hostile() {
            super::vitals::armor_reduce(damage, 2.0, 0.0)
        } else {
            damage
        };
        mob.hurt = 10;
        mob.last_hit = 100;
        mob.data.love = 0;
        mob.dirty = true;
        mob.fire = mob
            .fire
            .max(tool.map_or(0, |t| u16::from(t.level("minecraft:fire_aspect")) * 80));
        if !mob.hostile() {
            mob.panic = 80;
            mob.path.clear();
        }
        let (dx, dz) = (mob.data.pos.0 - pl.pos.0, mob.data.pos.2 - pl.pos.2);
        let scale = (if sprint { 0.9 } else { 0.4 }) / dx.hypot(dz).max(0.01);
        mob.velocity = [dx * scale, 0.32, dz * scale];
        for player in &mut self.players {
            if mob.viewers.contains(&player.entity_id) {
                if let Some(id) = vanadite_data::synchronized_registry_id(
                    "minecraft:damage_type",
                    "minecraft:player_attack",
                ) {
                    player.send(&p::DamageEvent {
                        entity_id: VarInt(target),
                        source_type: VarInt(id as i32),
                        cause: VarInt(attacker + 1),
                        direct: VarInt(attacker + 1),
                        source_position: None,
                    });
                }
                if crit {
                    player.send(&p::Animate {
                        entity_id: VarInt(target),
                        action: p::animation::CRITICAL_HIT,
                    });
                }
            }
        }
        true
    }

    pub(super) fn feed_mob(&mut self, player: i32, target: i32, hand: i32) {
        let Some(i) = self.players.iter().position(|p| p.entity_id == player) else {
            return;
        };
        let Some(t) = self.mobs.iter().position(|m| m.id == target) else {
            return;
        };
        let (p, m) = (&self.players[i], &self.mobs[t]);
        let slot = p.hand_slot(hand);
        if m.data.health <= 0.0
            || p.removed.is_some()
            || p.is_dead()
            || p.game_mode == GameMode::Spectator
            || p.menu.is_some()
            || !m.viewers.contains(&player)
            || !self.can_reach_entity(p, m.bounds())
            || m.data.age > 0
            || m.data.love > 0
            || !m.eats(p, slot)
        {
            return;
        }
        let m = &mut self.mobs[t];
        if m.data.age < 0 {
            m.data.age += (-m.data.age / 10).max(1);
            m.dirty = true
        } else {
            m.data.love = 600;
        }
        let pl = &mut self.players[i];
        if pl.game_mode != GameMode::Creative {
            pl.take_from_slot(slot, 1);
            pl.send_slots(&[slot]);
        }
        for v in &mut self.players {
            if m.viewers.contains(&v.entity_id) {
                v.send(&p::EntityEvent {
                    entity_id: target,
                    event: 18,
                });
            }
        }
    }
}
