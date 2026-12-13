//! Single writer for tick-boundary checkpoints. The game thread captures state,
//! while compression, journal publication and all disk I/O run on the worker.
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::JoinHandle;
use std::time::Instant;

use vanadite_vwf::{LevelData, PlayerData, VwfChunkStorage, VwfWorld, drops::DropData};
use vanadite_world::{ChunkPos, SaveScope, SaveSnapshot, World};

#[derive(Debug)]
struct StorageJob {
    chunks: SaveSnapshot,
    players: Vec<(String, Arc<PlayerData>)>,
    level: LevelData,
    drops: Vec<DropData>,
}

#[derive(Debug)]
pub struct StorageThread {
    tx: mpsc::Sender<StorageJob>,
    handle: JoinHandle<std::io::Result<()>>,
    busy: Arc<AtomicBool>,
    pending: Arc<Mutex<HashMap<String, Arc<PlayerData>>>>,
    world: Arc<World>,
}

impl StorageThread {
    pub fn start(
        world: Arc<World>,
        vwf: Arc<VwfWorld>,
        storage: VwfChunkStorage,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<StorageJob>();
        let busy = Arc::new(AtomicBool::new(false));
        let flag = busy.clone();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let written = pending.clone();
        let writer = world.clone();
        let handle = std::thread::Builder::new()
            .name("vanadite-storage".into())
            .spawn(move || {
                let mut last = Ok(());
                for job in rx {
                    let start = Instant::now();
                    let result = writer.commit_snapshot(job.chunks, |chunks| {
                        vwf.checkpoint(&storage, chunks, &job.level, &job.drops, &job.players)?;
                        Ok(())
                    });
                    match result {
                        Ok(stats) => {
                            let mut latest = written.lock().expect("pending player data");
                            for (uuid, data) in job.players {
                                if latest.get(&uuid).is_some_and(|p| Arc::ptr_eq(p, &data)) {
                                    latest.remove(&uuid);
                                }
                            }
                            last = Ok(());
                            tracing::debug!(
                                saved = stats.saved,
                                unloaded = stats.unloaded,
                                ms = start.elapsed().as_millis() as u64,
                                "world checkpoint"
                            );
                        }
                        Err(e) => {
                            tracing::error!("failed to save world checkpoint: {e}");
                            last = Err(e);
                        }
                    }
                    flag.store(false, Ordering::Release);
                }
                last
            })?;
        Ok(Self {
            tx,
            handle,
            busy,
            pending,
            world,
        })
    }

    pub fn pending_player(&self, uuid: &str) -> Option<PlayerData> {
        self.pending
            .lock()
            .expect("pending player data")
            .get(uuid)
            .map(|p| (**p).clone())
    }

    pub fn stage_players(&self, players: impl IntoIterator<Item = (String, PlayerData)>) {
        let mut pending = self.pending.lock().expect("pending player data");
        pending.extend(players.into_iter().map(|(id, data)| (id, Arc::new(data))));
    }

    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::Acquire) && !self.handle.is_finished()
    }

    pub fn save_world(
        &self,
        keep: Option<HashSet<ChunkPos>>,
        level: LevelData,
        drops: Vec<DropData>,
    ) -> std::io::Result<()> {
        self.busy.store(true, Ordering::Release);
        let chunks = self.world.snapshot(SaveScope::All, |p| {
            keep.as_ref().is_none_or(|k| k.contains(&p))
        });
        let players = self
            .pending
            .lock()
            .expect("pending player data")
            .iter()
            .map(|(id, p)| (id.clone(), p.clone()))
            .collect();
        self.tx
            .send(StorageJob {
                chunks,
                players,
                level,
                drops,
            })
            .map_err(|_| std::io::Error::other("storage worker stopped"))
    }

    pub fn finish(self, level: LevelData, drops: Vec<DropData>) -> std::io::Result<()> {
        let sent = self.save_world(None, level, drops);
        drop(self.tx);
        self.handle
            .join()
            .map_err(|_| std::io::Error::other("storage worker panicked"))??;
        sent
    }
}
