//! Version-specific Minecraft data for Vanadite.
//!
//! Everything in this crate is generated at build time from the output of Mojang's official data
//! generator (`cargo xtask extract-data`). Code in other crates must go through this API instead of
//! hard-coding ids, so that updating to a new Minecraft version is mostly a matter of re-running the
//! extraction and fixing the compile errors it causes.

#![allow(clippy::unreadable_literal)]

#[allow(clippy::type_complexity)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/generated.rs"));
}

pub mod gameplay;
pub use generated::packets;
pub use generated::{GAME_VERSION, PROTOCOL_VERSION, WORLD_VERSION};

use generated::{
    BLOCKS, BLOCKS_BY_NAME, DIMENSION_TYPES, PROPERTY_PAIRS, STATE_PROPERTY_REFS, STATES,
    STATIC_REGISTRIES, SYNCHRONIZED_REGISTRIES, TAGS,
};

/// A global block state id as used on the wire and in chunk palettes of this game version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct BlockState(pub u32);

/// Static information about one block type.
#[derive(Debug)]
pub struct BlockInfo {
    pub name: &'static str,
    pub default_state: BlockState,
    pub first_state: u32,
    pub state_count: u32,
    pub is_air: bool,
}

/// Fluid contained in a block state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fluid {
    None,
    Water,
    Lava,
}

impl BlockState {
    pub const AIR: BlockState = BlockState(0);

    /// Total number of block states in this game version.
    pub fn count() -> u32 {
        STATES.len() as u32
    }

    pub fn is_valid(self) -> bool {
        (self.0 as usize) < STATES.len()
    }

    /// The block this state belongs to. Invalid ids resolve to air.
    pub fn block(self) -> &'static BlockInfo {
        let row = STATES.get(self.0 as usize).map(|r| r.0).unwrap_or(0);
        &BLOCKS[row as usize]
    }

    pub fn is_air(self) -> bool {
        self.block().is_air
    }

    pub fn fluid(self) -> Fluid {
        match STATES.get(self.0 as usize).map(|r| r.3) {
            Some(1) => Fluid::Water,
            Some(2) => Fluid::Lava,
            _ => Fluid::None,
        }
    }

    /// Property name/value pairs in declaration order.
    pub fn properties(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        let (start, len) = STATES
            .get(self.0 as usize)
            .map(|r| (r.1 as usize, r.2 as usize))
            .unwrap_or((0, 0));
        STATE_PROPERTY_REFS[start..start + len]
            .iter()
            .map(|&i| PROPERTY_PAIRS[i as usize])
    }

    /// Value of one property, e.g. `get("axis")` on a log.
    pub fn get(self, key: &str) -> Option<&'static str> {
        self.properties().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// Whether the state has a property.
    pub fn has(self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// The same block with one property changed; unchanged if the block has no such property
    /// or the value is not allowed.
    pub fn with(self, key: &str, value: &str) -> BlockState {
        if self.get(key).is_none_or(|v| v == value) {
            return self;
        }
        let block = self.block();
        let current: Vec<_> = self.properties().collect();
        (block.first_state..block.first_state + block.state_count)
            .map(BlockState)
            .find(|s| {
                s.properties()
                    .zip(current.iter())
                    .all(|((k, v), (ck, cv))| {
                        k == *ck && if k == key { v == value } else { v == *cv }
                    })
            })
            .unwrap_or(self)
    }

    /// Canonical, version-independent text form, e.g. `minecraft:oak_log[axis=y]`.
    pub fn to_canonical_string(self) -> String {
        let block = self.block();
        let mut s = block.name.to_owned();
        let mut first = true;
        for (k, v) in self.properties() {
            s.push(if first { '[' } else { ',' });
            first = false;
            s.push_str(k);
            s.push('=');
            s.push_str(v);
        }
        if !first {
            s.push(']');
        }
        s
    }

    /// Parses the canonical text form. Unknown properties are ignored; missing ones keep the
    /// block's default value. Returns `None` for unknown blocks.
    pub fn from_canonical_string(text: &str) -> Option<BlockState> {
        let (name, props) = match text.find('[') {
            Some(i) => (&text[..i], text[i + 1..].strip_suffix(']')?),
            None => (text, ""),
        };
        let block = block_by_name(name)?;
        if props.is_empty() {
            return Some(block.default_state);
        }
        let wanted: Vec<(&str, &str)> =
            props.split(',').filter_map(|p| p.split_once('=')).collect();
        let default_props: Vec<_> = block.default_state.properties().collect();
        let target: Vec<(&str, &str)> = default_props
            .iter()
            .map(|&(k, v)| {
                (
                    k,
                    wanted
                        .iter()
                        .find(|(wk, _)| *wk == k)
                        .map(|&(_, wv)| wv)
                        .unwrap_or(v),
                )
            })
            .collect();
        (block.first_state..block.first_state + block.state_count)
            .map(BlockState)
            .find(|s| {
                s.properties()
                    .zip(target.iter())
                    .all(|((k, v), (tk, tv))| k == *tk && v == *tv)
            })
    }
}

