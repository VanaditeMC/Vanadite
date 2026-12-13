//! Play state (only the packets Vanadite currently uses).

use vanadite_protocol::codec::{Decode, Encode, Reader, write_var_int};
use vanadite_protocol::types::{ByteArray, RemainingBytes};
use vanadite_protocol::{BitSet, LpVec3, Position, ProtocolError, Result, Uuid, VarInt};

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
    pub const START_RAIN: u8 = 1;
    pub const STOP_RAIN: u8 = 2;
    pub const CHANGE_GAME_MODE: u8 = 3;
    pub const RAIN_LEVEL: u8 = 7;
    pub const THUNDER_LEVEL: u8 = 8;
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

// ---------------------------------------------------------------- entities

/// Converts degrees to the 1/256-turn byte angle used on the wire.
pub fn angle(degrees: f32) -> u8 {
    (degrees.rem_euclid(360.0) * 256.0 / 360.0).floor() as i32 as u8
}

packet!(
    /// Spawns a non-player-controlled view of an entity (also used for other players).
    AddEntity = cb::ADD_ENTITY; {
    entity_id: VarInt,
    uuid: Uuid,
    /// Id in the `minecraft:entity_type` registry.
    entity_type: VarInt,
    x: f64,
    y: f64,
    z: f64,
    velocity: LpVec3,
    pitch: u8,
    yaw: u8,
    head_yaw: u8,
    data: VarInt,
});
packet!(RemoveEntities = cb::REMOVE_ENTITIES; { entity_ids: Vec<VarInt> });
packet!(TakeItemEntity = cb::TAKE_ITEM_ENTITY; { item_id: VarInt, collector_id: VarInt, amount: VarInt });
packet!(
    /// Absolute position and rotation of an entity. `path_type` 0 is a linear path.
    EntityPositionSync = cb::ENTITY_POSITION_SYNC; {
    entity_id: VarInt,
    path_type: VarInt,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    head_yaw: f32,
    on_ground: bool,
});
packet!(RotateHead = cb::ROTATE_HEAD; { entity_id: VarInt, head_yaw: u8 });
packet!(EntityEvent = cb::ENTITY_EVENT; { entity_id: i32, event: u8 });
packet!(
    /// Arm swing of another entity: hand (0 main, 1 off), animation type and duration in ticks.
    SwingAnimation = cb::SWING_ANIMATION; {
    entity_id: VarInt,
    hand: VarInt,
    animation: VarInt,
    duration: VarInt,
});
packet!(SetEntityData = cb::SET_ENTITY_DATA; { entity_id: VarInt, data: EntityData });
packet!(
    /// Sets one slot of the player inventory (0-8 hotbar, 9-35 main, 36-39 feet to head, 40 off hand).
    SetPlayerInventory = cb::SET_PLAYER_INVENTORY; { slot: VarInt, item: ItemStack });

/// Entity event ids.
pub mod entity_event {
    /// Operator permission level 0 to 4 is `PERMISSION_LEVEL_ALL + level`.
    pub const PERMISSION_LEVEL_ALL: u8 = 24;
    pub const DEATH: u8 = 3;
    /// Finishes eating or drinking on the client.
    pub const USE_ITEM_COMPLETE: u8 = 9;
}

/// Swing animation types.
pub mod swing {
    pub const WHACK: i32 = 1;
    /// Duration of the default swing in ticks.
    pub const DEFAULT_DURATION: i32 = 6;
}

/// Synchronized entity data: `(index, serializer, value)` entries followed by `0xff`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EntityData(pub Vec<u8>);

/// Serializer ids and well-known entity data indices.
pub mod data {
    pub const BYTE: i32 = 0;
    pub const POSE: i32 = 20;
    pub const HUMANOID_ARM: i32 = 42;
    pub const INT: i32 = 1;
    pub const FLOAT: i32 = 3;
    pub const ITEM_STACK: i32 = 7;
    pub const BOOLEAN: i32 = 8;

    /// `ItemEntity`: the item stack.
    pub const ITEM: u8 = 8;
    /// `Entity`: remaining air (int, 300 is full).
    pub const AIR: u8 = 1;
    /// `LivingEntity`: flags (0x01 using an item, 0x02 with the off hand).
    pub const LIVING_FLAGS: u8 = 8;
    /// `LivingEntity`: health.
    pub const HEALTH: u8 = 9;

