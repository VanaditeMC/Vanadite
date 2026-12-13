//! Block states use their wire representation. Biome samples stay compact in
//! memory and VWF, and expand to block resolution when sent to the client.

/// Which kind of values a container stores; determines size and bit-width rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    /// 16×16×16 block states.
    Blocks,
    /// 4×4×4 biomes.
    Biomes,
}

impl ContainerKind {
    pub const fn entries(self) -> usize {
        match self {
            ContainerKind::Blocks => 4096,
            ContainerKind::Biomes => 64,
        }
    }

    /// Smallest and largest bit width that still uses a palette.
    const fn indirect_range(self) -> (u8, u8) {
        match self {
            ContainerKind::Blocks => (4, 8),
            ContainerKind::Biomes => (1, 3),
        }
    }

    /// Bit width of the direct (global id) form, derived from the registry size like the client does.
    fn direct_bits(self) -> u8 {
        let count = match self {
            ContainerKind::Blocks => vanadite_data::BlockState::count(),
            ContainerKind::Biomes => crate::biome_count(),
        };
        ceil_log2(count).max(1)
    }
}

fn ceil_log2(n: u32) -> u8 {
    if n <= 1 {
        0
    } else {
        (32 - (n - 1).leading_zeros()) as u8
    }
}

/// A container of `kind.entries()` global ids. Equality compares contents, not representation.
#[derive(Debug, Clone)]
pub struct PalettedContainer {
    kind: ContainerKind,
    /// 0 = single value, otherwise bits per entry.
    bits: u8,
    /// Palette for single/indirect forms; empty in direct form.
    palette: Vec<u32>,
    data: Vec<u64>,
}

impl PartialEq for PalettedContainer {
    fn eq(&self, other: &Self) -> bool {
        if self.kind != other.kind {
            return false;
        }
        if self.bits == other.bits && self.palette == other.palette && self.data == other.data {
            return true;
        }
        (0..self.kind.entries()).all(|i| self.get(i) == other.get(i))
    }
}

impl Eq for PalettedContainer {}

impl PalettedContainer {
    pub fn new(kind: ContainerKind, value: u32) -> Self {
        Self {
            kind,
            bits: 0,
            palette: vec![value],
            data: Vec::new(),
        }
    }

    /// Builds a container from all `kind.entries()` values in index order, choosing the smallest form.
    pub fn from_values(kind: ContainerKind, values: &[u32]) -> Self {
        assert_eq!(values.len(), kind.entries(), "wrong number of values");
        let mut palette: Vec<u32> = Vec::new();
        for &v in values {
            if !palette.contains(&v) {
                palette.push(v);
                if palette.len() > 1 << kind.indirect_range().1 {
                    break;
                }
            }
        }
        if palette.len() == 1 {
            return Self::new(kind, palette[0]);
        }
        let (min, max) = kind.indirect_range();
        let needed = ceil_log2(palette.len() as u32);
        let mut c = if needed > max {
            let bits = kind.direct_bits();
            Self {
                kind,
                bits,
                palette: Vec::new(),
                data: vec![0; kind.entries().div_ceil(Self::per_long(bits))],
            }
        } else {
            let bits = needed.max(min);
            Self {
                kind,
                bits,
                palette,
                data: vec![0; kind.entries().div_ceil(Self::per_long(bits))],
            }
        };
        if c.is_direct() {
            for (i, &v) in values.iter().enumerate() {
                c.raw_set(i, v);
            }
        } else {
            let index: std::collections::HashMap<u32, u32> = c
                .palette
                .iter()
                .enumerate()
                .map(|(i, &v)| (v, i as u32))
                .collect();
            for (i, v) in values.iter().enumerate() {
                c.raw_set(i, index.get(v).copied().unwrap_or(0));
            }
        }
        c
    }

    /// All values in index order.
    pub fn values(&self) -> Vec<u32> {
        (0..self.kind.entries()).map(|i| self.get(i)).collect()
    }

    pub fn kind(&self) -> ContainerKind {
        self.kind
    }

    fn is_direct(&self) -> bool {
        self.bits != 0 && self.palette.is_empty()
    }

    fn per_long(bits: u8) -> usize {
        64 / bits as usize
    }

    fn raw_get(&self, index: usize) -> u32 {
        let per = Self::per_long(self.bits);
        let word = self.data[index / per];
        let shift = (index % per) * self.bits as usize;
        ((word >> shift) & ((1u64 << self.bits) - 1)) as u32
    }

