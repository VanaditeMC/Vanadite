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

use super::chunk_packets::chunk_payload;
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
}

/// Effects of a region's tick that touch other regions or global state. Applied sequentially
/// after all regions finished.
#[derive(Debug, Default)]
pub struct Outbox {
    pub block_changes: Vec<(BlockPos, BlockState)>,
    pub chat: Vec<Text>,
    pub commands: Vec<(i32, String)>,
    pub chunk_requests: Vec<ChunkPos>,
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
    /// Creative inventory as reported by the client: (item id, count) per slot.
    pub inventory: [Option<(i32, i32)>; 46],
    pub selected_slot: u8,
    /// Set when the player must be removed, with the reason.
    pub removed: Option<String>,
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
            selected_slot: 0,
            removed: None,
        }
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
        let flags = match self.game_mode {
            GameMode::Creative => INVULNERABLE | MAY_FLY | INSTABUILD,
            GameMode::Spectator => INVULNERABLE | MAY_FLY | FLYING,
            _ => 0,
        };
        p::PlayerAbilities {
            flags,
            flying_speed: 0.05,
            walking_speed: 0.1,
        }
    }

    /// Everything done for this player in one tick, on a region worker.
    pub fn tick(&mut self, ctx: &TickCtx<'_>, out: &mut Outbox) {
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
        }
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
            } => self.handle_move(pos, rot, on_ground),
            Inbound::Action(a) => self.handle_action(&a, ctx, out),
            Inbound::UseItemOn(u) => self.handle_use_item_on(&u, ctx, out),
            Inbound::CarriedItem(slot) => {
                if (0..9).contains(&slot) {
                    self.selected_slot = slot as u8;
                }
            }
            Inbound::CreativeSlot { slot, item } => {
                if self.game_mode == GameMode::Creative && (0..46).contains(&slot) {
                    self.inventory[slot as usize] = item.map(|(count, id)| (id, count));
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
                    out.chat
                        .push(Text::plain(format!("<{}> {}", self.profile.name, message)));
                }
            }
            Inbound::Command(command) => out.commands.push((self.entity_id, command)),
            Inbound::ClientInformation(info) => {
                let vd = i32::from(info.view_distance).clamp(2, 32);
                if vd != self.client_view_distance {
                    self.client_view_distance = vd;
                    self.streamed_all = false;
                }
            }
            Inbound::Loaded => {}
            Inbound::Closed(reason) => {
                self.removed.get_or_insert(reason);
            }
        }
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

    fn in_reach(&self, pos: Position) -> bool {
        let dx = f64::from(pos.x) + 0.5 - self.pos.0;
        let dy = f64::from(pos.y) + 0.5 - (self.pos.1 + EYE_HEIGHT);
        let dz = f64::from(pos.z) + 0.5 - self.pos.2;
        dx * dx + dy * dy + dz * dz <= MAX_REACH_SQ
    }

    fn handle_action(&mut self, a: &p::PlayerAction, ctx: &TickCtx<'_>, out: &mut Outbox) {
        let breaks = match (a.status.0, self.game_mode) {
            (p::action::START_DESTROY_BLOCK, GameMode::Creative) => true,
            (p::action::STOP_DESTROY_BLOCK, GameMode::Survival) => true,
            (
                p::action::START_DESTROY_BLOCK
                | p::action::ABORT_DESTROY_BLOCK
                | p::action::STOP_DESTROY_BLOCK,
                _,
            ) => false,
            _ => return,
        };
        let bp = BlockPos::new(a.pos.x, a.pos.y, a.pos.z);
        if breaks {
            let current = ctx.world.block(bp);
            let allowed = self.in_reach(a.pos)
                && self.loaded.contains(&bp.chunk())
                && current.is_some_and(|s| {
                    !s.is_air() && (self.game_mode == GameMode::Creative || !unbreakable(s))
                });
            if allowed && ctx.world.set_block(bp, BlockState::AIR).is_some() {
                out.block_changes.push((bp, BlockState::AIR));
            } else if let Some(actual) = current {
                self.send(&p::BlockUpdate {
                    pos: a.pos,
                    state: VarInt(actual.0 as i32),
                });
            }
        }
        self.send(&p::BlockChangedAck {
            sequence: a.sequence,
        });
    }

    fn handle_use_item_on(&mut self, u: &p::UseItemOn, ctx: &TickCtx<'_>, out: &mut Outbox) {
        let placed = self.try_place(u, ctx, out);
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

    fn try_place(&mut self, u: &p::UseItemOn, ctx: &TickCtx<'_>, out: &mut Outbox) -> bool {
        if !matches!(self.game_mode, GameMode::Creative | GameMode::Survival) {
            return false;
        }
        let slot = if u.hand.0 == 1 {
            45
        } else {
            36 + self.selected_slot as usize
        };
        let Some((item, _)) = self.inventory[slot] else {
            return false;
        };
        let Some(state) = ctx.item_blocks.get(item as usize).copied().flatten() else {
            return false;
        };
        let clicked = BlockPos::new(u.pos.x, u.pos.y, u.pos.z);
        let Some(clicked_state) = ctx.world.block(clicked) else {
            return false;
        };
        let target = if replaceable(clicked_state) {
            u.pos
        } else {
            match u.pos.offset_face(u.face.0) {
                Some(p) => p,
                None => return false,
            }
        };
        let bp = BlockPos::new(target.x, target.y, target.z);
        if !self.in_reach(target) || !self.loaded.contains(&bp.chunk()) || self.intersects(bp) {
            return false;
        }
        match ctx.world.block(bp) {
            Some(existing) if replaceable(existing) => {}
            _ => return false,
        }
        if ctx.world.set_block(bp, state).is_none() {
            return false;
        }
        out.block_changes.push((bp, state));
        true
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
                    batch.push(chunk_payload(&entry.read()));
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

    /// Marks that chunk availability changed near the player so streaming resumes.
    pub fn wake_streaming(&mut self) {
        self.streamed_all = false;
    }
}

fn replaceable(state: BlockState) -> bool {
    state.is_air()
        || matches!(
            state.block().name,
            "minecraft:water" | "minecraft:lava" | "minecraft:short_grass" | "minecraft:fern"
        )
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
