//! Operators, permissions, bans and the whitelist.
//!
//! Each list is a TOML file next to `vanadite.toml`. Missing files are created empty. The game
//! thread changes the lists through commands and writes them back atomically; connection tasks
//! read them during login (bans, whitelist).
//!
//! Permission checks combine both systems: a permission node granted or denied in
//! `permissions.toml` decides; otherwise the operator level must reach the default level of the
//! node (like the reference server's operator levels).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vanadite_protocol::Uuid;

pub const OPS_FILE: &str = "ops.toml";
pub const PERMISSIONS_FILE: &str = "permissions.toml";
pub const BANS_FILE: &str = "bans.toml";
pub const WHITELIST_FILE: &str = "whitelist.toml";

/// Highest operator level (full access, including stopping the server).
pub const MAX_LEVEL: u8 = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpEntry {
    pub uuid: String,
    pub name: String,
    #[serde(default = "default_op_level")]
    pub level: u8,
}

fn default_op_level() -> u8 {
    MAX_LEVEL
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpsFile {
    #[serde(rename = "op")]
    pub ops: Vec<OpEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerBan {
    pub uuid: String,
    pub name: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub source: String,
    /// Unix time in seconds.
    #[serde(default)]
    pub created: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpBan {
    pub ip: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub created: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BansFile {
    pub player: Vec<PlayerBan>,
    pub ip: Vec<IpBan>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhitelistEntry {
    pub uuid: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WhitelistFile {
    pub enabled: bool,
    pub player: Vec<WhitelistEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Group {
    /// Groups whose permissions this group includes.
    pub inherit: Vec<String>,
    /// Permission nodes; `*` and `prefix.*` are wildcards, a leading `-` denies.
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlayerPermissions {
    pub groups: Vec<String>,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PermissionsFile {
    /// The group `default` applies to every player.
    pub groups: BTreeMap<String, Group>,
    /// Keyed by hyphenated UUID or by player name (case-insensitive).
    pub players: BTreeMap<String, PlayerPermissions>,
}

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid {path}: {message}")]
    Parse { path: String, message: String },
    #[error("cannot write {path}: {source}")]
    Write {
        path: String,
        source: std::io::Error,
    },
}

const OPS_HEADER: &str = "# Server operators. Levels: 1 bypass spawn protection, 2 game commands \
(gamemode, tp, give, time), 3 moderation (kick, ban, op), 4 server control (stop).\n\
# Edit with /op and /deop, or here and run /vanadite reload.\n\n";
const PERMISSIONS_HEADER: &str = "# Permission nodes, checked before operator levels.\n\
# Built-in commands use vanadite.command.<name>. \"*\" and \"prefix.*\" are wildcards;\n\
# a leading \"-\" denies. The group \"default\" applies to every player.\n\
#\n\
# [groups.default]\n\
# permissions = [\"vanadite.command.tps\"]\n\
#\n\
# [groups.moderator]\n\
# inherit = [\"default\"]\n\
# permissions = [\"vanadite.command.kick\", \"vanadite.command.teleport\"]\n\
#\n\
# [players.Notch]\n\
# groups = [\"moderator\"]\n\
# permissions = [\"-vanadite.command.teleport\"]\n\n";
const BANS_HEADER: &str = "# Banned players and addresses. Edit with /ban, /ban-ip, /pardon and \
/pardon-ip.\n\n";
const WHITELIST_HEADER: &str = "# When enabled, only listed players and operators can join. \
Edit with /whitelist.\n\n";

/// All access lists, loaded from and saved to the server directory.
#[derive(Debug, Clone, Default)]
pub struct Access {
    dir: PathBuf,
    pub ops: OpsFile,
    pub permissions: PermissionsFile,
    pub bans: BansFile,
    pub whitelist: WhitelistFile,
}

fn load_file<T: Default + Serialize + for<'de> Deserialize<'de>>(
    path: &Path,
    header: &str,
) -> Result<T, AccessError> {
    let display = path.display().to_string();
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| AccessError::Parse {
            path: display,
            message: e.to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let value = T::default();
            save_file(path, header, &value)?;
            Ok(value)
        }
        Err(source) => Err(AccessError::Read {
            path: display,
            source,
        }),
    }
}

fn save_file<T: Serialize>(path: &Path, header: &str, value: &T) -> Result<(), AccessError> {
    let display = path.display().to_string();
    let body = toml::to_string(value).map_err(|e| AccessError::Parse {
        path: display.clone(),
        message: e.to_string(),
    })?;
    let tmp = path.with_extension("toml.tmp");
    let write = || -> std::io::Result<()> {
        std::fs::write(&tmp, format!("{header}{body}"))?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|source| AccessError::Write {
        path: display,
        source,
    })
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whether `pattern` (a permission entry without `-`) covers `node`.
fn matches(pattern: &str, node: &str) -> bool {
    pattern == "*"
        || pattern.eq_ignore_ascii_case(node)
        || pattern.strip_suffix(".*").is_some_and(|prefix| {
            node.len() > prefix.len()
                && node[..prefix.len()].eq_ignore_ascii_case(prefix)
                && node.as_bytes()[prefix.len()] == b'.'
        })
}

impl Access {
    /// Loads every list from `dir`, creating missing files.
    pub fn load(dir: &Path) -> Result<Self, AccessError> {
        Ok(Self {
            dir: dir.to_path_buf(),
            ops: load_file(&dir.join(OPS_FILE), OPS_HEADER)?,
            permissions: load_file(&dir.join(PERMISSIONS_FILE), PERMISSIONS_HEADER)?,
            bans: load_file(&dir.join(BANS_FILE), BANS_HEADER)?,
            whitelist: load_file(&dir.join(WHITELIST_FILE), WHITELIST_HEADER)?,
        })
    }

    /// Lists kept only in memory (tests).
    pub fn in_memory() -> Self {
        Self::default()
    }

    fn save<T: Serialize>(&self, file: &str, header: &str, value: &T) -> Result<(), AccessError> {
        if self.dir.as_os_str().is_empty() {
            return Ok(());
        }
        save_file(&self.dir.join(file), header, value)
    }

    pub fn save_ops(&self) -> Result<(), AccessError> {
        self.save(OPS_FILE, OPS_HEADER, &self.ops)
    }

    pub fn save_bans(&self) -> Result<(), AccessError> {
        self.save(BANS_FILE, BANS_HEADER, &self.bans)
    }

    pub fn save_whitelist(&self) -> Result<(), AccessError> {
        self.save(WHITELIST_FILE, WHITELIST_HEADER, &self.whitelist)
    }

    pub fn op_level(&self, id: Uuid) -> u8 {
        let id = id.to_hyphenated();
        self.ops
            .ops
            .iter()
            .find(|o| o.uuid.eq_ignore_ascii_case(&id))
            .map_or(0, |o| o.level.min(MAX_LEVEL))
    }

    /// Makes a player an operator; returns false if the level did not change.
    pub fn set_op(&mut self, id: Uuid, name: &str, level: u8) -> bool {
        let uuid = id.to_hyphenated();
        let level = level.min(MAX_LEVEL);
        match self.ops.ops.iter_mut().find(|o| o.uuid == uuid) {
            Some(o) if o.level == level => false,
            Some(o) => {
                o.level = level;
                o.name = name.to_string();
                true
            }
            None => {
                self.ops.ops.push(OpEntry {
                    uuid,
                    name: name.to_string(),
                    level,
                });
                true
            }
        }
    }

    pub fn remove_op(&mut self, id: Uuid) -> bool {
        let uuid = id.to_hyphenated();
        let before = self.ops.ops.len();
        self.ops.ops.retain(|o| o.uuid != uuid);
        self.ops.ops.len() != before
    }

    /// An explicit grant (`Some(true)`) or denial (`Some(false)`) of `node` for a player.
    pub fn permission(&self, id: Uuid, name: &str, node: &str) -> Option<bool> {
        let mut entries: Vec<&str> = Vec::new();
        let mut seen = Vec::new();
        self.collect_group("default", &mut entries, &mut seen);
        let uuid = id.to_hyphenated();
        let player = self
            .permissions
            .players
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&uuid) || key.eq_ignore_ascii_case(name));
        if let Some((_, p)) = player {
            for g in &p.groups {
                self.collect_group(g, &mut entries, &mut seen);
            }
            entries.extend(p.permissions.iter().map(String::as_str));
        }
        let mut result = None;
        for entry in entries {
            let (allow, pattern) = match entry.strip_prefix('-') {
                Some(rest) => (false, rest),
                None => (true, entry),
            };
            if matches(pattern.trim(), node) {
                result = Some(allow);
            }
        }
        result
    }

    fn collect_group<'a>(&'a self, name: &str, out: &mut Vec<&'a str>, seen: &mut Vec<String>) {
        if seen.iter().any(|s| s.eq_ignore_ascii_case(name)) {
            return;
        }
        seen.push(name.to_string());
        let Some((_, group)) = self
            .permissions
            .groups
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        else {
            return;
        };
        for parent in &group.inherit {
            self.collect_group(parent, out, seen);
        }
        out.extend(group.permissions.iter().map(String::as_str));
    }

    /// Whether a player may use `node`, falling back to the operator level.
    pub fn allows(&self, id: Uuid, name: &str, node: &str, default_level: u8) -> bool {
        self.permission(id, name, node)
            .unwrap_or_else(|| self.op_level(id) >= default_level)
    }

    pub fn ban_of(&self, id: Uuid) -> Option<&PlayerBan> {
        let uuid = id.to_hyphenated();
        self.bans
            .player
            .iter()
            .find(|b| b.uuid.eq_ignore_ascii_case(&uuid))
    }

    pub fn ip_ban_of(&self, ip: &str) -> Option<&IpBan> {
        self.bans.ip.iter().find(|b| b.ip == ip)
    }

    pub fn ban(&mut self, id: Uuid, name: &str, reason: &str, source: &str) -> bool {
        if self.ban_of(id).is_some() {
            return false;
        }
        self.bans.player.push(PlayerBan {
            uuid: id.to_hyphenated(),
            name: name.to_string(),
            reason: reason.to_string(),
            source: source.to_string(),
            created: now(),
        });
        true
    }

    /// Removes a ban by player name; returns the removed entry.
    pub fn pardon(&mut self, name: &str) -> Option<PlayerBan> {
        let i = self
            .bans
            .player
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(name))?;
        Some(self.bans.player.remove(i))
    }

    pub fn ban_ip(&mut self, ip: &str, reason: &str, source: &str) -> bool {
        if self.ip_ban_of(ip).is_some() {
            return false;
        }
        self.bans.ip.push(IpBan {
            ip: ip.to_string(),
            reason: reason.to_string(),
            source: source.to_string(),
            created: now(),
        });
        true
    }

    pub fn pardon_ip(&mut self, ip: &str) -> bool {
        let before = self.bans.ip.len();
        self.bans.ip.retain(|b| b.ip != ip);
        self.bans.ip.len() != before
    }

    pub fn whitelisted(&self, id: Uuid) -> bool {
        let uuid = id.to_hyphenated();
        self.whitelist
            .player
            .iter()
            .any(|w| w.uuid.eq_ignore_ascii_case(&uuid))
    }

    pub fn whitelist_add(&mut self, id: Uuid, name: &str) -> bool {
        if self.whitelisted(id) {
            return false;
        }
        self.whitelist.player.push(WhitelistEntry {
            uuid: id.to_hyphenated(),
            name: name.to_string(),
        });
        true
    }

    pub fn whitelist_remove(&mut self, name: &str) -> bool {
        let before = self.whitelist.player.len();
        self.whitelist
            .player
            .retain(|w| !w.name.eq_ignore_ascii_case(name));
        self.whitelist.player.len() != before
    }

    /// Why a player may not join, if anything prevents it.
    pub fn login_denial(&self, id: Uuid, ip: &str) -> Option<String> {
        if let Some(ban) = self.ban_of(id) {
            return Some(denial("You are banned from this server", &ban.reason));
        }
        if let Some(ban) = self.ip_ban_of(ip) {
            return Some(denial(
                "Your IP address is banned from this server",
                &ban.reason,
            ));
        }
        if self.whitelist.enabled && !self.whitelisted(id) && self.op_level(id) == 0 {
            return Some("You are not whitelisted on this server!".into());
        }
        None
    }
}

fn denial(message: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("{message}.")
    } else {
        format!("{message}.\nReason: {reason}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid(n)
    }

    #[test]
    fn op_levels_and_permission_nodes_combine() {
        let mut a = Access::in_memory();
        assert!(!a.allows(id(1), "Alice", "vanadite.command.tp", 2));
        assert!(a.set_op(id(1), "Alice", 2));
        assert!(!a.set_op(id(1), "Alice", 2));
        assert!(a.allows(id(1), "Alice", "vanadite.command.tp", 2));
        assert!(!a.allows(id(1), "Alice", "vanadite.command.stop", 4));

        a.permissions.groups.insert(
            "default".into(),
            Group {
                inherit: vec![],
                permissions: vec!["vanadite.command.tps".into()],
            },
        );
        a.permissions.groups.insert(
            "mod".into(),
            Group {
                inherit: vec!["default".into(), "mod".into()],
                permissions: vec!["vanadite.command.*".into(), "-vanadite.command.stop".into()],
            },
        );
        a.permissions.players.insert(
            "bob".into(),
            PlayerPermissions {
                groups: vec!["mod".into()],
                permissions: vec!["-vanadite.command.ban".into()],
            },
        );
        // Everyone gets the default group.
        assert!(a.allows(id(3), "Carol", "vanadite.command.tps", 4));
        // Bob (matched by name, any case) through the group, with his own denial on top.
        assert!(a.allows(id(2), "Bob", "vanadite.command.kick", 3));
        assert!(!a.allows(id(2), "Bob", "vanadite.command.ban", 3));
        assert!(!a.allows(id(2), "Bob", "vanadite.command.stop", 0));
        assert_eq!(a.permission(id(2), "Bob", "vanadite.commandx"), None);
        // A denial overrides the operator level.
        a.set_op(id(2), "Bob", 4);
        assert!(!a.allows(id(2), "Bob", "vanadite.command.stop", 4));
    }

    #[test]
    fn bans_and_whitelist_decide_logins() {
        let mut a = Access::in_memory();
        assert_eq!(a.login_denial(id(1), "1.2.3.4"), None);
        assert!(a.ban(id(1), "Alice", "griefing", "Server"));
        assert!(
            a.login_denial(id(1), "1.2.3.4")
                .is_some_and(|m| m.contains("griefing"))
        );
        assert_eq!(a.pardon("alice").map(|b| b.name), Some("Alice".into()));
        assert!(a.ban_ip("1.2.3.4", "", "Server"));
        assert!(a.login_denial(id(1), "1.2.3.4").is_some());
        assert!(a.pardon_ip("1.2.3.4"));
        a.whitelist.enabled = true;
        assert!(a.login_denial(id(1), "1.2.3.4").is_some());
        assert!(a.whitelist_add(id(1), "Alice"));
        assert_eq!(a.login_denial(id(1), "1.2.3.4"), None);
        a.set_op(id(2), "Op", 1);
        assert_eq!(
            a.login_denial(id(2), "1.2.3.4"),
            None,
            "operators bypass the whitelist"
        );
    }

    #[test]
    fn files_are_created_and_round_trip() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut a = Access::load(dir.path()).expect("load");
        assert!(dir.path().join(OPS_FILE).exists());
        assert!(dir.path().join(PERMISSIONS_FILE).exists());
        a.set_op(id(7), "Steve", 3);
        a.save_ops().expect("save");
        a.ban(id(8), "Griefer", "x", "Console");
        a.save_bans().expect("save");
        let b = Access::load(dir.path()).expect("reload");
        assert_eq!(b.op_level(id(7)), 3);
        assert!(b.ban_of(id(8)).is_some());
    }
}
