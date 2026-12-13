//! Survival state of players: health, hunger, air, burning, falling, eating and damage.
//!
//! The rules follow the vanilla game: hunger drains through exhaustion and saturation,
//! a full food bar regenerates health, and damage respects armour and the short
//! invulnerability after a hit.

use vanadite_data::gameplay::{EquipSlot, block_in_tag};
use vanadite_data::{BlockState, Fluid};
use vanadite_packets::play as p;
use vanadite_protocol::VarInt;
use vanadite_protocol::nbt::Text;
use vanadite_world::BlockPos;

use super::Game;
use super::physics::{Aabb, block_boxes};
use super::player::{Item, Player, TickCtx, item_name};
use crate::config::{Difficulty, GameMode};

pub const MAX_HEALTH: f32 = 20.0;
pub const MAX_FOOD: i32 = 20;
pub const MAX_AIR: i32 = 300;

/// Survival state of a player.
#[derive(Debug, Clone)]
pub struct Vitals {
    pub food: i32,
    pub saturation: f32,
    pub exhaustion: f32,
    pub(super) food_timer: u32,
    peaceful_timer: u8,
    moved_horizontally: bool,
    pub air: i32,
    /// Remaining ticks on fire.
    pub fire: i32,
    pub fall_distance: f64,
    /// Ticks left of the protection after a hit (20 after each hit).
    invulnerable: u32,
    last_hurt: f32,
    /// The original stack identity prevents swapping a faster food for a slower one.
    using: Option<(usize, Item, u32)>,
    /// Ticks since the last attack, for the attack cooldown.
    pub since_attack: u32,
    /// Charge of the last attack (0 to 1), for the strong or weak attack sound.
    pub last_charge: f32,
    /// Damage of the last landing, for the small or big fall sound.
    pub last_fall: f32,
    held: Option<i32>,
    /// Values last sent with `SetHealth`.
    sent: Option<(f32, i32, f32)>,
    sent_air: i32,
    /// Hits taken this tick, shown to everyone: (damage type, attacker entity id).
    pub damage_events: Vec<(&'static str, Option<i32>)>,
    /// Set when the player died this tick: the death message.
    pub died: Option<Text>,
}

impl Default for Vitals {
    fn default() -> Self {
        Self {
            food: MAX_FOOD,
            saturation: 5.0,
            exhaustion: 0.0,
            food_timer: 0,
            peaceful_timer: 0,
            moved_horizontally: false,
            air: MAX_AIR,
            fire: 0,
            fall_distance: 0.0,
            invulnerable: 0,
            last_hurt: 0.0,
            using: None,
            since_attack: 100,
            last_charge: 0.0,
            last_fall: 0.0,
            held: None,
            sent: None,
            sent_air: MAX_AIR,
            damage_events: Vec::new(),
            died: None,
        }
    }
}

/// Damage type ids are assigned in configuration order, unlike the built-in item ids.
fn damage_tag(kind: &str, tag: &str) -> bool {
    let registry = "minecraft:damage_type";
    let Some(id) = vanadite_data::synchronized_registry_id(registry, kind) else {
        return false;
    };
    vanadite_data::tags()
        .iter()
        .find(|(r, _)| *r == registry)
        .and_then(|(_, tags)| tags.iter().find(|(t, _)| *t == tag))
        .is_some_and(|(_, ids)| ids.contains(&id))
}

/// Hunger caused by a hit of this type.
fn damage_exhaustion(kind: &str) -> f32 {
    match kind {
        "minecraft:player_attack"
        | "minecraft:mob_attack"
        | "minecraft:cactus"
        | "minecraft:campfire"
        | "minecraft:in_fire"
        | "minecraft:hot_floor"
        | "minecraft:lava"
        | "minecraft:sweet_berry_bush" => 0.1,
        _ => 0.0,
    }
}

/// Translation key of the death message for a damage type.
fn death_key(kind: &str) -> &'static str {
    match kind {
        "minecraft:fall" => "death.attack.fall",
        "minecraft:lava" => "death.attack.lava",
        "minecraft:drown" => "death.attack.drown",
        "minecraft:out_of_world" => "death.attack.outOfWorld",
        "minecraft:starve" => "death.attack.starve",
        "minecraft:in_fire" | "minecraft:campfire" => "death.attack.inFire",
        "minecraft:on_fire" => "death.attack.onFire",
        "minecraft:hot_floor" => "death.attack.hotFloor",
        "minecraft:cactus" => "death.attack.cactus",
        "minecraft:sweet_berry_bush" => "death.attack.sweetBerryBush",
        "minecraft:in_wall" => "death.attack.inWall",
        "minecraft:player_attack" => "death.attack.player",
        "minecraft:mob_attack" => "death.attack.mob",
        "minecraft:stalagmite" => "death.attack.stalagmite",
        "minecraft:generic_kill" => "death.attack.genericKill",
        _ => "death.attack.generic",
    }
}

/// Damage left after armour: points and toughness of the worn pieces.
pub fn armor_reduce(damage: f32, armor: f32, toughness: f32) -> f32 {
    let effective = (armor - damage / (2.0 + toughness / 4.0)).clamp(armor * 0.2, 20.0);
    damage * (1.0 - effective / 25.0)
}

impl Player {
    fn vulnerable(&self) -> bool {
        matches!(self.game_mode, GameMode::Survival | GameMode::Adventure)
    }

    fn block_at(ctx: &TickCtx<'_>, x: f64, y: f64, z: f64) -> Option<BlockState> {
        ctx.world.block(BlockPos::new(
            x.floor() as i32,
            y.floor() as i32,
            z.floor() as i32,
        ))
    }

    pub(super) fn eye_height(&self) -> f64 {
        if self.look.pose == p::data::pose::CROUCHING {
            1.27
        } else if self.look.pose == p::data::pose::SWIMMING
            || self.look.pose == p::data::pose::FALL_FLYING
        {
            0.4
        } else {
            1.62
        }
    }

    fn height(&self) -> f64 {
        match self.look.pose {
            p::data::pose::CROUCHING => 1.5,
            p::data::pose::SWIMMING | p::data::pose::FALL_FLYING => 0.6,
            _ => 1.8,
        }
    }