    /// `Entity`: bit flags, see [`flags`].
    pub const SHARED_FLAGS: u8 = 0;
    /// `Entity`: pose, see [`pose`].
    pub const POSE_INDEX: u8 = 6;
    /// `Avatar`: main hand (0 left, 1 right).
    pub const MAIN_HAND: u8 = 15;
    /// `Avatar`: displayed skin parts.
    pub const SKIN_PARTS: u8 = 16;

    pub mod flags {
        pub const ON_FIRE: u8 = 0x01;
        pub const CROUCHING: u8 = 0x02;
        pub const SPRINTING: u8 = 0x08;
        pub const FALL_FLYING: u8 = 0x80;
    }

    pub mod pose {
        pub const STANDING: i32 = 0;
        pub const FALL_FLYING: i32 = 1;
        pub const SWIMMING: i32 = 3;
        pub const CROUCHING: i32 = 5;
    }
}

impl EntityData {
    pub fn byte(mut self, index: u8, value: u8) -> Self {
        self.0.push(index);
        write_var_int(&mut self.0, data::BYTE);
        self.0.push(value);
        self
    }

    /// An item stack entry.
    pub fn item_stack(mut self, index: u8, stack: ItemStack) -> Self {
        self.0.push(index);
        write_var_int(&mut self.0, data::ITEM_STACK);
        stack.encode(&mut self.0);
        self
    }

    pub fn float(mut self, index: u8, value: f32) -> Self {
        self.0.push(index);
        write_var_int(&mut self.0, data::FLOAT);
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    /// An entry whose value is a single VarInt (poses, enums).
    pub fn var_int(mut self, index: u8, serializer: i32, value: i32) -> Self {
        self.0.push(index);
        write_var_int(&mut self.0, serializer);
        write_var_int(&mut self.0, value);
        self
    }
}

impl Encode for EntityData {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
        out.push(0xff);
    }
}

impl Decode for EntityData {
    /// Keeps the raw entries; only the byte and VarInt serializers can be skipped over.
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let mut raw = Vec::new();
        loop {
            let index = r.u8()?;
            if index == 0xff {
                return Ok(Self(raw));
            }
            raw.push(index);
            let serializer = r.var_int()?;
            write_var_int(&mut raw, serializer);
            match serializer {
                data::BYTE | data::BOOLEAN => raw.push(r.u8()?),
                data::POSE | data::HUMANOID_ARM | data::INT => {
                    write_var_int(&mut raw, r.var_int()?)
                }
                data::FLOAT => raw.extend_from_slice(&f32::decode(r)?.to_be_bytes()),
                data::ITEM_STACK => ItemStack::decode(r)?.encode(&mut raw),
                _ => return Err(ProtocolError::InvalidValue("entity data serializer")),
            }
        }
    }
}

/// Components supported on both inventory and equipment packets.
/// Enchantments are sorted (registry id, level) pairs, padded with zero levels.
/// `contents` is the [`container_contents`] id of a `minecraft:container` component (0 = none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ItemStack {
    pub item: i32,
    pub count: i32,
    pub damage: u32,
    pub enchantments: [(u8, u8); 8],
    pub contents: u32,
}

impl ItemStack {
    pub const EMPTY: Self = Self {
        item: 0,
        count: 0,
        damage: 0,
        enchantments: [(0, 0); 8],
        contents: 0,
    };
}

/// Item container contents (`minecraft:container`, e.g. of a shulker box item), interned as
/// immutable values so that item stacks stay small `Copy` values: copying a stack shares its
/// contents, and changing contents always creates a new id. Ids are never reused.
pub mod container_contents {
    use std::collections::HashMap;
    use std::sync::{Arc, OnceLock, RwLock};

    use super::ItemStack;

    /// Most slots a container component holds.
    pub const MAX_SLOTS: usize = 256;

    type Slots = Arc<[Option<ItemStack>]>;

    #[derive(Default)]
    struct Store {
        ids: HashMap<Slots, u32>,
        values: Vec<Slots>,
    }

