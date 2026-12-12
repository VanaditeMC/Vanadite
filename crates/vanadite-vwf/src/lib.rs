//! Vanadite World Format (VWF, `.vnd`): Vanadite's default on-disk world format.
//!
//! Directory layout of a world:
//!
//! ```text
//! <world>/
//!   session.lock                       exclusive OS lock while a server uses the world
//!   level.vnd                          world metadata record
//!   players/<uuid>.vnd                 player records
//!   dimensions/<namespace>/<path>/region/r.<x>.<z>.vnd
//! ```
//!
//! The format specification lives in `docs/vwf/SPEC.md`.

pub mod chunk_codec;
pub mod record;
pub mod region;

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use vanadite_world::{Chunk, ChunkPos, ChunkStorage};

use crate::record::{FieldReader, Fields, read_record, write_record};
use crate::region::{RegionFile, chunk_index};

#[derive(Debug, thiserror::Error)]
pub enum VwfError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is damaged: {reason}")]
    Corrupt { path: PathBuf, reason: String },
    #[error("{path} uses unsupported format version {version}")]
    UnsupportedVersion { path: PathBuf, version: u16 },
    #[error("chunk {pos:?} in {path} cannot be decoded: {source}")]
    Chunk {
        path: PathBuf,
        pos: ChunkPos,
        source: chunk_codec::DecodeError,
    },
    #[error("the world at {0} is already in use by another process")]
    Locked(PathBuf),
    #[error("chunk data larger than 4 GiB")]
    TooLarge,
}

impl VwfError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

impl From<VwfError> for std::io::Error {
    fn from(e: VwfError) -> Self {
        match e {
            VwfError::Io { source, .. } => source,
            other => std::io::Error::new(std::io::ErrorKind::InvalidData, other),
        }
    }
}

/// World metadata stored in `level.vnd`.
#[derive(Debug, Clone, PartialEq)]
pub struct LevelData {
    pub name: String,
    pub seed: i64,
    pub generator: String,
    pub spawn: (i32, i32, i32),
    pub game_time: i64,
    /// Minecraft world version that last wrote the world.
    pub data_version: i32,
    /// Ticks of the overworld day clock (24000 per day). Version 2.
    pub day_time: i64,
    /// Whether the day clock advances. Version 2.
    pub daylight_cycle: bool,
}

const LEVEL_KIND: [u8; 4] = *b"LEVL";
const LEVEL_VERSION: u16 = 2;
const PLAYER_KIND: [u8; 4] = *b"PLYR";
const PLAYER_VERSION: u16 = 2;

/// Per-player data stored in `players/<uuid>.vnd`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerData {
    pub name: String,
    pub dimension: String,
    pub pos: (f64, f64, f64),
    pub rotation: (f32, f32),
    pub game_mode: u8,
    pub selected_slot: u8,
    /// Inventory slots (menu numbering 0 to 45): slot, item name, count. Version 2.
    pub inventory: Vec<(u8, String, u8)>,
}

/// An open VWF world directory. Holds the session lock for its lifetime.
#[derive(Debug)]
pub struct VwfWorld {
    root: PathBuf,
    _lock: File,
}

