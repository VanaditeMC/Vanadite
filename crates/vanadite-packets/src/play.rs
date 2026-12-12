//! Play state (only the packets Vanadite currently uses).

use vanadite_protocol::codec::{Decode, Encode, Reader, write_var_int};
use vanadite_protocol::types::{ByteArray, RemainingBytes};
use vanadite_protocol::{BitSet, Position, ProtocolError, Result, Uuid, VarInt};

use crate::ids::play::{clientbound as cb, serverbound as sb};
use crate::{Nbt, ProfileProperty, packet};

// ---------------------------------------------------------------- shared structures

/// Death location used by the join and respawn packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalPos {
    pub dimension: String,
    pub pos: Position,
}

impl Encode for GlobalPos {
    fn encode(&self, out: &mut Vec<u8>) {
        self.dimension.encode(out);
        self.pos.encode(out);
    }
}

impl Decode for GlobalPos {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            dimension: String::decode(r)?,
            pos: Position::decode(r)?,
        })
    }
}

/// Spawn information shared by the join and respawn packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnInfo {
    /// Id in the synchronized `minecraft:dimension_type` registry.
    pub dimension_type: VarInt,
    pub dimension: String,
    pub game_mode: VarInt,
    /// 0 = none, otherwise previous game mode + 1.
    pub previous_game_mode: VarInt,
    pub is_flat: bool,
    pub death_location: Option<GlobalPos>,
    pub portal_cooldown: VarInt,
    pub sea_level: VarInt,
}

impl Encode for SpawnInfo {
    fn encode(&self, out: &mut Vec<u8>) {
        self.dimension_type.encode(out);
        self.dimension.encode(out);
        self.game_mode.encode(out);
        self.previous_game_mode.encode(out);
        self.is_flat.encode(out);
        self.death_location.encode(out);
        self.portal_cooldown.encode(out);
        self.sea_level.encode(out);
    }
}

impl Decode for SpawnInfo {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            dimension_type: VarInt::decode(r)?,
            dimension: String::decode(r)?,
            game_mode: VarInt::decode(r)?,
            previous_game_mode: VarInt::decode(r)?,
            is_flat: bool::decode(r)?,
            death_location: Option::decode(r)?,
            portal_cooldown: VarInt::decode(r)?,
            sea_level: VarInt::decode(r)?,
        })
    }
}

/// Heightmap types as used on the wire.
pub mod heightmap {
    pub const WORLD_SURFACE: i32 = 1;
    pub const MOTION_BLOCKING: i32 = 4;
    pub const MOTION_BLOCKING_NO_LEAVES: i32 = 5;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heightmap {
    pub kind: VarInt,
    pub data: Vec<i64>,
}

impl Encode for Heightmap {
    fn encode(&self, out: &mut Vec<u8>) {
        self.kind.encode(out);
        self.data.encode(out);
    }
}

impl Decode for Heightmap {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let kind = VarInt::decode(r)?;
        let len = r.length(r.remaining() / 8)?;
        let data = (0..len).map(|_| i64::decode(r)).collect::<Result<_>>()?;
        Ok(Self { kind, data })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockEntityInfo {
    /// `(x & 15) << 4 | (z & 15)`
    pub packed_xz: u8,
    pub y: i16,
    pub kind: VarInt,
    pub data: Nbt,
}

impl Encode for BlockEntityInfo {
    fn encode(&self, out: &mut Vec<u8>) {
        self.packed_xz.encode(out);
        self.y.encode(out);
        self.kind.encode(out);
        self.data.encode(out);
    }
}

impl Decode for BlockEntityInfo {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            packed_xz: u8::decode(r)?,
            y: i16::decode(r)?,
            kind: VarInt::decode(r)?,
            data: Nbt::decode(r)?,
        })
    }
}

/// Sky and block light of a chunk column. Masks have one bit per section plus one below and
/// one above the world; each present array holds 2048 bytes (4 bits per block).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LightData {
    pub sky_mask: BitSet,
    pub block_mask: BitSet,
    pub empty_sky_mask: BitSet,
    pub empty_block_mask: BitSet,
    pub sky_light: Vec<ByteArray>,
    pub block_light: Vec<ByteArray>,
}

impl Encode for LightData {
    fn encode(&self, out: &mut Vec<u8>) {
        self.sky_mask.encode(out);
        self.block_mask.encode(out);
        self.empty_sky_mask.encode(out);
        self.empty_block_mask.encode(out);
        self.sky_light.encode(out);
        self.block_light.encode(out);
    }
}