    /// Applies damage. Returns whether the player was hurt.
    pub fn hurt(&mut self, amount: f32, kind: &'static str, attacker: Option<i32>) -> bool {
        if self.is_dead() || !amount.is_finite() || amount <= 0.0 {
            return false;
        }
        if !self.vulnerable() && !damage_tag(kind, "minecraft:bypasses_invulnerability") {
            return false;
        }
        let v = &mut self.vitals;
        let mut amount = amount;
        if v.invulnerable > 10 && !damage_tag(kind, "minecraft:bypasses_cooldown") {
            if amount <= v.last_hurt {
                return false;
            }
            let full = amount;
            amount -= v.last_hurt;
            v.last_hurt = full;
        } else {
            v.last_hurt = amount;
            v.invulnerable = 20;
        }
        let protection = self.protection(kind);
        if !damage_tag(kind, "minecraft:bypasses_armor") {
            let (armor, toughness) = self.armor();
            if armor > 0.0 {
                let wear = (amount / 4.0).max(1.0) as u32;
                let fire = damage_tag(kind, "minecraft:is_fire");
                for slot in 5..=8 {
                    if let Some((item, _)) = self.inventory[slot]
                        && let Some(name) = item_name(item)
                        && vanadite_data::gameplay::item(name).is_some_and(|d| d.armor > 0.0)
                        && !(fire && name.starts_with("minecraft:netherite_"))
                    {
                        self.wear(slot, wear);
                    }
                }
            }
            amount = armor_reduce(amount, armor, toughness);
        }
        amount *= protection;
        if self.vulnerable() {
            self.exhaust(damage_exhaustion(kind));
        }
        self.health = (self.health - amount).max(0.0);
        self.look.data_dirty = true;
        self.vitals.damage_events.push((kind, attacker));
        if self.health <= 0.0 && self.vitals.died.is_none() {
            let name = Text::plain(self.profile.name.clone());
            let args = match (kind, attacker) {
                ("minecraft:mob_attack", Some(_)) => {
                    vec![name, Text::translated("entity.minecraft.zombie")]
                }
                ("minecraft:player_attack", Some(_)) => {
                    vec![name, Text::plain(self.last_attacker_name.clone())]
                }
                _ => vec![name],
            };
            self.vitals.died = Some(Text::translated_with(death_key(kind), args));
        }
        true
    }

    /// Armour points and toughness of the worn pieces.
    pub fn armor(&self) -> (f32, f32) {
        self.inventory[5..9]
            .iter()
            .flatten()
            .filter_map(|&(item, _)| vanadite_data::gameplay::item(item_name(item)?))
            .fold((0.0, 0.0), |(a, t), d| (a + d.armor, t + d.armor_toughness))
    }

    pub fn heal(&mut self, amount: f32) {
        if !self.is_dead() && amount > 0.0 {
            self.health = (self.health + amount).min(MAX_HEALTH);
            self.look.data_dirty = true;
        }
    }

    fn exhaust(&mut self, amount: f32) {
        self.vitals.exhaustion = (self.vitals.exhaustion + amount).min(40.0);
    }

    /// Restores full health, food and air (respawn).
    pub fn reset_vitals(&mut self) {
        self.health = MAX_HEALTH;
        self.vitals = Vitals::default();
        self.look.air = MAX_AIR;
        self.look.shared_flags = 0;
        self.look.living_flags = 0;
        self.look.pose = p::data::pose::STANDING;
        self.look.data_dirty = true;
        self.last_attacker_name.clear();
        self.on_ground = false;
    }

    /// Movement effects on hunger and falling, from a position update.
    pub(super) fn moved(&mut self, old: (f64, f64, f64), was_on_ground: bool) {
        if self.flying || !self.vulnerable() {
            self.vitals.fall_distance = 0.0;
            return;
        }
        let (dx, dy, dz) = (self.pos.0 - old.0, self.pos.1 - old.1, self.pos.2 - old.2);
        let sprinting = self.look.shared_flags & p::data::flags::SPRINTING != 0;
        let horizontal = (dx * dx + dz * dz).sqrt();
        self.vitals.moved_horizontally |= horizontal > 0.003;
        if sprinting && self.on_ground {
            self.exhaust(0.1 * horizontal as f32);
        }
        if was_on_ground && !self.on_ground && dy > 0.0 {
            self.exhaust(if sprinting { 0.2 } else { 0.05 });
        }
        if self.is_fall_flying() {
            self.vitals.fall_distance = 0.0;
        } else if dy < 0.0 {
            // Include the final movement onto the floor even when marked on-ground.
            self.vitals.fall_distance -= dy;
        }
    }

    /// Return the block actually supporting the player's feet. A client on-ground
    /// bit in mid air cannot reset the fall, and landing on the edge still counts.
    fn landing_block(&self, ctx: &TickCtx<'_>) -> Option<BlockState> {
        let (x, y, z) = self.pos;
        const EPS: f64 = 1e-5;
        let top = (y - EPS).floor() as i32;
        for by in [top, top - 1] {
            for bx in (x - 0.3).floor() as i32..=(x + 0.3).floor() as i32 {
                for bz in (z - 0.3).floor() as i32..=(z + 0.3).floor() as i32 {
                    let Some(s) = ctx.world.block(BlockPos::new(bx, by, bz)) else {
                        continue;
                    };
                    let dx = x - f64::from(bx);
                    let dz = z - f64::from(bz);
                    if s.collision_boxes().iter().any(|b| {
                        (f64::from(by) + b[4] - y).abs() < EPS
                            && dx + 0.3 > b[0]
                            && dx - 0.3 < b[3]
                            && dz + 0.3 > b[2]
                            && dz - 0.3 < b[5]
                    }) {
                        return Some(s);
                    }
                }
            }
        }
        None
    }

    fn fall_on(&mut self, state: BlockState) {
        let distance = std::mem::take(&mut self.vitals.fall_distance);
        let mut kind = "minecraft:fall";
        let mut safe = 3.0;
        let factor = match state.block().name {
            "minecraft:hay_block" | "minecraft:honey_block" => 0.2,
            "minecraft:slime_block" if self.look.pose != p::data::pose::CROUCHING => 0.0,
            "minecraft:pointed_dripstone"
                if state.get("vertical_direction") == Some("up")
                    && state.get("thickness") == Some("tip") =>
            {
                kind = "minecraft:stalagmite";
                safe = 1.0;
                2.0
            }
            n if block_in_tag(n, "minecraft:beds") => 0.5,
            _ => 1.0,
        };
        let damage = ((distance - safe - 1e-7).max(0.0) * factor).ceil() as f32;
        if damage > 0.0 {
            self.vitals.last_fall = damage;
            self.hurt(damage, kind, None);
        }
    }

