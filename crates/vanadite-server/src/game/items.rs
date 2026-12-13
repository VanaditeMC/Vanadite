//! Dropped items: spawning, physics, merging, pickup and despawning, and showing them to players.
//!
//! Runs on the game thread after the regions ticked.

use std::collections::HashSet;

use super::player::Item;
use vanadite_packets::Packet;
use vanadite_packets::play as p;
use vanadite_protocol::{LpVec3, Uuid, VarInt};
use vanadite_vwf::drops::DropData;
use vanadite_world::BlockPos;

use super::Game;
use super::physics::{Aabb, collide};
use crate::config::GameMode;

const SIZE: f64 = 0.25;
/// Items disappear after five minutes, like in vanilla.
const LIFETIME: u32 = 6000;
const PICKUP_DELAY: u32 = 10;
const THROWN_PICKUP_DELAY: u32 = 40;

/// An item lying in the world.
#[derive(Debug)]
pub struct ItemEntity {
    pub id: i32,
    uuid: Uuid,
    pub item: Item,
    pub count: i32,
    pub pos: (f64, f64, f64),
    vel: (f64, f64, f64),
    on_ground: bool,
    age: u32,
    pickup_delay: u32,
    /// Players that have this item spawned.
    viewers: HashSet<i32>,
    sent_pos: (f64, f64, f64),
    pub(super) count_dirty: bool,
    /// Thrown by this player (they cannot pick it up again right away).
    thrower: Option<i32>,
}

impl ItemEntity {
    fn aabb(&self) -> Aabb {
        Aabb::at(self.pos, SIZE, SIZE)
    }

    fn spawn_payloads(&self, entity_type: i32) -> Vec<Vec<u8>> {
        vec![
            p::AddEntity {
                entity_id: VarInt(self.id),
                uuid: self.uuid,
                entity_type: VarInt(entity_type),
                x: self.pos.0,
                y: self.pos.1,
                z: self.pos.2,
                velocity: LpVec3(self.vel.0, self.vel.1, self.vel.2),
                pitch: 0,
                yaw: 0,
                head_yaw: 0,
                data: VarInt(0),
            }
            .to_payload(),
            self.data_payload(),
        ]
    }

    fn data_payload(&self) -> Vec<u8> {
        p::SetEntityData {
            entity_id: VarInt(self.id),
            data: p::EntityData::default().item_stack(p::data::ITEM, self.item.stack(self.count)),
        }
        .to_payload()
    }
}

impl Game {
    pub(super) fn restore_drops(&mut self) -> std::io::Result<()> {
        for d in self.vwf.load_drops()? {
            if d.item.is_empty() {
                let id = self.allocate_entity_id();
                let uuid = self.new_uuid();
                self.orbs.push(super::experience::Orb {
                    id,
                    uuid,
                    pos: d.pos,
                    velocity: d.velocity,
                    value: d.amount,
                    age: d.age as u16,
                    viewers: HashSet::new(),
                });
            } else {
                let Some(item) = Item::from_saved_name(&d.item) else {
                    return Err(std::io::Error::other("unrecognized saved drop"));
                };
                if d.amount > super::crafting::max_stack(item) as u32 {
                    return Err(std::io::Error::other("invalid saved stack size"));
                }
                let [vx, vy, vz] = d.velocity;
                self.spawn_item(d.pos, (vx, vy, vz), item, d.amount as i32, d.delay, None);
                if let Some(drop) = self.items.last_mut() {
                    drop.age = d.age;
                }
            }
        }
        Ok(())
    }

    pub(super) fn saved_drops(&self) -> Vec<DropData> {
        self.items
            .iter()
            .map(|d| DropData {
                pos: d.pos,
                velocity: [d.vel.0, d.vel.1, d.vel.2],
                age: d.age,
                delay: d.pickup_delay,
                item: d.item.saved_name().expect("valid item"),
                amount: d.count as u32,
            })
            .chain(self.orbs.iter().map(|o| DropData {
                pos: o.pos,
                velocity: o.velocity,
                age: u32::from(o.age),
                delay: 0,
                item: String::new(),
                amount: o.value,
            }))
            .collect()
    }