    fn store() -> &'static RwLock<Store> {
        static STORE: OnceLock<RwLock<Store>> = OnceLock::new();
        STORE.get_or_init(Default::default)
    }

    /// The id of these slots; 0 when all are empty. Trailing empty slots are dropped.
    pub fn intern(slots: &[Option<ItemStack>]) -> u32 {
        let len = slots
            .iter()
            .rposition(|s| s.is_some_and(|s| s.count > 0))
            .map_or(0, |i| i + 1)
            .min(MAX_SLOTS);
        if len == 0 {
            return 0;
        }
        let slots: Slots = slots[..len]
            .iter()
            .map(|s| s.filter(|s| s.count > 0))
            .collect();
        let mut store = store().write().unwrap_or_else(|e| e.into_inner());
        if let Some(&id) = store.ids.get(&slots) {
            return id;
        }
        store.values.push(slots.clone());
        let id = store.values.len() as u32;
        store.ids.insert(slots, id);
        id
    }

    /// The slots of an id; empty for 0 or an unknown id.
    pub fn get(id: u32) -> Slots {
        let store = store().read().unwrap_or_else(|e| e.into_inner());
        id.checked_sub(1)
            .and_then(|i| store.values.get(i as usize).cloned())
            .unwrap_or_else(|| Arc::from([]))
    }
}

fn component(name: &str) -> i32 {
    vanadite_data::static_registry_id("minecraft:data_component_type", name)
        .expect("required item component missing from generated data") as i32
}

impl ItemStack {
    /// Reads a component patch. Contents may only be nested one level deep.
    fn decode_patch(&mut self, r: &mut Reader<'_>, nested: bool) -> Result<()> {
        let added = r.var_int()?;
        if !(0..=3).contains(&added) || r.var_int()? != 0 {
            return Err(ProtocolError::InvalidValue("item component patch"));
        }
        for _ in 0..added {
            let id = r.var_int()?;
            if id == component("minecraft:damage") {
                self.damage = u32::try_from(r.var_int()?)
                    .map_err(|_| ProtocolError::InvalidValue("negative item damage"))?;
            } else if id == component("minecraft:enchantments") {
                let n = r.var_int()?;
                if !(0..=8).contains(&n) {
                    return Err(ProtocolError::InvalidValue("enchantment count"));
                }
                for entry in &mut self.enchantments[..n as usize] {
                    *entry = (
                        u8::try_from(r.var_int()?)
                            .map_err(|_| ProtocolError::InvalidValue("enchantment id"))?,
                        u8::try_from(r.var_int()?)
                            .map_err(|_| ProtocolError::InvalidValue("enchantment level"))?,
                    );
                }
            } else if id == component("minecraft:container") && !nested {
                let n = usize::try_from(r.var_int()?)
                    .ok()
                    .filter(|n| *n <= container_contents::MAX_SLOTS)
                    .ok_or(ProtocolError::InvalidValue("container size"))?;
                let mut slots = Vec::with_capacity(n);
                for _ in 0..n {
                    slots.push(if bool::decode(r)? {
                        // An item stack template: item, count, components.
                        let mut stack = Self {
                            item: r.var_int()?,
                            count: r.var_int()?,
                            ..Self::EMPTY
                        };
                        if !(1..=99).contains(&stack.count) {
                            return Err(ProtocolError::InvalidValue("container item count"));
                        }
                        stack.decode_patch(r, true)?;
                        Some(stack)
                    } else {
                        None
                    });
                }
                self.contents = container_contents::intern(&slots);
            } else {
                return Err(ProtocolError::InvalidValue("unsupported item component"));
            }
        }
        Ok(())
    }

