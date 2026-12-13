//! Player entities as seen by other players: spawning, movement, appearance and removal.
//!
//! Runs on the game thread after all regions ticked, so it sees a consistent snapshot of every
//! player and never races with region workers.

use std::collections::HashSet;

use vanadite_packets::Packet;
use vanadite_packets::play as p;
use vanadite_protocol::{LpVec3, VarInt};

use super::Game;
use super::player::Player;
use crate::config::GameMode;

/// Whether `viewer` should have `target` spawned.
fn can_see(viewer: &Player, target: &Player, server_view_distance: i32) -> bool {
    if viewer.entity_id == target.entity_id || target.removed.is_some() {
        return false;
    }
    // Spectators are only visible to other spectators, like in the reference server.
    if target.game_mode == GameMode::Spectator && viewer.game_mode != GameMode::Spectator {
        return false;
    }
    let chunk = target.chunk();
    viewer.loaded.contains(&chunk)
        && chunk.distance(viewer.chunk()) <= viewer.view_distance(server_view_distance)
}

/// Packets that spawn `target` for a viewer.
pub fn spawn_payloads(target: &Player, entity_type: i32) -> Vec<Vec<u8>> {
    let (x, y, z) = target.pos;
    let (yaw, pitch) = target.rot;
    let mut out = vec![
        p::AddEntity {
            entity_id: VarInt(target.entity_id),
            uuid: target.profile.id,
            entity_type: VarInt(entity_type),
            x,
            y,
            z,
            velocity: LpVec3::default(),
            pitch: p::angle(pitch),
            yaw: p::angle(yaw),
            head_yaw: p::angle(yaw),
            data: VarInt(0),
        }
        .to_payload(),
        p::SetEntityData {
            entity_id: VarInt(target.entity_id),
            data: target
                .look
                .entity_data()
                .float(p::data::HEALTH, target.health),
        }
        .to_payload(),
    ];
    let equipment = target.equipment();
    if equipment.iter().any(|(_, s)| s.count > 0) {
        out.push(
            p::SetEquipment {
                entity_id: target.entity_id,
                slots: equipment,
            }
            .to_payload(),
        );
    }
    out
}

/// What changed about one player this tick, encoded once and sent to all its trackers.
#[derive(Debug, Default)]
struct Changes {
    entity_id: i32,
    for_trackers: Vec<Vec<u8>>,
    spawn: Vec<Vec<u8>>,
}

impl Game {
    /// Sends spawns, despawns, movement and appearance changes of players to each other.
    pub(super) fn sync_entities(&mut self) {
        let entity_type = self.player_entity_type;
        let mut changes = Vec::with_capacity(self.players.len());
        for player in &mut self.players {
            let mut c = Changes {
                entity_id: player.entity_id,
                ..Changes::default()
            };
            let look = &mut player.look;
            if look.data_dirty {
                look.data_dirty = false;
                let data = p::SetEntityData {
                    entity_id: VarInt(player.entity_id),
                    data: look.entity_data().float(p::data::HEALTH, player.health),
                }
                .to_payload();
                // The player itself needs its own flags (gliding, pose) and skin parts.
                if !player.sink.send_payload(data.clone()) {
                    player
                        .removed
                        .get_or_insert_with(|| "connection too slow or closed".into());
                }
                c.for_trackers.push(data);
            }
            let look = &mut player.look;
            let (pos, rot, on_ground) = look.synced;
            if pos != player.pos || rot != player.rot || on_ground != player.on_ground {
                look.synced = (player.pos, player.rot, player.on_ground);
                c.for_trackers.push(
                    p::EntityPositionSync {
                        entity_id: VarInt(player.entity_id),
                        path_type: VarInt(0),
                        x: player.pos.0,
                        y: player.pos.1,
                        z: player.pos.2,
                        yaw: player.rot.0,
                        pitch: player.rot.1,
                        head_yaw: player.rot.0,
                        on_ground: player.on_ground,
                    }
                    .to_payload(),
                );
                if rot.0 != player.rot.0 {
                    c.for_trackers.push(
                        p::RotateHead {
                            entity_id: VarInt(player.entity_id),
                            head_yaw: p::angle(player.rot.0),
                        }
                        .to_payload(),
                    );
                }
            }
            if look.equipment_dirty {
                look.equipment_dirty = false;
                c.for_trackers.push(
                    p::SetEquipment {
                        entity_id: player.entity_id,
                        slots: player.equipment(),
                    }
                    .to_payload(),
                );
            }
            let look = &mut player.look;
            if look.swing {
                look.swing = false;
                c.for_trackers.push(
                    p::SwingAnimation {
                        entity_id: VarInt(player.entity_id),
                        hand: VarInt(0),
                        animation: VarInt(p::swing::WHACK),
                        duration: VarInt(p::swing::DEFAULT_DURATION),
                    }
                    .to_payload(),
                );
            }
            changes.push(c);
        }

        let view = i32::from(self.shared.config.server.view_distance);
        for i in 0..self.players.len() {
            let mut spawn = Vec::new();
            let mut despawn = Vec::new();
            for j in 0..self.players.len() {
                if i == j {
                    continue;
                }
                let (viewer, target) = (&self.players[i], &self.players[j]);
                let visible = can_see(viewer, target, view);
                let tracked = viewer.tracked.contains(&target.entity_id);
                if visible && !tracked {
                    spawn.push(j);
                } else if !visible && tracked {
                    despawn.push(target.entity_id);
                }
            }
            for &j in &spawn {
                if changes[j].spawn.is_empty() {
                    changes[j].spawn = spawn_payloads(&self.players[j], entity_type);
                }
            }
            let viewer = &mut self.players[i];
            let mut payloads = Vec::new();
            if !despawn.is_empty() {
                for id in &despawn {
                    viewer.tracked.remove(id);
                }
                payloads.push(
                    p::RemoveEntities {
                        entity_ids: despawn.into_iter().map(VarInt).collect(),
                    }
                    .to_payload(),
                );
            }
            // Changes of already tracked players first, then fresh spawns with full state.
            for c in &changes {
                if viewer.tracked.contains(&c.entity_id) {
                    payloads.extend(c.for_trackers.iter().cloned());
                }
            }
            for &j in &spawn {
                viewer.tracked.insert(changes[j].entity_id);
                payloads.extend(changes[j].spawn.iter().cloned());
            }
            for payload in payloads {
                if !viewer.sink.send_payload(payload) {
                    viewer
                        .removed
                        .get_or_insert_with(|| "connection too slow or closed".into());
                    break;
                }
            }
        }
    }

    /// Despawns players that left for everyone who still sees them.
    pub(super) fn despawn_for_all(&mut self, gone: &HashSet<i32>) {
        for viewer in &mut self.players {
            let ids: Vec<VarInt> = gone
                .iter()
                .filter(|id| viewer.tracked.remove(id))
                .map(|&id| VarInt(id))
                .collect();
            if !ids.is_empty() {
                viewer.send(&p::RemoveEntities { entity_ids: ids });
            }
        }
    }
}
