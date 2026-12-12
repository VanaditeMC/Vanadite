//! State shared between connection tasks and the game thread.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use base64::Engine;
use parking_lot::RwLock;
use vanadite_packets::Packet;
use vanadite_packets::configuration::{RegistryData, RegistryEntry, RegistryTags, UpdateTags};
use vanadite_protocol::{Uuid, VarInt};

use crate::config::Config;
use crate::game::io::NewPlayer;

const BUILTIN_FAVICON: &[u8] = include_bytes!("../assets/favicon.png");

#[derive(Debug)]
pub struct Shared {
    pub config: Config,
    pub session_id: Uuid,
    pub online: AtomicUsize,
    /// Names and ids shown in the server list sample.
    pub sample: RwLock<Vec<(String, Uuid)>>,
    pub joins: mpsc::Sender<NewPlayer>,
    /// Registry data and tags sent during configuration (prebuilt once).
    pub registry_payloads: Vec<Vec<u8>>,
    /// Operators, permissions, bans and whitelist.
    pub access: RwLock<crate::access::Access>,
    favicon: Option<String>,
    stopping: AtomicBool,
}

impl Shared {
    pub fn new(
        config: Config,
        joins: mpsc::Sender<NewPlayer>,
        icon: Option<Vec<u8>>,
        access: crate::access::Access,
    ) -> Self {
        let icon = icon.unwrap_or_else(|| BUILTIN_FAVICON.to_vec());
        let favicon = Some(format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(icon)
        ));
        Self {
            config,
            session_id: Uuid::from_random_bytes(crate::auth::random_bytes::<16>()),
            online: AtomicUsize::new(0),
            sample: RwLock::new(Vec::new()),
            joins,
            registry_payloads: registry_payloads(),
            access: RwLock::new(access),
            favicon,
            stopping: AtomicBool::new(false),
        }
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub fn status_json(&self) -> String {
        let sample: Vec<serde_json::Value> = self
            .sample
            .read()
            .iter()
            .take(12)
            .map(|(name, id)| serde_json::json!({ "name": name, "id": id.to_hyphenated() }))
            .collect();
        let mut v = serde_json::json!({
            "version": { "name": vanadite_data::GAME_VERSION, "protocol": vanadite_data::PROTOCOL_VERSION },
            "players": {
                "max": self.config.server.max_players,
                "online": self.online.load(Ordering::Acquire),
                "sample": sample,
            },
            "description": { "text": self.config.server.motd },
            "enforcesSecureChat": false,
        });
        if let Some(f) = &self.favicon {
            v["favicon"] = serde_json::Value::String(f.clone());
        }
        v.to_string()
    }
}

/// Checks that a file is a 64×64 PNG (the size the client accepts as server icon).
pub fn is_valid_icon(bytes: &[u8]) -> bool {
    bytes.len() > 24
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        && bytes[16..20] == 64u32.to_be_bytes()
        && bytes[20..24] == 64u32.to_be_bytes()
}

/// Registry contents come from the client's built-in vanilla pack (`minecraft:core`), so only
/// entry names are sent. Tags are sent in full.
fn registry_payloads() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for (registry, entries) in vanadite_data::synchronized_registries() {
        let packet = RegistryData {
            registry: (*registry).to_string(),
            entries: entries
                .iter()
                .map(|e| RegistryEntry {
                    id: (*e).to_string(),
                    data: None,
                })
                .collect(),
        };
        out.push(packet.to_payload());
    }
    let tags = UpdateTags {
        registries: vanadite_data::tags()
            .iter()
            .map(|(registry, tags)| RegistryTags {
                registry: (*registry).to_string(),
                tags: tags
                    .iter()
                    .map(|(name, ids)| {
                        (
                            (*name).to_string(),
                            ids.iter().map(|&i| VarInt(i as i32)).collect(),
                        )
                    })
                    .collect(),
            })
            .collect(),
    };
    out.push(tags.to_payload());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_icon_is_valid() {
        assert!(is_valid_icon(BUILTIN_FAVICON));
    }

    #[test]
    fn status_json_has_required_fields() {
        let (tx, _rx) = mpsc::channel();
        let s = Shared::new(
            Config::default(),
            tx,
            None,
            crate::access::Access::in_memory(),
        );
        let v: serde_json::Value = serde_json::from_str(&s.status_json()).expect("json");
        assert_eq!(v["version"]["protocol"], vanadite_data::PROTOCOL_VERSION);
        assert_eq!(v["players"]["max"], 20);
        assert!(
            v["favicon"]
                .as_str()
                .is_some_and(|f| f.starts_with("data:image/png;base64,"))
        );
    }

    #[test]
    fn registries_are_prebuilt() {
        let p = registry_payloads();
        assert_eq!(p.len(), vanadite_data::synchronized_registries().len() + 1);
    }
}
