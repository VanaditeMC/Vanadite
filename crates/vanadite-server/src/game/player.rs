//! Connected players and the per-tick work done for each of them inside their region.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use vanadite_data::BlockState;
use vanadite_packets::GameProfile;
use vanadite_packets::play as p;
use vanadite_protocol::nbt::Text;
use vanadite_protocol::{Position, VarInt};
use vanadite_world::{BlockPos, ChunkPos, World};

use super::blocks;
use super::chunk_packets::chunk_payload;
use super::crafting::Stack;
pub use super::equipment::Item;
use super::io::{Inbound, PlayerSink};
use crate::config::GameMode;

const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PACKETS_PER_TICK: usize = 512;
const MAX_CHUNK_REQUESTS_PER_TICK: usize = 48;
const MAX_UNACKED_BATCHES: u32 = 2;
/// Squared distance a player may move in one packet before being reset (vanilla uses 100 blocks).
const MAX_MOVE_SQ: f64 = 100.0 * 100.0;
/// Squared distance from the eyes to a block centre allowed for interaction.
const MAX_REACH_SQ: f64 = 8.0 * 8.0;
const EYE_HEIGHT: f64 = 1.62;

/// Read-only context for a tick, shared by all regions.
#[derive(Debug)]
pub struct TickCtx<'a> {
    pub world: &'a World,
    pub now: Instant,
    pub server_view_distance: i32,
    /// Block placed by an item, indexed by item id.
    pub item_blocks: &'a [Option<BlockState>],
    /// Chunk offsets within 32 chunks, nearest first.
    pub spiral: &'a [(i32, i32)],
    /// Item id of the elytra, the only item that allows gliding.
    pub elytra: Option<i32>,
    pub difficulty: crate::config::Difficulty,
    pub natural_regeneration: bool,
}

/// Effects of a region's tick that touch other regions or global state. Applied sequentially
/// after all regions finished.
#[derive(Debug, Default)]
pub struct Outbox {
    pub block_changes: Vec<(BlockPos, BlockState)>,
    /// Blocks broken or placed by players, checked by plugins before they are broadcast.
    pub player_blocks: Vec<PlayerBlock>,
    /// Chat messages: (entity id, message).
    pub chat: Vec<(i32, String)>,
    pub commands: Vec<(i32, String)>,
    pub chunk_requests: Vec<ChunkPos>,
    /// Game mode switches requested with F3+F4: (entity id, game mode).
    pub game_mode_requests: Vec<(i32, GameMode)>,
    pub windows: Vec<(i32, WindowAction)>,
    pub thrown: Vec<(i32, Item, i32)>,
    pub attacks: Vec<(i32, i32)>,
    pub interactions: Vec<(i32, i32, i32)>,
    /// Dead players asking to respawn.
    pub respawns: Vec<i32>,
    /// Sounds to play: (sound, player who does not hear it).
    pub sounds: Vec<(super::sound::Sound, Option<i32>)>,
}

