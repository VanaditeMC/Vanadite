//! World model of Vanadite: chunks, paletted containers, generation, concurrent chunk storage
//! and the region scheduler. This crate is independent of the network protocol and of any
//! on-disk format; persistence plugs in through [`ChunkStorage`].

pub mod chunk;
pub mod generator;
pub mod light;
pub mod overworld;
pub mod palette;
pub mod region;
pub mod store;
pub mod vanilla;

use std::io;
use std::sync::Arc;

use vanadite_data::BlockState;

pub use chunk::{BlockEntity, BlockPos, Chunk, ChunkPos, Section};
pub use generator::{FlatGenerator, Geometry, TerrainGenerator, WorldGenerator};
pub use overworld::OverworldGenerator;
pub use store::{ChunkEntry, ChunkStore};

/// Number of biomes in the synchronized biome registry (determines direct palette width).
pub fn biome_count() -> u32 {
    vanadite_data::synchronized_registries()
        .iter()
        .find(|(name, _)| *name == "minecraft:worldgen/biome")
        .map_or(1, |(_, entries)| entries.len() as u32)
}

/// Persistent chunk storage (implemented by the VWF crate).
pub trait ChunkStorage: Send + Sync {
    fn load(&self, pos: ChunkPos) -> io::Result<Option<Chunk>>;
    /// Persists a batch of chunks atomically per region file.
    fn save(&self, chunks: &[Chunk]) -> io::Result<()>;
    /// Flushes everything to stable storage.
    fn flush(&self) -> io::Result<()>;
}

/// Storage that keeps nothing (for tests and throwaway worlds).
#[derive(Debug, Default)]
pub struct NoStorage;

impl ChunkStorage for NoStorage {
    fn load(&self, _pos: ChunkPos) -> io::Result<Option<Chunk>> {
        Ok(None)
    }

    fn save(&self, _chunks: &[Chunk]) -> io::Result<()> {
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

/// One dimension: loaded chunks, their generator and their storage.
pub struct World {
    pub name: String,
    pub geometry: Geometry,
    chunks: ChunkStore,
    generator: Box<dyn WorldGenerator>,
    storage: Box<dyn ChunkStorage>,
    /// An emergency save must not race an older autosave to disk.
    save_guard: parking_lot::Mutex<()>,
    pending_light: light::PendingLight,
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("name", &self.name)
            .field("loaded", &self.chunks.len())
            .finish()
    }
}

/// Which dirty chunks a save pass writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveScope {
    /// Every dirty chunk (autosave, shutdown).
    All,
    /// Only dirty chunks that are being unloaded.
    Unloading,
}

/// Captured between ticks. Entries stay pinned until the writer confirms their versions.
#[derive(Debug)]
pub struct SaveSnapshot {
    chunks: Vec<Chunk>,
    versions: Vec<(Arc<ChunkEntry>, u64)>,
    unload: Vec<ChunkPos>,
}

/// Result of a save pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SaveStats {
    pub saved: usize,
    pub unloaded: usize,
}

impl World {
    pub fn new(
        name: impl Into<String>,
        geometry: Geometry,
        generator: Box<dyn WorldGenerator>,
        storage: Box<dyn ChunkStorage>,
    ) -> Self {
        Self {
            name: name.into(),
            geometry,
            chunks: ChunkStore::new(),
            generator,
            storage,
            save_guard: parking_lot::Mutex::new(()),
            pending_light: light::PendingLight::default(),
        }
    }

    pub fn chunks(&self) -> &ChunkStore {
        &self.chunks
    }

    pub fn generator(&self) -> &dyn WorldGenerator {
        self.generator.as_ref()
    }

    pub fn loaded_chunk(&self, pos: ChunkPos) -> Option<Arc<ChunkEntry>> {
        self.chunks.get(pos)
    }

    /// Loads or generates every missing chunk in parallel on `pool` and returns the entries in
    /// input order. Storage errors are returned; corrupt or unreadable chunks are never silently
    /// replaced by freshly generated terrain.
    pub fn ensure_chunks(
        &self,
        pool: &rayon::ThreadPool,
        positions: &[ChunkPos],
    ) -> io::Result<Vec<Arc<ChunkEntry>>> {
        use rayon::prelude::*;
        pool.install(|| {
            positions
                .par_iter()
                .map(|&pos| self.load_or_generate(pos))
                .collect()
        })
    }

