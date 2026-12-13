//! Sky and emitted light in loaded columns. Local light is computed on the chunk
//! worker. At the end of a tick the changed columns and their immediate neighbours
//! are joined by flooding their shared faces. No saved light or global light grid.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use rayon::prelude::*;
use vanadite_data::BlockState;

use crate::{Chunk, ChunkEntry, ChunkPos, World};

const WEST: usize = 0;
const EAST: usize = 1;
const NORTH: usize = 2;
const SOUTH: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const SIDES: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Optics {
    emission: u8,
    loss: u8,
    sky: bool,
    /// Four quadrants of each face. This catches partial shapes such as two
    /// complementary slabs, without treating glass as an opaque collision box.
    faces: [u8; 6],
}

impl Optics {
    fn new(state: BlockState) -> Self {
        let loss = state.light_dampening();
        let mut faces = [0; 6];
        if state.occludes() && loss < 15 {
            for b in state.collision_boxes() {
                for (face, mask) in faces.iter_mut().enumerate() {
                    let (axis, a, c) = [(0, 1, 2), (2, 0, 1), (1, 0, 2)][face / 2];
                    if (face % 2 == 0 && b[axis] > 0.0) || (face % 2 == 1 && b[axis + 3] < 1.0) {
                        continue;
                    }
                    for i in 0..4 {
                        let u = (i % 2) as f64 * 0.5;
                        let v = (i / 2) as f64 * 0.5;
                        if b[a] <= u && b[a + 3] >= u + 0.5 && b[c] <= v && b[c + 3] >= v + 0.5 {
                            *mask |= 1 << i;
                        }
                    }
                }
            }
        }
        Self {
            emission: state.light_emission(),
            loss: loss.max(1),
            sky: loss == 0 && state.propagates_skylight_down(),
            faces,
        }
    }
}

fn table() -> &'static [Optics] {
    static TABLE: OnceLock<Vec<Optics>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..BlockState::count())
            .map(|i| Optics::new(BlockState(i)))
            .collect()
    })
}

pub(crate) fn properties_changed(old: BlockState, new: BlockState) -> bool {
    let optics = table();
    optics.get(old.0 as usize) != optics.get(new.0 as usize)
}

// One byte per lit block, high nibble sky and low nibble emitted light.
// All-dark and full-sky layers are shared across the whole world. Only layers
// that actually change during propagation are copied.
type Layer = Arc<[u8; 4096]>;

fn dark() -> &'static Layer {
    static DARK: OnceLock<Layer> = OnceLock::new();
    DARK.get_or_init(|| Arc::new([0; 4096]))
}

fn full_sky() -> &'static Layer {
    static SKY: OnceLock<Layer> = OnceLock::new();
    SKY.get_or_init(|| Arc::new([0xf0; 4096]))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightColumn(Vec<Layer>);

impl LightColumn {
    /// Seed direct skylight and block emitters, then spread sideways and up.
    pub fn new(chunk: &Chunk) -> Self {
        let optics = table();
        let mut out = Self(vec![dark().clone(); chunk.sections.len()]);
        let mut queue = VecDeque::new();
        let height = chunk.sections.len() * 16;
        let mut sky_floor = [height; 256];
        let mut above = [15; 256];
        let mut above_face = [0; 256];
        for (si, section) in chunk.sections.iter().enumerate().rev() {
            if section.is_empty() && above == [15; 256] && above_face == [0; 256] {
                out.0[si] = full_sky().clone();
                sky_floor.fill(si * 16);
                continue;
            }
            if section.blocks.distinct_values().into_iter().all(|id| {
                let op = optics[id as usize];
                op.loss == 15 && op.emission == 0
            }) {
                above.fill(0);
                above_face.fill(0);
                continue;
            }
            let mut layer = [0u8; 4096];
            for (i, dst) in layer.iter_mut().enumerate().rev() {
                let col = i & 255;
                let op = optics[section.blocks.get(i) as usize];
                let sky: u8 = if above_face[col] | op.faces[UP] == 15 {
                    0
                } else if above[col] == 15 && op.sky {
                    sky_floor[col] = si * 16 + (i >> 8);
                    15
                } else {
                    u8::saturating_sub(above[col], op.loss)
                };
                above[col] = sky;
                above_face[col] = op.faces[DOWN];
                *dst = (sky << 4) | op.emission;
                if op.emission > 1 || (2..15).contains(&sky) {
                    queue.push_back(si * 4096 + i);
                }
            }
            if layer != [0; 4096] {
                out.0[si] = if layer == [0xf0; 4096] {
                    full_sky().clone()
                } else {
                    Arc::new(layer)
                };
            }
        }

        // A direct sky cell can illuminate sideways only where the neighbouring
        // sky begins higher. Skip the vast empty volume above the terrain.
        for (col, &lo) in sky_floor.iter().enumerate() {
            let mut hi = lo;
            if col & 15 != 0 {
                hi = hi.max(sky_floor[col - 1]);
            }
            if col & 15 != 15 {
                hi = hi.max(sky_floor[col + 1]);
            }
            if col >= 16 {
                hi = hi.max(sky_floor[col - 16]);
            }
            if col < 240 {
                hi = hi.max(sky_floor[col + 16]);
            }
            for y in lo..hi {
                queue.push_back((y << 8) | col);
            }
        }
        out.flood(chunk, &mut queue);
        out
    }