/// Preserve wire order for operations on shared menus, including closing and reopening
/// a different window in the same tick.
#[derive(Debug)]
pub enum WindowAction {
    Open(&'static str, BlockPos),
    Click(p::ContainerClick),
    Close(i32),
    Recipe(p::PlaceRecipe),
}

/// A block a player changed this tick.
#[derive(Debug, Clone)]
pub struct PlayerBlock {
    pub entity_id: i32,
    pub pos: BlockPos,
    pub old: BlockState,
    pub new: BlockState,
    /// Further blocks changed with it (the other half of a door or bed): (pos, old, new).
    pub also: Vec<(BlockPos, BlockState, BlockState)>,
    /// Set when the block drops items (survival): the item used to break it.
    pub drops: Option<Option<Item>>,
    /// The inventory change associated with placing this block, for plugin vetoes.
    pub spent: Option<(usize, Item)>,
    /// The item a block was placed with, in every game mode.
    pub placed: Option<Item>,
}

#[derive(Debug)]
struct KeepAlive {
    last_sent: Instant,
    pending: Option<(i64, Instant)>,
}

/// A player in the world.
#[derive(Debug)]
pub struct Player {
    pub entity_id: i32,
    pub profile: GameProfile,
    pub sink: PlayerSink,
    inbound: mpsc::Receiver<Inbound>,
    pub pos: (f64, f64, f64),
    pub rot: (f32, f32),
    pub on_ground: bool,
    /// Whether the player is flying (creative or spectator flight).
    pub flying: bool,
    pub game_mode: GameMode,
    client_view_distance: i32,
    pub loaded: HashSet<ChunkPos>,
    center: ChunkPos,
    streamed_all: bool,
    pending_teleport: Option<i32>,
    next_teleport_id: i32,
    chunks_per_tick: f32,
    unacked_batches: u32,
    keep_alive: KeepAlive,
    pub latency_ms: i32,
    pub inventory: [Option<Stack>; 46],
    pub ender_chest: [Option<Stack>; 27],
    pub experience: u32,
    pub xp_cooldown: u8,
    pub(super) wear_rng: super::loot::Rng,
    glide_ticks: u32,
    pub selected_slot: u8,
    /// Set when the player must be removed, with the reason.
    pub removed: Option<String>,
    /// Operator level shown to the client (0 to 4); enables the F3+F4 switcher from 2.
    pub op_level: u8,
    /// IP address, for bans.
    pub address: String,
    /// Entity state seen by other players.
    pub look: Look,
    /// Health points (20 is full).
    pub health: f32,
    /// Block being mined in survival: position, start and progress per tick.
    pub digging: Option<(BlockPos, Instant, f32, BlockState, Option<Item>)>,
    /// A dig the client finished early: the server completes it once its own progress
    /// reaches the full block, as vanilla does (position, start, state, tool).
    pub delayed_destroy: Option<(BlockPos, Instant, BlockState, Option<Item>)>,
    /// Footstep accounting: position at the last tick, distance walked, next step at.
    step_from: (f64, f64, f64),
    move_dist: f32,
    next_step: f32,
    /// The item held by the mouse in an open window.
    pub cursor: Option<Stack>,
    /// Window state id, incremented on every change sent to the client.
    pub state_id: i32,
    /// The open container window, if any besides the inventory.
    pub menu: Option<super::menu::OpenMenu>,
    /// Slots of a drag in progress: (type, slots).
    pub drag: Option<(u8, Vec<usize>)>,
    menu_counter: u8,
    /// Entity ids of the other players this client currently has spawned.
    pub tracked: HashSet<i32>,
    /// Survival state: food, air, fire, falling, eating.
    pub vitals: super::vitals::Vitals,
    /// Name of the last player who hit this one (for death messages).
    pub last_attacker_name: String,
    /// Items that did not fit into the inventory and must be dropped: (item, count).
    pub pending_drops: Vec<Stack>,
}

/// The synchronized appearance of a player entity and what changed since the last sync.
#[derive(Debug, Clone)]
pub struct Look {
    pub shared_flags: u8,
    pub pose: i32,
    pub skin_parts: u8,
    pub main_hand: i32,
    input: u8,
    /// Entity data changed and must be sent to the player and its trackers.
    pub data_dirty: bool,
    /// Held or worn items changed.
    pub equipment_dirty: bool,
    /// The main-hand arm swing must be shown to trackers.
    pub swing: bool,
    /// Position and rotation last sent to trackers.
    pub synced: ((f64, f64, f64), (f32, f32), bool),
    /// Using an item (0x01) with the off hand (0x02).
    pub living_flags: u8,
    /// Remaining air.
    pub air: i32,
}

impl Look {
    /// Full entity data, as sent when a player is spawned for a viewer or changed.
    pub fn entity_data(&self) -> p::EntityData {
        use p::data;
        p::EntityData::default()
            .byte(data::SHARED_FLAGS, self.shared_flags)
            .var_int(data::POSE_INDEX, data::POSE, self.pose)
            .var_int(data::MAIN_HAND, data::HUMANOID_ARM, self.main_hand)
            .byte(data::SKIN_PARTS, self.skin_parts)
            .byte(data::LIVING_FLAGS, self.living_flags)
            .var_int(data::AIR, data::INT, self.air)
    }
}

impl Player {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        entity_id: i32,
        profile: GameProfile,
        sink: PlayerSink,
        inbound: mpsc::Receiver<Inbound>,
        pos: (f64, f64, f64),
        rot: (f32, f32),
        game_mode: GameMode,
        client_view_distance: i32,
        now: Instant,
    ) -> Self {
        Self {
            entity_id,
            profile,
            sink,
            inbound,
            pos,
            rot,
            on_ground: false,
            flying: game_mode == GameMode::Spectator,
            game_mode,
            client_view_distance,
            loaded: HashSet::new(),
            center: ChunkPos::from_block(pos.0.floor() as i32, pos.2.floor() as i32),
            streamed_all: false,
            pending_teleport: None,
            next_teleport_id: 1,
            chunks_per_tick: 9.0,
            unacked_batches: 0,
            keep_alive: KeepAlive {
                last_sent: now,
                pending: None,
            },
            latency_ms: 0,
            inventory: [None; 46],
            ender_chest: [None; 27],
            experience: 0,
            xp_cooldown: 0,
            wear_rng: super::loot::Rng::new(
                entity_id as u64
                    ^ std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64,
            ),
            glide_ticks: 0,
            selected_slot: 0,
            removed: None,
            op_level: 0,
            address: String::new(),
            look: Look {
                shared_flags: 0,
                pose: p::data::pose::STANDING,
                skin_parts: 0x7f,
                main_hand: 1,
                input: 0,
                data_dirty: true,
                equipment_dirty: true,
                swing: false,
                synced: (pos, rot, false),
                living_flags: 0,
                air: super::vitals::MAX_AIR,
            },
            tracked: HashSet::new(),
            vitals: super::vitals::Vitals::default(),
            last_attacker_name: String::new(),
            pending_drops: Vec::new(),
            health: 20.0,
            digging: None,
            delayed_destroy: None,
            step_from: pos,
            move_dist: 0.0,
            next_step: 1.0,
            cursor: None,
            state_id: 0,
            menu: None,
            drag: None,
            menu_counter: 0,
        }
    }

    /// Applies the skin and main-hand settings from the client options.
    pub fn set_client_options(
        &mut self,
        info: &vanadite_packets::configuration::ClientInformationData,
    ) {
        let parts = info.skin_parts & 0x7f;
        let hand = info.main_hand.0.clamp(0, 1);
        if parts != self.look.skin_parts || hand != self.look.main_hand {
            self.look.skin_parts = parts;
            self.look.main_hand = hand;
            self.look.data_dirty = true;
        }
    }

    /// The inventory for saving, with item names instead of version-specific ids.
    pub fn saved_inventory(&self) -> Vec<(u8, String, u8)> {
        self.inventory
            .iter()
            .enumerate()
            .filter_map(|(slot, s)| {
                let (item, count) = (*s)?;
                Some((slot as u8, item.saved_name()?, count.clamp(1, 99) as u8))
            })
            .chain(self.saved_menu_items())
            .collect()
    }

    /// Reject records we cannot restore instead of overwriting them on the next save.
    pub fn restore_inventory(&mut self, saved: &[(u8, String, u8)]) -> bool {
        let mut seen = [false; 83];
        for (slot, name, count) in saved {
            let Some(item) = Item::from_saved_name(name) else {
                return false;
            };
            let n = i32::from(*count);
            if n == 0
                || *slot == 0
                || *slot >= 83
                || std::mem::replace(&mut seen[usize::from(*slot)], true)
            {
                return false;
            }
            match *slot {
                5..=45 => self.inventory[usize::from(*slot)] = Some((item, n)),
                _ => self.restore_menu_item(*slot, item, n),
            }
        }
        true
    }

    /// Include empty slots so a death, rollback or world change cannot leave ghost items.
    pub fn send_inventory(&mut self) {
        self.send_slots(&(5..=45).collect::<Vec<_>>());
    }

    /// Adds items like the reference: first onto matching stacks, then into empty slots
    /// (hotbar before the main inventory). Returns how many did not fit.
    pub fn give(&mut self, item: Item, count: i32, max_stack: i32) -> i32 {
        let order: Vec<usize> = (36..=44).chain(9..=35).collect();
        let mut left = count;
        let mut changed = Vec::new();
        for &slot in &order {
            if left == 0 {
                break;
            }
            if let Some((id, n)) = self.inventory[slot]
                && id == item
                && n < max_stack
            {
                let add = left.min(max_stack - n);
                self.inventory[slot] = Some((id, n + add));
                left -= add;
                changed.push(slot);
            }
        }
        for &slot in &order {
            if left == 0 {
                break;
            }
            if self.inventory[slot].is_none() {
                let add = left.min(max_stack);
                self.inventory[slot] = Some((item, add));
                left -= add;
                changed.push(slot);
            }
        }
        self.send_slots(&changed);
        left
    }