impl Decode for LightData {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let sky_mask = BitSet::decode(r)?;
        let block_mask = BitSet::decode(r)?;
        let empty_sky_mask = BitSet::decode(r)?;
        let empty_block_mask = BitSet::decode(r)?;
        let arrays = |r: &mut Reader<'_>| -> Result<Vec<ByteArray>> {
            let n = r.length(r.remaining() / 2049)?;
            (0..n)
                .map(|_| {
                    let a = ByteArray::decode(r)?;
                    if a.0.len() == 2048 {
                        Ok(a)
                    } else {
                        Err(ProtocolError::InvalidValue("light array length"))
                    }
                })
                .collect()
        };
        Ok(Self {
            sky_mask,
            block_mask,
            empty_sky_mask,
            empty_block_mask,
            sky_light: arrays(r)?,
            block_light: arrays(r)?,
        })
    }
}

// ---------------------------------------------------------------- clientbound

packet!(
    /// "Join Game".
    Login = cb::LOGIN; {
    entity_id: i32,
    hardcore: bool,
    dimensions: Vec<String>,
    max_players: VarInt,
    view_distance: VarInt,
    simulation_distance: VarInt,
    reduced_debug_info: bool,
    show_death_screen: bool,
    limited_crafting: bool,
    spawn: SpawnInfo,
    online_mode: bool,
    enforces_secure_chat: bool,
});

/// Game event ids.
pub mod game_event {
    pub const CHANGE_GAME_MODE: u8 = 3;
    pub const LEVEL_CHUNKS_LOAD_START: u8 = 13;
}

packet!(GameEvent = cb::GAME_EVENT; { event: u8, value: f32 });
packet!(SetChunkCacheCenter = cb::SET_CHUNK_CACHE_CENTER; { x: VarInt, z: VarInt });
packet!(SetChunkCacheRadius = cb::SET_CHUNK_CACHE_RADIUS; { radius: VarInt });
packet!(LevelChunkWithLight = cb::LEVEL_CHUNK_WITH_LIGHT; {
    x: i32,
    z: i32,
    heightmaps: Vec<Heightmap>,
    /// Concatenated chunk sections, bottom to top.
    data: ByteArray,
    block_entities: Vec<BlockEntityInfo>,
    light: LightData,
});
packet!(
    /// Unload a chunk. The chunk position is encoded as one long: z in the high, x in the low half.
    ForgetLevelChunk = cb::FORGET_LEVEL_CHUNK; { z: i32, x: i32 });
packet!(ChunkBatchStart = cb::CHUNK_BATCH_START; {});
packet!(ChunkBatchFinished = cb::CHUNK_BATCH_FINISHED; { batch_size: VarInt });

/// Relative-movement flags of `PlayerPosition`.
pub mod relative {
    pub const NONE: i32 = 0;
}

packet!(
    /// Synchronize player position (teleport). The client confirms with `AcceptTeleportation`.
    PlayerPosition = cb::PLAYER_POSITION; {
    teleport_id: VarInt,
    x: f64,
    y: f64,
    z: f64,
    velocity_x: f64,
    velocity_y: f64,
    velocity_z: f64,
    yaw: f32,
    pitch: f32,
    relative_flags: i32,
});
packet!(SetDefaultSpawnPosition = cb::SET_DEFAULT_SPAWN_POSITION; {
    dimension: String,
    pos: Position,
    yaw: f32,
    pitch: f32,
});

/// Ability flags.
pub mod abilities {
    pub const INVULNERABLE: u8 = 0x01;
    pub const FLYING: u8 = 0x02;
    pub const MAY_FLY: u8 = 0x04;
    pub const INSTABUILD: u8 = 0x08;
}

packet!(PlayerAbilities = cb::PLAYER_ABILITIES; { flags: u8, flying_speed: f32, walking_speed: f32 });
packet!(BlockUpdate = cb::BLOCK_UPDATE; { pos: Position, state: VarInt });
packet!(BlockChangedAck = cb::BLOCK_CHANGED_ACK; { sequence: VarInt });
packet!(ClientboundKeepAlive = cb::KEEP_ALIVE; { id: i64 });
packet!(SystemChat = cb::SYSTEM_CHAT; { content: Nbt, overlay: bool });
packet!(PlayDisconnect = cb::DISCONNECT; { reason: Nbt });
packet!(PlayerInfoRemove = cb::PLAYER_INFO_REMOVE; { players: Vec<Uuid> });