    fn raw_set(&mut self, index: usize, value: u32) {
        let per = Self::per_long(self.bits);
        let shift = (index % per) * self.bits as usize;
        let mask = ((1u64 << self.bits) - 1) << shift;
        let word = &mut self.data[index / per];
        *word = (*word & !mask) | ((u64::from(value) << shift) & mask);
    }

    pub fn get(&self, index: usize) -> u32 {
        debug_assert!(index < self.kind.entries());
        if self.bits == 0 {
            self.palette[0]
        } else if self.is_direct() {
            self.raw_get(index)
        } else {
            self.palette[self.raw_get(index) as usize]
        }
    }

    /// Sets a value and returns the previous one.
    pub fn set(&mut self, index: usize, value: u32) -> u32 {
        let old = self.get(index);
        if old == value {
            return old;
        }
        if self.is_direct() {
            self.raw_set(index, value);
            return old;
        }
        let palette_index = match self.palette.iter().position(|&v| v == value) {
            Some(i) => i,
            None => {
                self.palette.push(value);
                let needed = ceil_log2(self.palette.len() as u32);
                let (min, max) = self.kind.indirect_range();
                if needed > max {
                    self.repack(self.kind.direct_bits(), true);
                    self.raw_set(index, value);
                    return old;
                }
                if self.bits == 0 || needed > self.bits {
                    self.repack(needed.max(min), false);
                }
                self.palette.len() - 1
            }
        };
        self.raw_set(index, palette_index as u32);
        old
    }

    /// Rewrites the data with a new bit width; `direct` switches to global ids.
    fn repack(&mut self, bits: u8, direct: bool) {
        let len = self.kind.entries();
        let values: Vec<u32> = (0..len).map(|i| self.get(i)).collect();
        let per = Self::per_long(bits);
        let old_palette = std::mem::take(&mut self.palette);
        self.bits = bits;
        self.data = vec![0; len.div_ceil(per)];
        if direct {
            for (i, v) in values.into_iter().enumerate() {
                self.raw_set(i, v);
            }
        } else {
            self.palette = old_palette;
            for (i, v) in values.into_iter().enumerate() {
                let p = self.palette.iter().position(|&x| x == v).unwrap_or(0);
                self.raw_set(i, p as u32);
            }
        }
    }