    fn get(&self, index: usize) -> u8 {
        self.0[index >> 12][index & 4095]
    }

    /// The receiving block absorbs at least one step of non-direct light.
    /// Full opaque emitters (glowstone, lit furnaces) still emit outwards.
    fn offer(
        &mut self,
        chunk: &Chunk,
        index: usize,
        source: u8,
        source_face: u8,
        side: usize,
        queue: &mut VecDeque<usize>,
    ) {
        let old = self.get(index);
        if (source >> 4) <= (old >> 4) + 1 && (source & 15) <= (old & 15) + 1 {
            return;
        }
        let block = chunk.sections[index >> 12].blocks.get(index & 4095);
        let op = table()[block as usize];
        if source_face | op.faces[side] == 15 {
            return;
        }
        let sky = (source >> 4).saturating_sub(op.loss).max(old >> 4);
        let emitted = (source & 15).saturating_sub(op.loss).max(old & 15);
        let value = (sky << 4) | emitted;
        if value != old {
            Arc::make_mut(&mut self.0[index >> 12])[index & 4095] = value;
            if sky > 1 || emitted > 1 {
                queue.push_back(index);
            }
        }
    }

    fn flood(&mut self, chunk: &Chunk, queue: &mut VecDeque<usize>) {
        let len = self.0.len() * 4096;
        while let Some(i) = queue.pop_front() {
            let light = self.get(i);
            let faces = table()[chunk.sections[i >> 12].blocks.get(i & 4095) as usize].faces;
            if i & 15 != 0 {
                self.offer(chunk, i - 1, light, faces[WEST], EAST, queue);
            }
            if i & 15 != 15 {
                self.offer(chunk, i + 1, light, faces[EAST], WEST, queue);
            }
            if i & 240 != 0 {
                self.offer(chunk, i - 16, light, faces[NORTH], SOUTH, queue);
            }
            if i & 240 != 240 {
                self.offer(chunk, i + 16, light, faces[SOUTH], NORTH, queue);
            }
            if i >= 256 {
                self.offer(chunk, i - 256, light, faces[DOWN], UP, queue);
            }
            if i + 256 < len {
                self.offer(chunk, i + 256, light, faces[UP], DOWN, queue);
            }
        }
    }

    fn receive(
        &mut self,
        chunk: &Chunk,
        side: usize,
        source: &Self,
        neighbour: &Chunk,
        queue: &mut VecDeque<usize>,
    ) {
        let (start, other, step) = [(0, 15, 16), (15, 0, 16), (0, 240, 1), (240, 0, 1)][side];
        for (si, src) in source.0.iter().enumerate().take(self.0.len()) {
            if Arc::ptr_eq(src, dark()) || Arc::ptr_eq(src, &self.0[si]) {
                continue;
            }
            for y in 0..16 {
                for k in 0..16 {
                    let i = (y << 8) + k * step;
                    let light = src[i + other];
                    let idx = (si << 12) + i + start;
                    let old = self.get(idx);
                    if (light >> 4) <= (old >> 4) + 1 && (light & 15) <= (old & 15) + 1 {
                        continue;
                    }
                    let block = neighbour.sections[si].blocks.get(i + other);
                    let face = table()[block as usize].faces[side ^ 1];
                    self.offer(chunk, idx, light, face, side, queue);
                }
            }
        }
    }

