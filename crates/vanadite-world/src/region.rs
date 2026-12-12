//! Region-based tick scheduling.
//!
//! The world is divided into fixed square *tiles* of chunks. Every tick the scheduler takes the
//! tiles that contain active things (players today, later entities and block ticks), merges tiles
//! that are close enough to interact into *regions* (union-find over neighbouring tiles), and
//! ticks the regions in parallel on a worker pool. Regions therefore merge when players approach
//! each other and split again when they move apart — the grouping is recomputed every tick, so
//! there is no stale region state to migrate.
//!
//! Regions never share mutable state during the parallel phase: a region task only mutates what
//! belongs to its own tiles and records everything else (effects on other regions, broadcasts)
//! in its returned outbox. Outboxes are applied sequentially afterwards in a deterministic
//! order (region order is sorted by smallest tile), which is what keeps ticks consistent and
//! free of item duplication across region borders. See `docs/adr/0003-region-threading.md`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::chunk::ChunkPos;

/// Tile coordinates (tile = `tile_size` × `tile_size` chunks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TilePos {
    pub x: i32,
    pub z: i32,
}

/// Scheduler configuration.
#[derive(Debug, Clone, Copy)]
pub struct RegionConfig {
    /// Edge length of a tile in chunks.
    pub tile_size: i32,
    /// Tiles whose Chebyshev distance is at most this many tiles are merged into one region.
    pub merge_radius: i32,
}

impl Default for RegionConfig {
    fn default() -> Self {
        Self {
            tile_size: 8,
            merge_radius: 1,
        }
    }
}

impl RegionConfig {
    pub fn tile_of(&self, chunk: ChunkPos) -> TilePos {
        TilePos {
            x: chunk.x.div_euclid(self.tile_size),
            z: chunk.z.div_euclid(self.tile_size),
        }
    }
}

/// One independent region for this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region<K> {
    /// Sorted tiles of this region.
    pub tiles: Vec<TilePos>,
    /// Members (e.g. player ids) in input order.
    pub members: Vec<K>,
}

/// Groups members by tile and merges nearby tiles. Output is deterministic: regions are ordered
/// by their smallest tile.
pub fn plan_regions<K: Copy>(config: &RegionConfig, members: &[(K, ChunkPos)]) -> Vec<Region<K>> {
    let mut tile_index: HashMap<TilePos, usize> = HashMap::new();
    let mut tiles: Vec<TilePos> = Vec::new();
    let mut member_tile: Vec<usize> = Vec::with_capacity(members.len());
    for (_, chunk) in members {
        let t = config.tile_of(*chunk);
        let i = *tile_index.entry(t).or_insert_with(|| {
            tiles.push(t);
            tiles.len() - 1
        });
        member_tile.push(i);
    }

    let mut uf = UnionFind::new(tiles.len());
    let r = config.merge_radius.max(0);
    for (i, t) in tiles.iter().enumerate() {
        for dx in -r..=r {
            for dz in -r..=r {
                if let Some(&j) = tile_index.get(&TilePos {
                    x: t.x + dx,
                    z: t.z + dz,
                }) {
                    uf.union(i, j);
                }
            }
        }
    }

    let mut groups: HashMap<usize, Region<K>> = HashMap::new();
    for (i, t) in tiles.iter().enumerate() {
        groups
            .entry(uf.find(i))
            .or_insert_with(|| Region {
                tiles: Vec::new(),
                members: Vec::new(),
            })
            .tiles
            .push(*t);
    }
    for ((k, _), &ti) in members.iter().zip(&member_tile) {
        let root = uf.find(ti);
        if let Some(g) = groups.get_mut(&root) {
            g.members.push(*k);
        }
    }
    let mut regions: Vec<Region<K>> = groups.into_values().collect();
    for g in &mut regions {
        g.tiles.sort_unstable();
    }
    regions.sort_by_key(|g| g.tiles[0]);
    regions
}

#[derive(Debug)]
struct UnionFind {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a == b {
            return;
        }
        match self.rank[a].cmp(&self.rank[b]) {
            std::cmp::Ordering::Less => self.parent[a] = b,
            std::cmp::Ordering::Greater => self.parent[b] = a,
            std::cmp::Ordering::Equal => {
                self.parent[b] = a;
                self.rank[a] += 1;
            }
        }
    }
}

/// Timing of one region in the last tick.
#[derive(Debug, Clone)]
pub struct RegionStat {
    pub tiles: usize,
    pub members: usize,
    pub duration: Duration,
}

/// Runs region tasks on a dedicated worker pool.
#[derive(Debug)]
pub struct RegionExecutor {
    pool: rayon::ThreadPool,
    threads: usize,
}

impl RegionExecutor {
    /// Creates a pool with `threads` workers (0 = number of available cores).
    pub fn new(threads: usize) -> std::io::Result<Self> {
        let threads = if threads == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        } else {
            threads
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("vanadite-region-{i}"))
            .build()
            .map_err(std::io::Error::other)?;
        Ok(Self { pool, threads })
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    pub fn pool(&self) -> &rayon::ThreadPool {
        &self.pool
    }

