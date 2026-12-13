//! Connects the plugin host to the game: snapshots of game state for plugins, events, and the
//! changes plugins ask for.

use std::sync::Arc;

use vanadite_packets::play as p;
use vanadite_plugins::{Action, BlockPos as PluginPos, PluginHost, ServerView, Snapshot, Vec3};
use vanadite_protocol::nbt::Text;
use vanadite_protocol::{Position, Uuid, VarInt};
use vanadite_world::{BlockPos, World};

use super::Game;
use super::player::{Player, PlayerBlock};
use crate::config::GameMode;
use crate::shared::Shared;

/// What plugins may read live while they run.
#[allow(missing_debug_implementations)]
pub struct PluginView {
    pub shared: Arc<Shared>,
    pub world: Arc<World>,
}

impl ServerView for PluginView {
    fn has_permission(&self, player: &str, name: &str, node: &str, level: u8) -> bool {
        Uuid::parse(player)
            .is_some_and(|id| self.shared.access.read().allows(id, name, node, level))
    }

    fn block(&self, pos: PluginPos) -> Option<String> {
        self.world
            .block(BlockPos::new(pos.x, pos.y, pos.z))
            .map(|s| s.to_canonical_string())
    }

    fn valid_block_state(&self, state: &str) -> bool {
        vanadite_data::BlockState::from_canonical_string(state).is_some()
    }
}

fn plugin_mode(mode: GameMode) -> vanadite_plugins::GameMode {
    use vanadite_plugins::GameMode as M;
    match mode {
        GameMode::Survival => M::Survival,
        GameMode::Creative => M::Creative,
        GameMode::Adventure => M::Adventure,
        GameMode::Spectator => M::Spectator,
    }
}

fn game_mode(mode: vanadite_plugins::GameMode) -> GameMode {
    use vanadite_plugins::GameMode as M;
    match mode {
        M::Survival => GameMode::Survival,
        M::Creative => GameMode::Creative,
        M::Adventure => GameMode::Adventure,
        M::Spectator => GameMode::Spectator,
    }
}

pub(super) fn plugin_player(p: &Player) -> vanadite_plugins::Player {
    vanadite_plugins::Player {
        id: p.profile.id.to_hyphenated(),
        name: p.profile.name.clone(),
        position: Vec3 {
            x: p.pos.0,
            y: p.pos.1,
            z: p.pos.2,
        },
        yaw: p.rot.0,
        pitch: p.rot.1,
        game_mode: plugin_mode(p.game_mode),
    }
}

impl Game {
    /// Refreshes what plugins see. Cheap enough to do before every batch of calls.
    fn plugin_snapshot(&mut self) -> Option<&mut PluginHost> {
        let snapshot = Snapshot {
            players: self
                .players
                .iter()
                .filter(|p| p.removed.is_none())
                .map(plugin_player)
                .collect(),
            game_time: self.level.game_time.max(0) as u64,
            day_time: self.level.day_time.rem_euclid(24000) as u64,
        };
        let host = self.plugins.as_mut().filter(|h| !h.is_empty())?;
        host.set_snapshot(snapshot);
        Some(host)
    }

    pub(super) fn plugins_tick(&mut self) {
        let time = self.level.game_time.max(0) as u64;
        if let Some(host) = self.plugin_snapshot() {
            let actions = host.run_tasks(time);
            self.apply_plugin_actions(actions);
        }
    }

    pub(super) fn plugins_join(&mut self, i: usize) {
        let player = plugin_player(&self.players[i]);
        if let Some(host) = self.plugin_snapshot() {
            let actions = host.player_join(&player);
            self.apply_plugin_actions(actions);
        }
    }

    pub(super) fn plugins_quit(&mut self, gone: &[Player]) {
        let gone: Vec<_> = gone.iter().map(plugin_player).collect();
        if let Some(host) = self.plugin_snapshot() {
            let mut actions = Vec::new();
            for p in &gone {
                actions.extend(host.player_quit(p));
            }
            self.apply_plugin_actions(actions);
        }
    }