/// Looks up a block by its namespaced name, e.g. `minecraft:stone`.
pub fn block_by_name(name: &str) -> Option<&'static BlockInfo> {
    BLOCKS_BY_NAME
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|i| &BLOCKS[BLOCKS_BY_NAME[i].1 as usize])
}

/// Default state of a block that is known to exist in every supported version.
///
/// # Panics
/// Panics if the block does not exist, which indicates a broken data extraction.
pub fn default_state(name: &str) -> BlockState {
    match block_by_name(name) {
        Some(b) => b.default_state,
        None => panic!("block {name} missing from generated data"),
    }
}

/// Entries of a built-in registry such as `minecraft:item`, indexed by protocol id.
pub fn static_registry(name: &str) -> Option<&'static [&'static str]> {
    STATIC_REGISTRIES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, e)| *e)
}

/// Default maximum stack size of an item (by `minecraft:item` id); `None` for unknown ids.
pub fn item_max_stack(item: i32) -> Option<u8> {
    usize::try_from(item)
        .ok()
        .and_then(|i| generated::ITEM_MAX_STACK.get(i).copied())
}

/// Protocol id of an entry in a built-in registry.
pub fn static_registry_id(registry: &str, entry: &str) -> Option<u32> {
    static_registry(registry)?
        .iter()
        .position(|e| *e == entry)
        .map(|i| i as u32)
}

/// Data-driven registries the server synchronizes during configuration, in send order.
/// Entry ids are their index in the slice.
pub fn synchronized_registries() -> &'static [(&'static str, &'static [&'static str])] {
    SYNCHRONIZED_REGISTRIES
}

/// Id of an entry in a synchronized registry (as assigned by the order Vanadite sends them in).
pub fn synchronized_registry_id(registry: &str, entry: &str) -> Option<u32> {
    let entries = SYNCHRONIZED_REGISTRIES
        .iter()
        .find(|(n, _)| *n == registry)?
        .1;
    entries.iter().position(|e| *e == entry).map(|i| i as u32)
}

/// Tags of one registry: tag name and resolved numeric ids.
pub type RegistryTagList = &'static [(&'static str, &'static [u32])];

/// All tags, grouped by registry, with resolved numeric ids.
pub fn tags() -> &'static [(&'static str, RegistryTagList)] {
    TAGS
}

/// Height information of a dimension type.
#[derive(Debug)]
pub struct DimensionTypeInfo {
    pub name: &'static str,
    pub min_y: i32,
    pub height: i32,
    pub has_skylight: bool,
}

pub fn dimension_type(name: &str) -> Option<&'static DimensionTypeInfo> {
    DIMENSION_TYPES.iter().find(|d| d.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn air_is_state_zero() {
        assert_eq!(BlockState(0).block().name, "minecraft:air");
        assert!(BlockState::AIR.is_air());
    }

    #[test]
    fn canonical_round_trip_for_every_state() {
        for id in 0..BlockState::count() {
            let state = BlockState(id);
            let text = state.to_canonical_string();
            assert_eq!(
                BlockState::from_canonical_string(&text),
                Some(state),
                "{text}"
            );
        }
    }

    #[test]
    fn fluids_are_detected() {
        assert_eq!(default_state("minecraft:water").fluid(), Fluid::Water);
        assert_eq!(default_state("minecraft:lava").fluid(), Fluid::Lava);
        assert_eq!(default_state("minecraft:stone").fluid(), Fluid::None);
        let waterlogged =
            BlockState::from_canonical_string("minecraft:oak_slab[type=bottom,waterlogged=true]");
        assert_eq!(waterlogged.map(BlockState::fluid), Some(Fluid::Water));
    }

    #[test]
    fn registries_are_present() {
        assert!(static_registry_id("minecraft:item", "minecraft:stone").is_some());
        assert!(synchronized_registry_id("minecraft:worldgen/biome", "minecraft:plains").is_some());
        assert!(
            synchronized_registry_id("minecraft:dimension_type", "minecraft:overworld").is_some()
        );
        let overworld = dimension_type("minecraft:overworld").expect("overworld");
        assert!(overworld.height > 0 && overworld.height % 16 == 0);
    }

    #[test]
    fn item_stack_sizes_come_from_the_generator() {
        let id = |n| static_registry_id("minecraft:item", n).expect("item") as i32;
        assert_eq!(item_max_stack(id("minecraft:stone")), Some(64));
        assert_eq!(item_max_stack(id("minecraft:ender_pearl")), Some(16));
        assert_eq!(item_max_stack(id("minecraft:elytra")), Some(1));
        assert_eq!(item_max_stack(-1), None);
    }

    #[test]
    fn join_packets_exist() {
        // Compile-time existence is the real check; this documents the dependency.
        let ids = [
            packets::play::clientbound::LOGIN,
            packets::play::clientbound::LEVEL_CHUNK_WITH_LIGHT,
        ];
        assert!(ids.iter().all(|&i| i >= 0));
    }
}

/// The overworld noise generator definition (noise settings, density functions, noises, material
/// rules and biome parameter points) as JSON, generated by `cargo xtask extract-data` into
/// `data/generated/worldgen.json`.
pub mod worldgen {
    pub static SOURCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/generated/worldgen.json"
    ));
}
