//! Chunk blob encoding. Block states and biomes are stored by name (canonical state strings such
//! as `minecraft:oak_log[axis=y]`), so stored worlds do not depend on version-specific numeric ids.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use vanadite_data::BlockState;
use vanadite_world::palette::{ContainerKind, PalettedContainer};
use vanadite_world::{Chunk, ChunkPos, Section};

/// Chunk payload layout version.
pub const CHUNK_VERSION: u16 = 2;
const COMPRESSION_NONE: u8 = 0;
const COMPRESSION_ZLIB: u8 = 1;
const MAX_UNCOMPRESSED: u32 = 64 << 20;

const BIOME_REGISTRY: &str = "minecraft:worldgen/biome";

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("unexpected end of chunk data")]
    Eof,
    #[error("unsupported chunk version {0}")]
    Version(u16),
    #[error("unknown compression {0}")]
    Compression(u8),
    #[error("invalid chunk data: {0}")]
    Invalid(&'static str),
    #[error("decompression failed: {0}")]
    Inflate(std::io::Error),
}

/// Names not present in the running version are reported instead of silently dropped.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DecodeReport {
    pub unknown_block_states: Vec<String>,
    pub unknown_biomes: Vec<String>,
}

struct Interner {
    names: Vec<String>,
    index: std::collections::HashMap<u32, u32>,
}

impl Interner {
    fn new() -> Self {
        Self {
            names: Vec::new(),
            index: std::collections::HashMap::new(),
        }
    }

    fn id(&mut self, value: u32, name: impl FnOnce() -> String) -> u32 {
        *self.index.entry(value).or_insert_with(|| {
            self.names.push(name());
            (self.names.len() - 1) as u32
        })
    }
}

fn biome_name(id: u32) -> String {
    vanadite_data::synchronized_registries()
        .iter()
        .find(|(n, _)| *n == BIOME_REGISTRY)
        .and_then(|(_, e)| e.get(id as usize))
        .map_or_else(|| "minecraft:plains".to_string(), |s| (*s).to_string())
}

fn bits_for(len: usize) -> u8 {
    if len <= 1 {
        0
    } else {
        (usize::BITS - (len - 1).leading_zeros()) as u8
    }
}

fn write_container(
    out: &mut Vec<u8>,
    values: &[u32],
    intern: &mut Interner,
    name: &dyn Fn(u32) -> String,
) {
    let mut palette: Vec<u32> = Vec::new();
    let mut local = std::collections::HashMap::new();
    let indices: Vec<u32> = values
        .iter()
        .map(|&v| {
            *local.entry(v).or_insert_with(|| {
                palette.push(intern.id(v, || name(v)));
                (palette.len() - 1) as u32
            })
        })
        .collect();
    out.extend_from_slice(&(palette.len() as u16).to_le_bytes());
    for p in &palette {
        out.extend_from_slice(&p.to_le_bytes());
    }
    let bits = bits_for(palette.len());
    if bits == 0 {
        return;
    }
    out.push(bits);
    let per = 64 / bits as usize;
    for chunk in indices.chunks(per) {
        let mut word = 0u64;
        for (i, &idx) in chunk.iter().enumerate() {
            word |= u64::from(idx) << (i * bits as usize);
        }
        out.extend_from_slice(&word.to_le_bytes());
    }
}