    fn encode_patch(&self, out: &mut Vec<u8>) {
        let n = self.enchantments.iter().filter(|e| e.1 != 0).count();
        let contents = container_contents::get(self.contents);
        write_var_int(
            out,
            i32::from(self.damage != 0) + i32::from(n != 0) + i32::from(!contents.is_empty()),
        );
        write_var_int(out, 0);
        if self.damage != 0 {
            write_var_int(out, component("minecraft:damage"));
            write_var_int(out, self.damage as i32);
        }
        if n != 0 {
            write_var_int(out, component("minecraft:enchantments"));
            write_var_int(out, n as i32);
            for &(id, level) in self.enchantments.iter().filter(|e| e.1 != 0) {
                write_var_int(out, i32::from(id));
                write_var_int(out, i32::from(level));
            }
        }
        if !contents.is_empty() {
            write_var_int(out, component("minecraft:container"));
            write_var_int(out, contents.len() as i32);
            for slot in contents.iter() {
                match slot {
                    Some(stack) => {
                        true.encode(out);
                        write_var_int(out, stack.item);
                        write_var_int(out, stack.count);
                        stack.encode_patch(out);
                    }
                    None => false.encode(out),
                }
            }
        }
    }
}

impl Decode for ItemStack {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let count = r.var_int()?;
        if count <= 0 {
            return Ok(Self::EMPTY);
        }
        let mut stack = Self {
            item: r.var_int()?,
            count,
            ..Self::EMPTY
        };
        stack.decode_patch(r, false)?;
        Ok(stack)
    }
}

impl Encode for ItemStack {
    fn encode(&self, out: &mut Vec<u8>) {
        if self.count <= 0 {
            write_var_int(out, 0);
            return;
        }
        write_var_int(out, self.count);
        write_var_int(out, self.item);
        self.encode_patch(out);
    }
}

/// Equipment slot ids used by `SetEquipment`.
pub mod equipment {
    pub const MAINHAND: u8 = 0;
    pub const OFFHAND: u8 = 1;
    pub const FEET: u8 = 2;
    pub const LEGS: u8 = 3;
    pub const CHEST: u8 = 4;
    pub const HEAD: u8 = 5;
}

/// Equipment shown on another entity. Encode-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetEquipment {
    pub entity_id: i32,
    pub slots: Vec<(u8, ItemStack)>,
}

impl crate::Packet for SetEquipment {
    const ID: i32 = cb::SET_EQUIPMENT;

    fn encode_body(&self, out: &mut Vec<u8>) {
        write_var_int(out, self.entity_id);
        for (i, (slot, item)) in self.slots.iter().enumerate() {
            let more = if i + 1 < self.slots.len() { 0x80 } else { 0 };
            out.push(slot | more);
            item.encode(out);
        }
    }

    fn decode_body(_: &mut Reader<'_>) -> Result<Self> {
        Err(ProtocolError::InvalidValue("SetEquipment is encode-only"))
    }
}

// ---------------------------------------------------------------- commands and time

/// Flags of a command tree node.
pub mod command_flags {
    pub const ROOT: u8 = 0;
    pub const LITERAL: u8 = 1;
    pub const ARGUMENT: u8 = 2;
    pub const EXECUTABLE: u8 = 0x04;
    pub const REDIRECT: u8 = 0x08;
    pub const CUSTOM_SUGGESTIONS: u8 = 0x10;
}

/// One node of the command tree sent to the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandNode {
    pub flags: u8,
    pub children: Vec<i32>,
    pub redirect: Option<i32>,
    /// Literal text or argument name; `None` for the root.
    pub name: Option<String>,
    /// Encoded argument type: id in `minecraft:command_argument_type`, then its properties.
    pub argument: Option<Vec<u8>>,
    /// Id in `minecraft:command_suggestion_type` (with the custom suggestions flag).
    pub suggestions: Option<i32>,
}

/// The command tree (encode-only); used by the client for parsing and tab completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commands {
    pub nodes: Vec<CommandNode>,
    pub root: i32,
}

impl crate::Packet for Commands {
    const ID: i32 = cb::COMMANDS;

    fn encode_body(&self, out: &mut Vec<u8>) {
        write_var_int(out, self.nodes.len() as i32);
        for n in &self.nodes {
            out.push(n.flags);
            write_var_int(out, n.children.len() as i32);
            for c in &n.children {
                write_var_int(out, *c);
            }
            if let Some(r) = n.redirect {
                write_var_int(out, r);
            }
            if let Some(name) = &n.name {
                name.encode(out);
            }
            if let Some(arg) = &n.argument {
                out.extend_from_slice(arg);
            }
            if let Some(s) = n.suggestions {
                write_var_int(out, s);
            }
        }
        write_var_int(out, self.root);
    }