impl VwfWorld {
    /// Opens (creating if necessary) a world directory and takes the exclusive session lock.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, VwfError> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(|e| VwfError::io(&root, e))?;
        let lock_path = root.join("session.lock");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| VwfError::io(&lock_path, e))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(VwfError::Locked(root)),
            Err(std::fs::TryLockError::Error(e)) => return Err(VwfError::io(&lock_path, e)),
        }
        Ok(Self { root, _lock: lock })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn load_level(&self) -> Result<Option<LevelData>, VwfError> {
        let path = self.root.join("level.vnd");
        let Some((version, payload)) = read_record(&path, LEVEL_KIND)? else {
            return Ok(None);
        };
        if !(1..=LEVEL_VERSION).contains(&version) {
            return Err(VwfError::UnsupportedVersion { path, version });
        }
        let mut r = FieldReader(&payload);
        let mut parse = || -> Option<LevelData> {
            Some(LevelData {
                name: r.str()?,
                seed: r.i64()?,
                generator: r.str()?,
                spawn: (r.i32()?, r.i32()?, r.i32()?),
                game_time: r.i64()?,
                data_version: r.i32()?,
                day_time: if version >= 2 { r.i64()? } else { 0 },
                daylight_cycle: if version >= 2 { r.u8()? != 0 } else { true },
            })
        };
        parse().map(Some).ok_or(VwfError::Corrupt {
            path,
            reason: "truncated level record".into(),
        })
    }

    pub fn save_level(&self, level: &LevelData) -> Result<(), VwfError> {
        let mut f = Fields::default();
        f.str(&level.name).i64(level.seed).str(&level.generator);
        f.i32(level.spawn.0)
            .i32(level.spawn.1)
            .i32(level.spawn.2)
            .i64(level.game_time)
            .i32(level.data_version)
            .i64(level.day_time)
            .u8(u8::from(level.daylight_cycle));
        write_record(
            &self.root.join("level.vnd"),
            LEVEL_KIND,
            LEVEL_VERSION,
            &f.0,
        )
    }

    fn player_path(&self, uuid: &str) -> PathBuf {
        self.root.join("players").join(format!("{uuid}.vnd"))
    }

    /// `uuid` must be the hyphenated UUID string.
    pub fn load_player(&self, uuid: &str) -> Result<Option<PlayerData>, VwfError> {
        let path = self.player_path(uuid);
        let Some((version, payload)) = read_record(&path, PLAYER_KIND)? else {
            return Ok(None);
        };
        if !(1..=PLAYER_VERSION).contains(&version) {
            return Err(VwfError::UnsupportedVersion { path, version });
        }
        let mut r = FieldReader(&payload);
        let mut parse = || -> Option<PlayerData> {
            Some(PlayerData {
                name: r.str()?,
                dimension: r.str()?,
                pos: (r.f64()?, r.f64()?, r.f64()?),
                rotation: (r.f32()?, r.f32()?),
                game_mode: r.u8()?,
                selected_slot: r.u8()?,
                inventory: if version >= 2 {
                    (0..r.u8()?)
                        .map(|_| Some((r.u8()?, r.str()?, r.u8()?)))
                        .collect::<Option<_>>()?
                } else {
                    Vec::new()
                },
            })
        };
        parse().map(Some).ok_or(VwfError::Corrupt {
            path,
            reason: "truncated player record".into(),
        })
    }

    pub fn save_player(&self, uuid: &str, p: &PlayerData) -> Result<(), VwfError> {
        let mut f = Fields::default();
        f.str(&p.name)
            .str(&p.dimension)
            .f64(p.pos.0)
            .f64(p.pos.1)
            .f64(p.pos.2);
        f.f32(p.rotation.0)
            .f32(p.rotation.1)
            .u8(p.game_mode)
            .u8(p.selected_slot)
            .u8(p.inventory.len().min(u8::MAX as usize) as u8);
        for (slot, item, count) in p.inventory.iter().take(u8::MAX as usize) {
            f.u8(*slot).str(item).u8(*count);
        }
        write_record(&self.player_path(uuid), PLAYER_KIND, PLAYER_VERSION, &f.0)
    }

    /// Hyphenated UUIDs and names of all saved players (unreadable records are skipped).
    pub fn saved_players(&self) -> Vec<(String, String)> {
        let Ok(dir) = std::fs::read_dir(self.root.join("players")) else {
            return Vec::new();
        };
        dir.filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            let uuid = name.strip_suffix(".vnd")?.to_string();
            let data = self.load_player(&uuid).ok()??;
            Some((uuid, data.name))
        })
        .collect()
    }

    /// Chunk storage for a dimension such as `minecraft:overworld`.
    pub fn dimension_storage(
        &self,
        dimension: &str,
        compression_level: Option<u32>,
    ) -> Result<VwfChunkStorage, VwfError> {
        let (ns, path) = dimension
            .split_once(':')
            .unwrap_or(("minecraft", dimension));
        let dir = self
            .root
            .join("dimensions")
            .join(ns)
            .join(path)
            .join("region");
        std::fs::create_dir_all(&dir).map_err(|e| VwfError::io(&dir, e))?;
        Ok(VwfChunkStorage {
            dir,
            compression_level,
            regions: Mutex::new(HashMap::new()),
        })
    }
}

