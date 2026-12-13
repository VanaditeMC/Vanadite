//! Building `level_chunk_with_light` packets from world chunks.

use vanadite_packets::Packet;
use vanadite_packets::play::{Heightmap, LevelChunkWithLight, LightData, LightUpdate, heightmap};
use vanadite_protocol::types::ByteArray;
use vanadite_protocol::{BitSet, VarInt};
use vanadite_world::ChunkEntry;
use vanadite_world::light::LightColumn;

/// Encodes a chunk column with both light channels.
pub fn chunk_payload(entry: &ChunkEntry) -> Vec<u8> {
    let chunk = entry.read();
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

    LevelChunkWithLight {
        x: chunk.pos.x,
        z: chunk.pos.z,
        heightmaps,
        data: ByteArray(data),
        block_entities: Vec::new(),
        light: light_data(&entry.light(), None),
    }
    .to_payload()
}

/// During streaming every layer is present or explicitly empty. Subsequent
/// edits only send changed layers, including masks to clear removed sources.
fn light_data(current: &LightColumn, previous: Option<&LightColumn>) -> LightData {
    let bits = current.layers();
    let mut light = LightData {
        sky_mask: BitSet::with_bits(bits),
        block_mask: BitSet::with_bits(bits),
        empty_sky_mask: BitSet::with_bits(bits),
        empty_block_mask: BitSet::with_bits(bits),
        sky_light: Vec::new(),
        block_light: Vec::new(),
    };
    for (sky, mask, empty, arrays) in [
        (
            true,
            &mut light.sky_mask,
            &mut light.empty_sky_mask,
            &mut light.sky_light,
        ),
        (
            false,
            &mut light.block_mask,
            &mut light.empty_block_mask,
            &mut light.block_light,
        ),
    ] {
        for i in 0..bits {
            if previous.is_some_and(|old| current.unchanged(old, i, sky)) {
                continue;
            }
            match current.packed(i, sky) {
                Some(arr) => {
                    mask.set(i);
                    arrays.push(ByteArray((arr as Box<[u8]>).into_vec()));
                }
                None => empty.set(i),
            }
        }
    }
    light
}

impl super::Game {
    pub(super) fn sync_lighting(&mut self) {
        for change in self.world.relight(self.executor.pool()) {
            let mut viewers = self
                .players
                .iter_mut()
                .filter(|p| p.loaded.contains(&change.pos))
                .peekable();
            if viewers.peek().is_none() {
                continue;
            }
            let payload = LightUpdate {
                x: VarInt(change.pos.x),
                z: VarInt(change.pos.z),
                light: light_data(&change.after, Some(&change.before)),
            }
            .to_payload();
            for player in viewers {
                if !player.sink.send_payload(payload.clone()) {
                    player
                        .removed
                        .get_or_insert_with(|| "connection too slow or closed".into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_packets::split_payload;
    use vanadite_world::{ChunkPos, Geometry, TerrainGenerator, WorldGenerator};

    #[test]
    fn lit_furnace_changes_only_block_light_and_clears_the_mask_on_extinguish() {
        let mut chunk = vanadite_world::Chunk::empty(ChunkPos::new(-1, 0), -16, 32, 0);
        let furnace = vanadite_data::default_state("minecraft:furnace");
        chunk.set_block(-1, 0, 0, furnace);
        let cold = LightColumn::new(&chunk);
        chunk.set_block(-1, 0, 0, furnace.with("lit", "true"));
        let hot = LightColumn::new(&chunk);
        let delta = light_data(&hot, Some(&cold));
        assert_eq!(count(&delta.sky_mask) + count(&delta.empty_sky_mask), 0);
        assert_eq!(count(&delta.block_mask), 2);
        assert_eq!(delta.block_light[1].0[7] >> 4, 13);
        let payload = LightUpdate {
            x: VarInt(-1),
            z: VarInt(0),
            light: light_data(&cold, Some(&hot)),
        }
        .to_payload();
        let (id, body) = split_payload(&payload).expect("id");
        assert_eq!(id, LightUpdate::ID);
        let clear = LightUpdate::from_body(body).expect("update");
        assert_eq!(clear.x.0, -1);
        assert_eq!(count(&clear.light.empty_block_mask), 2);
        assert!(clear.light.block_light.is_empty());
        assert!(clear.light.sky_light.is_empty());
    }

    #[test]
    fn chunk_packet_decodes_and_section_data_is_consistent() {
        let g = Geometry {
            min_y: -64,
            height: 384,
            sea_level: 63,
            biome: 0,
        };
        let chunk = TerrainGenerator::new(3, g).generate(ChunkPos::new(2, -1));
        let payload = chunk_payload(&ChunkEntry::new(chunk, false));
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
            skip_container(&mut r);
            skip_container(&mut r);
        }
        assert_eq!(r.remaining(), 0);
    }

    fn count(b: &BitSet) -> usize {
        b.0.iter().map(|w| w.count_ones() as usize).sum()
    }

    fn skip_container(r: &mut vanadite_protocol::Reader<'_>) {
        let bits = r.u8().expect("bits");
        if bits == 0 {
            r.var_int().expect("value");
            return;
        }
        if bits <= 8 {
            let n = r.var_int().expect("palette len");
            for _ in 0..n {
                r.var_int().expect("entry");
            }
        }
        let per = 64 / bits as usize;
        r.take(4096usize.div_ceil(per) * 8).expect("data");
    }
}
