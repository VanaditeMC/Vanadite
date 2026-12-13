//! Sounds played by the server. Like the reference server, a sound is sent to every player in
//! its range; the player who caused a sound their own client already plays is left out.

use vanadite_packets::play as p;
use vanadite_protocol::VarInt;

use super::Game;

/// A sound to play at a position.
#[derive(Debug, Clone, Copy)]
pub(super) struct Sound {
    pub name: &'static str,
    pub source: i32,
    pub pos: (f64, f64, f64),
    pub volume: f32,
    pub pitch: f32,
}

impl Game {
    /// Sends a sound to all players within its range (16 blocks, more for louder sounds),
    /// except `except`.
    pub(super) fn play_sound(&mut self, sound: Sound, except: Option<i32>) {
        let Some(id) = vanadite_data::static_registry_id("minecraft:sound_event", sound.name)
        else {
            tracing::debug!(sound = sound.name, "unknown sound event");
            return;
        };
        let range = if sound.volume > 1.0 {
            16.0 * f64::from(sound.volume)
        } else {
            16.0
        };
        let seed = self.rng.next_u64() as i64;
        let packet = p::SoundAt {
            sound: VarInt(id as i32 + 1),
            source: VarInt(sound.source),
            x: (sound.pos.0 * 8.0) as i32,
            y: (sound.pos.1 * 8.0) as i32,
            z: (sound.pos.2 * 8.0) as i32,
            volume: sound.volume,
            pitch: sound.pitch,
            seed,
        };
        for player in &mut self.players {
            let (dx, dy, dz) = (
                player.pos.0 - sound.pos.0,
                player.pos.1 - sound.pos.1,
                player.pos.2 - sound.pos.2,
            );
            if Some(player.entity_id) != except
                && player.removed.is_none()
                && dx * dx + dy * dy + dz * dz < range * range
            {
                player.send(&packet);
            }
        }
    }
}

impl Game {
    /// The sounds of a melee hit, as `Player::attack` plays them for everyone around,
    /// the attacker included.
    pub(super) fn attack_sounds(
        &mut self,
        pos: (f64, f64, f64),
        knockback: bool,
        critical: bool,
        charged: bool,
    ) {
        let mut names = Vec::with_capacity(2);
        if knockback {
            names.push("minecraft:entity.player.attack.knockback");
        }
        names.push(if critical {
            "minecraft:entity.player.attack.crit"
        } else if charged {
            "minecraft:entity.player.attack.strong"
        } else {
            "minecraft:entity.player.attack.weak"
        });
        for name in names {
            self.play_sound(
                Sound {
                    name,
                    source: p::sound_source::PLAYERS,
                    pos,
                    volume: 1.0,
                    pitch: 1.0,
                },
                None,
            );
        }
    }
}