    /// Wire layers include one boundary section below and one above the world.
    pub fn layers(&self) -> usize {
        self.0.len() + 2
    }

    fn layer(&self, i: usize) -> &Layer {
        match i {
            0 => dark(),
            i if i > self.0.len() => full_sky(),
            i => &self.0[i - 1],
        }
    }

    pub fn sky(&self, x: i32, relative_y: i32, z: i32) -> u8 {
        if relative_y < 0 {
            return 0;
        }
        self.layer(relative_y as usize / 16 + 1)
            [((relative_y as usize & 15) << 8) | ((z as usize & 15) << 4) | (x as usize & 15)]
            >> 4
    }

    /// Light at an index relative to the column minimum, with outdoor light reduced at night.
    pub fn brightness(&self, x: i32, relative_y: i32, z: i32, sky_darkening: u8) -> u8 {
        if relative_y < 0 {
            return 0;
        }
        let layer = self.layer(relative_y as usize / 16 + 1);
        let b =
            layer[((relative_y as usize & 15) << 8) | ((z as usize & 15) << 4) | (x as usize & 15)];
        (b & 15).max((b >> 4).saturating_sub(sky_darkening))
    }

    /// Omit channels that have not changed, even when the other channel changed.
    pub fn unchanged(&self, old: &Self, i: usize, sky: bool) -> bool {
        let (a, b) = (self.layer(i), old.layer(i));
        let mask = if sky { 0xf0 } else { 0x0f };
        Arc::ptr_eq(a, b) || a.iter().zip(b.iter()).all(|(x, y)| (x ^ y) & mask == 0)
    }

    /// Low half-byte first in section order (Y, Z, X); None means all zero.
    pub fn packed(&self, i: usize, sky: bool) -> Option<Box<[u8; 2048]>> {
        let layer = self.layer(i);
        if Arc::ptr_eq(layer, dark()) {
            return None;
        }
        if Arc::ptr_eq(layer, full_sky()) {
            return sky.then(|| Box::new([0xff; 2048]));
        }
        let mut out = Box::new([0; 2048]);
        let shift = if sky { 4 } else { 0 };
        for (byte, pair) in out.iter_mut().zip(layer.as_chunks::<2>().0) {
            *byte = ((pair[0] >> shift) & 15) | ((pair[1] >> shift) << 4);
        }
        (*out != [0; 2048]).then_some(out)
    }
}

#[derive(Debug)]
pub(crate) struct LightCache {
    local: LightColumn,
    visible: LightColumn,
}

impl LightCache {
    pub(crate) fn new(chunk: &Chunk) -> Self {
        let local = LightColumn::new(chunk);
        Self {
            visible: local.clone(),
            local,
        }
    }
}

impl ChunkEntry {
    pub fn light(&self) -> LightColumn {
        self.lighting.read().visible.clone()
    }
}

#[derive(Default)]
pub(crate) struct PendingLight(Mutex<BTreeMap<ChunkPos, bool>>);

impl PendingLight {
    pub fn rebuild(&self, pos: ChunkPos) {
        self.0.lock().insert(pos, true);
    }

    pub fn border(&self, pos: ChunkPos) {
        self.0.lock().entry(pos).or_insert(false);
    }
}

#[derive(Debug)]
pub struct LightChange {
    pub pos: ChunkPos,
    pub before: LightColumn,
    pub after: LightColumn,
}

