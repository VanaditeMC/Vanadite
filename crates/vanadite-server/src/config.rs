//! `vanadite.toml`: loading, defaults and validation.
//!
//! A missing file is created with commented defaults; missing keys fall back to defaults;
//! unknown keys and invalid values are reported with the offending key.

use std::net::SocketAddr;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: ServerSection,
    pub world: WorldSection,
    pub threads: ThreadSection,
    pub proxy: ProxySection,
    pub plugins: PluginsSection,
}

/// WebAssembly plugins.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginsSection {
    pub enabled: bool,
    /// Directory with `*.wasm` plugins, relative to the server directory.
    pub directory: String,
    pub memory_limit_mb: u32,
    pub call_timeout_ms: u32,
    /// Extra permissions per plugin file name (without `.wasm`).
    pub grants: std::collections::BTreeMap<String, PluginGrant>,
}

impl Default for PluginsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            directory: "plugins".into(),
            memory_limit_mb: 64,
            call_timeout_ms: 50,
            grants: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginGrant {
    /// Read and write access to `<plugins>/<name>/`, seen by the plugin as `/data`.
    pub filesystem: bool,
    /// Network access (TCP, UDP and DNS) to any address.
    pub network: bool,
}

/// How players reach the server.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// Players connect directly; `server.online_mode` decides about Mojang authentication.
    #[default]
    None,
    /// Only connections forwarded by VanaRelay (challenge-bound player info forwarding).
    Vanarelay,
    /// Only connections forwarded by Velocity (modern forwarding).
    Velocity,
}

