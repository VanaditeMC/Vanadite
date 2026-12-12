//! VWF region files (`r.<x>.<z>.vnd`), 32 × 32 chunks each.
//!
//! Crash safety comes from never modifying live data in place: new chunk blobs are appended,
//! synced, and only then published by writing the *inactive* one of two slot tables with a
//! higher sequence number. A crash at any point leaves at least one valid table that points only
//! at fully written, checksummed blobs. See `docs/vwf/SPEC.md` for the exact layout.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::VwfError;

pub const MAGIC: [u8; 8] = *b"VNDREGN\0";
pub const FORMAT_VERSION: u16 = 1;
pub const CHUNKS: usize = 32 * 32;
pub const HEADER_LEN: u64 = 64;
const ENTRY_LEN: usize = 16;
pub const TABLE_LEN: u64 = (8 + CHUNKS * ENTRY_LEN + 4) as u64;
pub const DATA_START: u64 = HEADER_LEN + 2 * TABLE_LEN;
/// Compact when at least this much space is garbage and garbage exceeds live data.
const COMPACT_MIN_GARBAGE: u64 = 1 << 20;

/// Location of one chunk blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Entry {
    pub offset: u64,
    pub length: u32,
    pub crc32: u32,
}

impl Entry {
    pub fn is_present(&self) -> bool {
        self.length != 0
    }
}

#[derive(Debug, Clone)]
struct Table {
    sequence: u64,
    entries: Box<[Entry; CHUNKS]>,
}

