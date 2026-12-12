//! Plugin host: loads WebAssembly components that implement the `vanadite:plugin` world
//! (`wit/plugin.wit`) and calls them on the game thread.
//!
//! Isolation:
//! - Each plugin has its own store and instance. It sees only the Vanadite API and a WASI
//!   environment with no files, no network, no environment variables and no arguments, unless the
//!   operator grants a data directory or network access for that plugin.
//! - Memory is limited per plugin, and every call has a wall-clock limit enforced with epoch
//!   interruption. A plugin that traps (for example by exceeding a limit) is disabled, because a
//!   trapped component instance cannot be entered again.
//! - Plugins never touch game state directly: queries are answered from a snapshot or a narrow
//!   [`ServerView`], and changes are returned as [`Action`]s that the server applies after the
//!   call, in order.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, bail};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit/plugin.wit",
        world: "plugin",
    });
}

pub use bindings::vanadite::plugin::types::{
    BlockPos, CommandSpec, GameMode, LogLevel, Player, PluginInfo, Vec3,
};
use bindings::vanadite::plugin::{server, types};

/// The plugin API version this server implements (`wit/plugin.wit`).
pub const API_VERSION: &str = "0.1.0";

/// How often the epoch advances; call time limits are counted in these steps.
const EPOCH: Duration = Duration::from_millis(5);

/// Limits and permissions from the server configuration.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Directory holding `*.wasm` plugins; data directories are created inside it.
    pub directory: PathBuf,
    pub memory_limit_bytes: usize,
    pub call_timeout: Duration,
    /// Extra permissions, keyed by the plugin's file name without `.wasm`.
    pub grants: HashMap<String, Grant>,
}

/// Permissions an operator can give one plugin. Everything is denied by default.
#[derive(Debug, Clone, Default)]
pub struct Grant {
    /// Read and write access to `plugins/<name>/`, seen by the plugin as `/data`.
    pub filesystem: bool,
    /// Outgoing and incoming TCP and UDP to any address, and DNS lookups.
    pub network: bool,
}

/// Live server state that plugins may query during a call.
pub trait ServerView: Send + Sync {
    fn has_permission(&self, player: &str, name: &str, node: &str, level: u8) -> bool;
    /// Canonical block state at a position, or `None` if the chunk is not loaded.
    fn block(&self, pos: BlockPos) -> Option<String>;
    /// Whether a block state string is valid.
    fn valid_block_state(&self, state: &str) -> bool;
}

/// Game state that changes between calls, set by the server before calling plugins.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub players: Vec<Player>,
    pub game_time: u64,
    pub day_time: u64,
}

/// A change a plugin asked for.
#[derive(Debug, Clone)]
pub enum Action {
    SendMessage { player: String, message: String },
    Broadcast(String),
    ActionBar { player: String, message: String },
    Teleport { player: String, position: Vec3 },
    SetGameMode { player: String, mode: GameMode },
    Kick { player: String, reason: String },
    SetBlock { position: BlockPos, state: String },
}

/// State of one plugin's store.
struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    name: String,
    view: Arc<dyn ServerView>,
    snapshot: Arc<Snapshot>,
    actions: Vec<Action>,
    enabling: bool,
    commands: Vec<CommandSpec>,
    tasks: HashMap<u32, Task>,
    next_task: u32,
}

#[derive(Debug, Clone, Copy)]
struct Task {
    due: u64,
    period: u32,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl types::Host for State {}

impl server::Host for State {
    fn log(&mut self, level: LogLevel, message: String) {
        let name = &self.name;
        match level {
            LogLevel::Trace => tracing::trace!(target: "plugin", "[{name}] {message}"),
            LogLevel::Debug => tracing::debug!(target: "plugin", "[{name}] {message}"),
            LogLevel::Info => tracing::info!(target: "plugin", "[{name}] {message}"),
            LogLevel::Warn => tracing::warn!(target: "plugin", "[{name}] {message}"),
            LogLevel::Error => tracing::error!(target: "plugin", "[{name}] {message}"),
        }
    }