/// Actions of `PlayerInfoUpdate` that Vanadite sends.
pub mod info_action {
    pub const ADD_PLAYER: u8 = 0x01;
    pub const UPDATE_GAME_MODE: u8 = 0x04;
    pub const UPDATE_LISTED: u8 = 0x08;
    pub const UPDATE_LATENCY: u8 = 0x10;
    pub const SUPPORTED: u8 = ADD_PLAYER | UPDATE_GAME_MODE | UPDATE_LISTED | UPDATE_LATENCY;
}

/// One player entry of `PlayerInfoUpdate`; fields are written only if their action is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerInfoEntry {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
    pub game_mode: i32,
    pub listed: bool,
    pub latency_ms: i32,
}

/// Tab list update. Only the actions in [`info_action::SUPPORTED`] are encodable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerInfoUpdate {
    pub actions: u8,
    pub entries: Vec<PlayerInfoEntry>,
}

impl crate::Packet for PlayerInfoUpdate {
    const ID: i32 = cb::PLAYER_INFO_UPDATE;

    fn encode_body(&self, out: &mut Vec<u8>) {
        debug_assert_eq!(
            self.actions & !info_action::SUPPORTED,
            0,
            "unsupported player info action"
        );
        out.push(self.actions);
        write_var_int(out, self.entries.len() as i32);
        for e in &self.entries {
            e.uuid.encode(out);
            if self.actions & info_action::ADD_PLAYER != 0 {
                e.name.encode(out);
                e.properties.encode(out);
            }
            if self.actions & info_action::UPDATE_GAME_MODE != 0 {
                VarInt(e.game_mode).encode(out);
            }
            if self.actions & info_action::UPDATE_LISTED != 0 {
                e.listed.encode(out);
            }
            if self.actions & info_action::UPDATE_LATENCY != 0 {
                VarInt(e.latency_ms).encode(out);
            }
        }
    }

    fn decode_body(r: &mut Reader<'_>) -> Result<Self> {
        let actions = r.u8()?;
        if actions & !info_action::SUPPORTED != 0 {
            return Err(ProtocolError::InvalidValue("player info action"));
        }
        let count = r.length(r.remaining() / 16)?;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let uuid = Uuid::decode(r)?;
            let (mut name, mut properties) = (String::new(), Vec::new());
            if actions & info_action::ADD_PLAYER != 0 {
                name = r.string(16)?;
                let n = r.length(16)?;
                properties = (0..n)
                    .map(|_| ProfileProperty::decode(r))
                    .collect::<Result<_>>()?;
            }
            let game_mode = if actions & info_action::UPDATE_GAME_MODE != 0 {
                VarInt::decode(r)?.0
            } else {
                0
            };
            let listed = if actions & info_action::UPDATE_LISTED != 0 {
                bool::decode(r)?
            } else {
                false
            };
            let latency_ms = if actions & info_action::UPDATE_LATENCY != 0 {
                VarInt::decode(r)?.0
            } else {
                0
            };
            entries.push(PlayerInfoEntry {
                uuid,
                name,
                properties,
                game_mode,
                listed,
                latency_ms,
            });
        }
        Ok(Self { actions, entries })
    }
}

// ---------------------------------------------------------------- serverbound

packet!(AcceptTeleportation = sb::ACCEPT_TELEPORTATION; {
    teleport_id: VarInt,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
});
packet!(ServerboundKeepAlive = sb::KEEP_ALIVE; { id: i64 });

/// Flags of the movement packets.
pub mod move_flags {
    pub const ON_GROUND: u8 = 0x01;
    pub const HORIZONTAL_COLLISION: u8 = 0x02;
}

packet!(MovePlayerPos = sb::MOVE_PLAYER_POS; { x: f64, y: f64, z: f64, flags: u8 });
packet!(MovePlayerPosRot = sb::MOVE_PLAYER_POS_ROT; { x: f64, y: f64, z: f64, yaw: f32, pitch: f32, flags: u8 });
packet!(MovePlayerRot = sb::MOVE_PLAYER_ROT; { yaw: f32, pitch: f32, flags: u8 });
packet!(MovePlayerStatusOnly = sb::MOVE_PLAYER_STATUS_ONLY; { flags: u8 });

/// Player action statuses.
pub mod action {
    pub const START_DESTROY_BLOCK: i32 = 0;
    pub const ABORT_DESTROY_BLOCK: i32 = 1;
    pub const STOP_DESTROY_BLOCK: i32 = 2;
}