    /// Ticks all regions in parallel (work stealing balances uneven regions across workers) and
    /// returns their outputs in region order, plus per-region timings.
    pub fn run<K, T, F>(&self, regions: &[Region<K>], task: F) -> (Vec<T>, Vec<RegionStat>)
    where
        K: Sync,
        T: Send,
        F: Fn(&Region<K>) -> T + Sync,
    {
        use rayon::prelude::*;
        let results: Vec<(T, RegionStat)> = self.pool.install(|| {
            regions
                .par_iter()
                .map(|region| {
                    let start = Instant::now();
                    let out = task(region);
                    let stat = RegionStat {
                        tiles: region.tiles.len(),
                        members: region.members.len(),
                        duration: start.elapsed(),
                    };
                    (out, stat)
                })
                .collect()
        });
        results.into_iter().unzip()
    }

    /// Like [`run`](Self::run), but every task owns its work item mutably (e.g. the players of
    /// one region that were moved out of the global list for this tick).
    pub fn run_mut<W, T, F>(&self, work: &mut [W], task: F) -> (Vec<T>, Vec<Duration>)
    where
        W: Send,
        T: Send,
        F: Fn(&mut W) -> T + Sync,
    {
        use rayon::prelude::*;
        let results: Vec<(T, Duration)> = self.pool.install(|| {
            work.par_iter_mut()
                .map(|w| {
                    let start = Instant::now();
                    let out = task(w);
                    (out, start.elapsed())
                })
                .collect()
        });
        results.into_iter().unzip()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn chunk(x: i32, z: i32) -> ChunkPos {
        ChunkPos::new(x, z)
    }

    #[test]
    fn nearby_players_share_a_region_far_ones_do_not() {
        let cfg = RegionConfig::default();
        let players = [
            (1, chunk(0, 0)),
            (2, chunk(9, 0)),
            (3, chunk(500, 500)),
            (4, chunk(-1, -1)),
        ];
        let regions = plan_regions(&cfg, &players);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].members, vec![1, 2, 4]);
        assert_eq!(regions[1].members, vec![3]);
    }

    #[test]
    fn regions_merge_and_split_as_players_move() {
        let cfg = RegionConfig::default();
        let mut b = chunk(200, 0);
        let mut counts = Vec::new();
        for step in 0..=50 {
            b.x = 200 - step * 4;
            counts.push(plan_regions(&cfg, &[(1, chunk(0, 0)), (2, b)]).len());
        }
        assert_eq!(counts[0], 2);
        assert_eq!(
            *counts.last().unwrap_or(&0),
            1,
            "players next to each other merge"
        );
        for step in 0..60 {
            b.x = step * 4;
            counts.push(plan_regions(&cfg, &[(1, chunk(0, 0)), (2, b)]).len());
        }
        assert_eq!(
            *counts.last().unwrap_or(&0),
            2,
            "players far apart split again"
        );
    }

    #[test]
    fn chains_of_tiles_merge_transitively() {
        let cfg = RegionConfig {
            tile_size: 8,
            merge_radius: 1,
        };
        let players: Vec<(usize, ChunkPos)> =
            (0..10).map(|i| (i, chunk(i as i32 * 8, 0))).collect();
        assert_eq!(plan_regions(&cfg, &players).len(), 1);
    }

    #[test]
    fn plan_is_deterministic() {
        let cfg = RegionConfig::default();
        let players: Vec<(u32, ChunkPos)> = (0..200)
            .map(|i| {
                (
                    i,
                    chunk((i as i32 * 37) % 400 - 200, (i as i32 * 91) % 400 - 200),
                )
            })
            .collect();
        let a = plan_regions(&cfg, &players);
        let b = plan_regions(&cfg, &players);
        assert_eq!(a, b);
        let total: usize = a.iter().map(|r| r.members.len()).sum();
        assert_eq!(
            total,
            players.len(),
            "every member is in exactly one region"
        );
    }

    #[test]
    fn executor_runs_every_region_once_in_parallel() {
        let exec = RegionExecutor::new(4).expect("pool");
        let cfg = RegionConfig::default();
        let players: Vec<(u32, ChunkPos)> =
            (0..64).map(|i| (i, chunk(i as i32 * 100, 0))).collect();
        let regions = plan_regions(&cfg, &players);
        assert_eq!(regions.len(), 64);
        let calls = AtomicUsize::new(0);
        let (out, stats) = exec.run(&regions, |r| {
            calls.fetch_add(1, Ordering::Relaxed);
            r.members[0]
        });
        assert_eq!(calls.load(Ordering::Relaxed), 64);
        assert_eq!(
            out,
            (0..64).collect::<Vec<_>>(),
            "outputs come back in region order"
        );
        assert_eq!(stats.len(), 64);
    }
}
