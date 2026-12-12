//! Chunk columns and sections.

use vanadite_data::{BlockState, Fluid};

use crate::palette::{ContainerKind, PalettedContainer};

/// Position of a chunk column in chunk coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct ChunkPos {
    pub x: i32,
    pub z: i32,
}

impl ChunkPos {
    pub const fn new(x: i32, z: i32) -> Self {
        Self { x, z }
    }

    pub fn from_block(x: i32, z: i32) -> Self {
        Self {
            x: x >> 4,
            z: z >> 4,
        }
    }

    /// Chebyshev distance, the metric used for view distance.
    pub fn distance(self, other: ChunkPos) -> i32 {
        (self.x - other.x).abs().max((self.z - other.z).abs())
    }

    /// Region file coordinates for regions of 32×32 chunks.
    pub fn region(self) -> (i32, i32) {
        (self.x >> 5, self.z >> 5)
    }
}

/// A block position in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    pub fn chunk(self) -> ChunkPos {
        ChunkPos::from_block(self.x, self.z)
    }
}

/// A 16×16×16 section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub blocks: PalettedContainer,
    pub biomes: PalettedContainer,
    non_air: u16,
    fluids: u16,
}

impl Section {
    pub fn filled(state: BlockState, biome: u32) -> Self {
        let mut s = Self {
            blocks: PalettedContainer::new(ContainerKind::Blocks, state.0),
            biomes: PalettedContainer::new(ContainerKind::Biomes, biome),
            non_air: 0,
            fluids: 0,
        };
        s.recount();
        s
    }

    pub fn from_containers(blocks: PalettedContainer, biomes: PalettedContainer) -> Self {
        let mut s = Self {
            blocks,
            biomes,
            non_air: 0,
            fluids: 0,
        };
        s.recount();
        s
    }

    fn recount(&mut self) {
        let (mut non_air, mut fluids) = (0usize, 0usize);
        for (v, n) in self.blocks.counts() {
            let state = BlockState(v);
            if !state.is_air() {
                non_air += n;
            }
            if state.fluid() != Fluid::None {
                fluids += n;
            }
        }
        self.non_air = non_air as u16;
        self.fluids = fluids as u16;
    }

    pub fn is_empty(&self) -> bool {
        self.non_air == 0
    }

    pub fn non_air_count(&self) -> u16 {
        self.non_air
    }

    #[inline]
    pub fn index(x: usize, y: usize, z: usize) -> usize {
        (y << 8) | (z << 4) | x
    }

    pub fn get(&self, x: usize, y: usize, z: usize) -> BlockState {
        BlockState(self.blocks.get(Self::index(x, y, z)))
    }

    pub fn set(&mut self, x: usize, y: usize, z: usize, state: BlockState) -> BlockState {
        let old = BlockState(self.blocks.set(Self::index(x, y, z), state.0));
        if old != state {
            if old.is_air() != state.is_air() {
                if state.is_air() {
                    self.non_air -= 1
                } else {
                    self.non_air += 1
                }
            }
            let (was, is) = (old.fluid() != Fluid::None, state.fluid() != Fluid::None);
            if was != is {
                if is {
                    self.fluids += 1
                } else {
                    self.fluids -= 1
                }
            }
        }
        old
    }

    /// Network form: block count, fluid count, block states, biomes.
    pub fn write_network(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.non_air as i16).to_be_bytes());
        out.extend_from_slice(&(self.fluids as i16).to_be_bytes());
        self.blocks.write_network(out);
        self.biomes.write_network(out);
    }
}

/// A full chunk column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub pos: ChunkPos,
    pub min_y: i32,
    pub sections: Vec<Section>,
}

impl Chunk {
    pub fn empty(pos: ChunkPos, min_y: i32, height: i32, biome: u32) -> Self {
        let n = (height / 16) as usize;
        Self {
            pos,
            min_y,
            sections: (0..n)
                .map(|_| Section::filled(BlockState::AIR, biome))
                .collect(),
        }
    }

    pub fn height(&self) -> i32 {
        self.sections.len() as i32 * 16
    }

    pub fn max_y(&self) -> i32 {
        self.min_y + self.height()
    }

    fn locate(&self, x: i32, y: i32, z: i32) -> Option<(usize, usize, usize, usize)> {
        if y < self.min_y || y >= self.max_y() {
            return None;
        }
        let ry = (y - self.min_y) as usize;
        Some(((x & 15) as usize, ry & 15, (z & 15) as usize, ry >> 4))
    }

    /// Block at world coordinates (x/z are reduced to the column). Outside the height range: air.
    pub fn block(&self, x: i32, y: i32, z: i32) -> BlockState {
        match self.locate(x, y, z) {
            Some((lx, ly, lz, s)) => self.sections[s].get(lx, ly, lz),
            None => BlockState::AIR,
        }
    }

    /// Sets a block, returning the previous state, or `None` if `y` is outside the world.
    pub fn set_block(&mut self, x: i32, y: i32, z: i32, state: BlockState) -> Option<BlockState> {
        let (lx, ly, lz, s) = self.locate(x, y, z)?;
        Some(self.sections[s].set(lx, ly, lz, state))
    }

