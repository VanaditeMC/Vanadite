//! Small checksummed record files (`level.vnd`, `players/<uuid>.vnd`), replaced atomically.
//!
//! Layout: magic (8) · kind (4) · version u16 · payload length u32 · payload · crc32 of all
//! preceding bytes. All integers little-endian.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use crate::VwfError;

const MAGIC: [u8; 8] = *b"VNDRECD\0";

/// Writes a record via temporary file + fsync + rename.
pub fn write_record(
    path: &Path,
    kind: [u8; 4],
    version: u16,
    payload: &[u8],
) -> Result<(), VwfError> {
    if payload.len() > u32::MAX as usize {
        return Err(VwfError::io(
            path,
            std::io::Error::other("VWF record too large"),
        ));
    }
    let mut buf = Vec::with_capacity(payload.len() + 24);
    buf.extend_from_slice(&MAGIC);
    buf.extend_from_slice(&kind);
    buf.extend_from_slice(&version.to_le_bytes());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    let crc = crc32fast::hash(&buf);
    buf.extend_from_slice(&crc.to_le_bytes());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| VwfError::io(dir, e))?;
    }
    let tmp = path.with_extension("vnd.tmp");
    let mut f = File::create(&tmp).map_err(|e| VwfError::io(&tmp, e))?;
    f.write_all(&buf)
        .and_then(|()| f.sync_all())
        .map_err(|e| VwfError::io(&tmp, e))?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| VwfError::io(path, e))
}

/// Reads a record; `Ok(None)` if the file does not exist. Returns `(version, payload)`.
pub fn read_record(path: &Path, kind: [u8; 4]) -> Result<Option<(u16, Vec<u8>)>, VwfError> {
    let buf = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(VwfError::io(path, e)),
    };
    let corrupt = |reason: &str| VwfError::Corrupt {
        path: path.to_path_buf(),
        reason: reason.into(),
    };
    if buf.len() < 22 || buf[0..8] != MAGIC {
        return Err(corrupt("not a VWF record"));
    }
    if buf[8..12] != kind {
        return Err(corrupt("unexpected record kind"));
    }
    let (body, crc) = buf.split_at(buf.len() - 4);
    if crc32fast::hash(body).to_le_bytes() != crc {
        return Err(corrupt("checksum mismatch"));
    }
    let version = u16::from_le_bytes([buf[12], buf[13]]);
    let len = u32::from_le_bytes([buf[14], buf[15], buf[16], buf[17]]) as usize;
    if 18 + len != body.len() {
        return Err(corrupt("length mismatch"));
    }
    Ok(Some((version, body[18..].to_vec())))
}

/// Minimal field writer/reader for record payloads.
#[derive(Debug, Default)]
pub struct Fields(pub Vec<u8>);

impl Fields {
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn f64(&mut self, v: f64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn str(&mut self, v: &str) -> &mut Self {
        self.0.extend_from_slice(&(v.len() as u16).to_le_bytes());
        self.0.extend_from_slice(v.as_bytes());
        self
    }
}

/// Reads fields written by [`Fields`].
#[derive(Debug)]
pub struct FieldReader<'a>(pub &'a [u8]);

impl FieldReader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, b) = self.0.split_first_chunk::<N>()?;
        self.0 = b;
        Some(*a)
    }
    pub fn i32(&mut self) -> Option<i32> {
        self.take().map(i32::from_le_bytes)
    }
    pub fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
    pub fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes)
    }
    pub fn f64(&mut self) -> Option<f64> {
        self.take().map(f64::from_le_bytes)
    }
    pub fn str(&mut self) -> Option<String> {
        let len = u16::from_le_bytes(self.take()?) as usize;
        if self.0.len() < len {
            return None;
        }
        let (s, rest) = self.0.split_at(len);
        self.0 = rest;
        String::from_utf8(s.to_vec()).ok()
    }
}
