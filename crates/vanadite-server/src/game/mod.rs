//! The game thread: a fixed 20 TPS loop that ticks player regions in parallel.

pub mod blocks;
pub mod chunk_packets;
mod command_tree;
mod commands;
mod crafting;
mod entities;
pub mod io;
mod items;
mod loot;
mod menu;
pub mod metrics;
mod physics;
pub mod player;
pub mod plugins;
mod storage;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use vanadite_packets::Packet;
use vanadite_packets::play as p;
use vanadite_protocol::nbt::Text;
use vanadite_protocol::{Position, VarInt};
use vanadite_vwf::{LevelData, PlayerData, VwfWorld};
use vanadite_world::region::{RegionConfig, RegionExecutor, plan_regions};
use vanadite_world::{BlockPos, ChunkPos, SaveScope, World};

use crate::config::GameMode;
use crate::shared::Shared;
use io::NewPlayer;
use metrics::{Metrics, RegionLoad};
use player::{Outbox, Player, TickCtx};
use storage::StorageThread;

pub const TICK: Duration = Duration::from_millis(50);
const UNLOAD_INTERVAL: Duration = Duration::from_secs(30);
const SPAWN_KEEP_RADIUS: i32 = 2;
pub const OVERWORLD: &str = "minecraft:overworld";

/// Everything the game thread needs.
#[derive(Debug)]
pub struct GameSetup {
    pub shared: Arc<Shared>,
    pub world: Arc<World>,
    pub vwf: Arc<VwfWorld>,
    pub level: LevelData,
    pub joins: mpsc::Receiver<NewPlayer>,
    pub commands: mpsc::Receiver<String>,
    pub executor: RegionExecutor,
    pub chunk_pool: Arc<rayon::ThreadPool>,
    /// Server directory (access lists live here).
    pub base_dir: std::path::PathBuf,
    /// Loaded plugins, if plugins are enabled.
    pub plugins: Option<vanadite_plugins::PluginHost>,
}

pub struct Game {
    shared: Arc<Shared>,
    world: Arc<World>,
    vwf: Arc<VwfWorld>,
    level: LevelData,
    joins: mpsc::Receiver<NewPlayer>,
    commands: mpsc::Receiver<String>,
    executor: RegionExecutor,
    chunk_pool: Arc<rayon::ThreadPool>,
    chunk_tx: mpsc::Sender<(ChunkPos, Result<(), String>)>,
    chunk_rx: mpsc::Receiver<(ChunkPos, Result<(), String>)>,
    in_flight: HashSet<ChunkPos>,
    failed: HashSet<ChunkPos>,
    players: Vec<Player>,
    next_entity_id: i32,
    items: Vec<items::ItemEntity>,
    containers: std::collections::HashMap<BlockPos, menu::Container>,
    item_entity_type: i32,
    rng: loot::Rng,
    storage: StorageThread,
    metrics: Metrics,
    region_config: RegionConfig,
    item_blocks: Vec<Option<vanadite_data::BlockState>>,
    spiral: Vec<(i32, i32)>,
    dimension_type: i32,
    player_entity_type: i32,
    elytra: Option<i32>,
    /// Id of the overworld day clock in the synchronized registry.
    clock: Option<i32>,
    default_game_mode: GameMode,
    /// Players that joined at some point, by lower-case name.
    known_players: std::collections::HashMap<String, (vanadite_protocol::Uuid, String)>,
    base_dir: std::path::PathBuf,
    plugins: Option<vanadite_plugins::PluginHost>,
    last_autosave: Instant,
    last_unload: Instant,
    stop: bool,
}

impl std::fmt::Debug for Game {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Game")
            .field("players", &self.players.len())
            .finish_non_exhaustive()
    }
}