    /// Distinct values (for a direct container this scans the data).
    pub fn distinct_values(&self) -> Vec<u32> {
        if !self.is_direct() {
            return self.palette.clone();
        }
        let mut v: Vec<u32> = (0..self.kind.entries()).map(|i| self.raw_get(i)).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Writes the network form: bits, palette (if any), packed data without length prefix.
    pub fn write_network(&self, out: &mut Vec<u8>) {
        if self.kind == ContainerKind::Biomes && self.bits != 0 {
            self.write_block_biomes(out);
            return;
        }
        out.push(self.bits);
        if self.bits == 0 {
            write_var_u32(out, self.palette[0]);
            return;
        }
        if !self.is_direct() {
            write_var_u32(out, self.palette.len() as u32);
            for &v in &self.palette {
                write_var_u32(out, v);
            }
        }
        for w in &self.data {
            out.extend_from_slice(&w.to_be_bytes());
        }
    }

    /// 26.4 uses 16³ biome entries for a level section. The 4³ noise
    /// samples in VWF each cover a cube with a side length of four blocks.
    fn write_block_biomes(&self, out: &mut Vec<u8>) {
        // Even a direct noise palette has at most 64 distinct values, so the
        // expanded section always fits an indirect biome palette (1..=8 bits).
        let mut palette = [0u32; 64];
        let mut count = 0;
        let mut indices = [0u64; 64];
        for (i, index) in indices.iter_mut().enumerate() {
            let biome = self.get(i);
            let slot = palette[..count]
                .iter()
                .position(|&id| id == biome)
                .unwrap_or_else(|| {
                    palette[count] = biome;
                    count += 1;
                    count - 1
                });
            *index = slot as u64;
        }
        let bits = ceil_log2(count as u32);
        out.push(bits);
        if bits == 0 {
            write_var_u32(out, palette[0]);
            return;
        }
        write_var_u32(out, count as u32);
        for &id in &palette[..count] {
            write_var_u32(out, id);
        }

        // X varies fastest. Values never straddle a 64-bit word.
        let per = Self::per_long(bits);
        let mut word = 0u64;
        let mut used = 0;
        for y in 0..16 {
            for z in 0..16 {
                let row = (y >> 2) * 16 + (z >> 2) * 4;
                for &index in &indices[row..row + 4] {
                    for _ in 0..4 {
                        word |= index << (used * usize::from(bits));
                        used += 1;
                        if used == per {
                            out.extend_from_slice(&word.to_be_bytes());
                            word = 0;
                            used = 0;
                        }
                    }
                }
            }
        }
        if used > 0 {
            out.extend_from_slice(&word.to_be_bytes());
        }
    }

    /// Iterates `(value, count)` pairs over all entries.
    pub fn counts(&self) -> Vec<(u32, usize)> {
        if self.bits == 0 {
            return vec![(self.palette[0], self.kind.entries())];
        }
        let mut map: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        for i in 0..self.kind.entries() {
            *map.entry(self.get(i)).or_default() += 1;
        }
        map.into_iter().collect()
    }
}

fn write_var_u32(out: &mut Vec<u8>, mut v: u32) {
    loop {
        if v & !0x7f == 0 {
            out.push(v as u8);
            return;
        }
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_through_all_forms() {
        let mut c = PalettedContainer::new(ContainerKind::Blocks, 0);
        assert_eq!(c.bits, 0);
        c.set(5, 1);
        assert_eq!(c.bits, 4);
        for v in 2..20u32 {
            c.set(v as usize * 7, v);
        }
        assert_eq!(c.bits, 5);
        for v in 20..300u32 {
            c.set(v as usize * 13 % 4096, v + 1000);
        }
        assert!(
            c.is_direct(),
            "more than 256 values must use the direct form"
        );
        assert_eq!(c.get(5), 1);
        assert_eq!(c.get(0), 0);
    }

    #[test]
    fn matches_a_reference_model() {
        let mut c = PalettedContainer::new(ContainerKind::Blocks, 9);
        let mut model = vec![9u32; 4096];
        let mut seed = 0x1234_5678_u64;
        for _ in 0..20_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let i = (seed % 4096) as usize;
            let v = ((seed >> 20) % 40) as u32;
            assert_eq!(c.set(i, v), model[i]);
            model[i] = v;
        }
        for (i, v) in model.iter().enumerate() {
            assert_eq!(c.get(i), *v);
        }
    }

    #[test]
    fn block_resolution_biomes_keep_xyz_order_and_word_padding() {
        for distinct in [1u32, 2, 3, 5, 9, 17, 33, 64] {
            let samples: Vec<_> = (0..64).map(|i| (i * 23) % distinct).collect();
            let b = PalettedContainer::from_values(ContainerKind::Biomes, &samples);
            let mut out = Vec::new();
            b.write_network(&mut out);
            if distinct == 1 {
                assert_eq!(out, [0, 0]);
                continue;
            }
            // These test ids and palette lengths all fit one VarInt byte.
            let bits = out[0] as usize;
            let n = out[1] as usize;
            assert_eq!(n, distinct as usize);
            let per = 64 / bits;
            let packed = &out[2 + n..];
            assert_eq!(packed.len(), 4096usize.div_ceil(per) * 8);
            for i in 0..4096 {
                let w = i / per * 8;
                let word = u64::from_be_bytes(packed[w..w + 8].try_into().expect("word"));
                let idx = ((word >> (i % per * bits)) & ((1 << bits) - 1)) as usize;
                let (x, y, z) = (i % 16, i / 256, (i / 16) % 16);
                assert_eq!(
                    u32::from(out[2 + idx]),
                    samples[(y / 4) * 16 + (z / 4) * 4 + x / 4]
                );
            }
        }
    }

    #[test]
    fn network_size_matches_spec() {
        let single = PalettedContainer::new(ContainerKind::Blocks, 1);
        let mut out = Vec::new();
        single.write_network(&mut out);
        assert_eq!(out, vec![0, 1]);

        let mut c = PalettedContainer::new(ContainerKind::Blocks, 0);
        c.set(0, 1);
        let mut out = Vec::new();
        c.write_network(&mut out);
        // bits + palette len + 2 ids + 256 longs (16 entries per long)
        assert_eq!(out.len(), 1 + 1 + 2 + 256 * 8);

        let mut b = PalettedContainer::new(ContainerKind::Biomes, 0);
        b.set(3, 1);
        let mut out = Vec::new();
        b.write_network(&mut out);
        // 4096 block-resolution biomes at one bit per entry.
        assert_eq!(out.len(), 1 + 1 + 2 + 64 * 8);
    }
}

#[cfg(test)]
mod from_values_tests {
    use super::*;

    #[test]
    fn from_values_equals_incremental_build() {
        for distinct in [1u32, 2, 17, 255, 300] {
            let values: Vec<u32> = (0..4096u32).map(|i| (i * 7919) % distinct).collect();
            let built = PalettedContainer::from_values(ContainerKind::Blocks, &values);
            assert_eq!(built.values(), values, "{distinct} distinct values");
        }
    }
}