    fn register_command(&mut self, spec: CommandSpec) -> Result<(), String> {
        if !self.enabling {
            return Err("commands can only be registered while the plugin is enabled".into());
        }
        let valid = |n: &str| {
            !n.is_empty()
                && n.len() <= 32
                && n.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c))
        };
        if !valid(&spec.name) || !spec.aliases.iter().all(|a| valid(a)) {
            return Err(format!(
                "invalid command name '{}': use 1 to 32 lower-case letters, digits, '-' or '_'",
                spec.name
            ));
        }
        if spec.level > 4 {
            return Err("level must be between 0 and 4".into());
        }
        self.commands.push(spec);
        Ok(())
    }

    fn schedule(&mut self, delay: u32, period: u32) -> u32 {
        self.next_task = self.next_task.wrapping_add(1).max(1);
        let id = self.next_task;
        self.tasks.insert(
            id,
            Task {
                due: self.snapshot.game_time + u64::from(delay.max(1)),
                period,
            },
        );
        id
    }

    fn cancel_task(&mut self, task: u32) {
        self.tasks.remove(&task);
    }

    fn players(&mut self) -> Vec<Player> {
        self.snapshot.players.clone()
    }

    fn find_player(&mut self, name_or_id: String) -> Option<Player> {
        self.snapshot
            .players
            .iter()
            .find(|p| p.id == name_or_id || p.name.eq_ignore_ascii_case(&name_or_id))
            .cloned()
    }

    fn has_permission(&mut self, player: String, node: String, level: u8) -> bool {
        let name = self
            .snapshot
            .players
            .iter()
            .find(|p| p.id == player)
            .map_or("", |p| p.name.as_str());
        self.view.has_permission(&player, name, &node, level)
    }

    fn send_message(&mut self, player: String, message: String) {
        self.actions.push(Action::SendMessage { player, message });
    }

    fn broadcast(&mut self, message: String) {
        self.actions.push(Action::Broadcast(message));
    }

    fn send_action_bar(&mut self, player: String, message: String) {
        self.actions.push(Action::ActionBar { player, message });
    }

    fn teleport(&mut self, player: String, position: Vec3) {
        if [position.x, position.y, position.z]
            .iter()
            .all(|v| v.is_finite() && v.abs() < 3.0e7)
        {
            self.actions.push(Action::Teleport { player, position });
        }
    }

    fn set_game_mode(&mut self, player: String, mode: GameMode) {
        self.actions.push(Action::SetGameMode { player, mode });
    }

    fn kick(&mut self, player: String, reason: String) {
        self.actions.push(Action::Kick { player, reason });
    }

    fn get_block(&mut self, position: BlockPos) -> Option<String> {
        self.view.block(position)
    }

    fn set_block(&mut self, position: BlockPos, state: String) -> Result<(), String> {
        if !self.view.valid_block_state(&state) {
            return Err(format!("unknown block state '{state}'"));
        }
        self.actions.push(Action::SetBlock { position, state });
        Ok(())
    }

    fn game_time(&mut self) -> u64 {
        self.snapshot.game_time
    }

    fn day_time(&mut self) -> u64 {
        self.snapshot.day_time
    }
}

/// One loaded plugin.
struct Loaded {
    file: String,
    info: PluginInfo,
    store: Store<State>,
    instance: bindings::Plugin,
    enabled: bool,
}

/// A command added by a plugin.
#[derive(Debug, Clone)]
pub struct PluginCommand {
    pub plugin: String,
    pub spec: CommandSpec,
}

/// Summary of a loaded plugin, for `/plugins` and the log.
#[derive(Debug, Clone)]
pub struct PluginSummary {
    pub file: String,
    pub info: PluginInfo,
    pub enabled: bool,
}

/// All plugins of a server.
pub struct PluginHost {
    engine: Engine,
    config: HostConfig,
    view: Arc<dyn ServerView>,
    snapshot: Arc<Snapshot>,
    plugins: Vec<Loaded>,
    ticker: Arc<AtomicBool>,
}

impl std::fmt::Debug for PluginHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field(
                "plugins",
                &self.plugins.iter().map(|p| &p.file).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.ticker.store(true, Ordering::Relaxed);
    }
}

fn plugin_name(info: &PluginInfo, file: &str) -> String {
    if info.name.is_empty() {
        file.to_string()
    } else {
        info.name.clone()
    }
}