    /// Broadcasts a chat message unless a plugin cancels it.
    pub(super) fn chat(&mut self, entity_id: i32, message: String) {
        let Some(i) = self.players.iter().position(|p| p.entity_id == entity_id) else {
            return;
        };
        let player = plugin_player(&self.players[i]);
        let name = player.name.clone();
        if let Some(host) = self.plugin_snapshot() {
            let (allowed, actions) = host.chat(&player, &message);
            self.apply_plugin_actions(actions);
            if !allowed {
                tracing::info!(target: "chat", "<{name}> {message} (cancelled by a plugin)");
                return;
            }
        }
        let text = Text::plain(format!("<{name}> {message}"));
        tracing::info!(target: "chat", "{}", text.to_plain());
        self.broadcast(&p::SystemChat {
            content: text.into(),
            overlay: false,
        });
    }

    /// Lets plugins veto a block a player changed. A vetoed change is undone (with the blocks
    /// changed along with it) and the player is corrected; returns whether the change stands.
    pub(super) fn check_player_block(&mut self, change: &PlayerBlock) -> bool {
        let Some(i) = self
            .players
            .iter()
            .position(|p| p.entity_id == change.entity_id)
        else {
            return true;
        };
        let player = plugin_player(&self.players[i]);
        let pos = PluginPos {
            x: change.pos.x,
            y: change.pos.y,
            z: change.pos.z,
        };
        let Some(host) = self.plugin_snapshot() else {
            return true;
        };
        let broke = change.new == super::blocks::remains(change.old) && change.old != change.new;
        let (allowed, actions) = if broke {
            host.block_break(&player, pos, &change.old.to_canonical_string())
        } else {
            host.block_place(&player, pos, &change.new.to_canonical_string())
        };
        self.apply_plugin_actions(actions);
        if allowed {
            return true;
        }
        // Undo the change unless something else already replaced the block.
        let all = std::iter::once((change.pos, change.old, change.new))
            .chain(change.also.iter().copied());
        for (pos, old, new) in all {
            if self.world.block(pos) == Some(new) {
                self.world.set_block(pos, old);
            }
            let actual = self.world.block(pos).unwrap_or(old);
            if let Some(i) = self
                .players
                .iter()
                .position(|p| p.entity_id == change.entity_id)
            {
                self.players[i].send(&p::BlockUpdate {
                    pos: Position::new(pos.x, pos.y, pos.z),
                    state: VarInt(actual.0 as i32),
                });
            }
        }
        if let Some(i) = self
            .players
            .iter()
            .position(|p| p.entity_id == change.entity_id)
        {
            let player = &mut self.players[i];
            if let Some((slot, item)) = change.spent {
                if super::player::item_name(item).is_some_and(|name| name.ends_with("_bucket"))
                    && player.inventory[slot].is_some_and(|(id, _)| {
                        super::player::item_name(id) == Some("minecraft:bucket")
                    })
                {
                    player.take_from_slot(slot, 1);
                }
                let max = i32::from(vanadite_data::item_max_stack(item.id).unwrap_or(1));
                if player.inventory[slot].is_none() {
                    player.inventory[slot] = Some((item, 1))
                } else if player.give(item, 1, max) > 0 {
                    player.pending_drops.push((item, 1))
                }
            }
            player.send_inventory();
        }
        false
    }

    fn player_index(&self, id: &str) -> Option<usize> {
        self.players
            .iter()
            .position(|p| p.removed.is_none() && p.profile.id.to_hyphenated() == id)
    }