/// Encodes a chunk into an (optionally compressed) blob.
pub fn encode_chunk(chunk: &Chunk, level: Option<u32>) -> Vec<u8> {
    let mut blocks = Interner::new();
    let mut biomes = Interner::new();
    let mut sections = Vec::new();
    for s in &chunk.sections {
        write_container(&mut sections, &s.blocks.values(), &mut blocks, &|v| {
            BlockState(v).to_canonical_string()
        });
        write_container(&mut sections, &s.biomes.values(), &mut biomes, &biome_name);
    }
    let mut payload = Vec::with_capacity(sections.len() + 1024);
    payload.extend_from_slice(&CHUNK_VERSION.to_le_bytes());
    payload.extend_from_slice(&vanadite_data::WORLD_VERSION.to_le_bytes());
    payload.extend_from_slice(&chunk.pos.x.to_le_bytes());
    payload.extend_from_slice(&chunk.pos.z.to_le_bytes());
    payload.extend_from_slice(&chunk.min_y.to_le_bytes());
    payload.extend_from_slice(&(chunk.sections.len() as u16).to_le_bytes());
    for table in [&blocks.names, &biomes.names] {
        payload.extend_from_slice(&(table.len() as u32).to_le_bytes());
        for n in table {
            payload.extend_from_slice(&(n.len() as u16).to_le_bytes());
            payload.extend_from_slice(n.as_bytes());
        }
    }
    payload.extend_from_slice(&sections);
    payload.extend_from_slice(&(chunk.block_entities.len() as u32).to_le_bytes());
    let put_str = |out: &mut Vec<u8>, s: &str| {
        out.extend_from_slice(&(s.len() as u16).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    };
    for (&(x, y, z), e) in &chunk.block_entities {
        for v in [x, y, z] {
            payload.extend_from_slice(&v.to_le_bytes());
        }
        put_str(&mut payload, &e.kind);
        payload.extend_from_slice(&(e.items.len() as u16).to_le_bytes());
        for (slot, name, count) in &e.items {
            payload.push(*slot);
            put_str(&mut payload, name);
            payload.push(*count);
        }
        payload.push(e.ints.len().min(255) as u8);
        for v in e.ints.iter().take(255) {
            payload.extend_from_slice(&v.to_le_bytes());
        }
    }

    let mut blob = Vec::with_capacity(payload.len() / 4 + 8);
    match level {
        Some(level) => {
            blob.push(COMPRESSION_ZLIB);
            blob.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            let mut enc = ZlibEncoder::new(blob, Compression::new(level.min(9)));
            // Writing into a Vec cannot fail.
            let _ = enc.write_all(&payload);
            enc.finish().unwrap_or_default()
        }
        None => {
            blob.push(COMPRESSION_NONE);
            blob.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            blob.extend_from_slice(&payload);
            blob
        }
    }
}

struct Cursor<'a>(&'a [u8]);

impl Cursor<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Eof);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().map_err(|_| DecodeError::Eof)?,
        ))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| DecodeError::Eof)?,
        ))
    }
    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.u32()? as i32)
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| DecodeError::Eof)?,
        ))
    }
}

fn read_container(
    c: &mut Cursor<'_>,
    kind: ContainerKind,
    table: &[u32],
) -> Result<PalettedContainer, DecodeError> {
    let len = c.u16()? as usize;
    if len == 0 || len > kind.entries() {
        return Err(DecodeError::Invalid("palette length"));
    }
    let palette = (0..len)
        .map(|_| {
            let i = c.u32()? as usize;
            table
                .get(i)
                .copied()
                .ok_or(DecodeError::Invalid("palette index"))
        })
        .collect::<Result<Vec<u32>, _>>()?;
    if len == 1 {
        return Ok(PalettedContainer::new(kind, palette[0]));
    }
    let bits = c.u8()?;
    if bits != bits_for(len) {
        return Err(DecodeError::Invalid("bits per entry"));
    }
    let per = 64 / bits as usize;
    let mask = (1u64 << bits) - 1;
    let mut values = Vec::with_capacity(kind.entries());
    for _ in 0..kind.entries().div_ceil(per) {
        let word = c.u64()?;
        for i in 0..per {
            if values.len() == kind.entries() {
                break;
            }
            let idx = ((word >> (i * bits as usize)) & mask) as usize;
            values.push(
                *palette
                    .get(idx)
                    .ok_or(DecodeError::Invalid("palette entry"))?,
            );
        }
    }
    Ok(PalettedContainer::from_values(kind, &values))
}

