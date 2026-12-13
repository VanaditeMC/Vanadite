//! The Vanadite server: networking, login, configuration phase and the game loop.

pub mod access;
pub mod auth;
pub mod config;
pub mod crash;
pub mod forwarding;
pub mod game;
pub mod key_exchange;
pub mod net;
pub mod session;
pub mod shared;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use vanadite_vwf::{LevelData, VwfWorld};
use vanadite_world::region::RegionExecutor;
use vanadite_world::vanilla::generator::VanillaGenerator;
use vanadite_world::{
    ChunkPos, ChunkStorage, FlatGenerator, Geometry, OverworldGenerator, TerrainGenerator, World,
    WorldGenerator,
};

use crate::config::{Config, GeneratorKind};
use crate::game::{Game, GameSetup, OVERWORLD};
use crate::shared::Shared;

/// Chunks around spawn generated before the server accepts players.
const SPAWN_PREGEN_RADIUS: i32 = 4;

/// A started server.
pub struct RunningServer {
    addr: SocketAddr,
    shared: Arc<Shared>,
    commands: mpsc::Sender<String>,
    game: Option<JoinHandle<std::io::Result<()>>>,
    world: Arc<World>,
    world_dir: PathBuf,
    runtime: Option<tokio::runtime::Runtime>,
}

impl std::fmt::Debug for RunningServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

/// Handle for sending console commands (also usable from other threads).
#[derive(Debug, Clone)]
pub struct CommandSender(mpsc::Sender<String>);

impl CommandSender {
    pub fn send(&self, command: impl Into<String>) -> bool {
        self.0.send(command.into()).is_ok()
    }
}

impl RunningServer {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn commands(&self) -> CommandSender {
        CommandSender(self.commands.clone())
    }

    pub fn runtime(&self) -> Option<&tokio::runtime::Runtime> {
        self.runtime.as_ref()
    }

    /// Requests a clean shutdown (same as the `stop` command).
    pub fn stop(&self) {
        self.shared.stop();
        let _ = self.commands.send("stop".into());
    }

    // Never mix chunks from a failed tick with player data from the last checkpoint.
    fn salvage_chunks(&self) -> anyhow::Result<()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let dir = self.world_dir.join(format!("recovery-{stamp}"));
        let salvage = VwfWorld::open(&dir)?;
        let dest = salvage
            .dimension_storage(OVERWORLD, Some(self.shared.config.world.compression_level))?;
        let entries = self.world.chunks().entries();
        for group in entries.chunks(64) {
            let chunks = group
                .iter()
                .map(|(_, e)| e.read().clone())
                .collect::<Vec<_>>();
            dest.save(&chunks)?;
        }
        tracing::info!(
            "Saved {} recovery chunks separately at {}",
            entries.len(),
            dir.display()
        );
        Ok(())
    }

    /// Waits for the game thread to finish. If it crashed, saves what can be saved.
    pub fn wait(mut self) -> anyhow::Result<()> {
        let result = self.game.take().map(JoinHandle::join);
        self.shared.stop();
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
        match result {
            Some(Err(_)) => {
                tracing::error!(
                    "The game thread crashed; attempting an emergency save of loaded chunks"
                );
                if let Err(e) = self.salvage_chunks() {
                    tracing::error!("Emergency save failed: {e}");
                }
                bail!("the server crashed; see the crash report")
            }
            Some(Ok(saved)) => saved.context("world checkpoint failed during shutdown"),
            None => Ok(()),
        }
    }
}

fn threads(configured: usize) -> usize {
    if configured == 0 {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    } else {
        configured
    }
}

fn random_seed() -> i64 {
    i64::from_le_bytes(auth::random_bytes::<8>())
}