    pub(super) fn apply_plugin_actions(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::SendMessage { player, message } => {
                    if let Some(i) = self.player_index(&player) {
                        self.players[i].send(&p::SystemChat {
                            content: Text::plain(message).into(),
                            overlay: false,
                        });
                    }
                }
                Action::ActionBar { player, message } => {
                    if let Some(i) = self.player_index(&player) {
                        self.players[i].send(&p::SystemChat {
                            content: Text::plain(message).into(),
                            overlay: true,
                        });
                    }
                }
                Action::Broadcast(message) => {
                    tracing::info!(target: "chat", "{message}");
                    self.broadcast(&p::SystemChat {
                        content: Text::plain(message).into(),
                        overlay: false,
                    });
                }
                Action::Teleport { player, position } => {
                    if let Some(i) = self.player_index(&player) {
                        let rot = self.players[i].rot;
                        self.players[i].teleport((position.x, position.y, position.z), rot);
                    }
                }
                Action::SetGameMode { player, mode } => {
                    if let Some(i) = self.player_index(&player) {
                        self.change_game_mode(i, game_mode(mode));
                    }
                }
                Action::Kick { player, reason } => {
                    if let Some(i) = self.player_index(&player) {
                        self.players[i].kick(Text::plain(reason));
                    }
                }
                Action::SetBlock { position, state } => {
                    let Some(state) = vanadite_data::BlockState::from_canonical_string(&state)
                    else {
                        continue;
                    };
                    let pos = BlockPos::new(position.x, position.y, position.z);
                    if self.world.set_block(pos, state).is_some() {
                        self.broadcast_block(pos, state);
                    }
                }
            }
        }
    }

    pub(super) fn broadcast_block(&mut self, pos: BlockPos, state: vanadite_data::BlockState) {
        let packet = p::BlockUpdate {
            pos: Position::new(pos.x, pos.y, pos.z),
            state: VarInt(state.0 as i32),
        };
        let chunk = pos.chunk();
        for player in self
            .players
            .iter_mut()
            .filter(|pl| pl.loaded.contains(&chunk))
        {
            player.send(&packet);
        }
    }

    /// Runs a plugin command if a plugin owns `name`. Returns the lines for the sender.
    pub(super) fn plugin_command(
        &mut self,
        sender: Option<i32>,
        name: &str,
        args: &[String],
    ) -> Option<Vec<String>> {
        let player = sender
            .and_then(|id| self.players.iter().find(|p| p.entity_id == id))
            .map(plugin_player);
        let host = self.plugin_snapshot()?;
        let (lines, actions) = host.command(player.as_ref(), name, args)?;
        self.apply_plugin_actions(actions);
        Some(lines)
    }

    pub(super) fn plugins_shutdown(&mut self) {
        if let Some(host) = self.plugin_snapshot() {
            let actions = host.disable_all();
            self.apply_plugin_actions(actions);
        }
    }
}