    /// Y of the block above the highest block matching `pred`, per column (x fastest), or `min_y`.
    fn heights(&self, pred: impl Fn(BlockState) -> bool) -> [i32; 256] {
        let mut out = [self.min_y; 256];
        for z in 0..16usize {
            for x in 0..16usize {
                'col: for (si, section) in self.sections.iter().enumerate().rev() {
                    if section.is_empty() {
                        continue;
                    }
                    for y in (0..16usize).rev() {
                        if pred(section.get(x, y, z)) {
                            out[z * 16 + x] = self.min_y + (si * 16 + y) as i32 + 1;
                            break 'col;
                        }
                    }
                }
            }
        }
        out
    }

    /// Packed heightmap longs as sent to the client (`ceil(log2(height + 1))` bits per entry,
    /// entries do not span longs).
    ///
    /// Currently every non-air block counts, which is exact for `WORLD_SURFACE` and an
    /// approximation for `MOTION_BLOCKING` (non-colliding blocks such as flowers also count).
    pub fn heightmap(&self) -> Vec<i64> {
        let heights = self.heights(|s| !s.is_air());
        let bits = (32 - (self.height() as u32).leading_zeros()) as usize;
        let per = 64 / bits;
        let mut longs = vec![0i64; 256usize.div_ceil(per)];
        for (i, h) in heights.iter().enumerate() {
            let v = (h - self.min_y) as u64;
            longs[i / per] |= (v << ((i % per) * bits)) as i64;
        }
        longs
    }

    /// Sky light per section from one below to one above the world (len = sections + 2).
    /// `None` means "all zero". Light travels straight down; water dims it by one per block and
    /// any other non-air block stops it. Horizontal propagation is not modelled yet.
    pub fn sky_light(&self) -> Vec<Option<Box<[u8; 2048]>>> {
        let n = self.sections.len();
        let mut out: Vec<Option<Box<[u8; 2048]>>> = (0..n + 2).map(|_| None).collect();
        out[n + 1] = Some(Box::new([0xff; 2048]));
        let mut level = [15u8; 256];
        for si in (0..n).rev() {
            let section = &self.sections[si];
            let mut arr = [0u8; 2048];
            let mut any = false;
            for y in (0..16usize).rev() {
                for z in 0..16usize {
                    for x in 0..16usize {
                        let col = z * 16 + x;
                        if level[col] > 0 && !section.is_empty() {
                            let s = section.get(x, y, z);
                            if !s.is_air() {
                                level[col] = if s.fluid() == Fluid::Water {
                                    level[col].saturating_sub(1)
                                } else {
                                    0
                                };
                            }
                        }
                        let l = level[col];
                        if l > 0 {
                            any = true;
                            let idx = Section::index(x, y, z);
                            arr[idx >> 1] |= l << ((idx & 1) * 4);
                        }
                    }
                }
            }
            if any {
                out[si + 1] = Some(Box::new(arr));
            }
        }
        out
    }

    /// Concatenated network form of all sections.
    pub fn write_sections(&self, out: &mut Vec<u8>) {
        for s in &self.sections {
            s.write_network(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_data::default_state;

    #[test]
    fn set_and_get_blocks_and_counts() {
        let mut c = Chunk::empty(ChunkPos::new(0, 0), -64, 384, 0);
        let stone = default_state("minecraft:stone");
        let water = default_state("minecraft:water");
        assert_eq!(c.set_block(3, -64, 5, stone), Some(BlockState::AIR));
        assert_eq!(c.set_block(3, 319, 5, water), Some(BlockState::AIR));
        assert_eq!(c.set_block(3, 320, 5, stone), None);
        assert_eq!(c.block(3, -64, 5), stone);
        assert_eq!(c.sections[0].non_air, 1);
        assert_eq!(c.sections[23].fluids, 1);
        c.set_block(3, 319, 5, BlockState::AIR);
        assert_eq!(c.sections[23].fluids, 0);
        assert!(c.sections[23].is_empty());
    }

    #[test]
    fn heightmap_packs_columns() {
        let mut c = Chunk::empty(ChunkPos::new(0, 0), -64, 384, 0);
        c.set_block(0, 64, 0, default_state("minecraft:stone"));
        let longs = c.heightmap();
        // 384 -> 9 bits, 7 per long, 37 longs
        assert_eq!(longs.len(), 37);
        assert_eq!(longs[0] & 0x1ff, 64 + 64 + 1);
    }

    #[test]
    fn sky_light_stops_at_solid_blocks() {
        let mut c = Chunk::empty(ChunkPos::new(0, 0), -64, 384, 0);
        for x in 0..16 {
            for z in 0..16 {
                c.set_block(x, 0, z, default_state("minecraft:stone"));
            }
        }
        let light = c.sky_light();
        assert_eq!(light.len(), 26);
        assert!(light[0].is_none(), "below the world is dark");
        assert!(
            light[1..5].iter().all(Option::is_none),
            "under the stone layer is dark"
        );
        assert!(light[25].is_some());
        let top = light[24].as_ref().expect("lit");
        assert_eq!(top[0] & 0xf, 15);
    }
}