impl World {
    /// Called once after region workers and block updates have finished. Reset
    /// affected columns to their local solution to remove stale light. An edit
    /// cannot change any column beyond the one-chunk ring: a lateral step loses
    /// at least one of the maximum 15 levels. The outer boundary remains fixed.
    pub fn relight(&self, pool: &rayon::ThreadPool) -> Vec<LightChange> {
        let changed = std::mem::take(&mut *self.pending_light.0.lock());
        if changed.is_empty() {
            return Vec::new();
        }
        let mut entries = BTreeMap::new();
        let mut rebuild = Vec::new();
        for (pos, edited) in changed {
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let at = ChunkPos::new(pos.x + dx, pos.z + dz);
                    if !entries.contains_key(&at)
                        && let Some(entry) = self.loaded_chunk(at)
                    {
                        entries.insert(at, entry);
                    }
                }
            }
            if edited && let Some(entry) = entries.get(&pos) {
                rebuild.push(entry.clone());
            }
        }
        if !rebuild.is_empty() {
            pool.install(|| {
                rebuild.par_iter().for_each(|entry| {
                    let local = LightColumn::new(&entry.read());
                    entry.lighting.write().local = local;
                })
            });
        }
        let mut work: BTreeMap<_, _> = entries
            .iter()
            .map(|(&pos, entry)| (pos, entry.lighting.read().local.clone()))
            .collect();
        let mut pending: BTreeSet<_> = entries.keys().copied().collect();
        let mut queue = VecDeque::new();
        while let Some(pos) = pending.pop_first() {
            let Some(mut light) = work.remove(&pos) else {
                continue;
            };
            let chunk = entries[&pos].read();
            for (side, &(dx, dz)) in SIDES.iter().enumerate() {
                let adjacent = ChunkPos::new(pos.x + dx, pos.z + dz);
                if let Some(source) = work.get(&adjacent) {
                    light.receive(&chunk, side, source, &entries[&adjacent].read(), &mut queue);
                } else if let Some(entry) = self.loaded_chunk(adjacent) {
                    light.receive(&chunk, side, &entry.light(), &entry.read(), &mut queue);
                }
            }
            if !queue.is_empty() {
                light.flood(&chunk, &mut queue);
                for (dx, dz) in SIDES {
                    let adjacent = ChunkPos::new(pos.x + dx, pos.z + dz);
                    if work.contains_key(&adjacent) {
                        pending.insert(adjacent);
                    }
                }
            }
            work.insert(pos, light);
        }
        work.into_iter()
            .filter_map(|(pos, after)| {
                let mut cache = entries[&pos].lighting.write();
                if cache.visible == after {
                    return None;
                }
                let before = std::mem::replace(&mut cache.visible, after.clone());
                Some(LightChange { pos, before, after })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlockPos, FlatGenerator, Geometry, NoStorage, SaveScope};
    use vanadite_data::default_state;

    fn at(light: &LightColumn, x: i32, y: i32, z: i32) -> (u8, u8) {
        let v = light.get((((y + 16) << 8) | ((z & 15) << 4) | (x & 15)) as usize);
        (v >> 4, v & 15)
    }

    fn flat() -> (World, rayon::ThreadPool) {
        let geometry = Geometry {
            min_y: -16,
            height: 32,
            sea_level: 0,
            biome: 0,
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .expect("workers");
        (
            World::new(
                "flat",
                geometry,
                Box::new(FlatGenerator::new(geometry)),
                Box::new(NoStorage),
            ),
            pool,
        )
    }

    #[test]
    fn skylight_spreads_under_an_overhang_and_does_not_wrap() {
        let mut chunk = Chunk::empty(ChunkPos::default(), -16, 32, 0);
        let stone = default_state("minecraft:stone");
        for x in 1..16 {
            for z in 0..16 {
                chunk.set_block(x, 0, z, stone);
            }
        }
        let light = LightColumn::new(&chunk);
        for y in -16..0 {
            for x in 0..16 {
                assert_eq!(at(&light, x, y, 8), (15 - x as u8, 0));
            }
        }
        assert_eq!(at(&light, 1, 0, 8), (0, 0));
    }

    #[test]
    fn generated_absorption_and_occluding_faces_apply_to_vertical_light() {
        for (name, sky) in [
            ("minecraft:glass", 15),
            ("minecraft:tinted_glass", 0),
            ("minecraft:water", 14),
            ("minecraft:oak_leaves", 14),
            ("minecraft:oak_slab", 15),
        ] {
            let mut chunk = Chunk::empty(ChunkPos::default(), -16, 32, 0);
            for x in 0..16 {
                for z in 0..16 {
                    chunk.set_block(x, 0, z, default_state(name));
                }
            }
            let light = LightColumn::new(&chunk);
            assert_eq!(at(&light, 8, 0, 8).0, sky, "{name}");
            let below = if name == "minecraft:oak_slab" {
                0
            } else if sky == 14 {
                13
            } else {
                sky
            };
            assert_eq!(at(&light, 8, -1, 8).0, below, "{name}");
        }
    }

    #[test]
    fn emitted_light_crosses_sections_and_is_packed_low_nibble_first() {
        let mut chunk = Chunk::empty(ChunkPos::default(), -16, 32, 0);
        chunk.set_block(0, 0, 0, default_state("minecraft:torch"));
        let light = LightColumn::new(&chunk);
        assert_eq!(light.packed(2, false).expect("torch")[0], 0xde);
        assert_eq!(light.packed(1, false).expect("lower")[1920], 0xcd);
        assert_eq!(at(&light, 1, 2, 3), (15, 8));
        assert_eq!(at(&light, 0, -14, 0), (15, 0));
        assert!(light.packed(0, false).is_none());
        assert!(light.packed(3, false).is_none());
    }

    #[test]
    fn joins_new_neighbours_across_a_negative_corner_then_removes_light() {
        let (world, pool) = flat();
        let pos = BlockPos::new(-1, 0, -1);
        let origin = world.load_or_generate(pos.chunk()).expect("source");
        world.set_block(pos, default_state("minecraft:glowstone"));
        world.relight(&pool);
        assert_eq!(at(&origin.light(), -1, 0, -1), (0, 15));
        let target = world.load_or_generate(ChunkPos::default()).expect("target");
        world.relight(&pool);
        assert_eq!(
            at(&target.light(), 0, 0, 0),
            (15, 0),
            "no path across a missing column"
        );
        world.load_or_generate(ChunkPos::new(-1, 0)).expect("link");
        let delta = world.relight(&pool);
        assert!(delta.iter().any(|d| d.pos == ChunkPos::default()));
        assert_eq!(at(&target.light(), 0, 0, 0), (15, 13));
        assert_eq!(at(&target.light(), 2, 1, 3), (15, 7));
        assert!(world.relight(&pool).is_empty());
        world.set_block(pos, BlockState::AIR);
        world.relight(&pool);
        assert_eq!(at(&target.light(), 0, 0, 0), (15, 0));
        assert_eq!(at(&origin.light(), -1, 0, -1), (15, 0));
    }

    #[test]
    fn removing_one_emitter_retains_the_other_and_unloading_clears_the_seam() {
        let (world, pool) = flat();
        let target = world.load_or_generate(ChunkPos::default()).expect("target");
        let a = BlockPos::new(16, 0, 3);
        let b = BlockPos::new(13, 0, 3);
        world.load_or_generate(a.chunk()).expect("source");
        let torch = default_state("minecraft:torch");
        world.set_block(a, torch);
        world.set_block(b, torch);
        world.relight(&pool);
        assert_eq!(at(&target.light(), 14, 0, 3), (15, 13));
        world.set_block(b, BlockState::AIR);
        world.relight(&pool);
        assert_eq!(at(&target.light(), 14, 0, 3), (15, 12));
        let stats = world
            .save(SaveScope::Unloading, |p| p == b.chunk())
            .expect("save");
        assert_eq!(stats.unloaded, 1);
        world.relight(&pool);
        assert_eq!(at(&target.light(), 14, 0, 3), (15, 0));
    }

    #[test]
    fn horizontal_sky_crosses_borders_and_disappears_when_roof_is_closed() {
        let (world, pool) = flat();
        let target = world.load_or_generate(ChunkPos::default()).expect("target");
        let stone = default_state("minecraft:stone");
        for x in 0..16 {
            for z in 0..16 {
                world.set_block(BlockPos::new(x, 1, z), stone);
            }
        }
        world.relight(&pool);
        assert_eq!(at(&target.light(), 0, 0, 5), (0, 0));
        world
            .load_or_generate(ChunkPos::new(-1, 0))
            .expect("neighbour");
        world.relight(&pool);
        assert_eq!(at(&target.light(), 0, 0, 5), (14, 0));
        assert_eq!(at(&target.light(), 12, 0, 5), (2, 0));
        for x in -16..0 {
            for z in 0..16 {
                world.set_block(BlockPos::new(x, 1, z), stone);
            }
        }
        world.relight(&pool);
        assert_eq!(at(&target.light(), 0, 0, 5), (0, 0));
    }
}