    /// Removes all items, or only those with id `filter`. Returns the number of items removed.
    pub fn clear(&mut self, filter: Option<i32>) -> i32 {
        let mut removed = 0;
        let mut changed = Vec::new();
        for slot in 5..self.inventory.len() {
            if let Some((id, n)) = self.inventory[slot]
                && filter.is_none_or(|f| f == id.id)
            {
                self.inventory[slot] = None;
                removed += n;
                changed.push(slot);
            }
        }
        self.send_slots(&changed);
        removed
    }

    pub(super) fn send_slots(&mut self, slots: &[usize]) {
        for &slot in slots {
            if let Some(index) = inventory_index(slot) {
                let item = self.inventory[slot]
                    .map_or(p::ItemStack::EMPTY, |(item, count)| item.stack(count));
                self.send(&p::SetPlayerInventory {
                    slot: VarInt(index),
                    item,
                });
            }
        }
        if !slots.is_empty() {
            self.look.equipment_dirty = true;
        }
    }

    /// Items shown on this player: main hand, off hand, then armour.
    pub fn equipment(&self) -> Vec<(u8, p::ItemStack)> {
        use p::equipment::*;
        let stack = |slot: usize| {
            self.inventory[slot].map_or(p::ItemStack::EMPTY, |(item, count)| item.stack(count))
        };
        vec![
            (MAINHAND, stack(36 + self.selected_slot as usize)),
            (OFFHAND, stack(45)),
            (HEAD, stack(5)),
            (CHEST, stack(6)),
            (LEGS, stack(7)),
            (FEET, stack(8)),
        ]
    }

    pub fn chunk(&self) -> ChunkPos {
        ChunkPos::from_block(self.pos.0.floor() as i32, self.pos.2.floor() as i32)
    }

    pub fn view_distance(&self, server: i32) -> i32 {
        self.client_view_distance.clamp(2, server)
    }

    pub fn send<P: vanadite_packets::Packet>(&mut self, packet: &P) {
        if !self.sink.send(packet) && self.removed.is_none() {
            self.removed = Some("connection too slow or closed".into());
        }
    }

    pub fn kick(&mut self, reason: Text) {
        self.sink.disconnect(reason);
        if self.removed.is_none() {
            self.removed = Some("kicked".into());
        }
    }

    /// Teleports the player; movement is ignored until the client confirms.
    pub fn teleport(&mut self, pos: (f64, f64, f64), rot: (f32, f32)) {
        let id = self.next_teleport_id;
        self.next_teleport_id = self.next_teleport_id.wrapping_add(1).max(1);
        self.pending_teleport = Some(id);
        self.vitals.fall_distance = 0.0;
        self.digging = None;
        self.on_ground = false;
        self.pos = pos;
        self.rot = rot;
        self.send(&p::PlayerPosition {
            teleport_id: VarInt(id),
            x: pos.0,
            y: pos.1,
            z: pos.2,
            velocity_x: 0.0,
            velocity_y: 0.0,
            velocity_z: 0.0,
            yaw: rot.0,
            pitch: rot.1,
            relative_flags: p::relative::NONE,
        });
    }

    pub fn abilities_packet(&self) -> p::PlayerAbilities {
        use p::abilities::*;
        let flying = if self.flying { FLYING } else { 0 };
        let flags = match self.game_mode {
            GameMode::Creative => INVULNERABLE | MAY_FLY | INSTABUILD | flying,
            GameMode::Spectator => INVULNERABLE | MAY_FLY | FLYING,
            _ => 0,
        };
        p::PlayerAbilities {
            flags,
            flying_speed: 0.05,
            walking_speed: 0.1,
        }
    }

    /// Id for a newly opened window (1 to 100, like vanilla).
    pub fn next_menu_id(&mut self) -> u8 {
        self.menu_counter = self.menu_counter % 100 + 1;
        self.menu_counter
    }

    pub fn is_dead(&self) -> bool {
        self.health <= 0.0
    }

    /// Switches the game mode and tells the client.
    pub fn set_game_mode(&mut self, mode: GameMode) {
        self.stop_using();
        self.digging = None;
        self.vitals.fall_distance = 0.0;
        self.game_mode = mode;
        self.flying = match mode {
            GameMode::Spectator => true,
            GameMode::Creative => self.flying,
            GameMode::Survival | GameMode::Adventure => false,
        };
        self.send(&p::GameEvent {
            event: p::game_event::CHANGE_GAME_MODE,
            value: f32::from(mode.id()),
        });
        self.send(&self.abilities_packet());
        self.look.data_dirty = true;
    }