/// Decodes a chunk blob produced by [`encode_chunk`].
pub fn decode_chunk(blob: &[u8], expected: ChunkPos) -> Result<(Chunk, DecodeReport), DecodeError> {
    let mut c = Cursor(blob);
    let compression = c.u8()?;
    let size = c.u32()?;
    if size > MAX_UNCOMPRESSED {
        return Err(DecodeError::Invalid("uncompressed size"));
    }
    let payload = match compression {
        COMPRESSION_NONE => c.0.to_vec(),
        COMPRESSION_ZLIB => {
            let mut out = Vec::with_capacity(size as usize);
            ZlibDecoder::new(c.0)
                .take(u64::from(size) + 1)
                .read_to_end(&mut out)
                .map_err(DecodeError::Inflate)?;
            out
        }
        other => return Err(DecodeError::Compression(other)),
    };
    if payload.len() != size as usize {
        return Err(DecodeError::Invalid("uncompressed size mismatch"));
    }
    let mut c = Cursor(&payload);
    let version = c.u16()?;
    if version != 1 && version != CHUNK_VERSION {
        return Err(DecodeError::Version(version));
    }
    let _data_version = c.u32()?;
    let pos = ChunkPos::new(c.i32()?, c.i32()?);
    if pos != expected {
        return Err(DecodeError::Invalid(
            "chunk position does not match its slot",
        ));
    }
    let min_y = c.i32()?;
    let section_count = c.u16()? as usize;
    let mut report = DecodeReport::default();
    let read_table = |c: &mut Cursor<'_>,
                      resolve: &dyn Fn(&str) -> Option<u32>,
                      unknown: &mut Vec<String>,
                      fallback: u32| {
        let n = c.u32()? as usize;
        if n > 1 << 20 {
            return Err(DecodeError::Invalid("name table size"));
        }
        let mut ids = Vec::with_capacity(n);
        for _ in 0..n {
            let len = c.u16()? as usize;
            let name = std::str::from_utf8(c.take(len)?)
                .map_err(|_| DecodeError::Invalid("utf-8 name"))?;
            ids.push(resolve(name).unwrap_or_else(|| {
                unknown.push(name.to_string());
                fallback
            }));
        }
        Ok::<_, DecodeError>(ids)
    };
    let block_ids = read_table(
        &mut c,
        &|n| BlockState::from_canonical_string(n).map(|s| s.0),
        &mut report.unknown_block_states,
        BlockState::AIR.0,
    )?;
    let plains =
        vanadite_data::synchronized_registry_id(BIOME_REGISTRY, "minecraft:plains").unwrap_or(0);
    let biome_ids = read_table(
        &mut c,
        &|n| vanadite_data::synchronized_registry_id(BIOME_REGISTRY, n),
        &mut report.unknown_biomes,
        plains,
    )?;
    let mut sections = Vec::with_capacity(section_count);
    for _ in 0..section_count {
        let blocks = read_container(&mut c, ContainerKind::Blocks, &block_ids)?;
        let biomes = read_container(&mut c, ContainerKind::Biomes, &biome_ids)?;
        sections.push(Section::from_containers(blocks, biomes));
    }
    let mut block_entities = std::collections::BTreeMap::new();
    if version >= 2 {
        let string = |c: &mut Cursor<'_>| -> Result<String, DecodeError> {
            let len = c.u16()? as usize;
            std::str::from_utf8(c.take(len)?)
                .map(str::to_string)
                .map_err(|_| DecodeError::Invalid("utf-8 name"))
        };
        let count = c.u32()?;
        if count > 1 << 20 {
            return Err(DecodeError::Invalid("block entity count"));
        }
        for _ in 0..count {
            let key = (c.i32()?, c.i32()?, c.i32()?);
            let kind = string(&mut c)?;
            let n = c.u16()?;
            let mut items = Vec::with_capacity(n as usize);
            for _ in 0..n {
                let slot = c.u8()?;
                let name = string(&mut c)?;
                items.push((slot, name, c.u8()?));
            }
            let ints = (0..c.u8()?)
                .map(|_| c.i32())
                .collect::<Result<Vec<_>, _>>()?;
            block_entities.insert(key, vanadite_world::BlockEntity { kind, items, ints });
        }
    }
    if !c.0.is_empty() {
        return Err(DecodeError::Invalid("trailing bytes"));
    }
    Ok((
        Chunk {
            pos,
            min_y,
            sections,
            block_entities,
        },
        report,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_world::{Geometry, TerrainGenerator, WorldGenerator};

    #[test]
    fn round_trip_generated_chunks() {
        let g = Geometry {
            min_y: -64,
            height: 384,
            sea_level: 63,
            biome: 0,
        };
        let generator = TerrainGenerator::new(99, g);
        for (x, z) in [(0, 0), (-7, 3), (31, -32)] {
            let mut chunk = generator.generate(ChunkPos::new(x, z));
            // add many distinct states to force the large-palette path
            for i in 0..400u32 {
                chunk.set_block(
                    (i % 16) as i32,
                    200 + (i / 256) as i32,
                    ((i / 16) % 16) as i32,
                    BlockState(i * 37 + 1),
                );
            }
            chunk.block_entities.insert(
                (x * 16 + 1, 70, z * 16 + 2),
                vanadite_world::BlockEntity {
                    kind: "minecraft:furnace".into(),
                    items: vec![
                        (0, "minecraft:raw_iron".into(), 5),
                        (2, "minecraft:iron_ingot".into(), 64),
                    ],
                    ints: vec![1600, 1600, 12, 200],
                },
            );
            for level in [None, Some(6)] {
                let blob = encode_chunk(&chunk, level);
                let (back, report) = decode_chunk(&blob, chunk.pos).expect("decodes");
                assert_eq!(report, DecodeReport::default());
                assert_eq!(back, chunk);
            }
        }
    }

    #[test]
    fn wrong_slot_is_rejected() {
        let chunk = Chunk::empty(ChunkPos::new(1, 1), -64, 384, 0);
        let blob = encode_chunk(&chunk, Some(1));
        assert!(decode_chunk(&blob, ChunkPos::new(2, 1)).is_err());
    }
}