    /// Returns a loaded chunk, loading it from storage or generating it on the calling thread.
    pub fn load_or_generate(&self, pos: ChunkPos) -> io::Result<Arc<ChunkEntry>> {
        if let Some(e) = self.chunks.get(pos) {
            return Ok(e);
        }
        let entry = match self.storage.load(pos)? {
            Some(chunk) => ChunkEntry::new(chunk, false),
            // A newly generated chunk is dirty so that it gets persisted.
            None => ChunkEntry::new(self.generator.generate(pos), true),
        };
        let entry = self.chunks.insert(entry);
        self.pending_light.border(pos);
        Ok(entry)
    }

    /// Block entity at a position, if its chunk is loaded and it has one.
    pub fn block_entity(&self, pos: BlockPos) -> Option<BlockEntity> {
        self.chunks
            .get(pos.chunk())?
            .read()
            .block_entities
            .get(&(pos.x, pos.y, pos.z))
            .cloned()
    }

    /// Stores or removes a block entity; returns false if the chunk is not loaded.
    pub fn set_block_entity(&self, pos: BlockPos, entity: Option<BlockEntity>) -> bool {
        let Some(entry) = self.chunks.get(pos.chunk()) else {
            return false;
        };
        let key = (pos.x, pos.y, pos.z);
        entry.update(|chunk| {
            if chunk.block_entities.get(&key) == entity.as_ref() {
                return (true, false);
            }
            match entity {
                Some(e) => chunk.block_entities.insert(key, e),
                None => chunk.block_entities.remove(&key),
            };
            (true, true)
        })
    }

    /// Block at a position, or `None` if its chunk is not loaded.
    pub fn block(&self, pos: BlockPos) -> Option<BlockState> {
        self.chunks
            .get(pos.chunk())
            .map(|e| e.read().block(pos.x, pos.y, pos.z))
    }

    /// Sets a block in a loaded chunk; returns the previous state, or `None` if the chunk is not
    /// loaded or `y` is outside the world.
    pub fn set_block(&self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        self.edit_block(pos, None, state)
    }

    /// Changes a block only if it still has the expected state. Exactly one
    /// successful change can grant loot when two regions mine the same block.
    pub fn replace_block(&self, pos: BlockPos, expected: BlockState, state: BlockState) -> bool {
        expected != state && self.edit_block(pos, Some(expected), state).is_some()
    }

    fn edit_block(
        &self,
        pos: BlockPos,
        expected: Option<BlockState>,
        state: BlockState,
    ) -> Option<BlockState> {
        let entry = self.chunks.get(pos.chunk())?;
        if pos.y < self.geometry.min_y || pos.y >= self.geometry.min_y + self.geometry.height {
            return None;
        }
        let previous = entry.update(|chunk| {
            let old = chunk.block(pos.x, pos.y, pos.z);
            if expected.is_some_and(|s| s != old) {
                return (None, false);
            }
            if old == state {
                return (Some(old), false);
            }
            let result = chunk.set_block(pos.x, pos.y, pos.z, state);
            (result, result.is_some())
        })?;
        if previous != state && light::properties_changed(previous, state) {
            self.pending_light.rebuild(pos.chunk());
        }
        Some(previous)
    }

    /// Saves dirty chunks and unloads the chunks for which `keep` returns false. With
    /// [`SaveScope::Unloading`] only chunks that are about to be unloaded are written.
    pub fn save(&self, scope: SaveScope, keep: impl Fn(ChunkPos) -> bool) -> io::Result<SaveStats> {
        let _guard = self.save_guard.lock();
        self.commit_snapshot(self.snapshot(scope, keep), |chunks| {
            if !chunks.is_empty() {
                self.storage.save(chunks)?;
                self.storage.flush()?;
            }
            Ok(())
        })
    }

    pub fn snapshot(&self, scope: SaveScope, keep: impl Fn(ChunkPos) -> bool) -> SaveSnapshot {
        let mut snapshots = Vec::new();
        let mut versions = Vec::new();
        let mut unload = Vec::new();
        for (pos, entry) in self.chunks.entries() {
            let kept = keep(pos);
            if entry.is_dirty() && (scope == SaveScope::All || !kept) {
                let chunk = entry.read();
                let v = entry.version();
                snapshots.push(chunk.clone());
                versions.push((entry.clone(), v));
            }
            if !kept {
                unload.push(pos);
            }
        }
        SaveSnapshot {
            chunks: snapshots,
            versions,
            unload,
        }
    }