    /// Everything done for this player in one tick, on a region worker.
    pub fn tick(&mut self, ctx: &TickCtx<'_>, out: &mut Outbox) {
        let before = out.player_blocks.len();
        for _ in 0..MAX_PACKETS_PER_TICK {
            match self.inbound.try_recv() {
                Ok(packet) => self.handle(packet, ctx, out),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    self.removed.get_or_insert_with(|| "disconnected".into());
                    break;
                }
            }
            if self.removed.is_some() {
                return;
            }
            // Commit a block transaction before the next packet can move its tool or bucket.
            if out.player_blocks.len() != before {
                break;
            }
        }
        self.xp_cooldown = self.xp_cooldown.saturating_sub(1);
        self.update_pose(ctx);
        self.tick_vitals(ctx);
        self.tick_delayed_destroy(ctx, out);
        self.tick_steps(ctx, out);
        self.keep_alive(ctx.now);
        self.stream_chunks(ctx, out);
    }

    fn keep_alive(&mut self, now: Instant) {
        if let Some((_, sent)) = self.keep_alive.pending {
            if now.duration_since(sent) > KEEP_ALIVE_TIMEOUT {
                self.kick(Text::plain("Timed out"));
            }
            return;
        }
        if now.duration_since(self.keep_alive.last_sent) >= KEEP_ALIVE_INTERVAL {
            let id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            self.keep_alive.pending = Some((id, now));
            self.keep_alive.last_sent = now;
            self.send(&p::ClientboundKeepAlive { id });
        }
    }

    fn handle(&mut self, packet: Inbound, ctx: &TickCtx<'_>, out: &mut Outbox) {
        if self.is_dead()
            && !matches!(
                &packet,
                Inbound::AcceptTeleport(_)
                    | Inbound::ChunkBatchReceived(_)
                    | Inbound::KeepAlive(_)
                    | Inbound::Chat(_)
                    | Inbound::ClientInformation(_)
                    | Inbound::ClientCommand(_)
                    | Inbound::Loaded
                    | Inbound::Closed(_)
            )
        {
            return;
        }
        match packet {
            Inbound::AcceptTeleport(id) => {
                if self.pending_teleport == Some(id) {
                    self.pending_teleport = None;
                }
            }
            Inbound::Move {
                pos,
                rot,
                on_ground,
            } => {
                if !self.is_dead() {
                    let (old, was_on_ground) = (self.pos, self.on_ground);
                    self.handle_move(pos, rot, on_ground);
                    self.moved(old, was_on_ground);
                }
            }
            Inbound::Action(a) if !self.is_dead() => self.handle_action(&a, ctx, out),
            Inbound::Action(_) => {}
            Inbound::UseItemOn(u) => self.handle_use_item_on(&u, ctx, out),
            Inbound::CarriedItem(slot) => {
                if (0..9).contains(&slot) {
                    self.selected_slot = slot as u8;
                    self.stop_using();
                    self.look.equipment_dirty = true;
                }
            }
            Inbound::CreativeSlot { slot, item } => {
                if self.game_mode != GameMode::Creative {
                    return;
                }
                let stack = if item.count > 0 {
                    if item.item <= 0
                        || !vanadite_data::item_max_stack(item.item)
                            .is_some_and(|n| item.count <= i32::from(n))
                    {
                        return;
                    }
                    let Some(key) = Item::from_stack(item) else {
                        return;
                    };
                    Some((key, item.count))
                } else {
                    None
                };
                if slot == -1
                    && let Some((key, count)) = stack
                {
                    out.thrown.push((self.entity_id, key, count));
                } else if (1..46).contains(&slot) {
                    self.inventory[slot as usize] = stack;
                    self.look.equipment_dirty = true;
                }
            }
            Inbound::ChunkBatchReceived(per_tick) => {
                self.unacked_batches = self.unacked_batches.saturating_sub(1);
                if per_tick.is_finite() {
                    self.chunks_per_tick = per_tick.clamp(0.01, 64.0);
                }
            }
            Inbound::KeepAlive(id) => match self.keep_alive.pending {
                Some((expected, sent)) if expected == id => {
                    self.latency_ms = ctx
                        .now
                        .duration_since(sent)
                        .as_millis()
                        .min(i32::MAX as u128) as i32;
                    self.keep_alive.pending = None;
                }
                _ => self.kick(Text::plain("Invalid keep-alive")),
            },
            Inbound::Chat(message) => {
                let message: String = message.chars().filter(|c| !c.is_control()).collect();
                if !message.trim().is_empty() {
                    out.chat.push((self.entity_id, message));
                }
            }
            Inbound::Command(command) => out.commands.push((self.entity_id, command)),
            Inbound::ClientInformation(info) => {
                self.set_client_options(&info);
                let vd = i32::from(info.view_distance).clamp(2, 32);
                if vd != self.client_view_distance {
                    self.client_view_distance = vd;
                    self.streamed_all = false;
                }
            }
            Inbound::PlayerCommand(action) => self.handle_player_command(action, ctx),
            Inbound::Input(flags) => {
                let crouching = flags & p::input::SHIFT != 0;
                if crouching != (self.look.input & p::input::SHIFT != 0) {
                    self.set_flag(p::data::flags::CROUCHING, crouching);
                }
                self.look.input = flags;
            }
            Inbound::Flying(flying) => {
                // Only players allowed to fly may fly; others are corrected by the abilities packet.
                if matches!(self.game_mode, GameMode::Creative | GameMode::Spectator) {
                    self.flying = flying;
                } else if flying {
                    self.send(&self.abilities_packet());
                }
            }
            Inbound::Punch => self.look.swing = true,
            Inbound::UseItem(u) => {
                if matches!(u.hand.0, 0 | 1)
                    && self.game_mode != GameMode::Spectator
                    && !self.fill_bucket(u.hand.0, ctx, out)
                {
                    self.start_using(u.hand.0);
                }
                self.send(&p::BlockChangedAck {
                    sequence: u.sequence,
                });
            }
            Inbound::Interact(u) => {
                if matches!(u.hand.0, 0 | 1) && self.game_mode != GameMode::Spectator {
                    out.interactions
                        .push((self.entity_id, u.entity_id.0, u.hand.0));
                }
            }
            Inbound::Attack(target) => {
                if self.game_mode != GameMode::Spectator && target != self.entity_id {
                    out.attacks.push((self.entity_id, target));
                }
            }
            Inbound::ClientCommand(action) => {
                if action == p::client_command::PERFORM_RESPAWN && self.is_dead() {
                    out.respawns.push(self.entity_id);
                }
            }
            Inbound::ChangeGameMode(id) => {
                // Permission is checked on the game thread.
                if let Some(mode) = u8::try_from(id).ok().and_then(GameMode::from_id) {
                    out.game_mode_requests.push((self.entity_id, mode));
                }
            }
            Inbound::Loaded => {}
            Inbound::Click(click) => out
                .windows
                .push((self.entity_id, WindowAction::Click(click))),
            Inbound::PlaceRecipe(r) => out.windows.push((self.entity_id, WindowAction::Recipe(r))),
            Inbound::CloseContainer(id) => {
                out.windows.push((self.entity_id, WindowAction::Close(id)))
            }
            Inbound::Closed(reason) => {
                self.removed.get_or_insert(reason);
            }
        }
    }

    /// Footsteps for everyone else, as `Entity::applyMovementEmissionAndPlaySound` with the
    /// emission rules of `Player::getMovementEmission`; the walking player's client plays its
    /// own. Movement is summed per tick rather than per packet.
    fn tick_steps(&mut self, ctx: &TickCtx<'_>, out: &mut Outbox) {
        let from = std::mem::replace(&mut self.step_from, self.pos);
        let (dx, dy, dz) = (
            self.pos.0 - from.0,
            self.pos.1 - from.1,
            self.pos.2 - from.2,
        );
        let crouching = self.look.input & p::input::SHIFT != 0;
        if self.pending_teleport.is_some()
            || dx * dx + dy * dy + dz * dz > 100.0
            || self.flying
            || (self.on_ground && crouching)
            || self.game_mode == GameMode::Spectator
            || self.is_dead()
        {
            return;
        }
        let on = BlockPos::new(
            self.pos.0.floor() as i32,
            (self.pos.1 - 0.2).floor() as i32,
            self.pos.2.floor() as i32,
        );
        use super::blocks::Blocks;
        let state = ctx.world.or_air(on);
        let climbable =
            vanadite_data::gameplay::block_in_tag(state.block().name, "minecraft:climbable");
        let dist = if climbable {
            (dx * dx + dy * dy + dz * dz).sqrt()
        } else {
            (dx * dx + dz * dz).sqrt()
        };
        self.move_dist += dist as f32 * 0.6;
        if self.move_dist <= self.next_step
            || state.is_air()
            || !(self.on_ground || climbable || (crouching && dy == 0.0))
        {
            return;
        }
        self.next_step = self.move_dist.floor() + 1.0;
        let above = ctx.world.or_air(BlockPos::new(on.x, on.y + 1, on.z));
        let tagged = |tag: &str| vanadite_data::gameplay::block_in_tag(above.block().name, tag);
        let me = Some(self.entity_id);
        let sounds = if tagged("minecraft:combination_step_sound_blocks") {
            [
                super::sound::step_sound(above, self.pos, 0.15, 1.0),
                super::sound::step_sound(state, self.pos, 0.05, 0.8),
            ]
        } else if tagged("minecraft:inside_step_sound_blocks") {
            [super::sound::step_sound(above, self.pos, 0.15, 1.0), None]
        } else {
            [super::sound::step_sound(state, self.pos, 0.15, 1.0), None]
        };
        out.sounds
            .extend(sounds.into_iter().flatten().map(|s| (s, me)));
    }

    fn handle_move(
        &mut self,
        pos: Option<(f64, f64, f64)>,
        rot: Option<(f32, f32)>,
        on_ground: bool,
    ) {
        if self.pending_teleport.is_some() {
            return;
        }
        if let Some((yaw, pitch)) = rot
            && yaw.is_finite()
            && pitch.is_finite()
        {
            self.rot = (yaw.rem_euclid(360.0), pitch.clamp(-90.0, 90.0));
        }
        if let Some(new) = pos {
            let valid = [new.0, new.1, new.2]
                .iter()
                .all(|v| v.is_finite() && v.abs() < 3.0e7);
            let (dx, dy, dz) = (new.0 - self.pos.0, new.1 - self.pos.1, new.2 - self.pos.2);
            if !valid || dx * dx + dy * dy + dz * dz > MAX_MOVE_SQ {
                tracing::warn!(name = %self.profile.name, "moved too quickly or invalid position; resetting");
                self.teleport(self.pos, self.rot);
                return;
            }
            self.pos = new;
        }
        self.on_ground = on_ground;
    }

    pub(super) fn set_flag(&mut self, flag: u8, on: bool) {
        let flags = if on {
            self.look.shared_flags | flag
        } else {
            self.look.shared_flags & !flag
        };
        if flags != self.look.shared_flags {
            self.look.shared_flags = flags;
            self.look.data_dirty = true;
        }
    }

    pub fn is_fall_flying(&self) -> bool {
        self.look.shared_flags & p::data::flags::FALL_FLYING != 0
    }

    /// Whether the player could glide now: in the air with an elytra worn.
    fn can_glide(&self, ctx: &TickCtx<'_>) -> bool {
        !self.on_ground
            && self.game_mode != GameMode::Spectator
            && ctx.elytra.is_some_and(|e| {
                self.inventory[6].is_some_and(|(item, _)| {
                    item.id == e && item.max_damage().is_some_and(|max| item.damage + 1 < max)
                })
            })
    }

    fn handle_player_command(&mut self, action: i32, ctx: &TickCtx<'_>) {
        use p::player_command::*;
        match action {
            START_SPRINTING => self.set_flag(p::data::flags::SPRINTING, true),
            STOP_SPRINTING => self.set_flag(p::data::flags::SPRINTING, false),
            START_FALL_FLYING => {
                if !self.is_fall_flying() && self.can_glide(ctx) {
                    self.set_flag(p::data::flags::FALL_FLYING, true);
                } else {
                    // Correct the client's prediction.
                    self.look.data_dirty = true;
                }
            }
            _ => {}
        }
    }

    /// Ends gliding when no longer possible and derives the pose like the reference server.
    fn update_pose(&mut self, ctx: &TickCtx<'_>) {
        if self.is_fall_flying() && !self.can_glide(ctx) {
            self.set_flag(p::data::flags::FALL_FLYING, false);
        }
        if self.is_fall_flying() {
            self.glide_ticks += 1;
            if self.glide_ticks.is_multiple_of(20) {
                self.wear(6, 1)
            }
        } else {
            self.glide_ticks = 0;
        }
        let pose = if self.is_fall_flying() {
            p::data::pose::FALL_FLYING
        } else if self.look.input & p::input::SHIFT != 0
            && !self.flying
            && self.game_mode != GameMode::Spectator
        {
            p::data::pose::CROUCHING
        } else {
            p::data::pose::STANDING
        };
        if pose != self.look.pose {
            self.look.pose = pose;
            self.look.data_dirty = true;
        }
    }

    pub(super) fn in_reach(&self, pos: Position) -> bool {
        let dx = f64::from(pos.x) + 0.5 - self.pos.0;
        let dy = f64::from(pos.y) + 0.5 - (self.pos.1 + EYE_HEIGHT);
        let dz = f64::from(pos.z) + 0.5 - self.pos.2;
        dx * dx + dy * dy + dz * dz <= MAX_REACH_SQ
    }

    fn handle_action(&mut self, a: &p::PlayerAction, ctx: &TickCtx<'_>, out: &mut Outbox) {
        use p::action::*;
        match a.status.0 {
            DROP_ALL_ITEMS | DROP_ITEM => {
                if self.game_mode != GameMode::Spectator && !self.is_dead() {
                    let slot = self.hand_slot(0);
                    if let Some((item, count)) = self.inventory[slot] {
                        let n = if a.status.0 == DROP_ALL_ITEMS {
                            count
                        } else {
                            1
                        };
                        self.take_from_slot(slot, n);
                        self.send_slots(&[slot]);
                        out.thrown.push((self.entity_id, item, n));
                    }
                }
                return;
            }
            RELEASE_USE_ITEM | CANCEL_USE_ITEM => {
                self.stop_using();
                return;
            }
            SWAP_ITEM_WITH_OFFHAND => {
                self.stop_using();
                if self.game_mode != GameMode::Spectator {
                    let slot = self.hand_slot(0);
                    self.inventory.swap(slot, 45);
                    self.look.equipment_dirty = true;
                    self.send_slots(&[slot, 45]);
                }
                return;
            }
            // A face change keeps the current mining progress and still needs an ack.
            START_DESTROY_BLOCK
            | CHANGE_DESTROY_DIRECTION
            | ABORT_DESTROY_BLOCK
            | STOP_DESTROY_BLOCK => {}
            _ => return,
        }
        let bp = BlockPos::new(a.pos.x, a.pos.y, a.pos.z);
        let tool = self.inventory[self.hand_slot(0)].map(|s| s.0);
        let held = tool.and_then(item_name);
        if a.status.0 == START_DESTROY_BLOCK {
            self.digging = None;
            self.delayed_destroy = None;
        }
        let mut delayed = false;
        let breaks = match (a.status.0, self.game_mode) {
            (START_DESTROY_BLOCK, GameMode::Creative) => held
                .and_then(vanadite_data::gameplay::item)
                .and_then(|i| i.tool.as_ref())
                .is_none_or(|t| t.can_destroy_blocks_in_creative),
            (START_DESTROY_BLOCK, GameMode::Survival) => {
                let state = ctx.world.block(bp).unwrap_or(BlockState::AIR);
                let progress = self.mining_progress(state, held, ctx);
                if progress >= 1.0 {
                    true
                } else {
                    if progress > 0.0 && self.in_reach(a.pos) && self.loaded.contains(&bp.chunk()) {
                        self.digging = Some((bp, ctx.now, progress, state, tool));
                    }
                    false
                }
            }
            (STOP_DESTROY_BLOCK, GameMode::Survival) => match self.digging.take() {
                Some((pos, started, _, state, original_tool))
                    if pos == bp && original_tool == tool && ctx.world.block(bp) == Some(state) =>
                {
                    // Like vanilla: the progress uses the conditions now (on the ground, under
                    // water), 70 % is accepted for latency, and a slower dig is finished later.
                    let progress = self.mining_progress(state, held, ctx);
                    let ticks = ctx.now.duration_since(started).as_secs_f32() * 20.0 + 1.0;
                    if ticks * progress >= 0.7 {
                        true
                    } else {
                        delayed = progress > 0.0;
                        if delayed {
                            self.delayed_destroy = Some((pos, started, state, original_tool));
                        }
                        false
                    }
                }
                _ => false,
            },
            (ABORT_DESTROY_BLOCK, _) => {
                self.digging = None;
                self.delayed_destroy = None;
                false
            }
            _ => false,
        };
        let rejected = matches!(a.status.0, STOP_DESTROY_BLOCK) && !breaks && !delayed
            || a.status.0 == START_DESTROY_BLOCK && self.game_mode == GameMode::Creative && !breaks;
        if rejected && let Some(actual) = ctx.world.block(bp) {
            self.send(&p::BlockUpdate {
                pos: a.pos,
                state: VarInt(actual.0 as i32),
            });
        }
        if breaks {
            self.break_block(bp, ctx, out);
        }
        self.send(&p::BlockChangedAck {
            sequence: a.sequence,
        });
    }

    /// Completes a dig the client finished before the server's own progress was full.
    fn tick_delayed_destroy(&mut self, ctx: &TickCtx<'_>, out: &mut Outbox) {
        let Some((bp, started, state, tool)) = self.delayed_destroy else {
            return;
        };
        let held_item = self.inventory[self.hand_slot(0)].map(|s| s.0);
        let pos = Position::new(bp.x, bp.y, bp.z);
        let elapsed = ctx.now.duration_since(started).as_secs_f32();
        if ctx.world.block(bp) != Some(state)
            || held_item != tool
            || !self.in_reach(pos)
            || self.game_mode != GameMode::Survival
            || elapsed > 60.0
        {
            self.delayed_destroy = None;
            if let Some(actual) = ctx.world.block(bp) {
                self.send(&p::BlockUpdate {
                    pos,
                    state: VarInt(actual.0 as i32),
                });
            }
            return;
        }
        let progress = self.mining_progress(state, tool.and_then(item_name), ctx);
        if progress * (elapsed * 20.0 + 1.0) >= 1.0 {
            self.delayed_destroy = None;
            self.break_block(bp, ctx, out);
        }
    }

    /// Breaks a block for this player if it is still allowed, or restores the client's view.
    fn break_block(&mut self, bp: BlockPos, ctx: &TickCtx<'_>, out: &mut Outbox) {
        let a_pos = Position::new(bp.x, bp.y, bp.z);
        {
            let current = ctx.world.block(bp);
            let allowed = self.in_reach(a_pos)
                && self.loaded.contains(&bp.chunk())
                && current.is_some_and(|s| {
                    !s.is_air()
                        && !matches!(s.block().name, "minecraft:water" | "minecraft:lava")
                        && (self.game_mode == GameMode::Creative
                            || (s.physics().hardness >= 0.0 && !unbreakable(s)))
                });
            if let Some(old) = current.filter(|_| allowed)
                && ctx.world.replace_block(bp, old, blocks::remains(old))
            {
                let mut also = Vec::new();
                if let Some(other) = blocks::other_part(ctx.world, bp, old)
                    && let Some(o) = ctx.world.block(other)
                    && ctx.world.replace_block(other, o, blocks::remains(o))
                {
                    also.push((other, o, blocks::remains(o)));
                }
                let survival = self.game_mode == GameMode::Survival;

                out.player_blocks.push(PlayerBlock {
                    entity_id: self.entity_id,
                    pos: bp,
                    old,
                    new: blocks::remains(old),
                    also,
                    spent: None,
                    placed: None,
                    drops: survival
                        .then(|| self.inventory[self.hand_slot(0)].map(|(item, _)| item)),
                });
            } else if let Some(actual) = current {
                self.send(&p::BlockUpdate {
                    pos: a_pos,
                    state: VarInt(actual.0 as i32),
                });
            }
        }
    }

    fn handle_use_item_on(&mut self, u: &p::UseItemOn, ctx: &TickCtx<'_>, out: &mut Outbox) {
        if self.try_interact(u, ctx, out) {
            self.send(&p::BlockChangedAck {
                sequence: u.sequence,
            });
            return;
        }
        let placed = self.use_tool(u, ctx, out) || self.try_place(u, ctx, out);
        if !placed {
            // Undo the client's prediction for the affected positions.
            for pos in [Some(u.pos), u.pos.offset_face(u.face.0)]
                .into_iter()
                .flatten()
            {
                if let Some(actual) = ctx.world.block(BlockPos::new(pos.x, pos.y, pos.z)) {
                    self.send(&p::BlockUpdate {
                        pos,
                        state: VarInt(actual.0 as i32),
                    });
                }
            }
        }
        self.send(&p::BlockChangedAck {
            sequence: u.sequence,
        });
    }

    /// Right-click on an interactive block (doors, levers, containers). Sneaking with an item
    /// in hand skips the interaction, as in vanilla.
    fn try_interact(&mut self, u: &p::UseItemOn, ctx: &TickCtx<'_>, out: &mut Outbox) -> bool {
        if self.game_mode == GameMode::Spectator || !self.in_reach(u.pos) {
            return false;
        }
        let sneaking = self.look.input & p::input::SHIFT != 0;
        let holding = self.inventory[self.hand_slot(0)].is_some() || self.inventory[45].is_some();
        if sneaking && holding {
            return false;
        }
        let pos = BlockPos::new(u.pos.x, u.pos.y, u.pos.z);
        let Some(state) = ctx.world.block(pos) else {
            return false;
        };
        match blocks::interact(ctx.world, pos, state) {
            blocks::Interaction::Changed(changes) => {
                for (pos, new) in changes {
                    if ctx.world.set_block(pos, new).is_some() {
                        out.block_changes.push((pos, new));
                    }
                }
                self.look.swing = u.hand.0 == 0;
                true
            }
            blocks::Interaction::Open(kind) => {
                out.windows
                    .push((self.entity_id, WindowAction::Open(kind, pos)));
                true
            }
            blocks::Interaction::Pass => false,
        }
    }

    /// Fraction of a block broken per tick, as in vanilla: tool speed / hardness / 30 with a
    /// correct tool, / 100 without; five times slower in the air or with the head under water.
    fn mining_progress(&self, state: BlockState, held: Option<&str>, ctx: &TickCtx<'_>) -> f32 {
        let physics = state.physics();
        if physics.hardness < 0.0 {
            return 0.0;
        }
        if physics.hardness == 0.0 {
            return 1.0;
        }
        let block = state.block().name;
        let tool = held
            .and_then(vanadite_data::gameplay::item)
            .and_then(|i| i.tool.as_ref());
        let mut speed = tool.map_or(1.0, |t| t.speed(block));
        if speed > 1.0
            && let Some((item, _)) = self.inventory[self.hand_slot(0)]
        {
            let efficiency = f32::from(item.level("minecraft:efficiency"));
            if efficiency > 0.0 {
                speed += efficiency * efficiency + 1.0;
            }
        }
        let eyes = BlockPos::new(
            self.pos.0.floor() as i32,
            (self.pos.1 + EYE_HEIGHT).floor() as i32,
            self.pos.2.floor() as i32,
        );
        if ctx
            .world
            .block(eyes)
            .is_some_and(|s| s.fluid() == vanadite_data::Fluid::Water)
            && !self.inventory[5]
                .is_some_and(|(helmet, _)| helmet.level("minecraft:aqua_affinity") > 0)
        {
            speed /= 5.0;
        }
        if !self.on_ground {
            speed /= 5.0;
        }
        let correct = !physics.requires_tool || tool.is_some_and(|t| t.correct_for(block));
        speed / physics.hardness / if correct { 30.0 } else { 100.0 }
    }

    /// The slot of the hand used by a packet's `hand` field.
    pub(super) fn hand_slot(&self, hand: i32) -> usize {
        if hand == 1 {
            45
        } else {
            36 + self.selected_slot as usize
        }
    }

    fn try_place(&mut self, u: &p::UseItemOn, ctx: &TickCtx<'_>, out: &mut Outbox) -> bool {
        if !matches!(self.game_mode, GameMode::Creative | GameMode::Survival) {
            return false;
        }
        let slot = self.hand_slot(u.hand.0);
        let Some((item, _)) = self.inventory[slot] else {
            return false;
        };
        let Some(item_name) = item_name(item) else {
            return false;
        };
        let is_block = ctx
            .item_blocks
            .get(item.id as usize)
            .copied()
            .flatten()
            .is_some();
        if !is_block && blocks::block_for_item(item_name).is_none() {
            return false;
        }
        let Some(face) = blocks::Dir::from_face(u.face.0) else {
            return false;
        };
        let clicked = BlockPos::new(u.pos.x, u.pos.y, u.pos.z);
        let Some(clicked_state) = ctx.world.block(clicked) else {
            return false;
        };
        if clicked_state.is_air() {
            return false;
        }
        let click = blocks::Click {
            clicked,
            face,
            cursor: (u.cursor_x, u.cursor_y, u.cursor_z),
            yaw: self.rot.0,
            pitch: self.rot.1,
            sneaking: self.look.input & p::input::SHIFT != 0,
        };
        let same_block = blocks::block_for_item(item_name).unwrap_or(item_name);
        let mut targets = Vec::with_capacity(2);
        if clicked_state.is_replaceable() || clicked_state.block().name == same_block {
            targets.push(clicked);
        }
        targets.push(blocks::step(clicked, face));
        let Some(changes) = targets
            .into_iter()
            .find_map(|t| blocks::place(item_name, ctx.world, &click, t))
        else {
            return false;
        };
        let allowed = changes.iter().all(|(pos, state)| {
            self.in_reach(Position::new(pos.x, pos.y, pos.z))
                && self.loaded.contains(&pos.chunk())
                && (state.collision_boxes().is_empty() || !self.intersects(*pos))
        });
        if !allowed {
            return false;
        }
        let mut applied = Vec::with_capacity(changes.len());
        for (pos, state) in changes {
            match ctx.world.set_block(pos, state) {
                Some(old) => applied.push((pos, old, state)),
                None => {
                    // Roll back what was already placed.
                    for (pos, old, _) in applied {
                        ctx.world.set_block(pos, old);
                    }
                    return false;
                }
            }
        }
        let (pos, old, new) = applied[0];
        out.player_blocks.push(PlayerBlock {
            entity_id: self.entity_id,
            pos,
            old,
            new,
            also: applied[1..].to_vec(),
            drops: None,
            spent: (self.game_mode == GameMode::Survival).then_some((slot, item)),
            placed: Some(item),
        });
        if self.game_mode == GameMode::Survival {
            self.take_from_slot(slot, 1);
            if let Some(remainder) = item_name
                .strip_suffix("_bucket")
                .filter(|_| item_name != "minecraft:bucket")
                .and(item_id("minecraft:bucket"))
                && self.inventory[slot].is_none()
            {
                self.inventory[slot] = Some((remainder, 1));
            }
            self.send_slots(&[slot]);
        }
        if u.hand.0 == 0 {
            self.look.swing = true;
        }
        true
    }

    /// Removes `count` items from a slot.
    pub fn take_from_slot(&mut self, slot: usize, count: i32) {
        if let Some((item, n)) = self.inventory[slot] {
            self.inventory[slot] = (n > count).then_some((item, n - count));
            if slot == self.hand_slot(0) || slot == 45 {
                self.look.equipment_dirty = true;
            }
        }
    }

    /// Whether a full block at `b` would overlap the player's bounding box.
    fn intersects(&self, b: BlockPos) -> bool {
        let (x, y, z) = self.pos;
        let (bx, by, bz) = (f64::from(b.x), f64::from(b.y), f64::from(b.z));
        x + 0.3 > bx
            && x - 0.3 < bx + 1.0
            && y + 1.8 > by
            && y < by + 1.0
            && z + 0.3 > bz
            && z - 0.3 < bz + 1.0
    }

    /// Unloads chunks out of range and sends missing ones within the client's budget.
    fn stream_chunks(&mut self, ctx: &TickCtx<'_>, out: &mut Outbox) {
        let center = self.chunk();
        let radius = self.view_distance(ctx.server_view_distance);
        if center != self.center {
            self.center = center;
            self.streamed_all = false;
            self.send(&p::SetChunkCacheCenter {
                x: VarInt(center.x),
                z: VarInt(center.z),
            });
        }
        if !self.streamed_all {
            let far: Vec<ChunkPos> = self
                .loaded
                .iter()
                .copied()
                .filter(|c| c.distance(center) > radius)
                .collect();
            for c in far {
                self.loaded.remove(&c);
                self.send(&p::ForgetLevelChunk { z: c.z, x: c.x });
            }
        }
        if self.streamed_all || self.unacked_batches >= MAX_UNACKED_BATCHES {
            return;
        }
        let budget = (self.chunks_per_tick.ceil() as usize).clamp(1, 64);
        let mut batch = Vec::new();
        let mut missing = false;
        let mut requests = 0;
        for &(dx, dz) in ctx.spiral {
            if dx.abs().max(dz.abs()) > radius {
                break;
            }
            let pos = ChunkPos::new(center.x + dx, center.z + dz);
            if self.loaded.contains(&pos) {
                continue;
            }
            missing = true;
            if batch.len() >= budget {
                break;
            }
            match ctx.world.loaded_chunk(pos) {
                Some(entry) => {
                    batch.push(chunk_payload(&entry));
                    self.loaded.insert(pos);
                }
                None if requests < MAX_CHUNK_REQUESTS_PER_TICK => {
                    out.chunk_requests.push(pos);
                    requests += 1;
                }
                None => {}
            }
        }
        if !missing {
            self.streamed_all = true;
        }
        if !batch.is_empty() {
            self.send(&p::ChunkBatchStart {});
            let n = batch.len() as i32;
            for payload in batch {
                if !self.sink.send_payload(payload) {
                    self.removed
                        .get_or_insert_with(|| "connection too slow or closed".into());
                    return;
                }
            }
            self.send(&p::ChunkBatchFinished {
                batch_size: VarInt(n),
            });
            self.unacked_batches += 1;
        }
    }

    pub(super) fn resend_chunks(&mut self) {
        self.loaded.clear();
        self.unacked_batches = 0;
        self.streamed_all = false;
        self.center = self.chunk();
        self.send(&p::SetChunkCacheCenter {
            x: VarInt(self.center.x),
            z: VarInt(self.center.z),
        });
    }

    /// Marks that chunk availability changed near the player so streaming resumes.
    pub fn wake_streaming(&mut self) {
        self.streamed_all = false;
    }
}

