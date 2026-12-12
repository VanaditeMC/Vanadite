//! Background storage thread: all world and player writes happen here so that the tick thread
//! never waits for disk I/O. Jobs run in submission order on one thread.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Instant;

use vanadite_vwf::{LevelData, PlayerData, VwfWorld};
use vanadite_world::{ChunkPos, SaveScope, World};

#[derive(Debug)]
pub enum StorageJob {
    Players(Vec<(String, PlayerData)>),
    World {
        scope: SaveScope,
        keep: Option<HashSet<ChunkPos>>,
        level: LevelData,
    },
}

#[derive(Debug)]
pub struct StorageThread {
    tx: Option<mpsc::Sender<StorageJob>>,
    handle: Option<JoinHandle<()>>,
    world_job_pending: Arc<AtomicBool>,
}

impl StorageThread {
    pub fn start(world: Arc<World>, vwf: Arc<VwfWorld>) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<StorageJob>();
        let pending = Arc::new(AtomicBool::new(false));
        let flag = pending.clone();
        let handle = std::thread::Builder::new()
            .name("vanadite-storage".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        StorageJob::Players(players) => {
                            for (uuid, data) in players {
                                if let Err(e) = vwf.save_player(&uuid, &data) {
                                    tracing::error!(
                                        "failed to save player {} ({uuid}): {e}",
                                        data.name
                                    );
                                }
                            }
                        }
                        StorageJob::World { scope, keep, level } => {
                            let start = Instant::now();
                            let result = match &keep {
                                Some(keep) => world.save(scope, |p| keep.contains(&p)),
                                None => world.save(scope, |_| true),
                            };
                            match result {
                                Ok(stats) => tracing::debug!(
                                    saved = stats.saved,
                                    unloaded = stats.unloaded,
                                    loaded = world.chunks().len(),
                                    ms = start.elapsed().as_millis() as u64,
                                    "world save pass"
                                ),
                                Err(e) => tracing::error!("failed to save world chunks: {e}"),
                            }
                            if let Err(e) = vwf.save_level(&level) {
                                tracing::error!("failed to save level data: {e}");
                            }
                            flag.store(false, Ordering::Release);
                        }
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
            world_job_pending: pending,
        })
    }

    pub fn save_players(&self, players: Vec<(String, PlayerData)>) {
        if let Some(tx) = &self.tx
            && !players.is_empty()
        {
            let _ = tx.send(StorageJob::Players(players));
        }
    }

    /// Queues a world save unless one is still running; returns whether it was queued.
    pub fn save_world(
        &self,
        scope: SaveScope,
        keep: Option<HashSet<ChunkPos>>,
        level: LevelData,
    ) -> bool {
        if self.world_job_pending.swap(true, Ordering::AcqRel) {
            return false;
        }
        match &self.tx {
            Some(tx) => tx.send(StorageJob::World { scope, keep, level }).is_ok(),
            None => false,
        }
    }

    /// Queues a final full save regardless of pending jobs and waits for all jobs to finish.
    pub fn finish(mut self, level: LevelData) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(StorageJob::World {
                scope: SaveScope::All,
                keep: None,
                level,
            });
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