packet!(PlayerAction = sb::PLAYER_ACTION; { status: VarInt, pos: Position, face: u8, sequence: VarInt });
packet!(UseItemOn = sb::USE_ITEM_ON; {
    hand: VarInt,
    pos: Position,
    face: VarInt,
    cursor_x: f32,
    cursor_y: f32,
    cursor_z: f32,
    inside: bool,
    world_border_hit: bool,
    sequence: VarInt,
});
packet!(SetCarriedItem = sb::SET_CARRIED_ITEM; { slot: i16 });
packet!(
    /// The item is kept raw: [`SetCreativeModeSlot::item_id`] reads the parts Vanadite needs.
    SetCreativeModeSlot = sb::SET_CREATIVE_MODE_SLOT; { slot: i16, item: RemainingBytes });
packet!(ChunkBatchReceived = sb::CHUNK_BATCH_RECEIVED; { chunks_per_tick: f32 });
packet!(PlayerLoaded = sb::PLAYER_LOADED; {});
packet!(ClientTickEnd = sb::CLIENT_TICK_END; {});
packet!(ChatCommand = sb::CHAT_COMMAND; { command: String });
packet!(
    /// Chat message; signature data after the message is not interpreted yet.
    Chat = sb::CHAT; { message: String, rest: RemainingBytes });
packet!(PlayClientInformation = sb::CLIENT_INFORMATION; {
    info: crate::configuration::ClientInformationData,
});

impl SetCreativeModeSlot {
    /// Returns `(item count, item registry id)` or `None` for an empty slot. Data components
    /// following the id are not interpreted.
    pub fn item_id(&self) -> Result<Option<(i32, i32)>> {
        let mut r = Reader::new(&self.item.0);
        let count = r.var_int()?;
        if count <= 0 {
            return Ok(None);
        }
        Ok(Some((count, r.var_int()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_protocol::nbt::Text;

    #[test]
    fn round_trips() {
        crate::round_trip(&Login {
            entity_id: 1,
            hardcore: false,
            dimensions: vec!["minecraft:overworld".into()],
            max_players: VarInt(20),
            view_distance: VarInt(10),
            simulation_distance: VarInt(10),
            reduced_debug_info: false,
            show_death_screen: true,
            limited_crafting: false,
            spawn: SpawnInfo {
                dimension_type: VarInt(0),
                dimension: "minecraft:overworld".into(),
                game_mode: VarInt(1),
                previous_game_mode: VarInt(0),
                is_flat: false,
                death_location: Some(GlobalPos {
                    dimension: "minecraft:overworld".into(),
                    pos: Position::new(1, 2, 3),
                }),
                portal_cooldown: VarInt(0),
                sea_level: VarInt(63),
            },
            online_mode: true,
            enforces_secure_chat: false,
        });
        let mut sky = BitSet::with_bits(26);
        sky.set(3);
        crate::round_trip(&LevelChunkWithLight {
            x: -3,
            z: 7,
            heightmaps: vec![Heightmap {
                kind: VarInt(heightmap::MOTION_BLOCKING),
                data: vec![1, 2, 3],
            }],
            data: ByteArray(vec![0; 100]),
            block_entities: vec![],
            light: LightData {
                sky_mask: sky,
                block_mask: BitSet::default(),
                empty_sky_mask: BitSet::default(),
                empty_block_mask: BitSet::default(),
                sky_light: vec![ByteArray(vec![0xff; 2048])],
                block_light: vec![],
            },
        });
        crate::round_trip(&PlayerInfoUpdate {
            actions: info_action::SUPPORTED,
            entries: vec![PlayerInfoEntry {
                uuid: Uuid(5),
                name: "Steve".into(),
                properties: vec![],
                game_mode: 1,
                listed: true,
                latency_ms: 20,
            }],
        });
        crate::round_trip(&SystemChat {
            content: Text::plain("hi").into(),
            overlay: false,
        });
        crate::round_trip(&UseItemOn {
            hand: VarInt(0),
            pos: Position::new(1, -5, 2),
            face: VarInt(1),
            cursor_x: 0.5,
            cursor_y: 1.0,
            cursor_z: 0.25,
            inside: false,
            world_border_hit: false,
            sequence: VarInt(12),
        });
    }

    #[test]
    fn creative_slot_item_id() {
        let mut item = Vec::new();
        write_var_int(&mut item, 64);
        write_var_int(&mut item, 1);
        item.extend_from_slice(&[0, 0]); // no component changes
        let p = SetCreativeModeSlot {
            slot: 36,
            item: RemainingBytes(item),
        };
        assert_eq!(p.item_id().ok().flatten(), Some((64, 1)));
        let empty = SetCreativeModeSlot {
            slot: 36,
            item: RemainingBytes(vec![0]),
        };
        assert_eq!(empty.item_id().ok().flatten(), None);
    }
}
