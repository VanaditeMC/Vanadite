//! An idempotent redo log. No region or player file is updated until the whole
//! checkpoint has been published. A failed replay keeps the journal for recovery.
use super::{
    Chunk, ChunkPos, FieldReader, Fields, LEVEL_KIND, LEVEL_VERSION, LevelData, PLAYER_KIND,
    PLAYER_VERSION, PlayerData, VwfChunkStorage, VwfError, VwfWorld, chunk_codec, drops::DropData,
    read_record, write_record,
};
use rayon::prelude::*;
use std::sync::Arc;

const FILE: &str = "checkpoint.vnd";
const KIND: [u8; 4] = *b"CKPT";
const VERSION: u16 = 1;

struct Batch {
    level: Vec<u8>,
    drops: Vec<u8>,
    players: Vec<(String, Vec<u8>)>,
    chunks: Vec<(ChunkPos, Vec<u8>)>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn append(f: &mut Fields, blob: &[u8]) -> std::io::Result<()> {
    f.i32(i32::try_from(blob.len()).map_err(std::io::Error::other)?);
    f.0.extend_from_slice(blob);
    Ok(())
}

fn read(r: &mut FieldReader<'_>) -> Option<Vec<u8>> {
    let n = usize::try_from(r.i32()?).ok()?;
    let (b, tail) = r.0.split_at_checked(n)?;
    r.0 = tail;
    Some(b.to_vec())
}

impl Batch {
    fn encode(&self) -> std::io::Result<Vec<u8>> {
        let mut f = Fields::default();
        append(&mut f, &self.level)?;
        append(&mut f, &self.drops)?;
        f.i32(self.players.len() as i32);
        for (id, b) in &self.players {
            if !valid_id(id) {
                return Err(std::io::Error::other("invalid player UUID in checkpoint"));
            }
            f.str(id);
            append(&mut f, b)?;
        }
        for (p, b) in &self.chunks {
            f.i32(p.x).i32(p.z);
            append(&mut f, b)?;
        }
        Ok(f.0)
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = FieldReader(bytes);
        let level = read(&mut r)?;
        let drops = read(&mut r)?;
        let mut players = Vec::new();
        for _ in 0..usize::try_from(r.i32()?).ok()? {
            let id = r.str()?;
            if !valid_id(&id) {
                return None;
            }
            players.push((id, read(&mut r)?));
        }
        let mut chunks = Vec::new();
        while !r.0.is_empty() {
            let p = ChunkPos::new(r.i32()?, r.i32()?);
            chunks.push((p, read(&mut r)?));
        }
        Some(Self {
            level,
            drops,
            players,
            chunks,
        })
    }
}

impl VwfWorld {
    /// Called by the single save worker, using the same region handles as chunk loading.
    pub fn checkpoint(
        &self,
        storage: &VwfChunkStorage,
        chunks: &[Chunk],
        level: &LevelData,
        drops: &[DropData],
        players: &[(String, Arc<PlayerData>)],
    ) -> Result<(), VwfError> {
        let path = self.root.join(FILE);
        if let Some(old) = self.read_checkpoint()? {
            self.apply_checkpoint(storage, old)?;
        }
        let batch = Batch {
            level: Self::encode_level(level),
            drops: Self::encode_drops(drops),
            players: players
                .iter()
                .map(|(id, p)| (id.clone(), Self::encode_player(p)))
                .collect(),
            chunks: chunks
                .par_iter()
                .map(|c| {
                    (
                        c.pos,
                        chunk_codec::encode_chunk(c, storage.compression_level),
                    )
                })
                .collect(),
        };
        let payload = batch.encode().map_err(|e| VwfError::io(&path, e))?;
        write_record(&path, KIND, VERSION, &payload)?;
        drop(payload);
        self.apply_checkpoint(storage, batch)
    }

    fn read_checkpoint(&self) -> Result<Option<Batch>, VwfError> {
        let path = self.root.join(FILE);
        let Some((version, bytes)) = read_record(&path, KIND)? else {
            return Ok(None);
        };
        if version != VERSION {
            return Err(VwfError::UnsupportedVersion { path, version });
        }
        Batch::decode(&bytes)
            .map(Some)
            .ok_or_else(|| VwfError::Corrupt {
                path,
                reason: "invalid checkpoint".into(),
            })
    }

    pub(super) fn recover_checkpoint(&self) -> Result<(), VwfError> {
        if let Some(batch) = self.read_checkpoint()? {
            tracing::warn!("Recovering interrupted overworld save");
            self.apply_checkpoint(&self.dimension_storage("minecraft:overworld", None)?, batch)?;
        }
        Ok(())
    }

    fn apply_checkpoint(&self, storage: &VwfChunkStorage, batch: Batch) -> Result<(), VwfError> {
        storage.save_encoded(batch.chunks)?;
        for (id, b) in batch.players {
            write_record(&self.player_path(&id), PLAYER_KIND, PLAYER_VERSION, &b)?;
        }
        write_record(&self.root.join("drops.vnd"), *b"DROP", 1, &batch.drops)?;
        write_record(
            &self.root.join("level.vnd"),
            LEVEL_KIND,
            LEVEL_VERSION,
            &batch.level,
        )?;
        let path = self.root.join(FILE);
        std::fs::remove_file(&path).map_err(|e| VwfError::io(&path, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn damaged_journal_is_preserved_and_prevents_open() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join(FILE);
        write_record(&path, KIND, VERSION, &[0; 7]).expect("write");
        assert!(matches!(
            VwfWorld::open(dir.path()),
            Err(VwfError::Corrupt { .. })
        ));
        assert!(path.exists());
        assert!(!valid_id("../../../../players/invalid"));
    }
}