    fn decode_body(_: &mut Reader<'_>) -> Result<Self> {
        Err(ProtocolError::InvalidValue("Commands is encode-only"))
    }
}

/// State of one world clock: total ticks, partial tick and rate (0 when frozen).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockState {
    /// Id in the synchronized `minecraft:world_clock` registry.
    pub clock: i32,
    pub total_ticks: i64,
    pub partial_tick: f32,
    pub rate: f32,
}

/// Game time and world clocks (encode-only).
#[derive(Debug, Clone, PartialEq)]
pub struct SetTime {
    pub game_time: i64,
    pub clocks: Vec<ClockState>,
}

impl crate::Packet for SetTime {
    const ID: i32 = cb::SET_TIME;

    fn encode_body(&self, out: &mut Vec<u8>) {
        self.game_time.encode(out);
        write_var_int(out, self.clocks.len() as i32);
        for c in &self.clocks {
            write_var_int(out, c.clock);
            vanadite_protocol::VarLong(c.total_ticks).encode(out);
            c.partial_tick.encode(out);
            c.rate.encode(out);
        }
    }

    fn decode_body(_: &mut Reader<'_>) -> Result<Self> {
        Err(ProtocolError::InvalidValue("SetTime is encode-only"))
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
    pub const CHANGE_DESTROY_DIRECTION: i32 = 1;
    pub const ABORT_DESTROY_BLOCK: i32 = 2;
    pub const STOP_DESTROY_BLOCK: i32 = 3;
    pub const DROP_ALL_ITEMS: i32 = 4;
    pub const DROP_ITEM: i32 = 5;
    pub const RELEASE_USE_ITEM: i32 = 6;
    pub const CANCEL_USE_ITEM: i32 = 7;
    pub const SWAP_ITEM_WITH_OFFHAND: i32 = 8;
    pub const STAB: i32 = 9;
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
    /// Tab completion request for a command typed so far.
    CommandSuggestion = sb::COMMAND_SUGGESTION; { id: VarInt, command: String });
packet!(
    /// Chat message; signature data after the message is not interpreted yet.
    Chat = sb::CHAT; { message: String, rest: RemainingBytes });
packet!(PlayClientInformation = sb::CLIENT_INFORMATION; {
    info: crate::configuration::ClientInformationData,
});

/// Player command actions.
pub mod player_command {
    pub const START_SPRINTING: i32 = 1;
    pub const STOP_SPRINTING: i32 = 2;
    pub const START_FALL_FLYING: i32 = 6;
}

packet!(PlayerCommand = sb::PLAYER_COMMAND; { entity_id: VarInt, action: VarInt, data: VarInt });

/// Movement key flags of `PlayerInput`.
pub mod input {
    pub const SHIFT: u8 = 0x20;
    pub const SPRINT: u8 = 0x40;
}

packet!(PlayerInput = sb::PLAYER_INPUT; { flags: u8 });
packet!(
    /// Sent when the player starts or stops flying (flag `0x02`).
    ServerboundPlayerAbilities = sb::PLAYER_ABILITIES; { flags: u8 });
packet!(
    /// Left click into the air or at an entity: the main-hand arm swing.
    Punch = sb::PUNCH; {});
packet!(UseItem = sb::USE_ITEM; { hand: VarInt, sequence: VarInt, yaw: f32, pitch: f32 });
packet!(
    /// Game mode switcher (F3+F4); requires the gamemaster permission level.
    ChangeGameMode = sb::CHANGE_GAME_MODE; { mode: VarInt });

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

/// How a container slot was clicked (`ContainerInput`).
pub mod click {
    pub const PICKUP: i32 = 0;
    pub const QUICK_MOVE: i32 = 1;
    pub const SWAP: i32 = 2;
    pub const CLONE: i32 = 3;
    pub const THROW: i32 = 4;
    pub const QUICK_CRAFT: i32 = 5;
    pub const PICKUP_ALL: i32 = 6;
}

packet!(
/// A click in a container window. The client's predicted slot changes (hashed stacks) are
/// kept raw: the server computes the result itself and resynchronizes the window.
ContainerClick = sb::CONTAINER_CLICK; {
    container_id: VarInt,
    state_id: VarInt,
    slot: i16,
    button: u8,
    mode: VarInt,
    predicted: RemainingBytes,
});
packet!(ServerboundContainerClose = sb::CONTAINER_CLOSE; { container_id: VarInt });
packet!(ContainerSetContent = cb::CONTAINER_SET_CONTENT; {
    container_id: VarInt,
    state_id: VarInt,
    items: Vec<ItemStack>,
    carried: ItemStack,
});
packet!(ContainerSetSlot = cb::CONTAINER_SET_SLOT; { container_id: VarInt, state_id: VarInt, slot: i16, item: ItemStack });
packet!(ContainerSetData = cb::CONTAINER_SET_DATA; { container_id: VarInt, property: i16, value: i16 });
packet!(OpenScreen = cb::OPEN_SCREEN; { container_id: VarInt, menu_type: VarInt, title: Nbt });
packet!(ClientboundContainerClose = cb::CONTAINER_CLOSE; { container_id: VarInt });

/// A position with full precision (three doubles).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3(pub f64, pub f64, pub f64);

impl Encode for Vec3 {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.encode(out);
        self.2.encode(out);
    }
}