impl Table {
    fn empty() -> Self {
        Self {
            sequence: 0,
            entries: Box::new([Entry::default(); CHUNKS]),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(TABLE_LEN as usize);
        out.extend_from_slice(&self.sequence.to_le_bytes());
        for e in self.entries.iter() {
            out.extend_from_slice(&e.offset.to_le_bytes());
            out.extend_from_slice(&e.length.to_le_bytes());
            out.extend_from_slice(&e.crc32.to_le_bytes());
        }
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    /// `None` if the checksum does not match (torn or never written table).
    fn decode(bytes: &[u8]) -> Option<Self> {
        let (body, crc) = bytes.split_at(bytes.len() - 4);
        if crc32fast::hash(body).to_le_bytes() != crc {
            return None;
        }
        let sequence = u64::from_le_bytes(body[0..8].try_into().ok()?);
        let mut entries = Box::new([Entry::default(); CHUNKS]);
        for (i, e) in entries.iter_mut().enumerate() {
            let b = &body[8 + i * ENTRY_LEN..8 + (i + 1) * ENTRY_LEN];
            e.offset = u64::from_le_bytes(b[0..8].try_into().ok()?);
            e.length = u32::from_le_bytes(b[8..12].try_into().ok()?);
            e.crc32 = u32::from_le_bytes(b[12..16].try_into().ok()?);
        }
        Some(Self { sequence, entries })
    }
}

fn encode_header(x: i32, z: i32) -> [u8; HEADER_LEN as usize] {
    let mut h = [0u8; HEADER_LEN as usize];
    h[0..8].copy_from_slice(&MAGIC);
    h[8..10].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    h[12..16].copy_from_slice(&x.to_le_bytes());
    h[16..20].copy_from_slice(&z.to_le_bytes());
    h[20..24].copy_from_slice(&(CHUNKS as u32).to_le_bytes());
    let crc = crc32fast::hash(&h[..60]);
    h[60..64].copy_from_slice(&crc.to_le_bytes());
    h
}

/// Index of a chunk inside its region.
pub fn chunk_index(chunk_x: i32, chunk_z: i32) -> usize {
    (chunk_z.rem_euclid(32) * 32 + chunk_x.rem_euclid(32)) as usize
}

/// An open region file.
#[derive(Debug)]
pub struct RegionFile {
    path: PathBuf,
    file: File,
    x: i32,
    z: i32,
    table: Table,
    /// Slot (0 = A, 1 = B) holding `table`.
    active_slot: u8,
    end: u64,
}

impl RegionFile {
    pub fn path_for(dir: &Path, x: i32, z: i32) -> PathBuf {
        dir.join(format!("r.{x}.{z}.vnd"))
    }

    /// Opens an existing region file; `Ok(None)` if it does not exist.
    pub fn open(dir: &Path, x: i32, z: i32) -> Result<Option<Self>, VwfError> {
        let path = Self::path_for(dir, x, z);
        let mut file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(VwfError::io(&path, e)),
        };
        let corrupt = |reason: &str| VwfError::Corrupt {
            path: path.clone(),
            reason: reason.to_string(),
        };
        let mut header = [0u8; HEADER_LEN as usize];
        file.read_exact(&mut header)
            .map_err(|_| corrupt("truncated header"))?;
        if header[0..8] != MAGIC {
            return Err(corrupt("not a VWF region file"));
        }
        if crc32fast::hash(&header[..60]).to_le_bytes() != header[60..64] {
            return Err(corrupt("header checksum mismatch"));
        }
        let version = u16::from_le_bytes([header[8], header[9]]);
        if version != FORMAT_VERSION {
            return Err(VwfError::UnsupportedVersion { path, version });
        }
        let hx = i32::from_le_bytes(header[12..16].try_into().unwrap_or_default());
        let hz = i32::from_le_bytes(header[16..20].try_into().unwrap_or_default());
        if (hx, hz) != (x, z) {
            return Err(corrupt("region coordinates do not match file name"));
        }
        let mut tables = vec![0u8; 2 * TABLE_LEN as usize];
        file.read_exact(&mut tables)
            .map_err(|_| corrupt("truncated slot tables"))?;
        let a = Table::decode(&tables[..TABLE_LEN as usize]);
        let b = Table::decode(&tables[TABLE_LEN as usize..]);
        let (table, active_slot) = match (a, b) {
            (Some(a), Some(b)) => {
                if b.sequence > a.sequence {
                    (b, 1)
                } else {
                    (a, 0)
                }
            }
            (Some(a), None) => (a, 0),
            (None, Some(b)) => (b, 1),
            (None, None) => return Err(corrupt("both slot tables are damaged")),
        };
        let end = file
            .seek(SeekFrom::End(0))
            .map_err(|e| VwfError::io(&path, e))?
            .max(DATA_START);
        Ok(Some(Self {
            path,
            file,
            x,
            z,
            table,
            active_slot,
            end,
        }))
    }

    /// Opens a region file, creating an empty one if needed.
    pub fn open_or_create(dir: &Path, x: i32, z: i32) -> Result<Self, VwfError> {
        if let Some(r) = Self::open(dir, x, z)? {
            return Ok(r);
        }
        let path = Self::path_for(dir, x, z);
        let tmp = path.with_extension("vnd.tmp");
        {
            let mut f = File::create(&tmp).map_err(|e| VwfError::io(&tmp, e))?;
            let empty = Table::empty().encode();
            let mut buf = encode_header(x, z).to_vec();
            buf.extend_from_slice(&empty);
            buf.extend_from_slice(&empty);
            f.write_all(&buf)
                .and_then(|()| f.sync_all())
                .map_err(|e| VwfError::io(&tmp, e))?;
        }
        std::fs::rename(&tmp, &path).map_err(|e| VwfError::io(&path, e))?;
        sync_dir(dir);
        Self::open(dir, x, z)?.ok_or_else(|| VwfError::Corrupt {
            path,
            reason: "vanished after creation".into(),
        })
    }

    pub fn coords(&self) -> (i32, i32) {
        (self.x, self.z)
    }

    pub fn entry(&self, index: usize) -> Entry {
        self.table.entries[index]
    }

    pub fn sequence(&self) -> u64 {
        self.table.sequence
    }

    /// Reads and verifies a chunk blob.
    pub fn read(&mut self, index: usize) -> Result<Option<Vec<u8>>, VwfError> {
        let e = self.table.entries[index];
        if !e.is_present() {
            return Ok(None);
        }
        let corrupt = |reason: String| VwfError::Corrupt {
            path: self.path.clone(),
            reason,
        };
        if e.offset < DATA_START || e.offset + u64::from(e.length) > self.end {
            return Err(corrupt(format!("chunk {index} points outside the file")));
        }
        let mut buf = vec![0u8; e.length as usize];
        self.file
            .seek(SeekFrom::Start(e.offset))
            .and_then(|_| self.file.read_exact(&mut buf))
            .map_err(|err| VwfError::io(&self.path, err))?;
        if crc32fast::hash(&buf) != e.crc32 {
            return Err(corrupt(format!("chunk {index} checksum mismatch")));
        }
        Ok(Some(buf))
    }

    /// Appends blobs and publishes them atomically with one table write.
    pub fn write(&mut self, blobs: &[(usize, Vec<u8>)]) -> Result<(), VwfError> {
        if blobs.is_empty() {
            return Ok(());
        }
        let mut table = self.table.clone();
        let mut data = Vec::with_capacity(blobs.iter().map(|(_, b)| b.len()).sum());
        for (index, blob) in blobs {
            let length = u32::try_from(blob.len()).map_err(|_| VwfError::TooLarge)?;
            table.entries[*index] = Entry {
                offset: self.end + data.len() as u64,
                length,
                crc32: crc32fast::hash(blob),
            };
            data.extend_from_slice(blob);
        }
        // 1. Append data and make it durable before anything references it.
        self.file
            .seek(SeekFrom::Start(self.end))
            .and_then(|_| self.file.write_all(&data))
            .and_then(|()| self.file.sync_data())
            .map_err(|e| VwfError::io(&self.path, e))?;
        self.end += data.len() as u64;
        // 2. Publish through the inactive table.
        table.sequence = self.table.sequence + 1;
        let slot = 1 - self.active_slot;
        self.file
            .seek(SeekFrom::Start(HEADER_LEN + u64::from(slot) * TABLE_LEN))
            .and_then(|_| self.file.write_all(&table.encode()))
            .and_then(|()| self.file.sync_data())
            .map_err(|e| VwfError::io(&self.path, e))?;
        self.table = table;
        self.active_slot = slot;
        if self.should_compact() {
            self.compact()?;
        }
        Ok(())
    }

    pub fn live_bytes(&self) -> u64 {
        self.table.entries.iter().map(|e| u64::from(e.length)).sum()
    }

    pub fn file_len(&self) -> u64 {
        self.end
    }

    fn should_compact(&self) -> bool {
        let garbage = self.end - DATA_START - self.live_bytes();
        garbage >= COMPACT_MIN_GARBAGE && garbage > self.live_bytes()
    }

    /// Rewrites only live blobs into a new file and atomically replaces this one.
    pub fn compact(&mut self) -> Result<(), VwfError> {
        let tmp = self.path.with_extension("vnd.tmp");
        let mut table = Table::empty();
        table.sequence = self.table.sequence + 1;
        let mut data = Vec::with_capacity(self.live_bytes() as usize);
        for i in 0..CHUNKS {
            if let Some(blob) = self.read(i)? {
                let e = self.table.entries[i];
                table.entries[i] = Entry {
                    offset: DATA_START + data.len() as u64,
                    length: e.length,
                    crc32: e.crc32,
                };
                data.extend_from_slice(&blob);
            }
        }
        let encoded = table.encode();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| VwfError::io(&tmp, e))?;
        let mut buf = encode_header(self.x, self.z).to_vec();
        buf.extend_from_slice(&encoded);
        buf.extend_from_slice(&encoded);
        buf.extend_from_slice(&data);
        file.write_all(&buf)
            .and_then(|()| file.sync_all())
            .map_err(|e| VwfError::io(&tmp, e))?;
        // Release the old handle before replacing the file (required on Windows).
        let old = std::mem::replace(&mut self.file, file);
        drop(old);
        std::fs::rename(&tmp, &self.path).map_err(|e| VwfError::io(&self.path, e))?;
        if let Some(dir) = self.path.parent() {
            sync_dir(dir);
        }
        self.end = DATA_START + data.len() as u64;
        self.table = table;
        self.active_slot = 0;
        Ok(())
    }
}