    /// The caller serialises writes. Only acknowledge the exact versions written.
    pub fn commit_snapshot(
        &self,
        batch: SaveSnapshot,
        write: impl FnOnce(&[Chunk]) -> io::Result<()>,
    ) -> io::Result<SaveStats> {
        let SaveSnapshot {
            chunks: snapshots,
            versions,
            unload,
        } = batch;
        write(&snapshots)?;
        for (entry, v) in versions {
            entry.mark_saved(v);
        }
        // Only clean, unreferenced chunks are dropped; a chunk modified after the snapshot stays
        // loaded and is written by the next pass.
        let unloaded = unload
            .into_iter()
            .filter(|&pos| {
                let removed = self.chunks.remove_if_idle(pos);
                if removed {
                    self.pending_light.border(pos);
                }
                removed
            })
            .count();
        Ok(SaveStats {
            saved: snapshots.len(),
            unloaded,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemStorage(Mutex<HashMap<ChunkPos, Chunk>>);

    impl ChunkStorage for Arc<MemStorage> {
        fn load(&self, pos: ChunkPos) -> io::Result<Option<Chunk>> {
            Ok(self.0.lock().get(&pos).cloned())
        }
        fn save(&self, chunks: &[Chunk]) -> io::Result<()> {
            let mut m = self.0.lock();
            for c in chunks {
                m.insert(c.pos, c.clone());
            }
            Ok(())
        }
        fn flush(&self) -> io::Result<()> {
            Ok(())
        }
    }

    fn geometry() -> Geometry {
        Geometry {
            min_y: -64,
            height: 384,
            sea_level: 63,
            biome: 0,
        }
    }

    #[test]
    fn parallel_generation_saves_and_reloads() {
        let storage = Arc::new(MemStorage::default());
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .expect("pool");
        let world = World::new(
            "overworld",
            geometry(),
            Box::new(TerrainGenerator::new(1, geometry())),
            Box::new(storage.clone()),
        );
        let positions: Vec<ChunkPos> = (-5..5)
            .flat_map(|x| (-5..5).map(move |z| ChunkPos::new(x, z)))
            .collect();
        world.ensure_chunks(&pool, &positions).expect("generate");
        assert_eq!(world.chunks().len(), 100);

        let glass = vanadite_data::default_state("minecraft:glass");
        assert!(world.set_block(BlockPos::new(3, 200, 3), glass).is_some());
        let stats = world.save(SaveScope::All, |_| false).expect("save");
        assert_eq!(stats.saved, 100);
        assert_eq!(world.chunks().len(), 0);

        let world2 = World::new(
            "overworld",
            geometry(),
            Box::new(FlatGenerator::new(geometry())),
            Box::new(storage.clone()),
        );
        world2
            .ensure_chunks(&pool, &[ChunkPos::new(0, 0)])
            .expect("load");
        assert_eq!(
            world2.block(BlockPos::new(3, 200, 3)),
            Some(glass),
            "stored chunk wins over generator"
        );
    }

    #[test]
    fn set_block_outside_world_is_rejected() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("pool");
        let world = World::new(
            "w",
            geometry(),
            Box::new(FlatGenerator::new(geometry())),
            Box::new(NoStorage),
        );
        world
            .ensure_chunks(&pool, &[ChunkPos::new(0, 0)])
            .expect("gen");
        assert_eq!(
            world.set_block(BlockPos::new(0, 320, 0), BlockState::AIR),
            None
        );
        assert_eq!(
            world.set_block(BlockPos::new(0, -65, 0), BlockState::AIR),
            None
        );
        assert_eq!(
            world.set_block(BlockPos::new(99, 0, 0), BlockState::AIR),
            None,
            "not loaded"
        );
    }

    #[test]
    fn only_one_concurrent_miner_can_replace_the_block() {
        let world = World::new(
            "w",
            geometry(),
            Box::new(FlatGenerator::new(geometry())),
            Box::new(NoStorage),
        );
        let pos = BlockPos::new(-1, 0, 0);
        let entry = world.load_or_generate(pos.chunk()).expect("chunk");
        let stone = vanadite_data::default_state("minecraft:stone");
        world.set_block(pos, stone);
        let version = entry.version();
        let gate = std::sync::Barrier::new(8);
        let wins = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        gate.wait();
                        world.replace_block(pos, stone, BlockState::AIR)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| usize::from(w.join().expect("miner")))
                .sum::<usize>()
        });
        assert_eq!(wins, 1);
        assert_eq!(entry.version(), version + 1);
        assert_eq!(world.block(pos), Some(BlockState::AIR));
    }
}