impl Game {
    pub fn new(setup: GameSetup) -> std::io::Result<Self> {
        let (chunk_tx, chunk_rx) = mpsc::channel();
        let storage = StorageThread::start(setup.world.clone(), setup.vwf.clone())?;
        let now = Instant::now();
        Ok(Self {
            dimension_type: vanadite_data::synchronized_registry_id(
                "minecraft:dimension_type",
                OVERWORLD,
            )
            .map_or(0, |v| v as i32),
            player_entity_type: vanadite_data::static_registry_id(
                "minecraft:entity_type",
                "minecraft:player",
            )
            .map_or(0, |v| v as i32),
            elytra: vanadite_data::static_registry_id("minecraft:item", "minecraft:elytra")
                .map(|v| v as i32),
            clock: vanadite_data::synchronized_registry_id("minecraft:world_clock", OVERWORLD)
                .map(|v| v as i32),
            default_game_mode: setup.shared.config.server.default_game_mode,
            known_players: commands::known_players(setup.vwf.saved_players()),
            base_dir: setup.base_dir,
            plugins: setup.plugins,
            shared: setup.shared,
            world: setup.world,
            vwf: setup.vwf,
            level: setup.level,
            joins: setup.joins,
            commands: setup.commands,
            executor: setup.executor,
            chunk_pool: setup.chunk_pool,
            chunk_tx,
            chunk_rx,
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            players: Vec::new(),
            next_entity_id: 1,
            items: Vec::new(),
            containers: std::collections::HashMap::new(),
            item_entity_type: vanadite_data::static_registry_id(
                "minecraft:entity_type",
                "minecraft:item",
            )
            .map_or(0, |i| i as i32),
            rng: loot::Rng::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64),
            ),
            storage,
            metrics: Metrics::default(),
            region_config: RegionConfig::default(),
            item_blocks: player::item_blocks(),
            spiral: player::spiral(32),
            last_autosave: now,
            last_unload: now,
            stop: false,
        })
    }

    /// Runs until a stop command; then saves everything.
    pub fn run(mut self) {
        let mut next = Instant::now();
        while !self.stop {
            let start = Instant::now();
            self.tick(start);
            let took = start.elapsed();
            self.metrics.record(start, took);
            next += TICK;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else if now - next > Duration::from_secs(2) {
                tracing::warn!(
                    "Can't keep up! Running {} ms behind, skipping {} tick(s)",
                    (now - next).as_millis(),
                    (now - next).as_millis() / TICK.as_millis()
                );
                next = now;
            }
        }
        self.shutdown();
    }

    fn tick(&mut self, now: Instant) {
        self.level.game_time += 1;
        if self.level.daylight_cycle {
            self.level.day_time += 1;
        }
        if self.level.game_time % 20 == 0 {
            self.broadcast_time();
        }
        while let Ok(line) = self.commands.try_recv() {
            self.console_command(&line);
        }
        while let Ok(np) = self.joins.try_recv() {
            self.join(np, now);
        }
        self.collect_chunk_results();
        self.plugins_tick();
        self.tick_regions(now);
        self.tick_items();
        self.tick_furnaces();
        self.remove_disconnected();

        if now.duration_since(self.last_autosave)
            >= Duration::from_secs(self.shared.config.world.autosave_interval_seconds)
        {
            self.last_autosave = now;
            self.last_unload = now;
            self.save(SaveScope::All);
        } else if now.duration_since(self.last_unload) >= UNLOAD_INTERVAL {
            self.last_unload = now;
            self.save(SaveScope::Unloading);
        }
    }

    fn tick_regions(&mut self, now: Instant) {
        let members: Vec<(usize, ChunkPos)> = self
            .players
            .iter()
            .enumerate()
            .map(|(i, p)| (i, p.chunk()))
            .collect();
        let regions = plan_regions(&self.region_config, &members);
        let mut slots: Vec<Option<Player>> = std::mem::take(&mut self.players)
            .into_iter()
            .map(Some)
            .collect();
        let mut groups: Vec<Vec<Player>> = regions
            .iter()
            .map(|r| r.members.iter().filter_map(|&i| slots[i].take()).collect())
            .collect();
        let ctx = TickCtx {
            world: &self.world,
            now,
            server_view_distance: i32::from(self.shared.config.server.view_distance),
            item_blocks: &self.item_blocks,
            spiral: &self.spiral,
            elytra: self.elytra,
        };
        let (outboxes, durations) = self.executor.run_mut(&mut groups, |group| {
            let mut out = Outbox::default();
            for player in group.iter_mut() {
                player.tick(&ctx, &mut out);
            }
            out
        });
        self.metrics.last_regions = RegionLoad {
            regions: groups.len(),
            players: groups.iter().map(Vec::len).sum(),
            slowest: durations.iter().copied().max().unwrap_or_default(),
            total: durations.iter().sum(),
        };
        self.players = groups.into_iter().flatten().collect();
        for out in outboxes {
            self.apply(out);
        }
        self.sync_entities();
    }

    /// Applies one region's cross-region effects. Runs sequentially in region order.
    fn apply(&mut self, out: Outbox) {
        for (pos, state) in out.block_changes {
            let payload = p::BlockUpdate {
                pos: Position::new(pos.x, pos.y, pos.z),
                state: VarInt(state.0 as i32),
            }
            .to_payload();
            let chunk = pos.chunk();
            for player in self
                .players
                .iter_mut()
                .filter(|pl| pl.loaded.contains(&chunk))
            {
                if !player.sink.send_payload(payload.clone()) {
                    player
                        .removed
                        .get_or_insert_with(|| "connection too slow or closed".into());
                }
            }
        }
        for change in out.player_blocks {
            if self.check_player_block(&change) {
                self.player_block_changed(&change);
            }
        }
        for (entity_id, item, count) in out.thrown {
            if let Some(i) = self.players.iter().position(|p| p.entity_id == entity_id) {
                self.throw_item(i, item, count);
            }
        }
        for (entity_id, kind, pos) in out.open_menus {
            self.open_menu(entity_id, kind, pos);
        }
        for (entity_id, click) in &out.clicks {
            self.container_click(*entity_id, click);
        }
        for (entity_id, id) in out.closed_menus {
            self.menu_closed(entity_id, id);
        }
        for (entity_id, message) in out.chat {
            self.chat(entity_id, message);
        }
        for (entity_id, command) in out.commands {
            self.player_command(entity_id, &command);
        }
        for pos in out.chunk_requests {
            self.request_chunk(pos);
        }
        for (entity_id, mode) in out.game_mode_requests {
            let Some(i) = self.players.iter().position(|p| p.entity_id == entity_id) else {
                continue;
            };
            if self.may_use_command(entity_id, "gamemode") {
                let line = self.change_game_mode(i, mode);
                tracing::info!("{line} (game mode switcher)");
            }
        }
    }

    fn request_chunk(&mut self, pos: ChunkPos) {
        if self.failed.contains(&pos) || !self.in_flight.insert(pos) {
            return;
        }
        let world = self.world.clone();
        let tx = self.chunk_tx.clone();
        self.chunk_pool.spawn(move || {
            let result = world
                .load_or_generate(pos)
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = tx.send((pos, result));
        });
    }

    fn collect_chunk_results(&mut self) {
        let mut any = false;
        while let Ok((pos, result)) = self.chunk_rx.try_recv() {
            self.in_flight.remove(&pos);
            match result {
                Ok(()) => {
                    any = true;
                    self.resume_furnaces(pos);
                }
                Err(e) => {
                    tracing::error!(
                        ?pos,
                        "chunk could not be loaded and will not be regenerated: {e}"
                    );
                    self.failed.insert(pos);
                }
            }
        }
        if any {
            for player in &mut self.players {
                player.wake_streaming();
            }
        }
    }

    fn broadcast<P: Packet>(&mut self, packet: &P) {
        let payload = packet.to_payload();
        for player in &mut self.players {
            if !player.sink.send_payload(payload.clone()) {
                player
                    .removed
                    .get_or_insert_with(|| "connection too slow or closed".into());
            }
        }
    }

    fn info_entry(p: &Player) -> p::PlayerInfoEntry {
        p::PlayerInfoEntry {
            uuid: p.profile.id,
            name: p.profile.name.clone(),
            properties: p.profile.properties.clone(),
            game_mode: i32::from(p.game_mode.id()),
            listed: true,
            latency_ms: p.latency_ms,
        }
    }

    fn join(&mut self, np: NewPlayer, now: Instant) {
        if self.stop || np.sink.is_closed() {
            return;
        }
        if let Some(old) = self
            .players
            .iter_mut()
            .find(|p| p.profile.id == np.profile.id)
        {
            old.kick(Text::plain("You logged in from another location"));
            old.removed = Some("logged in from another location".into());
            self.remove_disconnected();
        }
        let uuid = np.profile.id.to_hyphenated();
        let saved = match self.vwf.load_player(&uuid) {
            Ok(s) => s.filter(|d| d.dimension == OVERWORLD),
            Err(e) => {
                tracing::error!(
                    "could not read player data of {} ({uuid}): {e}",
                    np.profile.name
                );
                np.sink.disconnect(Text::plain(
                    "Your player data could not be loaded. Please contact the server operator.",
                ));
                return;
            }
        };
        let spawn = self.level.spawn;
        let (pos, rot, game_mode, slot) = match &saved {
            Some(d) => (
                d.pos,
                d.rotation,
                GameMode::from_id(d.game_mode).unwrap_or(self.default_game_mode),
                d.selected_slot,
            ),
            None => (
                (
                    f64::from(spawn.0) + 0.5,
                    f64::from(spawn.1),
                    f64::from(spawn.2) + 0.5,
                ),
                (0.0, 0.0),
                self.default_game_mode,
                0,
            ),
        };
        let view = np.info.as_ref().map_or(10, |i| i32::from(i.view_distance));
        let entity_id = self.next_entity_id;
        self.next_entity_id += 1;
        let mut player = Player::new(
            entity_id, np.profile, np.sink, np.inbound, pos, rot, game_mode, view, now,
        );
        player.selected_slot = slot.min(8);
        player.address = np.address;
        if let Some(d) = &saved {
            player.restore_inventory(&d.inventory);
        }
        if let Some(info) = &np.info {
            player.set_client_options(info);
        }
        let cfg = &self.shared.config.server;

        player.send(&p::Login {
            entity_id,
            hardcore: false,
            dimensions: vec![OVERWORLD.into()],
            max_players: VarInt(cfg.max_players.min(i32::MAX as u32) as i32),
            view_distance: VarInt(i32::from(cfg.view_distance)),
            simulation_distance: VarInt(i32::from(cfg.simulation_distance)),
            reduced_debug_info: false,
            show_death_screen: true,
            limited_crafting: false,
            spawn: p::SpawnInfo {
                dimension_type: VarInt(self.dimension_type),
                dimension: OVERWORLD.into(),
                game_mode: VarInt(i32::from(game_mode.id())),
                previous_game_mode: VarInt(0),
                is_flat: self.level.generator == "flat",
                death_location: None,
                portal_cooldown: VarInt(0),
                sea_level: VarInt(self.world.geometry.sea_level),
            },
            online_mode: cfg.online_mode,
            enforces_secure_chat: false,
        });
        player.send(&player.abilities_packet());
        player.send_inventory();
        player.send(&p::SetDefaultSpawnPosition {
            dimension: OVERWORLD.into(),
            pos: Position::new(spawn.0, spawn.1, spawn.2),
            yaw: 0.0,
            pitch: 0.0,
        });
        let mut entries: Vec<p::PlayerInfoEntry> =
            self.players.iter().map(Self::info_entry).collect();
        entries.push(Self::info_entry(&player));
        player.send(&p::PlayerInfoUpdate {
            actions: p::info_action::SUPPORTED,
            entries,
        });
        self.broadcast(&p::PlayerInfoUpdate {
            actions: p::info_action::SUPPORTED,
            entries: vec![Self::info_entry(&player)],
        });
        player.teleport(pos, rot);
        player.send(&p::GameEvent {
            event: p::game_event::LEVEL_CHUNKS_LOAD_START,
            value: 0.0,
        });
        let c = player.chunk();
        player.send(&p::SetChunkCacheCenter {
            x: VarInt(c.x),
            z: VarInt(c.z),
        });

        tracing::info!(
            "{} joined (entity {entity_id}) at {:.1} {:.1} {:.1} in {} mode",
            player.profile.name,
            pos.0,
            pos.1,
            pos.2,
            game_mode.name()
        );
        let msg = Text::colored(format!("{} joined the game", player.profile.name), "yellow");
        self.broadcast(&p::SystemChat {
            content: msg.into(),
            overlay: false,
        });
        self.remember_player(player.profile.id, &player.profile.name.clone());
        self.players.push(player);
        let i = self.players.len() - 1;
        self.send_command_tree(i);
        let time = self.time_packet();
        self.players[i].send(&time);
        self.plugins_join(i);
        self.update_online();
    }

    fn update_online(&self) {
        self.shared
            .online
            .store(self.players.len(), Ordering::Release);
        *self.shared.sample.write() = self
            .players
            .iter()
            .map(|p| (p.profile.name.clone(), p.profile.id))
            .collect();
    }

    fn player_data(p: &Player) -> (String, PlayerData) {
        (
            p.profile.id.to_hyphenated(),
            PlayerData {
                name: p.profile.name.clone(),
                dimension: OVERWORLD.into(),
                pos: p.pos,
                rotation: p.rot,
                game_mode: p.game_mode.id(),
                selected_slot: p.selected_slot,
                inventory: p.saved_inventory(),
            },
        )
    }

    fn remove_disconnected(&mut self) {
        if self.players.iter().all(|p| p.removed.is_none()) {
            return;
        }
        let (gone, stay): (Vec<Player>, Vec<Player>) = std::mem::take(&mut self.players)
            .into_iter()
            .partition(|p| p.removed.is_some());
        for player in &gone {
            self.forget_items_for(player.entity_id);
        }
        self.players = stay;
        self.plugins_quit(&gone);
        let mut data = Vec::new();
        for p in &gone {
            tracing::info!(
                "{} left the game ({})",
                p.profile.name,
                p.removed.as_deref().unwrap_or("unknown")
            );
            data.push(Self::player_data(p));
        }
        self.storage.save_players(data);
        self.despawn_for_all(&gone.iter().map(|p| p.entity_id).collect());
        let ids = gone.iter().map(|p| p.profile.id).collect();
        self.broadcast(&p::PlayerInfoRemove { players: ids });
        for p in &gone {
            let msg = Text::colored(format!("{} left the game", p.profile.name), "yellow");
            self.broadcast(&p::SystemChat {
                content: msg.into(),
                overlay: false,
            });
        }
        self.update_online();
    }

    fn keep_set(&self) -> HashSet<ChunkPos> {
        let mut keep = HashSet::new();
        let server_vd = i32::from(self.shared.config.server.view_distance);
        for p in &self.players {
            let c = p.chunk();
            let r = p.view_distance(server_vd) + 1;
            for x in -r..=r {
                for z in -r..=r {
                    keep.insert(ChunkPos::new(c.x + x, c.z + z));
                }
            }
        }
        let s = ChunkPos::from_block(self.level.spawn.0, self.level.spawn.2);
        for x in -SPAWN_KEEP_RADIUS..=SPAWN_KEEP_RADIUS {
            for z in -SPAWN_KEEP_RADIUS..=SPAWN_KEEP_RADIUS {
                keep.insert(ChunkPos::new(s.x + x, s.z + z));
            }
        }
        // Chunks being generated stay until they were sent.
        keep.extend(self.in_flight.iter().copied());
        keep
    }

    fn save(&mut self, scope: SaveScope) {
        if scope == SaveScope::All {
            self.storage
                .save_players(self.players.iter().map(Self::player_data).collect());
        }
        let keep = self.keep_set();
        if !self
            .storage
            .save_world(scope, Some(keep), self.level.clone())
        {
            tracing::debug!("previous save still running; skipping this pass");
        }
    }

    fn shutdown(mut self) {
        tracing::info!("Stopping server: disconnecting players and saving the world");
        self.plugins_shutdown();
        for p in &mut self.players {
            p.kick(Text::plain("Server closed"));
        }
        self.storage
            .save_players(self.players.iter().map(Self::player_data).collect());
        self.players.clear();
        self.update_online();
        let start = Instant::now();
        self.storage.finish(self.level.clone());
        tracing::info!("World saved in {} ms", start.elapsed().as_millis());
    }
}