/// A chunk blob with its index inside the region file.
type IndexedBlob = (usize, Vec<u8>);

/// A lazily opened region file shared between threads.
type SharedRegion = Arc<Mutex<Option<RegionFile>>>;

/// Chunk storage of one dimension. Region files are locked individually, so loads and saves in
/// different regions proceed in parallel.
#[derive(Debug)]
pub struct VwfChunkStorage {
    dir: PathBuf,
    compression_level: Option<u32>,
    regions: Mutex<HashMap<(i32, i32), SharedRegion>>,
}

impl VwfChunkStorage {
    fn region(&self, key: (i32, i32)) -> SharedRegion {
        let mut map = self.regions.lock();
        if map.len() > 256 && !map.contains_key(&key) {
            // Bound open handles: drop handles that no one is using right now.
            map.retain(|_, r| Arc::strong_count(r) > 1);
        }
        map.entry(key).or_default().clone()
    }

    fn load_chunk(&self, pos: ChunkPos) -> Result<Option<Chunk>, VwfError> {
        let key = pos.region();
        let region = self.region(key);
        let mut guard = region.lock();
        if guard.is_none() {
            *guard = RegionFile::open(&self.dir, key.0, key.1)?;
        }
        let Some(file) = guard.as_mut() else {
            return Ok(None);
        };
        let Some(blob) = file.read(chunk_index(pos.x, pos.z))? else {
            return Ok(None);
        };
        drop(guard);
        let path = RegionFile::path_for(&self.dir, key.0, key.1);
        let (chunk, report) =
            chunk_codec::decode_chunk(&blob, pos).map_err(|source| VwfError::Chunk {
                path: path.clone(),
                pos,
                source,
            })?;
        if !report.unknown_block_states.is_empty() || !report.unknown_biomes.is_empty() {
            tracing::warn!(
                ?pos,
                blocks = ?report.unknown_block_states,
                biomes = ?report.unknown_biomes,
                "chunk contains names unknown to this version; they were replaced by air/plains"
            );
        }
        Ok(Some(chunk))
    }

    fn save_chunks(&self, chunks: &[Chunk]) -> Result<(), VwfError> {
        use rayon::prelude::*;
        let encoded: Vec<(ChunkPos, Vec<u8>)> = chunks
            .par_iter()
            .map(|c| (c.pos, chunk_codec::encode_chunk(c, self.compression_level)))
            .collect();
        let mut by_region: HashMap<(i32, i32), Vec<IndexedBlob>> = HashMap::new();
        for (pos, blob) in encoded {
            by_region
                .entry(pos.region())
                .or_default()
                .push((chunk_index(pos.x, pos.z), blob));
        }
        let groups: Vec<_> = by_region.into_iter().collect();
        groups.into_par_iter().try_for_each(|(key, blobs)| {
            let region = self.region(key);
            let mut guard = region.lock();
            if guard.is_none() {
                *guard = Some(RegionFile::open_or_create(&self.dir, key.0, key.1)?);
            }
            match guard.as_mut() {
                Some(file) => file.write(&blobs),
                None => Ok(()),
            }
        })
    }
}

impl ChunkStorage for VwfChunkStorage {
    fn load(&self, pos: ChunkPos) -> std::io::Result<Option<Chunk>> {
        Ok(self.load_chunk(pos)?)
    }