/// Opens the world and starts networking and the game thread. `base_dir` is where the world
/// directory, `server-icon.png` and crash reports live.
pub fn start(config: Config, base_dir: &Path) -> anyhow::Result<RunningServer> {
    let started = Instant::now();
    let world_dir: PathBuf = base_dir.join(&config.world.directory);
    let vwf = Arc::new(
        VwfWorld::open(&world_dir)
            .with_context(|| format!("cannot open world {}", world_dir.display()))?,
    );

    let dim = vanadite_data::dimension_type(OVERWORLD)
        .context("overworld dimension type missing from data")?;
    let geometry = Geometry {
        min_y: dim.min_y,
        height: dim.height,
        sea_level: 63,
        biome: vanadite_data::synchronized_registry_id(
            "minecraft:worldgen/biome",
            "minecraft:plains",
        )
        .unwrap_or(0),
    };

    let level = match vwf.load_level()? {
        Some(level) => {
            if level.data_version > vanadite_data::WORLD_VERSION {
                bail!(
                    "the world was saved by a newer Minecraft version (data version {}); this build supports {}",
                    level.data_version,
                    vanadite_data::WORLD_VERSION
                );
            }
            if level.generator != config.world.generator.name() {
                tracing::warn!(
                    "world.generator is \"{}\" but the existing world uses \"{}\"; keeping \"{}\"",
                    config.world.generator.name(),
                    level.generator,
                    level.generator
                );
            }
            level
        }
        None => {
            let seed = config.seed().unwrap_or_else(random_seed);
            let generator = make_generator(config.world.generator.name(), seed, geometry);
            let spawn = generator.find_spawn();
            let level = LevelData {
                name: config.world.directory.clone(),
                seed,
                generator: config.world.generator.name().into(),
                spawn,
                game_time: 0,
                data_version: vanadite_data::WORLD_VERSION,
                day_time: 0,
                daylight_cycle: true,
                keep_inventory: false,
                natural_regeneration: true,
                mobs: Vec::new(),
                spawn_mobs: true,
                advance_weather: true,
                weather: 0,
                weather_ticks: 0,
                random_tick_speed: 3,
                block_ticks: Vec::new(),
            };
            vwf.save_level(&level)?;
            tracing::info!("Created a new world \"{}\" with seed {seed}", level.name);
            level
        }
    };

    let storage = vwf.dimension_storage(OVERWORLD, Some(config.world.compression_level))?;
    let generator = make_generator(&level.generator, level.seed, geometry);
    let world = Arc::new(World::new(
        OVERWORLD,
        geometry,
        generator,
        Box::new(storage.clone()),
    ));

    let chunk_pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads(config.threads.chunk_workers))
            .thread_name(|i| format!("vanadite-chunk-{i}"))
            .build()?,
    );
    let executor = RegionExecutor::new(config.threads.region_workers)?;

    let spawn_chunk = ChunkPos::from_block(level.spawn.0, level.spawn.2);
    let r = SPAWN_PREGEN_RADIUS;
    let spawn_area: Vec<ChunkPos> = (-r..=r)
        .flat_map(|x| (-r..=r).map(move |z| ChunkPos::new(spawn_chunk.x + x, spawn_chunk.z + z)))
        .collect();
    let pregen = Instant::now();
    world
        .ensure_chunks(&chunk_pool, &spawn_area)
        .context("cannot prepare the spawn area")?;
    tracing::info!(
        "Prepared {} spawn chunks in {} ms",
        spawn_area.len(),
        pregen.elapsed().as_millis()
    );

    if config.proxy.mode != config::ProxyMode::None {
        tracing::info!(
            "Proxy forwarding ({:?}) is enabled: only players forwarded by the proxy can join; \
             the proxy authenticates them. Keep this port unreachable from the internet.",
            config.proxy.mode
        );
    } else if !config.server.online_mode {
        tracing::warn!(
            "online_mode is false: players are not authenticated and can join with any name. \
             Only use this behind a trusted proxy or on a private network."
        );
    }
    let icon = std::fs::read(base_dir.join("server-icon.png"))
        .ok()
        .filter(|b| {
            let ok = shared::is_valid_icon(b);
            if !ok {
                tracing::warn!("server-icon.png must be a 64x64 PNG; using the built-in icon");
            }
            ok
        });

    let (join_tx, join_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let access = access::Access::load(base_dir)?;
    let shared = Arc::new(Shared::new(config.clone(), join_tx, icon, access));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads(config.threads.network_workers))
        .thread_name("vanadite-net")
        .enable_all()
        .build()?;
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind(config.server.bind))
        .with_context(|| format!("cannot listen on {}", config.server.bind))?;
    let addr = listener.local_addr()?;
    let accept_shared = shared.clone();
    runtime.spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    if accept_shared.is_stopping() {
                        break;
                    }
                    tokio::spawn(session::handle(stream, accept_shared.clone()));
                }
                Err(e) => {
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    });

    let plugins = if config.plugins.enabled {
        let pc = &config.plugins;
        let host_config = vanadite_plugins::HostConfig {
            directory: base_dir.join(&pc.directory),
            memory_limit_bytes: pc.memory_limit_mb as usize * 1024 * 1024,
            call_timeout: Duration::from_millis(u64::from(pc.call_timeout_ms)),
            grants: pc
                .grants
                .iter()
                .map(|(k, g)| {
                    (
                        k.clone(),
                        vanadite_plugins::Grant {
                            filesystem: g.filesystem,
                            network: g.network,
                        },
                    )
                })
                .collect(),
        };
        let view = Arc::new(game::plugins::PluginView {
            shared: shared.clone(),
            world: world.clone(),
        });
        let mut host = vanadite_plugins::PluginHost::new(host_config, view)?;
        host.load_all()?;
        Some(host)
    } else {
        None
    };

    let game = Game::new(GameSetup {
        storage,
        shared: shared.clone(),
        world: world.clone(),
        vwf,
        level,
        joins: join_rx,
        commands: cmd_rx,
        executor,
        chunk_pool,
        base_dir: base_dir.to_path_buf(),
        plugins,
    })?;
    let game_thread = std::thread::Builder::new()
        .name("vanadite-tick".into())
        .spawn(move || game.run())?;

    tracing::info!(
        "Vanadite {} for Minecraft {} listening on {addr} (started in {} ms)",
        env!("CARGO_PKG_VERSION"),
        vanadite_data::GAME_VERSION,
        started.elapsed().as_millis()
    );
    Ok(RunningServer {
        addr,
        shared,
        commands: cmd_tx,
        game: Some(game_thread),
        world_dir,
        world,
        runtime: Some(runtime),
    })
}

fn make_generator(name: &str, seed: i64, geometry: Geometry) -> Box<dyn WorldGenerator> {
    match name {
        n if n == GeneratorKind::Flat.name() => Box::new(FlatGenerator::new(geometry)),
        n if n == GeneratorKind::Terrain.name() => Box::new(TerrainGenerator::new(seed, geometry)),
        n if n == GeneratorKind::Vanilla.name() => Box::new(
            // The data is compiled in, so this only fails for a broken build.
            VanillaGenerator::new(seed, geometry)
                .expect("embedded vanilla worldgen data is invalid"),
        ),
        _ => Box::new(OverworldGenerator::new(seed, geometry)),
    }
}

/// Targeted Minecraft version and protocol.
pub fn version() -> (&'static str, i32) {
    (vanadite_data::GAME_VERSION, vanadite_data::PROTOCOL_VERSION)
}
