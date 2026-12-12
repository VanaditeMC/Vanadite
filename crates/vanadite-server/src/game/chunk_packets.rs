//! Building `level_chunk_with_light` packets from world chunks.

use vanadite_packets::Packet;
use vanadite_packets::play::{Heightmap, LevelChunkWithLight, LightData, heightmap};
use vanadite_protocol::types::ByteArray;
use vanadite_protocol::{BitSet, VarInt};
use vanadite_world::Chunk;

/// Encodes a chunk column with its sky light. Block light is not computed yet (all zero).
pub fn chunk_payload(chunk: &Chunk) -> Vec<u8> {
    let mut data = Vec::with_capacity(16 * 1024);
    chunk.write_sections(&mut data);
    let hm = chunk.heightmap();
    let heightmaps = [
        heightmap::WORLD_SURFACE,
        heightmap::MOTION_BLOCKING,
        heightmap::MOTION_BLOCKING_NO_LEAVES,
    ]
    .into_iter()
    .map(|kind| Heightmap {
        kind: VarInt(kind),
        data: hm.clone(),
    })
    .collect();

    let sky = chunk.sky_light();
    let bits = sky.len();
    let mut light = LightData {
        sky_mask: BitSet::with_bits(bits),
        block_mask: BitSet::with_bits(bits),
        empty_sky_mask: BitSet::with_bits(bits),
        empty_block_mask: BitSet::with_bits(bits),
        sky_light: Vec::new(),
        block_light: Vec::new(),
    };
    for (i, section) in sky.into_iter().enumerate() {
        match section {
            Some(arr) => {
                light.sky_mask.set(i);
                light.sky_light.push(ByteArray(arr.to_vec()));
            }
            None => light.empty_sky_mask.set(i),
        }
        light.empty_block_mask.set(i);
    }
    LevelChunkWithLight {
        x: chunk.pos.x,
        z: chunk.pos.z,
        heightmaps,
        data: ByteArray(data),
        block_entities: Vec::new(),
        light,
    }
    .to_payload()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_packets::split_payload;
    use vanadite_world::{ChunkPos, Geometry, TerrainGenerator, WorldGenerator};

    #[test]
    fn chunk_packet_decodes_and_section_data_is_consistent() {
        let g = Geometry {
            min_y: -64,
            height: 384,
            sea_level: 63,
            biome: 0,
        };
        let chunk = TerrainGenerator::new(3, g).generate(ChunkPos::new(2, -1));
        let payload = chunk_payload(&chunk);
        let (id, body) = split_payload(&payload).expect("id");
        assert_eq!(id, LevelChunkWithLight::ID);
        let p = LevelChunkWithLight::from_body(body).expect("decodes");
        assert_eq!((p.x, p.z), (2, -1));
        assert_eq!(p.light.sky_light.len() + count(&p.light.empty_sky_mask), 26);

        // Walk the section data the way the client does.
        let mut r = vanadite_protocol::Reader::new(&p.data.0);
        for _ in 0..24 {
            let _blocks = r.array::<2>().expect("count");
            let _fluids = r.array::<2>().expect("fluids");
            skip_container(&mut r, 4096, 15);
            skip_container(&mut r, 64, 7);
        }
        assert_eq!(r.remaining(), 0);
    }

    fn count(b: &BitSet) -> usize {
        b.0.iter().map(|w| w.count_ones() as usize).sum()
    }

    fn skip_container(r: &mut vanadite_protocol::Reader<'_>, entries: usize, direct_bits: u8) {
        let bits = r.u8().expect("bits");
        if bits == 0 {
            r.var_int().expect("value");
            return;
        }
        if bits < direct_bits {
            let n = r.var_int().expect("palette len");
            for _ in 0..n {
                r.var_int().expect("entry");
            }
        }
        let per = 64 / bits as usize;
        r.take(entries.div_ceil(per) * 8).expect("data");
    }
}