impl Game {
    /// Broadcasts an accepted player block change and updates the blocks around it.
    pub(super) fn player_block_changed(&mut self, change: &PlayerBlock) {
        let mut positions = vec![change.pos];
        // Breaking shows particles and plays the break sound for everyone else; the breaking
        // player's client does that itself (`Block::playerWillDestroy`).
        if !change.old.is_air()
            && change.new != change.old
            && change.new == super::blocks::remains(change.old)
        {
            self.level_event(
                p::level_event::BLOCK_DESTROYED,
                change.pos,
                change.old.0 as i32,
                Some(change.entity_id),
            );
        }
        // Placing a block plays its place sound for everyone else (`BlockItem::place`).
        if !change.new.is_air()
            && change.new.block().name != change.old.block().name
            && (change.old.is_air() || change.old.is_replaceable())
            && let Some(set) = vanadite_data::gameplay::block_sounds(change.new.block().name)
        {
            let pos = change.pos;
            self.play_sound(
                super::sound::Sound {
                    name: &set.place_sound,
                    source: p::sound_source::BLOCKS,
                    pos: (
                        f64::from(pos.x) + 0.5,
                        f64::from(pos.y) + 0.5,
                        f64::from(pos.z) + 0.5,
                    ),
                    volume: (set.volume + 1.0) / 2.0,
                    pitch: set.pitch * 0.8,
                },
                Some(change.entity_id),
            );
        }
        self.broadcast_block(change.pos, change.new);
        for &(pos, _, new) in &change.also {
            self.broadcast_block(pos, new);
            positions.push(pos);
        }
        let shulker = |s: vanadite_data::BlockState| s.block().name.ends_with("shulker_box");
        if change.drops.is_none() && shulker(change.old) && !shulker(change.new) {
            // Creative breaking keeps a filled box as an item (`ShulkerBoxBlock::playerWillDestroy`).
            let contents = self.take_shulker_contents(change.pos);
            if contents != 0
                && let Some(mut item) = super::player::item_id(change.old.block().name)
            {
                item.contents = contents;
                self.drop_at_block(change.pos, item, 1);
            }
        }
        if let Some(tool) = change.drops {
            if let Some(player) = self
                .players
                .iter_mut()
                .find(|p| p.entity_id == change.entity_id)
            {
                player.vitals.exhaustion = (player.vitals.exhaustion + 0.005).min(40.0);
                if change.old.physics().hardness > 0.0
                    && let Some(data) = tool
                        .and_then(super::player::item_name)
                        .and_then(vanadite_data::gameplay::item)
                        .and_then(|i| i.tool.as_ref())
                {
                    player.wear(player.hand_slot(0), data.damage_per_block);
                }
            }
            self.drop_block_loot(change.pos, change.old, tool);
            for &(pos, old, _) in &change.also {
                self.drop_block_loot(pos, old, tool);
            }
        }
        self.after_block_changes(&positions);
        if let Some(item) = change.placed
            && shulker(change.new)
        {
            self.fill_placed_shulker(change.pos, item);
        }
    }

    /// Spawns the items a broken block drops. Blocks that need a tool drop nothing without one.
    pub(super) fn drop_block_loot(
        &mut self,
        pos: BlockPos,
        state: vanadite_data::BlockState,
        tool: Option<super::player::Item>,
    ) {
        let physics = state.physics();
        let block = state.block().name;
        if physics.requires_tool
            && !tool
                .and_then(super::player::item_name)
                .and_then(vanadite_data::gameplay::item)
                .and_then(|i| i.tool.as_ref())
                .is_some_and(|t| t.correct_for(block))
        {
            return;
        }
        if tool.is_none_or(|t| t.level("minecraft:silk_touch") == 0) {
            let (lo, hi) = super::experience::mining_xp(block);
            if hi > 0 {
                let xp = lo + (self.rng.next_u64() % u64::from(hi - lo + 1)) as u32;
                self.spawn_experience(
                    (
                        f64::from(pos.x) + 0.5,
                        f64::from(pos.y) + 0.5,
                        f64::from(pos.z) + 0.5,
                    ),
                    xp,
                );
            }
        }
        // Shulker boxes keep their contents (`copy_components` in their loot table).
        let contents = if block.ends_with("shulker_box") {
            self.take_shulker_contents(pos)
        } else {
            0
        };
        let ctx = super::loot::LootContext { block: state, tool };
        for (item, count) in super::loot::block_drops(&ctx, &mut self.rng) {
            if let Some(mut id) = super::player::item_id(&item) {
                if item.ends_with("shulker_box") {
                    id.contents = contents;
                }
                self.drop_at_block(pos, id, count);
            }
        }
    }

    /// Runs neighbour updates for changed positions and broadcasts their results.
    pub(super) fn after_block_changes(&mut self, positions: &[BlockPos]) {
        for &pos in positions {
            self.schedule_near(pos);
            self.block_entity_removed(pos);
        }
        let updates = super::blocks::neighbor_updates(&*self.world, positions);
        for update in updates {
            self.schedule_near(update.pos);
            self.broadcast_block(update.pos, update.new);
            if update.broken {
                self.level_event(
                    p::level_event::BLOCK_DESTROYED,
                    update.pos,
                    update.old.0 as i32,
                    None,
                );
                self.block_entity_removed(update.pos);
                self.drop_block_loot(update.pos, update.old, None);
            }
        }
    }
}