impl ProxyMode {
    /// Parses the configuration name (`none`, `vanarelay`, `velocity`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "vanarelay" => Some(Self::Vanarelay),
            "velocity" => Some(Self::Velocity),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProxySection {
    pub mode: ProxyMode,
    /// Shared forwarding secret. The environment variable `VANADITE_PROXY_SECRET` overrides it.
    pub secret: String,
}

impl ProxySection {
    /// The secret in effect (environment first, then the file).
    pub fn effective_secret(&self) -> String {
        std::env::var("VANADITE_PROXY_SECRET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.secret.clone())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerSection {
    pub bind: SocketAddr,
    pub motd: String,
    pub max_players: u32,
    pub online_mode: bool,
    pub view_distance: u8,
    pub simulation_distance: u8,
    /// Packets of at least this many bytes are compressed; -1 disables compression.
    pub compression_threshold: i32,
    pub compression_level: u32,
    pub default_game_mode: GameMode,
    pub difficulty: Difficulty,
    /// Whether players can hurt each other.
    pub pvp: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorldSection {
    pub directory: String,
    /// Empty = random seed on first start. Numbers are used as-is; other text is hashed.
    pub seed: String,
    pub generator: GeneratorKind,
    pub autosave_interval_seconds: u64,
    /// zlib level 0-9 for stored chunks.
    pub compression_level: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThreadSection {
    /// Workers ticking regions; 0 = number of CPU cores.
    pub region_workers: usize,
    /// Workers loading and generating chunks; 0 = number of CPU cores.
    pub chunk_workers: usize,
    /// Async network and I/O threads; 0 = number of CPU cores.
    pub network_workers: usize,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Difficulty {
    Peaceful,
    Easy,
    Normal,
    Hard,
}

impl Difficulty {
    pub fn id(self) -> u8 {
        self as u8
    }

    pub fn name(self) -> &'static str {
        match self {
            Difficulty::Peaceful => "peaceful",
            Difficulty::Easy => "easy",
            Difficulty::Normal => "normal",
            Difficulty::Hard => "hard",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GameMode {
    Survival,
    Creative,
    Adventure,
    Spectator,
}

impl GameMode {
    pub fn id(self) -> u8 {
        match self {
            GameMode::Survival => 0,
            GameMode::Creative => 1,
            GameMode::Adventure => 2,
            GameMode::Spectator => 3,
        }
    }

    pub fn from_id(id: u8) -> Option<Self> {
        Some(match id {
            0 => GameMode::Survival,
            1 => GameMode::Creative,
            2 => GameMode::Adventure,
            3 => GameMode::Spectator,
            _ => return None,
        })
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_lowercase().as_str() {
            "survival" | "s" | "0" => GameMode::Survival,
            "creative" | "c" | "1" => GameMode::Creative,
            "adventure" | "a" | "2" => GameMode::Adventure,
            "spectator" | "sp" | "3" => GameMode::Spectator,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            GameMode::Survival => "survival",
            GameMode::Creative => "creative",
            GameMode::Adventure => "adventure",
            GameMode::Spectator => "spectator",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GeneratorKind {
    /// Biomes, rivers, mountains, caves, ores and trees.
    Normal,
    /// The official overworld terrain, aquifers, biomes and surface for the seed (no caves
    /// from carvers, trees, plants or structures yet).
    Vanilla,
    /// The first, simpler height-field generator (kept for worlds created with it).
    Terrain,
    Flat,
}

impl GeneratorKind {
    pub fn name(self) -> &'static str {
        match self {
            GeneratorKind::Normal => "normal",
            GeneratorKind::Vanilla => "vanilla",
            GeneratorKind::Terrain => "terrain",
            GeneratorKind::Flat => "flat",
        }
    }
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([0, 0, 0, 0], 25565)),
            motd: "A Vanadite server".into(),
            max_players: 20,
            online_mode: true,
            view_distance: 10,
            simulation_distance: 10,
            compression_threshold: 256,
            compression_level: 4,
            default_game_mode: GameMode::Survival,
            difficulty: Difficulty::Easy,
            pvp: true,
        }
    }
}

impl Default for WorldSection {
    fn default() -> Self {
        Self {
            directory: "world".into(),
            seed: String::new(),
            generator: GeneratorKind::Normal,
            autosave_interval_seconds: 300,
            compression_level: 4,
        }
    }
}

/// The file written when no configuration exists.
pub const DEFAULT_FILE: &str = r#"# Vanadite configuration. Missing keys use the defaults shown here.

[server]
# Address and port to listen on.
bind = "0.0.0.0:25565"
motd = "A Vanadite server"
max_players = 20
# Verify players with Mojang's session servers. Only disable this behind a trusted proxy
# or on a private network: offline mode lets anyone join under any name.
online_mode = true
# Chunk radius sent to clients (2-32) and simulated around players (2-32).
view_distance = 10
simulation_distance = 10
# Packets of at least this many bytes are compressed; -1 disables network compression.
compression_threshold = 256
# zlib level 1-9 for network compression.
compression_level = 4
# Game mode for new players: survival, creative, adventure or spectator.
# Survival mechanics are still incomplete (see COMPATIBILITY.md).
default_game_mode = "survival"
# peaceful, easy, normal or hard. Decides how far hunger can hurt (easy stops at 5 hearts).
difficulty = "easy"
# Whether players can hurt each other.
pvp = true

[world]
directory = "world"
# Empty for a random seed. Only used when the world is created.
seed = ""
# Only used when the world is created. "normal": Vanadite's own biome generator with rivers,
# mountains, caves, ores and trees (not vanilla terrain). "flat": superflat. "terrain": the
# older, simpler generator.
generator = "normal"
autosave_interval_seconds = 300
# zlib level 0-9 for stored chunks.
compression_level = 4

[threads]
# 0 = one thread per CPU core.
region_workers = 0
chunk_workers = 0
network_workers = 0

[proxy]
# "none": players connect directly.
# "vanarelay" or "velocity": only accept players forwarded by that proxy. The proxy then
# authenticates players with Mojang and server.online_mode is not used. Make sure this
# port is not reachable from the internet without the proxy.
mode = "none"
# Shared forwarding secret, at least 32 characters; must match the proxy configuration.
# The environment variables VANADITE_PROXY_MODE and VANADITE_PROXY_SECRET take precedence.
secret = ""

[plugins]
# WebAssembly plugins (`*.wasm`) are loaded from this directory on start.
enabled = true
directory = "plugins"
# Limits per plugin. A plugin that exceeds them is disabled.
memory_limit_mb = 64
call_timeout_ms = 50
# Plugins get no file or network access unless granted here, per file name:
# [plugins.grants.my-plugin]
# filesystem = true   # read and write plugins/my-plugin/ (seen as /data)
# network = true
"#;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("cannot write default configuration to {path}: {source}")]
    Write {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid configuration in {path}: {message}")]
    Parse { path: String, message: String },
    #[error("invalid configuration in {path}: {key} {problem}")]
    Invalid {
        path: String,
        key: &'static str,
        problem: String,
    },
}

impl Config {
    /// Loads the configuration, creating the file with defaults if it does not exist.
    /// Returns the config and whether the file was created.
    pub fn load_or_create(path: &Path) -> Result<(Config, bool), ConfigError> {
        let display = path.display().to_string();
        let (text, created) = match std::fs::read_to_string(path) {
            Ok(t) => (t, false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::write(path, DEFAULT_FILE).map_err(|source| ConfigError::Write {
                    path: display.clone(),
                    source,
                })?;
                (DEFAULT_FILE.to_string(), true)
            }
            Err(source) => {
                return Err(ConfigError::Read {
                    path: display,
                    source,
                });
            }
        };
        let mut config: Config = toml::from_str(&text).map_err(|e| ConfigError::Parse {
            path: display.clone(),
            message: e.to_string(),
        })?;
        if let Ok(mode) = std::env::var("VANADITE_PROXY_MODE")
            && !mode.trim().is_empty()
        {
            config.proxy.mode =
                ProxyMode::from_name(mode.trim()).ok_or_else(|| ConfigError::Invalid {
                    path: "VANADITE_PROXY_MODE".into(),
                    key: "proxy.mode",
                    problem: format!(
                        "unknown proxy mode \"{mode}\"; use none, vanarelay or velocity"
                    ),
                })?;
        }
        config.validate(&display)?;
        Ok((config, created))
    }

    pub fn parse(text: &str, path: &str) -> Result<Config, ConfigError> {
        let config: Config = toml::from_str(text).map_err(|e| ConfigError::Parse {
            path: path.to_string(),
            message: e.to_string(),
        })?;
        config.validate(path)?;
        Ok(config)
    }

    fn validate(&self, path: &str) -> Result<(), ConfigError> {
        let invalid = |key: &'static str, problem: &str| ConfigError::Invalid {
            path: path.to_string(),
            key,
            problem: problem.to_string(),
        };
        let s = &self.server;
        if !(2..=32).contains(&s.view_distance) {
            return Err(invalid("server.view_distance", "must be between 2 and 32"));
        }
        if !(2..=32).contains(&s.simulation_distance) {
            return Err(invalid(
                "server.simulation_distance",
                "must be between 2 and 32",
            ));
        }
        let pl = &self.plugins;
        if !(1..=4096).contains(&pl.memory_limit_mb) {
            return Err(invalid(
                "plugins.memory_limit_mb",
                "must be between 1 and 4096",
            ));
        }
        if !(1..=10_000).contains(&pl.call_timeout_ms) {
            return Err(invalid(
                "plugins.call_timeout_ms",
                "must be between 1 and 10000",
            ));
        }
        if s.max_players == 0 || s.max_players > 100_000 {
            return Err(invalid(
                "server.max_players",
                "must be between 1 and 100000",
            ));
        }
        if s.compression_threshold < -1 {
            return Err(invalid(
                "server.compression_threshold",
                "must be -1 (off) or at least 0",
            ));
        }
        if !(1..=9).contains(&s.compression_level) {
            return Err(invalid(
                "server.compression_level",
                "must be between 1 and 9",
            ));
        }
        if s.motd.len() > 1024 {
            return Err(invalid("server.motd", "must be at most 1024 bytes"));
        }
        if self.world.directory.trim().is_empty() {
            return Err(invalid("world.directory", "must not be empty"));
        }
        if self.world.compression_level > 9 {
            return Err(invalid(
                "world.compression_level",
                "must be between 0 and 9",
            ));
        }
        if self.world.autosave_interval_seconds == 0 {
            return Err(invalid(
                "world.autosave_interval_seconds",
                "must be at least 1",
            ));
        }
        if self.proxy.mode != ProxyMode::None && self.proxy.effective_secret().len() < 32 {
            return Err(invalid(
                "proxy.secret",
                "must be at least 32 characters when proxy.mode is not \"none\" (or set VANADITE_PROXY_SECRET)",
            ));
        }
        for (key, v) in [
            ("threads.region_workers", self.threads.region_workers),
            ("threads.chunk_workers", self.threads.chunk_workers),
            ("threads.network_workers", self.threads.network_workers),
        ] {
            if v > 1024 {
                return Err(invalid(key, "must be at most 1024"));
            }
        }
        Ok(())
    }

    /// Seed derived from the configured text.
    pub fn seed(&self) -> Option<i64> {
        let text = self.world.seed.trim();
        if text.is_empty() {
            return None;
        }
        Some(text.parse::<i64>().unwrap_or_else(|_| {
            // Java's String.hashCode, so text seeds behave like in other servers.
            text.encode_utf16().fold(0i32, |h, c| {
                h.wrapping_mul(31).wrapping_add(i32::from(c as i16))
            }) as i64
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_matches_defaults() {
        let c = Config::parse(DEFAULT_FILE, "default").expect("valid");
        let d = Config::default();
        assert_eq!(c.server.bind, d.server.bind);
        assert_eq!(c.server.view_distance, d.server.view_distance);
        assert_eq!(c.server.default_game_mode, d.server.default_game_mode);
        assert_eq!(c.world.generator, d.world.generator);
        assert_eq!(
            c.world.autosave_interval_seconds,
            d.world.autosave_interval_seconds
        );
    }

    #[test]
    fn missing_keys_use_defaults_and_errors_name_the_key() {
        let c = Config::parse("[server]\nmax_players = 5\n", "t").expect("valid");
        assert_eq!(c.server.max_players, 5);
        assert!(c.server.online_mode);
        let e = Config::parse("[server]\nview_distance = 99\n", "t").expect_err("invalid");
        assert!(e.to_string().contains("server.view_distance"));
        let e = Config::parse("[server]\nunknown = 1\n", "t").expect_err("unknown key");
        assert!(e.to_string().contains("unknown"));
    }

    #[test]
    fn proxy_mode_requires_a_long_secret() {
        let e = Config::parse("[proxy]\nmode = \"vanarelay\"\n", "t").expect_err("no secret");
        assert!(e.to_string().contains("proxy.secret"));
        let ok = format!(
            "[proxy]\nmode = \"vanarelay\"\nsecret = \"{}\"\n",
            "x".repeat(32)
        );
        assert_eq!(
            Config::parse(&ok, "t").expect("valid").proxy.mode,
            ProxyMode::Vanarelay
        );
        let e = Config::parse("[proxy]\nmode = \"bungee\"\n", "t").expect_err("unknown mode");
        assert!(e.to_string().contains("bungee"));
    }

    #[test]
    fn text_seeds_are_stable() {
        let mut c = Config::default();
        c.world.seed = "12345".into();
        assert_eq!(c.seed(), Some(12345));
        c.world.seed = "vanadite".into();
        assert_eq!(c.seed(), c.seed());
        c.world.seed = String::new();
        assert_eq!(c.seed(), None);
    }
}