/// Player menu slot (5-8 armour head to feet, 9-35 main, 36-44 hotbar, 45 off hand) to the
/// inventory index used by `SetPlayerInventory`.
pub fn inventory_index(menu_slot: usize) -> Option<i32> {
    Some(match menu_slot {
        5..=8 => 39 - (menu_slot as i32 - 5),
        9..=35 => menu_slot as i32,
        36..=44 => menu_slot as i32 - 36,
        45 => 40,
        _ => return None,
    })
}

/// Blocks survival players cannot break (hardness -1 in vanilla).
fn unbreakable(state: BlockState) -> bool {
    matches!(
        state.block().name,
        "minecraft:bedrock"
            | "minecraft:barrier"
            | "minecraft:end_portal_frame"
            | "minecraft:end_portal"
            | "minecraft:end_gateway"
            | "minecraft:nether_portal"
            | "minecraft:command_block"
            | "minecraft:chain_command_block"
            | "minecraft:repeating_command_block"
            | "minecraft:structure_block"
            | "minecraft:jigsaw"
            | "minecraft:light"
            | "minecraft:reinforced_deepslate"
            | "minecraft:test_block"
            | "minecraft:test_instance_block"
    )
}

/// Chunk offsets up to `radius`, nearest first (by Chebyshev ring, then Euclidean distance).
pub fn spiral(radius: i32) -> Vec<(i32, i32)> {
    let mut v: Vec<(i32, i32)> = (-radius..=radius)
        .flat_map(|x| (-radius..=radius).map(move |z| (x, z)))
        .collect();
    v.sort_by_key(|&(x, z)| (x.abs().max(z.abs()), x * x + z * z));
    v
}

