//! Concurrent chunk storage without a global lock.
//!
//! Chunks live in 64 independently locked shards; each chunk has its own `RwLock`, so threads
//! working on different chunks never contend, and a shard lock is only held for map lookups.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::chunk::{Chunk, ChunkPos};

const SHARDS: usize = 64;

type Shard = RwLock<HashMap<ChunkPos, Arc<ChunkEntry>>>;

/// A loaded chunk with its own lock and change tracking.
#[derive(Debug)]
pub struct ChunkEntry {
    chunk: RwLock<Chunk>,
    pub(crate) lighting: RwLock<crate::light::LightCache>,
    dirty: AtomicBool,
    /// Incremented on every modification; used for consistent snapshots while saving.
    version: AtomicU64,
}

impl ChunkEntry {
    pub fn new(chunk: Chunk, dirty: bool) -> Self {
        Self {
            lighting: RwLock::new(crate::light::LightCache::new(&chunk)),
            chunk: RwLock::new(chunk),
            dirty: AtomicBool::new(dirty),
            version: AtomicU64::new(0),
        }
    }

    pub fn read(&self) -> RwLockReadGuard<'_, Chunk> {
        self.chunk.read()
    }

    /// Write access; marks the chunk dirty.
    pub fn write(&self) -> RwLockWriteGuard<'_, Chunk> {
        let chunk = self.chunk.write();
        self.mark_changed();
        chunk
    }

    /// Compare and edit under the same lock. A failed comparison or a no-op
    /// must not force another save of the entire column.
    pub(crate) fn update<R>(&self, edit: impl FnOnce(&mut Chunk) -> (R, bool)) -> R {
        let mut chunk = self.chunk.write();
        let (result, changed) = edit(&mut chunk);
        if changed {
            self.mark_changed();
        }
        result
    }

    fn mark_changed(&self) {
        self.dirty.store(true, Ordering::Release);
        self.version.fetch_add(1, Ordering::AcqRel);
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Clears the dirty flag if nothing changed since `version` was observed.
    pub fn mark_saved(&self, version: u64) {
        // Exclude writers between the version check and clearing dirty. The
        // corresponding version bump happens while holding the write lock.
        let _guard = self.read();
        if self.version.load(Ordering::Acquire) == version {
            self.dirty.store(false, Ordering::Release);
        }
    }
}

/// Sharded map of loaded chunks.
#[derive(Debug)]
pub struct ChunkStore {
    shards: Box<[Shard]>,
}

impl Default for ChunkStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkStore {
    pub fn new() -> Self {
        Self {
            shards: (0..SHARDS).map(|_| RwLock::new(HashMap::new())).collect(),
        }
    }

    fn shard(&self, pos: ChunkPos) -> &Shard {
        let h = (pos.x as u32).wrapping_mul(0x9e37_79b1) ^ (pos.z as u32).wrapping_mul(0x85eb_ca6b);
        &self.shards[(h >> 26) as usize % SHARDS]
    }

    pub fn get(&self, pos: ChunkPos) -> Option<Arc<ChunkEntry>> {
        self.shard(pos).read().get(&pos).cloned()
    }

    /// Inserts a chunk unless one is already present; returns the stored entry either way.
    pub fn insert(&self, entry: ChunkEntry) -> Arc<ChunkEntry> {
        let pos = entry.read().pos;
        self.shard(pos)
            .write()
            .entry(pos)
            .or_insert_with(|| Arc::new(entry))
            .clone()
    }

    pub fn remove(&self, pos: ChunkPos) -> Option<Arc<ChunkEntry>> {
        self.shard(pos).write().remove(&pos)
    }

    /// Removes a chunk only if it is saved and nobody else holds a reference to it. The check
    /// runs under the shard's write lock, so no thread can obtain the entry concurrently and
    /// modify it after it was removed (which would lose that modification).
    pub fn remove_if_idle(&self, pos: ChunkPos) -> bool {
        let mut shard = self.shard(pos).write();
        match shard.get(&pos) {
            Some(e) if Arc::strong_count(e) == 1 && !e.is_dirty() => {
                shard.remove(&pos);
                true
            }
            _ => false,
        }
    }

    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| s.read().len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Snapshot of all loaded positions and entries.
    pub fn entries(&self) -> Vec<(ChunkPos, Arc<ChunkEntry>)> {
        self.shards
            .iter()
            .flat_map(|s| {
                s.read()
                    .iter()
                    .map(|(p, e)| (*p, e.clone()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_data::default_state;

    #[test]
    fn concurrent_writers_on_distinct_chunks() {
        let store = Arc::new(ChunkStore::new());
        for x in 0..32 {
            store.insert(ChunkEntry::new(
                Chunk::empty(ChunkPos::new(x, 0), -64, 384, 0),
                false,
            ));
        }
        let stone = default_state("minecraft:stone");
        std::thread::scope(|s| {
            for t in 0..8 {
                let store = store.clone();
                s.spawn(move || {
                    for x in (t..32).step_by(8) {
                        let e = store.get(ChunkPos::new(x, 0)).expect("loaded");
                        for y in 0..64 {
                            e.write().set_block(0, y, 0, stone);
                        }
                    }
                });
            }
        });
        for x in 0..32 {
            let e = store.get(ChunkPos::new(x, 0)).expect("loaded");
            assert!(e.is_dirty());
            assert_eq!(e.read().block(0, 63, 0), stone);
        }
    }

    #[test]
    fn mark_saved_respects_concurrent_changes() {
        let e = ChunkEntry::new(Chunk::empty(ChunkPos::new(0, 0), -64, 384, 0), true);
        let v = e.version();
        e.write()
            .set_block(0, 0, 0, default_state("minecraft:stone"));
        e.mark_saved(v);
        assert!(
            e.is_dirty(),
            "a change after the snapshot keeps the chunk dirty"
        );
        e.mark_saved(e.version());
        assert!(!e.is_dirty());
    }

    #[test]
    fn waiting_writer_cannot_publish_its_version_before_the_edit() {
        let e = ChunkEntry::new(Chunk::empty(ChunkPos::default(), -64, 384, 0), true);
        std::thread::scope(|s| {
            let snapshot = e.read();
            let v = e.version();
            let writer = s.spawn(|| {
                e.write()
                    .set_block(0, 0, 0, default_state("minecraft:stone"));
            });
            // The snapshot is consistent for the entire read guard.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while e.chunk.try_read().is_some() {
                assert!(std::time::Instant::now() < deadline, "writer never queued");
                std::thread::yield_now();
            }
            assert_eq!(v, e.version());
            assert_eq!(snapshot.block(0, 0, 0), vanadite_data::BlockState::AIR);
            drop(snapshot);
            writer.join().expect("writer");
            e.mark_saved(v);
            assert!(e.is_dirty());
        });
    }
}