impl Decode for Vec3 {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self(f64::decode(r)?, f64::decode(r)?, f64::decode(r)?))
    }
}

packet!(LightUpdate = cb::LIGHT_UPDATE; { x: VarInt, z: VarInt, light: LightData });
packet!(SetHeldSlot = cb::SET_HELD_SLOT; { slot: VarInt });
packet!(Animate = cb::ANIMATE; {entity_id: VarInt, action: u8});
pub mod animation {
    pub const CRITICAL_HIT: u8 = 4;
}
packet!(SetExperience = cb::SET_EXPERIENCE; {progress: f32, level: VarInt, total: VarInt});
packet!(PlaceRecipe = sb::PLACE_RECIPE; {container_id: VarInt, recipe: VarInt, max_items: bool});
packet!(SetHealth = cb::SET_HEALTH; { health: f32, food: VarInt, saturation: f32 });
packet!(Respawn = cb::RESPAWN; { spawn: SpawnInfo, data_to_keep: u8 });
packet!(PlayerCombatKill = cb::PLAYER_COMBAT_KILL; { player_id: VarInt, message: Nbt });
packet!(ChangeDifficulty = cb::CHANGE_DIFFICULTY; { difficulty: VarInt, locked: bool });
packet!(SetEntityMotion = cb::SET_ENTITY_MOTION; { entity_id: VarInt, velocity: LpVec3 });
// Damage taken by an entity: plays the hurt animation and sound. Entity ids of the cause and
// the direct source are sent plus one (zero for none).
packet!(DamageEvent = cb::DAMAGE_EVENT; {
    entity_id: VarInt,
    source_type: VarInt,
    cause: VarInt,
    direct: VarInt,
    source_position: Option<Vec3>,
});
packet!(Interact = sb::INTERACT; { entity_id: VarInt, hand: VarInt, location: Vec3, secondary: bool });
packet!(Attack = sb::ATTACK; { entity_id: VarInt });
packet!(ClientCommand = sb::CLIENT_COMMAND; { action: VarInt });

/// Client command actions.
pub mod client_command {
    pub const PERFORM_RESPAWN: i32 = 0;
}

// A sound at a position. The sound is a `minecraft:sound_event` registry id plus one (zero
// would introduce an inline definition); coordinates are in eighths of a block.
packet!(SoundAt = cb::SOUND; {
    sound: VarInt,
    source: VarInt,
    x: i32,
    y: i32,
    z: i32,
    volume: f32,
    pitch: f32,
    seed: i64,
});

/// Sound categories (`SoundSource` order).
pub mod sound_source {
    pub const BLOCKS: i32 = 4;
    pub const HOSTILE: i32 = 5;
    pub const NEUTRAL: i32 = 6;
    pub const PLAYERS: i32 = 7;
}

packet!(LevelEvent = cb::LEVEL_EVENT; { event: i32, pos: Position, data: i32, global: bool });

/// Level event ids.
pub mod level_event {
    /// A block was destroyed: particles and break sound; the data is the block state id.
    pub const BLOCK_DESTROYED: i32 = 2001;
}