/// Item id → block placed by it (same-named block items only).
pub fn item_blocks() -> Vec<Option<BlockState>> {
    vanadite_data::static_registry("minecraft:item")
        .unwrap_or(&[])
        .iter()
        .map(|name| {
            vanadite_data::block_by_name(name)
                .map(|_| vanadite_data::default_state(name))
                .filter(|s| !s.is_air())
        })
        .collect()
}

/// Name of an item id.
pub fn item_name(item: Item) -> Option<&'static str> {
    vanadite_data::static_registry("minecraft:item")?
        .get(usize::try_from(item.id).ok()?)
        .copied()
}

/// Id of an item name.
pub fn item_id(name: &str) -> Option<Item> {
    vanadite_data::static_registry_id("minecraft:item", name).map(|i| Item::new(i as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spiral_is_sorted_and_complete() {
        let s = spiral(3);
        assert_eq!(s.len(), 49);
        assert_eq!(s[0], (0, 0));
        assert!(
            s.windows(2)
                .all(|w| w[0].0.abs().max(w[0].1.abs()) <= w[1].0.abs().max(w[1].1.abs()))
        );
    }

    #[test]
    fn block_items_map_to_their_blocks() {
        let map = item_blocks();
        let stone = vanadite_data::static_registry_id("minecraft:item", "minecraft:stone")
            .expect("stone item");
        assert_eq!(
            map[stone as usize],
            Some(vanadite_data::default_state("minecraft:stone"))
        );
        let stick = vanadite_data::static_registry_id("minecraft:item", "minecraft:stick")
            .expect("stick item");
        assert_eq!(map[stick as usize], None);
    }
}