    /// Survival effects for one tick: environment damage, air, fire, hunger and eating.
    pub(super) fn tick_vitals(&mut self, ctx: &TickCtx<'_>) {
        if self.is_dead() {
            return;
        }
        let held = self.inventory[self.hand_slot(0)].map(|(item, _)| item.id);
        let v = &mut self.vitals;
        if v.held != held {
            v.since_attack = 0;
            v.held = held;
        }
        let moving = std::mem::take(&mut v.moved_horizontally);
        v.since_attack = v.since_attack.saturating_add(1);
        v.invulnerable = v.invulnerable.saturating_sub(1);

        let (x, y, z) = self.pos;
        let feet = Self::block_at(ctx, x, y, z);
        let below = Self::block_at(ctx, x, y - 0.2, z);
        let eye = Self::block_at(ctx, x, y + self.eye_height(), z);
        let feet_name = feet.map_or("", |s| s.block().name);
        let eyes_in_water = eye.is_some_and(|s| s.fluid() == Fluid::Water);
        let in_water = feet.is_some_and(|s| s.fluid() == Fluid::Water) || eyes_in_water;
        let in_lava = feet.is_some_and(|s| s.fluid() == Fluid::Lava)
            || eye.is_some_and(|s| s.fluid() == Fluid::Lava);

        // Out of the world.
        if y < f64::from(ctx.world.geometry.min_y) - 64.0 {
            self.hurt(4.0, "minecraft:out_of_world", None);
        }

        // Falling: water, ladders, cobwebs and climbing stop a fall; landing hurts.
        if self.vitals.fall_distance > 0.0 {
            if in_water
                || matches!(
                    feet_name,
                    "minecraft:cobweb" | "minecraft:powder_snow" | "minecraft:sweet_berry_bush"
                )
                || feet
                    .is_some_and(|s| !s.is_air() && block_in_tag(feet_name, "minecraft:climbable"))
            {
                self.vitals.fall_distance = 0.0;
            } else if let Some(state) = self.landing_block(ctx) {
                self.fall_on(state);
            } else if in_lava {
                self.vitals.fall_distance *= 0.5;
            }
        }

        // Air under water.
        if eyes_in_water
            && self.vulnerable()
            && !eye.is_some_and(|s| s.block().name == "minecraft:bubble_column")
        {
            self.vitals.air -= 1;
            if self.vitals.air <= -20 {
                self.vitals.air = 0;
                self.hurt(2.0, "minecraft:drown", None);
            }
        } else if self.vitals.air < MAX_AIR {
            self.vitals.air = (self.vitals.air + 4).min(MAX_AIR);
        }

        // Fire and lava.
        if in_lava {
            self.hurt(4.0, "minecraft:lava", None);
            if self.vulnerable() {
                self.vitals.fire = self.vitals.fire.max(300);
            }
        }
        if matches!(feet_name, "minecraft:campfire" | "minecraft:soul_campfire")
            && feet.and_then(|s| s.get("lit")) == Some("true")
        {
            let damage = if feet_name == "minecraft:soul_campfire" {
                2.0
            } else {
                1.0
            };
            self.hurt(damage, "minecraft:campfire", None);
        }
        if matches!(feet_name, "minecraft:fire" | "minecraft:soul_fire") {
            let damage = if feet_name == "minecraft:soul_fire" {
                2.0
            } else {
                1.0
            };
            self.hurt(damage, "minecraft:in_fire", None);
            if self.vulnerable() {
                self.vitals.fire = self.vitals.fire.max(160);
            }
        }
        if in_water || !self.vulnerable() {
            self.vitals.fire = 0;
        }
        if self.vitals.fire > 0 {
            if self.vitals.fire % 20 == 0 && !in_lava {
                self.hurt(1.0, "minecraft:on_fire", None);
            }
            self.vitals.fire -= 1;
        }
        let burning = self.vitals.fire > 0;
        if (self.look.shared_flags & p::data::flags::ON_FIRE != 0) != burning {
            self.set_flag(p::data::flags::ON_FIRE, burning);
        }

        // Blocks that hurt on contact.
        if self.on_ground
            && below.is_some_and(|s| s.block().name == "minecraft:magma_block")
            && self.look.pose != p::data::pose::CROUCHING
        {
            self.hurt(1.0, "minecraft:hot_floor", None);
        }
        if self.vulnerable() && self.touching(ctx, "minecraft:cactus") {
            self.hurt(1.0, "minecraft:cactus", None);
        }
        if moving
            && feet_name == "minecraft:sweet_berry_bush"
            && feet.and_then(|s| s.get("age")).is_some_and(|a| a != "0")
        {
            self.hurt(1.0, "minecraft:sweet_berry_bush", None);
        }
        // Suffocation inside solid blocks.
        if let Some(s) = eye
            && s.is_full_cube()
            && s.occludes()
            && self.game_mode != GameMode::Spectator
        {
            self.hurt(1.0, "minecraft:in_wall", None);
        }

        if self.vulnerable() && !self.is_dead() {
            self.tick_food(ctx.difficulty, ctx.natural_regeneration);
            if self.vitals.food <= 6 {
                self.set_flag(p::data::flags::SPRINTING, false);
            }
        }
        if !self.is_dead() {
            self.tick_using();
        }
    }