impl PluginHost {
    pub fn new(config: HostConfig, view: Arc<dyn ServerView>) -> anyhow::Result<Self> {
        let mut wasm = Config::new();
        wasm.wasm_component_model(true).epoch_interruption(true);
        let engine = Engine::new(&wasm)?;
        let ticker = Arc::new(AtomicBool::new(false));
        {
            let engine = engine.clone();
            let stop = ticker.clone();
            std::thread::Builder::new()
                .name("vanadite-plugin-epoch".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(EPOCH);
                        engine.increment_epoch();
                    }
                })?;
        }
        Ok(Self {
            engine,
            config,
            view,
            snapshot: Arc::new(Snapshot::default()),
            plugins: Vec::new(),
            ticker,
        })
    }

    /// Loads and enables every `*.wasm` file in the plugin directory, in name order. Failures are
    /// logged and skip only that plugin.
    pub fn load_all(&mut self) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.config.directory)
            .with_context(|| format!("cannot create {}", self.config.directory.display()))?;
        let mut files: Vec<PathBuf> = std::fs::read_dir(&self.config.directory)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "wasm") && p.is_file())
            .collect();
        files.sort();
        for path in files {
            if let Err(e) = self.load(&path) {
                tracing::error!("Could not load plugin {}: {e:#}", path.display());
            }
        }
        Ok(())
    }

    /// Loads and enables one plugin file.
    pub fn load(&mut self, path: &Path) -> anyhow::Result<()> {
        let file = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("plugin file name is not valid UTF-8")?
            .to_string();
        if self.plugins.iter().any(|p| p.file == file) {
            bail!("a plugin named {file} is already loaded");
        }
        let grant = self.config.grants.get(&file).cloned().unwrap_or_default();
        let component = Component::from_file(&self.engine, path)?;

        let mut linker: Linker<State> = Linker::new(&self.engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
        bindings::Plugin::add_to_linker::<State, wasmtime::component::HasSelf<State>>(
            &mut linker,
            |s| s,
        )?;

        let mut wasi = WasiCtxBuilder::new();
        if grant.filesystem {
            let dir = self.config.directory.join(&file);
            std::fs::create_dir_all(&dir)?;
            wasi.preopened_dir(&dir, "/data", FsPerms::ReadWrite)?;
        }
        if grant.network {
            wasi.inherit_network()
                .allow_ip_name_lookup(true)
                .allow_tcp(true)
                .allow_udp(true);
        }
        let state = State {
            wasi: wasi.build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(self.config.memory_limit_bytes)
                .instances(64)
                .tables(64)
                .memories(16)
                .build(),
            name: file.clone(),
            view: self.view.clone(),
            snapshot: self.snapshot.clone(),
            actions: Vec::new(),
            enabling: false,
            commands: Vec::new(),
            tasks: HashMap::new(),
            next_task: 0,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_epoch_deadline(self.deadline_steps());
        let instance = bindings::Plugin::instantiate(&mut store, &component, &linker)
            .map_err(anyhow::Error::from)
            .context("instantiation failed (is it built for vanadite:plugin 0.1?)")?;
        store.set_epoch_deadline(self.deadline_steps());
        let info = instance.call_info(&mut store)?;
        let name = plugin_name(&info, &file);
        store.data_mut().name = name.clone();
        let mut loaded = Loaded {
            file,
            info,
            store,
            instance,
            enabled: false,
        };
        loaded.store.data_mut().enabling = true;
        loaded.store.set_epoch_deadline(self.deadline_steps());
        let result = loaded.instance.call_enable(&mut loaded.store);
        loaded.store.data_mut().enabling = false;
        match result {
            Ok(Ok(())) => {
                loaded.enabled = true;
                let i = &loaded.info;
                tracing::info!(
                    "Enabled plugin {name} {} ({} command(s){}{})",
                    i.version,
                    loaded.store.data().commands.len(),
                    if grant.filesystem {
                        ", data directory"
                    } else {
                        ""
                    },
                    if grant.network { ", network" } else { "" },
                );
            }
            Ok(Err(e)) => tracing::error!("Plugin {name} failed to enable: {e}"),
            Err(e) => tracing::error!("Plugin {name} crashed while enabling: {e:#}"),
        }
        self.plugins.push(loaded);
        Ok(())
    }

    fn deadline_steps(&self) -> u64 {
        (self.config.call_timeout.as_millis() / EPOCH.as_millis()).max(1) as u64
    }

    /// Updates what plugins see of the game before the next calls.
    pub fn set_snapshot(&mut self, snapshot: Snapshot) {
        let snapshot = Arc::new(snapshot);
        for p in &mut self.plugins {
            p.store.data_mut().snapshot = snapshot.clone();
        }
        self.snapshot = snapshot;
    }

    pub fn is_empty(&self) -> bool {
        self.plugins.iter().all(|p| !p.enabled)
    }

    pub fn summaries(&self) -> Vec<PluginSummary> {
        self.plugins
            .iter()
            .map(|p| PluginSummary {
                file: p.file.clone(),
                info: p.info.clone(),
                enabled: p.enabled,
            })
            .collect()
    }

    /// Commands of all enabled plugins. Later plugins cannot take names already in use.
    pub fn commands(&self) -> Vec<PluginCommand> {
        let mut out: Vec<PluginCommand> = Vec::new();
        for p in self.plugins.iter().filter(|p| p.enabled) {
            for spec in &p.store.data().commands {
                let taken = out
                    .iter()
                    .any(|c| c.spec.name == spec.name || c.spec.aliases.contains(&spec.name));
                if !taken {
                    out.push(PluginCommand {
                        plugin: p.file.clone(),
                        spec: spec.clone(),
                    });
                }
            }
        }
        out
    }

    /// Calls `f` on every enabled plugin and collects the queued actions. A plugin whose call
    /// traps is disabled.
    fn each<R>(
        &mut self,
        what: &str,
        mut f: impl FnMut(&bindings::Plugin, &mut Store<State>) -> wasmtime::Result<R>,
    ) -> (Vec<R>, Vec<Action>) {
        let steps = self.deadline_steps();
        let mut results = Vec::new();
        let mut actions = Vec::new();
        for p in self.plugins.iter_mut().filter(|p| p.enabled) {
            p.store.set_epoch_deadline(steps);
            match f(&p.instance, &mut p.store) {
                Ok(r) => results.push(r),
                Err(e) => {
                    p.enabled = false;
                    tracing::error!(
                        "Plugin {} failed in {what} and was disabled: {e:#}",
                        p.store.data().name
                    );
                }
            }
            actions.append(&mut p.store.data_mut().actions);
        }
        (results, actions)
    }

    pub fn player_join(&mut self, player: &Player) -> Vec<Action> {
        self.each("on-player-join", |i, s| i.call_on_player_join(s, player))
            .1
    }

    pub fn player_quit(&mut self, player: &Player) -> Vec<Action> {
        self.each("on-player-quit", |i, s| i.call_on_player_quit(s, player))
            .1
    }

    /// Whether every plugin allows the chat message.
    pub fn chat(&mut self, player: &Player, message: &str) -> (bool, Vec<Action>) {
        let (results, actions) = self.each("on-chat", |i, s| i.call_on_chat(s, player, message));
        (results.iter().all(|&r| r), actions)
    }

    pub fn block_break(
        &mut self,
        player: &Player,
        pos: BlockPos,
        block: &str,
    ) -> (bool, Vec<Action>) {
        let (results, actions) = self.each("on-block-break", |i, s| {
            i.call_on_block_break(s, player, pos, block)
        });
        (results.iter().all(|&r| r), actions)
    }

    pub fn block_place(
        &mut self,
        player: &Player,
        pos: BlockPos,
        block: &str,
    ) -> (bool, Vec<Action>) {
        let (results, actions) = self.each("on-block-place", |i, s| {
            i.call_on_block_place(s, player, pos, block)
        });
        (results.iter().all(|&r| r), actions)
    }

    /// Runs a plugin command (by name or alias). Returns `None` if no plugin owns it.
    pub fn command(
        &mut self,
        sender: Option<&Player>,
        name: &str,
        args: &[String],
    ) -> Option<(Vec<String>, Vec<Action>)> {
        let steps = self.deadline_steps();
        let owner = self
            .commands()
            .into_iter()
            .find(|c| c.spec.name == name || c.spec.aliases.iter().any(|a| a == name))?;
        let p = self.plugins.iter_mut().find(|p| p.file == owner.plugin)?;
        p.store.set_epoch_deadline(steps);
        let lines = match p
            .instance
            .call_on_command(&mut p.store, sender, &owner.spec.name, args)
        {
            Ok(lines) => lines,
            Err(e) => {
                p.enabled = false;
                tracing::error!(
                    "Plugin {} failed in command /{name} and was disabled: {e:#}",
                    p.store.data().name
                );
                vec!["An internal error occurred while running this command.".into()]
            }
        };
        Some((lines, std::mem::take(&mut p.store.data_mut().actions)))
    }

    /// Runs scheduled tasks that are due at `game_time`.
    pub fn run_tasks(&mut self, game_time: u64) -> Vec<Action> {
        let steps = self.deadline_steps();
        let mut actions = Vec::new();
        for p in self.plugins.iter_mut().filter(|p| p.enabled) {
            let mut due: Vec<u32> = p
                .store
                .data()
                .tasks
                .iter()
                .filter(|(_, t)| t.due <= game_time)
                .map(|(&id, _)| id)
                .collect();
            due.sort_unstable();
            for id in due {
                let tasks = &mut p.store.data_mut().tasks;
                match tasks.get(&id).copied() {
                    Some(t) if t.period > 0 => {
                        tasks.insert(
                            id,
                            Task {
                                due: game_time + u64::from(t.period),
                                period: t.period,
                            },
                        );
                    }
                    Some(_) => {
                        tasks.remove(&id);
                    }
                    None => continue,
                }
                p.store.set_epoch_deadline(steps);
                if let Err(e) = p.instance.call_on_task(&mut p.store, id) {
                    p.enabled = false;
                    tracing::error!(
                        "Plugin {} failed in a scheduled task and was disabled: {e:#}",
                        p.store.data().name
                    );
                    break;
                }
            }
            actions.append(&mut p.store.data_mut().actions);
        }
        actions
    }

    /// Disables all plugins (server shutdown).
    pub fn disable_all(&mut self) -> Vec<Action> {
        let (_, actions) = self.each("disable", |i, s| i.call_disable(s));
        for p in &mut self.plugins {
            if p.enabled {
                tracing::info!("Disabled plugin {}", p.store.data().name);
            }
            p.enabled = false;
        }
        actions
    }
}