    pub(super) fn new_uuid(&mut self) -> Uuid {
        let a = self.rng.next_u64();
        let b = self.rng.next_u64();
        // Version 4, IETF variant.
        let a = (a & !0xF000) | 0x4000;
        let b = (b & !(0xC000_0000_0000_0000)) | 0x8000_0000_0000_0000;
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&a.to_be_bytes());
        bytes[8..].copy_from_slice(&b.to_be_bytes());
        Uuid::from_bytes(bytes)
    }

    pub(super) fn allocate_entity_id(&mut self) -> i32 {
        let id = self.next_entity_id;
        self.next_entity_id += 1;
        id
    }

    /// Drops `count` of `item` at the centre of a block, as broken blocks do.
    pub(super) fn drop_at_block(&mut self, pos: BlockPos, item: Item, count: i32) {
        let x = f64::from(pos.x) + 0.5 + (self.rng.next_f64() - 0.5) * 0.5;
        let y = f64::from(pos.y) + 0.5 + (self.rng.next_f64() - 0.5) * 0.5 - SIZE / 2.0;
        let z = f64::from(pos.z) + 0.5 + (self.rng.next_f64() - 0.5) * 0.5;
        let vel = (
            self.rng.next_f64() * 0.2 - 0.1,
            0.2,
            self.rng.next_f64() * 0.2 - 0.1,
        );
        self.spawn_item((x, y, z), vel, item, count, PICKUP_DELAY, None);
    }

    /// Spawns item entities, splitting counts into stacks.
    pub(super) fn spawn_item(
        &mut self,
        pos: (f64, f64, f64),
        vel: (f64, f64, f64),
        item: Item,
        mut count: i32,
        pickup_delay: u32,
        thrower: Option<i32>,
    ) {
        let max = vanadite_data::item_max_stack(item.id)
            .map_or(64, i32::from)
            .max(1);
        while count > 0 {
            let n = count.min(max);
            count -= n;
            let id = self.allocate_entity_id();
            let uuid = self.new_uuid();
            self.items.push(ItemEntity {
                id,
                uuid,
                item,
                count: n,
                pos,
                vel,
                on_ground: false,
                age: 0,
                pickup_delay,
                viewers: HashSet::new(),
                sent_pos: pos,
                count_dirty: false,
                thrower,
            });
        }
    }

    /// An item thrown by a player (Q key or dropped out of the inventory).
    pub(super) fn throw_item(&mut self, player: usize, item: Item, count: i32) {
        let pl = &self.players[player];
        let (yaw, pitch) = (pl.rot.0.to_radians(), pl.rot.1.to_radians());
        let pos = (pl.pos.0, pl.pos.1 + 1.62 - 0.3, pl.pos.2);
        let speed = 0.3;
        let vel = (
            -f64::from(yaw.sin() * pitch.cos()) * speed,
            -f64::from(pitch.sin()) * speed + 0.1,
            f64::from(yaw.cos() * pitch.cos()) * speed,
        );
        let thrower = Some(pl.entity_id);
        self.spawn_item(pos, vel, item, count, THROWN_PICKUP_DELAY, thrower);
    }

    /// Moves, merges, picks up and despawns items, and sends them to players.
    pub(super) fn tick_items(&mut self) {
        if self.items.is_empty() {
            return;
        }
        let world = self.world.clone();
        let min_y = f64::from(world.geometry.min_y);
        let mut removed = Vec::new();
        for item in &mut self.items {
            if item.count == 0 {
                removed.push(item.id);
                continue;
            }
            let chunk = BlockPos::new(
                item.pos.0.floor() as i32,
                item.pos.1.floor() as i32,
                item.pos.2.floor() as i32,
            )
            .chunk();
            if world.loaded_chunk(chunk).is_none() {
                continue;
            }
            item.age += 1;
            item.pickup_delay = item.pickup_delay.saturating_sub(1);
            // Gravity and drag as for vanilla items.
            item.vel.1 -= 0.04;
            let in_water = world
                .block(BlockPos::new(
                    item.pos.0.floor() as i32,
                    (item.pos.1 + 0.1).floor() as i32,
                    item.pos.2.floor() as i32,
                ))
                .is_some_and(|s| s.fluid() == vanadite_data::Fluid::Water);
            if in_water {
                // Items float up in water.
                item.vel.1 = (item.vel.1 + 0.05).min(0.06);
                item.vel.0 *= 0.99;
                item.vel.2 *= 0.99;
            }
            let (d, blocked) = collide(&*world, item.aabb(), [item.vel.0, item.vel.1, item.vel.2]);
            item.pos = (item.pos.0 + d[0], item.pos.1 + d[1], item.pos.2 + d[2]);
            item.on_ground = blocked[1] && item.vel.1 < 0.0;
            if blocked[0] {
                item.vel.0 = 0.0;
            }
            if blocked[1] {
                item.vel.1 = 0.0;
            }
            if blocked[2] {
                item.vel.2 = 0.0;
            }
            let friction = if item.on_ground {
                let below = world.block(BlockPos::new(
                    item.pos.0.floor() as i32,
                    (item.pos.1 - 0.5).floor() as i32,
                    item.pos.2.floor() as i32,
                ));
                f64::from(below.map_or(0.6, |s| s.physics().friction)) * 0.98
            } else {
                0.98
            };
            item.vel.0 *= friction;
            item.vel.1 *= 0.98;
            item.vel.2 *= friction;
            if item.on_ground && item.vel.1 < 0.0 {
                item.vel.1 *= -0.5;
            }
            if item.age >= LIFETIME || item.pos.1 < min_y - 64.0 {
                removed.push(item.id);
            }
        }
        self.items.retain(|i| !removed.contains(&i.id));
        self.merge_items();
        self.pick_up_items(&mut removed);
        self.items.retain(|i| !removed.contains(&i.id));
        self.sync_items(&removed);
    }

    /// Merges nearby stacks of the same item, every few ticks.
    fn merge_items(&mut self) {
        if self.level.game_time % 10 != 0 || self.items.len() < 2 {
            return;
        }
        let mut gone = HashSet::new();
        for i in 0..self.items.len() {
            if gone.contains(&i) {
                continue;
            }
            for j in i + 1..self.items.len() {
                if gone.contains(&j) {
                    continue;
                }
                let (a, b) = (&self.items[i], &self.items[j]);
                if a.item != b.item {
                    continue;
                }
                let max = vanadite_data::item_max_stack(a.item.id).map_or(64, i32::from);
                if a.count + b.count > max {
                    continue;
                }
                let near = a.aabb().inflate(0.5, 0.0, 0.5).intersects(&b.aabb());
                if near {
                    let (add, age) = (self.items[j].count, self.items[j].age);
                    let a = &mut self.items[i];
                    a.count += add;
                    a.count_dirty = true;
                    a.age = a.age.min(age);
                    let delay = a.pickup_delay.max(self.items[j].pickup_delay);
                    self.items[i].pickup_delay = delay;
                    gone.insert(j);
                }
            }
        }
        if gone.is_empty() {
            return;
        }
        let ids: Vec<i32> = gone.iter().map(|&i| self.items[i].id).collect();
        self.items.retain(|i| !ids.contains(&i.id));
        self.despawn_items_for_all(&ids);
    }

    fn pick_up_items(&mut self, removed: &mut Vec<i32>) {
        for pi in 0..self.players.len() {
            let pl = &self.players[pi];
            if pl.removed.is_some() || pl.game_mode == GameMode::Spectator || pl.is_dead() {
                continue;
            }
            let reach = Aabb::at(pl.pos, 0.6, 1.8).inflate(1.0, 0.5, 1.0);
            let collector = pl.entity_id;
            for item in &mut self.items {
                if item.pickup_delay > 0
                    || removed.contains(&item.id)
                    || (item.thrower == Some(collector) && item.age < THROWN_PICKUP_DELAY)
                    || !reach.intersects(&item.aabb())
                {
                    continue;
                }
                let max = vanadite_data::item_max_stack(item.item.id).map_or(64, i32::from);
                let left = self.players[pi].give(item.item, item.count, max);
                let taken = item.count - left;
                if taken == 0 {
                    continue;
                }
                let packet = p::TakeItemEntity {
                    item_id: VarInt(item.id),
                    collector_id: VarInt(collector),
                    amount: VarInt(taken),
                }
                .to_payload();
                for viewer in self
                    .players
                    .iter()
                    .filter(|v| item.viewers.contains(&v.entity_id))
                {
                    viewer.sink.send_payload(packet.clone());
                }
                if left == 0 {
                    removed.push(item.id);
                } else {
                    item.count = left;
                    item.count_dirty = true;
                }
            }
        }
    }

    fn despawn_items_for_all(&mut self, ids: &[i32]) {
        if ids.is_empty() {
            return;
        }
        let packet = p::RemoveEntities {
            entity_ids: ids.iter().map(|&i| VarInt(i)).collect(),
        }
        .to_payload();
        for player in &self.players {
            player.sink.send_payload(packet.clone());
        }
    }

    /// Spawns items for players that came in range, removes them for others and sends movement.
    fn sync_items(&mut self, removed: &[i32]) {
        self.despawn_items_for_all(removed);
        let entity_type = self.item_entity_type;
        let server_vd = i32::from(self.shared.config.server.view_distance);
        let players: Vec<_> = self
            .players
            .iter()
            .filter(|p| p.removed.is_none())
            .map(|p| {
                (
                    p.entity_id,
                    &p.loaded,
                    p.chunk(),
                    p.view_distance(server_vd),
                )
            })
            .collect();
        let mut outgoing: Vec<(i32, Vec<u8>)> = Vec::new();
        for item in &mut self.items {
            let chunk =
                BlockPos::new(item.pos.0.floor() as i32, 0, item.pos.2.floor() as i32).chunk();
            let mut now_viewing = HashSet::new();
            for (id, loaded, center, vd) in &players {
                if loaded.contains(&chunk) && chunk.distance(*center) <= *vd {
                    now_viewing.insert(*id);
                }
            }
            for &id in now_viewing.difference(&item.viewers) {
                for payload in item.spawn_payloads(entity_type) {
                    outgoing.push((id, payload));
                }
            }
            let gone: Vec<i32> = item.viewers.difference(&now_viewing).copied().collect();
            for id in gone {
                outgoing.push((
                    id,
                    p::RemoveEntities {
                        entity_ids: vec![VarInt(item.id)],
                    }
                    .to_payload(),
                ));
            }
            let moved = item.pos != item.sent_pos;
            let mut updates = Vec::new();
            if moved {
                item.sent_pos = item.pos;
                updates.push(
                    p::EntityPositionSync {
                        entity_id: VarInt(item.id),
                        path_type: VarInt(0),
                        x: item.pos.0,
                        y: item.pos.1,
                        z: item.pos.2,
                        yaw: 0.0,
                        pitch: 0.0,
                        head_yaw: 0.0,
                        on_ground: item.on_ground,
                    }
                    .to_payload(),
                );
            }
            if item.count_dirty {
                item.count_dirty = false;
                updates.push(item.data_payload());
            }
            for update in updates {
                for &id in now_viewing.intersection(&item.viewers) {
                    outgoing.push((id, update.clone()));
                }
            }
            item.viewers = now_viewing;
        }
        for (id, payload) in outgoing {
            if let Some(pl) = self.players.iter().find(|p| p.entity_id == id) {
                pl.sink.send_payload(payload);
            }
        }
    }

    /// Spawns every item a player can see when it joins or respawns.
    pub(super) fn forget_items_for(&mut self, entity_id: i32) {
        for mob in &mut self.mobs {
            mob.viewers.remove(&entity_id);
        }
        for orb in &mut self.orbs {
            orb.viewers.remove(&entity_id);
        }
        for item in &mut self.items {
            item.viewers.remove(&entity_id);
        }
    }
}