    /// Whether the player's box touches a block with this name.
    fn touching(&self, ctx: &TickCtx<'_>, name: &str) -> bool {
        let (x, y, z) = self.pos;
        let (w, h) = (0.3 + 0.001, self.height());
        for bx in (x - w).floor() as i32..=(x + w).floor() as i32 {
            for by in (y - 0.001).floor() as i32..=(y + h).floor() as i32 {
                for bz in (z - w).floor() as i32..=(z + w).floor() as i32 {
                    if ctx
                        .world
                        .block(BlockPos::new(bx, by, bz))
                        .is_some_and(|s| s.block().name == name)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn tick_food(&mut self, difficulty: Difficulty, natural_regeneration: bool) {
        if natural_regeneration && difficulty == Difficulty::Peaceful {
            // The peaceful timer is independent of the hunger regeneration timer.
            self.vitals.peaceful_timer = (self.vitals.peaceful_timer + 1) % 20;
            if self.vitals.peaceful_timer == 0 && self.health < MAX_HEALTH {
                self.heal(1.0);
            }
            if self.vitals.food < MAX_FOOD && self.vitals.peaceful_timer.is_multiple_of(10) {
                self.vitals.food += 1;
            }
        }
        let hurt = self.health < MAX_HEALTH;
        let v = &mut self.vitals;
        if v.exhaustion > 4.0 {
            v.exhaustion -= 4.0;
            if v.saturation > 0.0 {
                v.saturation = (v.saturation - 1.0).max(0.0);
            } else if difficulty != Difficulty::Peaceful {
                v.food = (v.food - 1).max(0);
            }
        }
        if natural_regeneration && v.saturation > 0.0 && hurt && v.food >= MAX_FOOD {
            v.food_timer = v.food_timer.saturating_add(1);
            if v.food_timer >= 10 {
                let amount = v.saturation.min(6.0);
                v.exhaustion += amount;
                v.food_timer = 0;
                self.heal(amount / 6.0);
            }
        } else if natural_regeneration && v.food >= 18 && hurt {
            v.food_timer = v.food_timer.saturating_add(1);
            if v.food_timer >= 80 {
                v.exhaustion += 6.0;
                v.food_timer = 0;
                self.heal(1.0);
            }
        } else if v.food <= 0 && difficulty != Difficulty::Peaceful {
            v.food_timer = v.food_timer.saturating_add(1);
            if v.food_timer >= 80 {
                v.food_timer = 0;
                let health = self.health;
                if health > 10.0
                    || difficulty == Difficulty::Hard
                    || (health > 1.0 && difficulty == Difficulty::Normal)
                {
                    self.hurt(1.0, "minecraft:starve", None);
                }
            }
        } else {
            v.food_timer = 0;
        }
    }

    /// Equip a single piece and put the old piece back in the same hand when possible.
    fn equip(&mut self, hand: usize, target: usize, item: Item, count: i32) {
        let old = self.inventory[target];
        if old.is_some_and(|(piece, _)| {
            piece == item || (self.vulnerable() && piece.level("minecraft:binding_curse") > 0)
        }) {
            return;
        }
        if count == 1 {
            self.inventory.swap(hand, target);
        } else {
            self.take_from_slot(hand, 1);
            self.inventory[target] = Some((item, 1));
            if let Some((piece, n)) = old {
                self.give_or_drop(piece, n);
            }
        }
        self.send_slots(&[hand, target]);
    }

    fn give_or_drop(&mut self, item: Item, count: i32) {
        let max = vanadite_data::item_max_stack(item.id).map_or(1, i32::from);
        let left = self.give(item, count, max);
        if left > 0 {
            self.pending_drops.push((item, left));
        }
    }

    /// Starts eating, drinking or equipping the item in a hand.
    pub(super) fn start_using(&mut self, hand: i32) {
        if self.is_dead()
            || self.game_mode == GameMode::Spectator
            || self.vitals.using.is_some()
            || !matches!(hand, 0 | 1)
            || self.menu.is_some()
        {
            return;
        }
        let slot = self.hand_slot(hand);
        let Some((item, count)) = self.inventory[slot] else {
            return;
        };
        let Some(data) = item_name(item).and_then(vanadite_data::gameplay::item) else {
            return;
        };
        let Some(seconds) = data.consume_seconds else {
            let target = match data.equip_slot {
                Some(EquipSlot::Head) => 5,
                Some(EquipSlot::Chest) => 6,
                Some(EquipSlot::Legs) => 7,
                Some(EquipSlot::Feet) => 8,
                _ => return,
            };
            self.equip(slot, target, item, count);
            return;
        };
        if let Some(food) = &data.food
            && !food.can_always_eat
            && self.vitals.food >= MAX_FOOD
            && self.game_mode != GameMode::Creative
        {
            return;
        }
        let ticks = (seconds * 20.0).round().max(1.0) as u32;
        self.vitals.using = Some((slot, item, ticks));
        self.look.living_flags = 0x01 | if hand == 1 { 0x02 } else { 0 };
        self.look.data_dirty = true;
    }

    pub(super) fn is_using_item(&self) -> bool {
        self.vitals.using.is_some()
    }

    pub(super) fn stop_using(&mut self) {
        if self.vitals.using.take().is_some() || self.look.living_flags != 0 {
            self.look.living_flags = 0;
            self.look.data_dirty = true;
        }
    }

    fn tick_using(&mut self) {
        let Some((slot, item, ticks)) = self.vitals.using else {
            return;
        };
        if self.game_mode == GameMode::Spectator
            || self.menu.is_some()
            || (slot != 45 && slot != self.hand_slot(0))
            || self.inventory[slot].is_none_or(|(current, n)| current != item || n <= 0)
        {
            self.stop_using();
            return;
        }
        if ticks > 1 {
            self.vitals.using = Some((slot, item, ticks - 1));
            return;
        }
        self.stop_using();
        let Some(data) = item_name(item).and_then(vanadite_data::gameplay::item) else {
            return;
        };
        if let Some(food) = &data.food {
            let v = &mut self.vitals;
            v.food = (v.food + food.nutrition as i32).min(MAX_FOOD);
            v.saturation = (v.saturation + food.saturation).min(v.food as f32);
        }
        self.send(&p::EntityEvent {
            entity_id: self.entity_id,
            event: p::entity_event::USE_ITEM_COMPLETE,
        });
        if self.game_mode != GameMode::Creative {
            self.take_from_slot(slot, 1);
            if let Some(rest) = data
                .use_remainder
                .as_deref()
                .and_then(super::player::item_id)
            {
                if self.inventory[slot].is_none() {
                    self.inventory[slot] = Some((rest, 1));
                } else {
                    self.give_or_drop(rest, 1);
                }
            }
            self.send_slots(&[slot]);
        }
    }

    /// Sends health, food and air to the client when they changed.
    pub fn sync_vitals(&mut self) {
        let now = (self.health, self.vitals.food, self.vitals.saturation);
        if self.vitals.sent != Some(now) {
            self.vitals.sent = Some(now);
            self.send(&p::SetHealth {
                health: now.0,
                food: VarInt(now.1),
                saturation: now.2,
            });
        }
        if self.vitals.air != self.vitals.sent_air {
            self.vitals.sent_air = self.vitals.air;
            self.look.air = self.vitals.air;
            self.look.data_dirty = true;
        }
    }

    /// Forces the next `sync_vitals` to send everything.
    pub fn resend_vitals(&mut self) {
        self.vitals.sent = None;
        self.sync_vitals();
    }

    /// Attack damage, knockback bonus and whether it is a critical hit, for an attack now.
    pub(super) fn attack_strength(&mut self) -> (f32, bool, bool) {
        let item = self.inventory[self.hand_slot(0)].map(|(item, _)| item);
        let held = item
            .and_then(item_name)
            .and_then(vanadite_data::gameplay::item);
        if self.vitals.held != item.map(|it| it.id) {
            self.vitals.since_attack = 0;
        }
        let (damage, speed) = held.map_or((1.0, 4.0), |d| {
            (1.0 + d.attack_damage, 4.0 + d.attack_speed)
        });
        let period = 20.0 / speed.max(0.1);
        let charge = ((self.vitals.since_attack as f32 + 0.5) / period).clamp(0.0, 1.0);
        self.vitals.last_charge = charge;
        self.vitals.since_attack = 0;
        let mut damage = damage * (0.2 + charge * charge * 0.8);
        let sprinting = self.look.shared_flags & p::data::flags::SPRINTING != 0;
        let critical = charge > 0.9
            && self.vitals.fall_distance > 0.0
            && !self.on_ground
            && !sprinting
            && !self.flying;
        if critical {
            damage *= 1.5;
        }
        if let Some(item) = item {
            let sharpness = item.level("minecraft:sharpness");
            if sharpness > 0 {
                damage += charge * (0.5 + 0.5 * f32::from(sharpness));
            }
        }
        (damage, sprinting && charge > 0.9, critical)
    }
}

impl Game {
    /// Shows hits, drops overflowing items and handles deaths after the players ticked.
    pub(super) fn process_vitals(&mut self) {
        for pi in 0..self.players.len() {
            let events = std::mem::take(&mut self.players[pi].vitals.damage_events);
            for (kind, attacker) in events {
                let Some(source_type) =
                    vanadite_data::synchronized_registry_id("minecraft:damage_type", kind)
                else {
                    continue;
                };
                let id = attacker.map_or(0, |a| a + 1);
                let entity_id = self.players[pi].entity_id;
                let packet = p::DamageEvent {
                    entity_id: VarInt(entity_id),
                    source_type: VarInt(source_type as i32),
                    cause: VarInt(id),
                    direct: VarInt(id),
                    source_position: None,
                };
                for other in &mut self.players {
                    if other.entity_id == entity_id || other.tracked.contains(&entity_id) {
                        other.send(&packet);
                    }
                }
                // Like `Player::playSound`: the hurt player's own client plays it already.
                let player = &self.players[pi];
                let sound = if player.health <= 0.0 {
                    "minecraft:entity.player.death"
                } else {
                    player_hurt_sound(kind)
                };
                if kind == "minecraft:fall" {
                    let fall = if player.vitals.last_fall > 4.0 {
                        "minecraft:entity.player.big_fall"
                    } else {
                        "minecraft:entity.player.small_fall"
                    };
                    let pos = player.pos;
                    self.play_sound(
                        super::sound::Sound {
                            name: fall,
                            source: p::sound_source::PLAYERS,
                            pos,
                            volume: 1.0,
                            pitch: 1.0,
                        },
                        Some(entity_id),
                    );
                }
                let player = &self.players[pi];
                let pos = player.pos;
                let pitch = 1.0 + (self.rng.next_f32() - self.rng.next_f32()) * 0.2;
                self.play_sound(
                    super::sound::Sound {
                        name: sound,
                        source: p::sound_source::PLAYERS,
                        pos,
                        volume: 1.0,
                        pitch,
                    },
                    Some(entity_id),
                );
            }
            // Region actions and attacks on the game thread must be reflected in the
            // same health packet, including the final hit before the death screen.
            self.players[pi].sync_vitals();
            for (item, count) in std::mem::take(&mut self.players[pi].pending_drops) {
                self.throw_item(pi, item, count);
            }
            if let Some(message) = self.players[pi].vitals.died.take() {
                self.player_died(pi, message);
            }
        }
    }

    fn player_died(&mut self, pi: usize, message: Text) {
        tracing::info!("{}", message.to_plain());
        let entity_id = self.players[pi].entity_id;
        self.close_menu(pi);
        if !self.level.keep_inventory {
            self.drop_player_experience(pi);
        }
        let player = &mut self.players[pi];
        player.stop_using();
        player.digging = None;
        player.send(&p::PlayerCombatKill {
            player_id: VarInt(entity_id),
            message: (&message).into(),
        });
        let mut items = Vec::new();
        if !self.level.keep_inventory {
            let mut changed = Vec::new();
            // Slot 0 is a virtual crafting preview, never a real item.
            player.inventory[0] = None;
            for (slot, stack) in player.inventory.iter_mut().enumerate().skip(1) {
                if let Some((piece, n)) = stack.take() {
                    changed.push(slot);
                    if piece.level("minecraft:vanishing_curse") == 0 {
                        items.push((piece, n));
                    }
                }
            }
            // send_inventory only sends occupied slots, so explicitly clear these.
            player.send_slots(&changed);
        }
        let pos = (player.pos.0, player.pos.1 + 1.32, player.pos.2);
        for (item, count) in items {
            let speed = self.rng.next_f64() * 0.5;
            let angle = self.rng.next_f64() * std::f64::consts::TAU;
            let vel = (-angle.sin() * speed, 0.2, angle.cos() * speed);
            self.spawn_item(pos, vel, item, count, 40, None);
        }
        let event = p::EntityEvent {
            entity_id,
            event: p::entity_event::DEATH,
        };
        for (i, other) in self.players.iter_mut().enumerate() {
            if i != pi && other.tracked.contains(&entity_id) {
                other.send(&event);
            }
        }
        self.broadcast(&p::SystemChat {
            content: (&message).into(),
            overlay: false,
        });
    }

    /// Brings a dead player back at the world spawn.
    pub(super) fn respawn(&mut self, entity_id: i32) {
        let Some(pi) = self.players.iter().position(|p| p.entity_id == entity_id) else {
            return;
        };
        if !self.players[pi].is_dead() {
            return;
        }
        let spawn = self.level.spawn;
        let pos = (
            f64::from(spawn.0) + 0.5,
            f64::from(spawn.1),
            f64::from(spawn.2) + 0.5,
        );
        let game_mode = self.players[pi].game_mode;
        let mut info = self.spawn_info(game_mode);
        let (x, y, z) = self.players[pi].pos;
        info.death_location = Some(p::GlobalPos {
            dimension: super::OVERWORLD.into(),
            pos: vanadite_protocol::Position::new(
                x.floor() as i32,
                y.floor() as i32,
                z.floor() as i32,
            ),
        });
        let time = self.time_packet();
        self.forget_items_for(entity_id);
        let player = &mut self.players[pi];
        player.tracked.clear();
        player.reset_vitals();
        player.send(&p::Respawn {
            spawn: info,
            data_to_keep: 0,
        });
        player.send(&player.abilities_packet());
        player.send(&p::SetDefaultSpawnPosition {
            dimension: super::OVERWORLD.into(),
            pos: vanadite_protocol::Position::new(spawn.0, spawn.1, spawn.2),
            yaw: 0.0,
            pitch: 0.0,
        });
        player.teleport(pos, (0.0, 0.0));
        player.send(&p::GameEvent {
            event: p::game_event::LEVEL_CHUNKS_LOAD_START,
            value: 0.0,
        });
        player.send(&time);
        // The client may have dropped its chunks; send them again.
        player.resend_chunks();
        player.send_inventory();
        player.send_experience();
        player.look.data_dirty = true;
        player.look.equipment_dirty = true;
        player.resend_vitals();
        let gone = std::collections::HashSet::from([entity_id]);
        self.despawn_for_all(&gone);
    }

    /// Resolve hits only once all region workers have finished moving their players.
    pub(super) fn attack(&mut self, attacker: i32, target: i32) {
        if !self.shared.config.server.pvp || attacker == target {
            return;
        }
        let Some(ai) = self.players.iter().position(|p| p.entity_id == attacker) else {
            return;
        };
        let Some(ti) = self.players.iter().position(|p| p.entity_id == target) else {
            return;
        };
        let a = &self.players[ai];
        let t = &self.players[ti];
        if a.is_dead()
            || a.removed.is_some()
            || a.game_mode == GameMode::Spectator
            || a.vitals.using.is_some()
            || a.vitals.since_attack == 0
            || a.menu.is_some()
            || !a.tracked.contains(&target)
            || !a.loaded.contains(&t.chunk())
            || t.is_dead()
            || t.removed.is_some()
            || !t.vulnerable()
            || !t.loaded.contains(&t.chunk())
            || !self.can_hit(a, t)
        {
            return;
        }
        let (a_pos, a_rot, a_name) = (a.pos, a.rot, a.profile.name.clone());
        let slot = a.hand_slot(0);
        let held = a.inventory[slot].map(|(item, _)| item);
        let (damage, knockback, critical) = self.players[ai].attack_strength();
        let t = &mut self.players[ti];
        let (dx, dz) = (t.pos.0 - a_pos.0, t.pos.2 - a_pos.2);
        let resistance: f32 = t.inventory[5..9]
            .iter()
            .flatten()
            .filter_map(|&(item, _)| vanadite_data::gameplay::item(item_name(item)?))
            .map(|data| data.knockback_resistance)
            .sum();
        t.last_attacker_name = a_name;
        if !t.hurt(damage, "minecraft:player_attack", Some(attacker)) {
            return;
        }
        let fire = held.map_or(0, |item| item.level("minecraft:fire_aspect"));
        t.vitals.fire = t.vitals.fire.max(80 * i32::from(fire));
        // Knockback away from the attacker, plus extra along its view for sprint hits.
        let len = (dx * dx + dz * dz).sqrt().max(1e-4);
        let mut vel = (
            dx / len * 0.4,
            if t.on_ground { 0.4 } else { 0.0 },
            dz / len * 0.4,
        );
        let bonus = f64::from(held.map_or(0, |item| item.level("minecraft:knockback")))
            + f64::from(u8::from(knockback));
        if bonus > 0.0 {
            let yaw = f64::from(a_rot.0.to_radians());
            vel.0 += -yaw.sin() * 0.5 * bonus;
            vel.2 += yaw.cos() * 0.5 * bonus;
            vel.1 += 0.1;
        }
        let scale = 1.0 - f64::from(resistance.clamp(0.0, 1.0));
        t.send(&p::SetEntityMotion {
            entity_id: VarInt(target),
            velocity: vanadite_protocol::LpVec3(vel.0 * scale, vel.1 * scale, vel.2 * scale),
        });
        let a = &mut self.players[ai];
        if a.vulnerable() {
            a.exhaust(0.1);
            let wear = held
                .and_then(item_name)
                .and_then(vanadite_data::gameplay::item)
                .map_or(0, |data| data.damage_per_attack);
            a.wear(slot, wear);
        }
        if knockback {
            a.set_flag(p::data::flags::SPRINTING, false);
        }
        let charged = a.vitals.last_charge > 0.9;
        self.attack_sounds(a_pos, knockback, critical, charged);
        if critical {
            let event = p::Animate {
                entity_id: VarInt(target),
                action: p::animation::CRITICAL_HIT,
            };
            for other in &mut self.players {
                if other.entity_id == target || other.tracked.contains(&target) {
                    other.send(&event);
                }
            }
        }
    }

    fn can_hit(&self, attacker: &Player, target: &Player) -> bool {
        self.can_reach_entity(attacker, Aabb::at(target.pos, 0.6, target.height()))
    }

    pub(super) fn can_reach_entity(&self, attacker: &Player, hitbox: Aabb) -> bool {
        let eye = [
            attacker.pos.0,
            attacker.pos.1 + attacker.eye_height(),
            attacker.pos.2,
        ];
        let end: [f64; 3] = std::array::from_fn(|i| eye[i].clamp(hitbox.min[i], hitbox.max[i]));
        let reach = if attacker.game_mode == GameMode::Creative {
            5.0
        } else {
            3.0
        };
        let distance_sq: f64 = (0..3).map(|i| (eye[i] - end[i]).powi(2)).sum();
        if distance_sq > reach * reach {
            return false;
        }
        let area = Aabb {
            min: std::array::from_fn(|i| eye[i].min(end[i])),
            max: std::array::from_fn(|i| eye[i].max(end[i])),
        }
        .inflate(1e-6, 1e-6, 1e-6);
        !block_boxes(&*self.world, area)
            .into_iter()
            .any(|b| obstructs(eye, end, b))
    }
}

/// Clip the melee sight line against block collision shapes, including partial blocks.
pub(super) fn obstructs(start: [f64; 3], end: [f64; 3], b: Aabb) -> bool {
    let (mut near, mut far) = (0.0_f64, 1.0_f64);
    for i in 0..3 {
        let delta = end[i] - start[i];
        if delta.abs() < 1e-7 {
            if start[i] <= b.min[i] || start[i] >= b.max[i] {
                return false;
            }
        } else {
            let a = (b.min[i] - start[i]) / delta;
            let z = (b.max[i] - start[i]) / delta;
            near = near.max(a.min(z));
            far = far.min(a.max(z));
        }
    }
    near < far
}

/// Hurt sound of a player for a damage type.
fn player_hurt_sound(kind: &str) -> &'static str {
    match kind {
        "minecraft:drown" => "minecraft:entity.player.hurt_drown",
        "minecraft:on_fire" | "minecraft:in_fire" | "minecraft:lava" | "minecraft:hot_floor" => {
            "minecraft:entity.player.hurt_on_fire"
        }
        "minecraft:freeze" => "minecraft:entity.player.hurt_freeze",
        "minecraft:sweet_berry_bush" => "minecraft:entity.player.hurt_sweet_berry_bush",
        _ => "minecraft:entity.player.hurt",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::io::{Outbound, PlayerSink};
    use crate::game::player::item_id;
    use std::time::Instant;
    use tokio::sync::mpsc;
    use vanadite_data::default_state;
    use vanadite_packets::GameProfile;
    use vanadite_protocol::Uuid;
    use vanadite_world::{FlatGenerator, Geometry, NoStorage, World};

    fn player() -> (Player, mpsc::UnboundedReceiver<Outbound>) {
        let (sink, rx, _) = PlayerSink::new();
        let profile = GameProfile {
            id: Uuid::NIL,
            name: "Alex".into(),
            properties: vec![],
        };
        (
            Player::new(
                1,
                profile,
                sink,
                mpsc::channel(8).1,
                (0.5, 4.0, 0.5),
                (0., 0.),
                GameMode::Survival,
                4,
                Instant::now(),
            ),
            rx,
        )
    }

    fn flat_world() -> World {
        let g = Geometry {
            min_y: 0,
            height: 32,
            sea_level: 5,
            biome: 0,
        };
        let world = World::new(
            super::super::OVERWORLD,
            g,
            Box::new(FlatGenerator::new(g)),
            Box::new(NoStorage),
        );
        world
            .load_or_generate(BlockPos::new(0, 0, 0).chunk())
            .expect("flat spawn");
        world
    }

    fn context(world: &World) -> TickCtx<'_> {
        TickCtx {
            world,
            now: Instant::now(),
            server_view_distance: 4,
            item_blocks: &[],
            spiral: &[],
            elytra: None,
            difficulty: Difficulty::Normal,
            natural_regeneration: false,
        }
    }

    #[test]
    fn armor_reduces_like_vanilla() {
        // Full diamond armour: 20 points, 8 toughness.
        assert!((armor_reduce(10.0, 20.0, 8.0) - 3.0).abs() < 1e-4);
        assert_eq!(armor_reduce(7.0, 0.0, 0.0), 7.0);
        // Iron armour: 15 - 5/2 = 12.5 -> 50 % reduction.
        assert!((armor_reduce(5.0, 15.0, 0.0) - 2.5).abs() < 1e-4);
    }

    #[test]
    fn equipment_swaps_and_respects_bypass_tags_and_durability() {
        let (mut pl, _rx) = player();
        let iron = item_id("minecraft:iron_chestplate").expect("iron");
        let diamond = item_id("minecraft:diamond_chestplate").expect("diamond");
        pl.inventory[36] = Some((iron, 1));
        pl.start_using(0);
        assert_eq!(pl.armor(), (6.0, 0.0));
        assert!(pl.inventory[36].is_none());
        pl.inventory[45] = Some((diamond, 1));
        pl.start_using(1);
        assert_eq!(pl.armor(), (8.0, 2.0));
        assert_eq!(pl.inventory[45], Some((iron, 1)));
        assert!(pl.hurt(8.0, "minecraft:player_attack", Some(2)));
        assert!((pl.health - (20.0 - armor_reduce(8.0, 8.0, 2.0))).abs() < 1e-4);
        assert_eq!(pl.inventory[6].expect("worn").0.damage, 2);
        pl.reset_vitals();
        assert!(pl.hurt(8.0, "minecraft:fall", None));
        assert_eq!(pl.health, 12.0);
        assert_eq!(pl.inventory[6].expect("intact").0.damage, 2);
        assert_eq!(pl.vitals.exhaustion, 0.0);
    }

    #[test]
    fn stronger_hits_apply_only_the_difference_and_death_is_final() {
        let (mut pl, _rx) = player();
        assert!(pl.hurt(3.0, "minecraft:cactus", None));
        assert!(!pl.hurt(2.0, "minecraft:fall", None));
        assert!(pl.hurt(4.0, "minecraft:lava", None));
        assert_eq!(pl.health, 16.0);
        pl.last_attacker_name = "Bob".into();
        assert!(pl.hurt(20.0, "minecraft:player_attack", Some(4)));
        pl.heal(20.0);
        assert!(pl.is_dead());
        let death = pl.vitals.died.take().expect("message").to_plain();
        assert!(death.contains("Alex") && death.contains("Bob"));
        assert!(!pl.hurt(1.0, "minecraft:generic_kill", None));
        assert!(pl.vitals.died.is_none());
        pl.reset_vitals();
        pl.game_mode = GameMode::Creative;
        assert!(!pl.hurt(30.0, "minecraft:fall", None));
        assert!(pl.hurt(4.0, "minecraft:out_of_world", None));
        assert!(!pl.hurt(4.0, "minecraft:out_of_world", None));
        assert!(pl.hurt(30.0, "minecraft:generic_kill", None));
    }

    #[test]
    fn damage_from_landing_includes_last_move_and_uses_actual_surface() {
        let world = flat_world();
        let ctx = context(&world);
        let (mut pl, _rx) = player();
        pl.pos.1 = 9.0;
        pl.on_ground = true;
        pl.moved((0.5, 15.0, 0.5), false);
        pl.tick_vitals(&ctx);
        assert_eq!(pl.health, 20.0);
        assert_eq!(
            pl.vitals.fall_distance, 6.0,
            "midair on-ground flag ignored"
        );
        pl.pos.1 = 4.0;
        pl.on_ground = false;
        pl.moved((0.5, 9.0, 0.5), true);
        pl.tick_vitals(&ctx);
        assert_eq!(pl.health, 12.0);
        assert_eq!(pl.vitals.fall_distance, 0.0);
        for (name, damage) in [
            ("minecraft:hay_block", 2.0),
            ("minecraft:slime_block", 0.0),
            ("minecraft:blue_bed", 4.0),
        ] {
            pl.reset_vitals();
            pl.vitals.fall_distance = 11.0;
            pl.fall_on(default_state(name));
            assert_eq!(pl.health, MAX_HEALTH - damage, "{name}");
        }
    }

    #[test]
    fn air_drowning_bubbles_extinguishing_and_suffocation() {
        let world = flat_world();
        let ctx = context(&world);
        let (mut pl, _rx) = player();
        let eye = BlockPos::new(0, 5, 0);
        world.set_block(eye, default_state("minecraft:water"));
        pl.vitals.fire = 30;
        pl.vitals.fall_distance = 30.0;
        for _ in 0..319 {
            pl.tick_vitals(&ctx);
        }
        assert_eq!(pl.vitals.fire, 0);
        assert_eq!(pl.vitals.fall_distance, 0.0);
        assert_eq!(pl.health, MAX_HEALTH);
        pl.tick_vitals(&ctx);
        assert_eq!((pl.health, pl.vitals.air), (18.0, 0));
        world.set_block(eye, default_state("minecraft:bubble_column"));
        pl.tick_vitals(&ctx);
        assert_eq!(pl.vitals.air, 4);
        pl.reset_vitals();
        world.set_block(eye, default_state("minecraft:stone"));
        pl.tick_vitals(&ctx);
        assert_eq!(pl.health, 19.0);
        world.set_block(eye, BlockState::AIR);
        let feet = BlockPos::new(0, 4, 0);
        world.set_block(feet, default_state("minecraft:lava"));
        pl.reset_vitals();
        pl.tick_vitals(&ctx);
        assert_eq!(pl.health, 16.0);
        assert!(pl.vitals.fire > 0);
        world.set_block(feet, default_state("minecraft:water"));
        pl.tick_vitals(&ctx);
        assert_eq!(pl.vitals.fire, 0);
        assert_eq!(pl.look.shared_flags & p::data::flags::ON_FIRE, 0);
    }

    #[test]
    fn saturation_precedes_food_and_regeneration_consumes_energy() {
        let (mut pl, _rx) = player();
        pl.vitals.exhaustion = 24.5;
        for _ in 0..5 {
            pl.tick_food(Difficulty::Normal, true);
        }
        assert_eq!((pl.vitals.food, pl.vitals.saturation), (20, 0.0));
        pl.tick_food(Difficulty::Normal, true);
        assert_eq!(pl.vitals.food, 19);
        pl.health = 15.0;
        for _ in 0..80 {
            pl.tick_food(Difficulty::Normal, false);
        }
        assert_eq!(pl.health, 15.0);
        for _ in 0..80 {
            pl.tick_food(Difficulty::Normal, true);
        }
        assert_eq!(pl.health, 16.0);
        assert_eq!(pl.vitals.exhaustion, 6.5);
        pl.reset_vitals();
        pl.health = 12.0;
        pl.vitals.saturation = 3.0;
        for _ in 0..10 {
            pl.tick_food(Difficulty::Normal, true);
        }
        assert_eq!((pl.health, pl.vitals.exhaustion), (12.5, 3.0));
    }

    #[test]
    fn starvation_thresholds_and_peaceful_recovery_use_distinct_timers() {
        let (mut pl, _rx) = player();
        for (difficulty, initial, expected) in [
            (Difficulty::Easy, 10.0, 10.0),
            (Difficulty::Normal, 10.0, 9.0),
            (Difficulty::Normal, 1.0, 1.0),
            (Difficulty::Hard, 1.0, 0.0),
        ] {
            pl.reset_vitals();
            pl.health = initial;
            pl.vitals.food = 0;
            pl.vitals.saturation = 0.0;
            for _ in 0..80 {
                pl.tick_food(difficulty, false);
            }
            assert_eq!(pl.health, expected);
        }
        pl.reset_vitals();
        pl.vitals.food = 0;
        pl.health = 10.0;
        for _ in 0..20 {
            pl.tick_food(Difficulty::Peaceful, true);
        }
        assert_eq!((pl.vitals.food, pl.health), (2, 11.0));
    }

    #[test]
    fn eating_is_timed_bound_to_hand_and_stack_and_leaves_a_bowl() {
        let (mut pl, _rx) = player();
        let apple = item_id("minecraft:apple").expect("apple");
        let stew = item_id("minecraft:mushroom_stew").expect("stew");
        pl.inventory[36] = Some((apple, 2));
        pl.start_using(0);
        assert!(
            pl.vitals.using.is_none(),
            "full players cannot eat normal food"
        );
        pl.vitals.food = 10;
        pl.start_using(0);
        for _ in 0..31 {
            pl.tick_using();
        }
        assert_eq!(pl.vitals.food, 10);
        pl.inventory[36] = Some((stew, 1));
        pl.tick_using();
        assert_eq!(pl.vitals.food, 10, "replacing the food cancels use");
        assert_eq!(pl.look.living_flags, 0);
        pl.inventory.swap(36, 45);
        pl.start_using(1);
        assert_eq!(pl.look.living_flags, 3);
        for _ in 0..32 {
            pl.tick_using();
        }
        assert_eq!(pl.look.living_flags, 0);
        assert_eq!(pl.vitals.food, 16);
        assert!((pl.vitals.saturation - 12.2).abs() < 1e-5);
        assert_eq!(
            pl.inventory[45],
            Some((item_id("minecraft:bowl").expect("bowl"), 1))
        );
    }

    #[test]
    fn attack_charge_critical_hit_and_obstruction() {
        let (mut pl, _rx) = player();
        let mut sword = item_id("minecraft:diamond_sword").expect("sword");
        sword.enchant("minecraft:sharpness", 3).expect("sharpness");
        pl.inventory[36] = Some((sword, 1));
        pl.vitals.held = Some(sword.id);
        pl.vitals.fall_distance = 1.0;
        assert_eq!(pl.attack_strength(), (12.5, false, true));
        assert!(pl.attack_strength().0 < 2.0);
        let wall = Aabb::at((1.5, 0., 0.5), 1.0, 1.);
        assert!(obstructs([0., 0.6, 0.2], [3., 0.6, 0.5], wall));
        assert!(!obstructs([0., 1.5, 0.2], [3., 1.5, 0.5], wall));
        assert!(!obstructs([0., 0.6, 0.2], [0.5, 0.6, 0.5], wall));
    }
}