    fn save(&self, chunks: &[Chunk]) -> std::io::Result<()> {
        Ok(self.save_chunks(chunks)?)
    }

    fn flush(&self) -> std::io::Result<()> {
        // Every region write is synced before it returns.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_world::{BlockPos, Geometry, TerrainGenerator, World, WorldGenerator};

    fn geometry() -> Geometry {
        Geometry {
            min_y: -64,
            height: 384,
            sea_level: 63,
            biome: 0,
        }
    }

    #[test]
    fn level_and_player_round_trip() {
        let dir = tempfile::tempdir().expect("tmp");
        let world = VwfWorld::open(dir.path()).expect("open");
        assert_eq!(world.load_level().expect("load"), None);
        let level = LevelData {
            name: "world".into(),
            seed: -42,
            generator: "terrain".into(),
            spawn: (1, 70, -3),
            game_time: 1000,
            data_version: vanadite_data::WORLD_VERSION,
            day_time: 13000,
            daylight_cycle: false,
        };
        world.save_level(&level).expect("save");
        assert_eq!(world.load_level().expect("load"), Some(level));
        let player = PlayerData {
            name: "Steve".into(),
            dimension: "minecraft:overworld".into(),
            pos: (0.5, 64.0, -10.25),
            rotation: (90.0, -12.5),
            game_mode: 1,
            selected_slot: 4,
            inventory: vec![
                (36, "minecraft:stone".into(), 64),
                (6, "minecraft:elytra".into(), 1),
            ],
        };
        let id = "069a79f4-44e9-4726-a5be-fca90e38aaf5";
        world.save_player(id, &player).expect("save");
        assert_eq!(world.load_player(id).expect("load"), Some(player));
    }

    #[test]
    fn second_open_of_the_same_world_is_refused() {
        let dir = tempfile::tempdir().expect("tmp");
        let _first = VwfWorld::open(dir.path()).expect("open");
        assert!(matches!(
            VwfWorld::open(dir.path()),
            Err(VwfError::Locked(_))
        ));
    }

    #[test]
    fn world_persists_across_restart() {
        let dir = tempfile::tempdir().expect("tmp");
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .expect("pool");
        let positions: Vec<ChunkPos> = (-40..40)
            .step_by(5)
            .flat_map(|x| (-3..3).map(move |z| ChunkPos::new(x, z)))
            .collect();
        let diamond = vanadite_data::default_state("minecraft:diamond_block");
        {
            let vwf = VwfWorld::open(dir.path()).expect("open");
            let storage = vwf
                .dimension_storage("minecraft:overworld", Some(4))
                .expect("storage");
            let world = World::new(
                "overworld",
                geometry(),
                Box::new(TerrainGenerator::new(5, geometry())),
                Box::new(storage),
            );
            world.ensure_chunks(&pool, &positions).expect("generate");
            world
                .set_block(BlockPos::new(-40 * 16, 100, 0), diamond)
                .expect("loaded");
            assert_eq!(
                world
                    .save(vanadite_world::SaveScope::All, |_| true)
                    .expect("save")
                    .saved,
                positions.len()
            );
        }
        let vwf = VwfWorld::open(dir.path()).expect("reopen");
        let storage = vwf
            .dimension_storage("minecraft:overworld", Some(4))
            .expect("storage");
        let world = World::new(
            "overworld",
            geometry(),
            Box::new(TerrainGenerator::new(5, geometry())),
            Box::new(storage),
        );
        world.ensure_chunks(&pool, &positions).expect("load");
        assert_eq!(world.block(BlockPos::new(-40 * 16, 100, 0)), Some(diamond));
        let expected = TerrainGenerator::new(5, geometry()).generate(ChunkPos::new(10, 2));
        assert_eq!(
            *world
                .loaded_chunk(ChunkPos::new(10, 2))
                .expect("loaded")
                .read(),
            expected
        );
    }
}