/// Makes a rename durable on platforms that support syncing directories.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_read_reopen() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut r = RegionFile::open_or_create(dir.path(), -1, 2).expect("create");
        r.write(&[(0, b"hello".to_vec()), (1023, vec![7; 10_000])])
            .expect("write");
        r.write(&[(0, b"hello again".to_vec())]).expect("write");
        drop(r);
        let mut r = RegionFile::open(dir.path(), -1, 2)
            .expect("open")
            .expect("exists");
        assert_eq!(r.read(0).expect("read"), Some(b"hello again".to_vec()));
        assert_eq!(r.read(1023).expect("read"), Some(vec![7; 10_000]));
        assert_eq!(r.read(5).expect("read"), None);
        assert_eq!(r.sequence(), 2);
    }

    #[test]
    fn torn_table_write_falls_back_to_previous_state() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut r = RegionFile::open_or_create(dir.path(), 0, 0).expect("create");
        r.write(&[(3, b"v1".to_vec())]).expect("write");
        r.write(&[(3, b"v2".to_vec())]).expect("write");
        let slot = r.active_slot;
        drop(r);
        // Simulate a crash in the middle of writing the newest table.
        let path = RegionFile::path_for(dir.path(), 0, 0);
        let mut bytes = std::fs::read(&path).expect("read");
        let start = (HEADER_LEN + u64::from(slot) * TABLE_LEN) as usize;
        for b in &mut bytes[start + 100..start + 200] {
            *b ^= 0xff;
        }
        std::fs::write(&path, &bytes).expect("write");
        let mut r = RegionFile::open(dir.path(), 0, 0)
            .expect("open")
            .expect("exists");
        assert_eq!(
            r.read(3).expect("read"),
            Some(b"v1".to_vec()),
            "previous consistent state survives"
        );
    }

    #[test]
    fn crash_after_append_before_publish_keeps_old_data() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut r = RegionFile::open_or_create(dir.path(), 0, 0).expect("create");
        r.write(&[(9, b"stable".to_vec())]).expect("write");
        drop(r);
        // Simulate appended-but-unpublished garbage.
        let path = RegionFile::path_for(dir.path(), 0, 0);
        let mut f = OpenOptions::new().append(true).open(&path).expect("open");
        f.write_all(&[0xAB; 4096]).expect("append");
        drop(f);
        let mut r = RegionFile::open(dir.path(), 0, 0)
            .expect("open")
            .expect("exists");
        assert_eq!(r.read(9).expect("read"), Some(b"stable".to_vec()));
        r.write(&[(10, b"next".to_vec())])
            .expect("write after garbage");
        assert_eq!(r.read(10).expect("read"), Some(b"next".to_vec()));
    }

    #[test]
    fn corrupt_blob_is_reported_not_ignored() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut r = RegionFile::open_or_create(dir.path(), 0, 0).expect("create");
        r.write(&[(1, vec![1; 64])]).expect("write");
        let offset = r.entry(1).offset as usize;
        drop(r);
        let path = RegionFile::path_for(dir.path(), 0, 0);
        let mut bytes = std::fs::read(&path).expect("read");
        bytes[offset + 10] ^= 1;
        std::fs::write(&path, &bytes).expect("write");
        let mut r = RegionFile::open(dir.path(), 0, 0)
            .expect("open")
            .expect("exists");
        assert!(matches!(r.read(1), Err(VwfError::Corrupt { .. })));
    }

    #[test]
    fn compaction_reclaims_space_and_keeps_data() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut r = RegionFile::open_or_create(dir.path(), 0, 0).expect("create");
        for round in 0..40u8 {
            let blobs: Vec<(usize, Vec<u8>)> = (0..8).map(|i| (i, vec![round; 8 * 1024])).collect();
            r.write(&blobs).expect("write");
        }
        assert!(
            r.file_len() < DATA_START + 2 * COMPACT_MIN_GARBAGE,
            "compaction bounded the garbage"
        );
        drop(r);
        let mut r = RegionFile::open(dir.path(), 0, 0)
            .expect("open")
            .expect("exists");
        for i in 0..8 {
            assert_eq!(r.read(i).expect("read"), Some(vec![39; 8 * 1024]));
        }
    }
}
