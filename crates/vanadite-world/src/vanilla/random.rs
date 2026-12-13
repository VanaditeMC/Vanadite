//! The random sources of vanilla world generation: Xoroshiro128++ seeded through a
//! SplitMix-style mixer, and positional derivation of independent sources from names and block
//! positions. Everything is a pure function of the world seed.

/// Xoroshiro128++ with the conversions world generation uses.
#[derive(Debug, Clone)]
pub struct Xoroshiro {
    lo: u64,
    hi: u64,
}

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;
const SILVER: u64 = 0x6A09_E667_F3BC_C909;

/// The Stafford "mix 13" finaliser.
fn mix_stafford(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Xoroshiro {
    /// A source from 128 bits of state; the all-zero state is replaced by a fixed one.
    pub fn from_state(lo: u64, hi: u64) -> Self {
        if lo | hi == 0 {
            Self {
                lo: GOLDEN,
                hi: SILVER,
            }
        } else {
            Self { lo, hi }
        }
    }

    /// A source from a 64-bit seed, spread over 128 bits.
    pub fn from_seed(seed: u64) -> Self {
        let lo = seed ^ SILVER;
        let hi = lo.wrapping_add(GOLDEN);
        Self::from_state(mix_stafford(lo), mix_stafford(hi))
    }

    pub fn next_u64(&mut self) -> u64 {
        let (lo, mut hi) = (self.lo, self.hi);
        let out = lo.wrapping_add(hi).rotate_left(17).wrapping_add(lo);
        hi ^= lo;
        self.lo = lo.rotate_left(49) ^ hi ^ (hi << 21);
        self.hi = hi.rotate_left(28);
        out
    }

    fn next_bits(&mut self, bits: u32) -> u64 {
        self.next_u64() >> (64 - bits)
    }

    /// The low 32 bits as a signed integer.
    pub fn next_i32(&mut self) -> i32 {
        self.next_u64() as i32
    }

    /// A uniform integer in `0..bound` (`bound > 0`) by multiply-and-reject.
    pub fn next_bounded(&mut self, bound: u32) -> u32 {
        let bound = u64::from(bound);
        let mut product = u64::from(self.next_i32() as u32) * bound;
        if product & 0xFFFF_FFFF < bound {
            let threshold = (bound.wrapping_neg() & 0xFFFF_FFFF) % bound;
            while product & 0xFFFF_FFFF < threshold {
                product = u64::from(self.next_i32() as u32) * bound;
            }
        }
        (product >> 32) as u32
    }

    pub fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 != 0
    }

    pub fn next_f64(&mut self) -> f64 {
        // The scale is a float constant slightly off 2^-53, widened to double.
        self.next_bits(53) as f64 * f64::from(1.110_223e-16_f32)
    }

    pub fn next_f32(&mut self) -> f32 {
        self.next_bits(24) as f32 * 5.960_464_5e-8_f32
    }

    /// A derivation source for independent named or positional sources.
    pub fn fork_positional(&mut self) -> Positional {
        Positional {
            lo: self.next_u64(),
            hi: self.next_u64(),
        }
    }
}

/// Derives independent sources from a name or a block position.
#[derive(Debug, Clone, Copy)]
pub struct Positional {
    lo: u64,
    hi: u64,
}

impl Positional {
    /// The source for a name, such as a noise identifier.
    pub fn from_name(&self, name: &str) -> Xoroshiro {
        let digest = md5(name.as_bytes());
        let a = u64::from_be_bytes(digest[..8].try_into().unwrap_or_default());
        let b = u64::from_be_bytes(digest[8..].try_into().unwrap_or_default());
        Xoroshiro::from_state(a ^ self.lo, b ^ self.hi)
    }

    /// The source for a block position.
    pub fn at(&self, x: i32, y: i32, z: i32) -> Xoroshiro {
        Xoroshiro::from_state(position_hash(x, y, z) as u64 ^ self.lo, self.hi)
    }
}

/// The classic block position hash.
pub fn position_hash(x: i32, y: i32, z: i32) -> i64 {
    let mut h = i64::from(x.wrapping_mul(3_129_871)) ^ (i64::from(z) * 116_129_781) ^ i64::from(y);
    h = h
        .wrapping_mul(h)
        .wrapping_mul(42_317_861)
        .wrapping_add(h.wrapping_mul(11));
    h >> 16
}

/// MD5 (RFC 1321), used to turn names into seeds.
pub fn md5(input: &[u8]) -> [u8; 16] {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    // K[i] = floor(|sin(i + 1)| * 2^32).
    let constants: [u32; 64] =
        std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32);
    let mut state: [u32; 4] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476];
    let mut message = input.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((input.len() as u64).wrapping_mul(8)).to_le_bytes());
    for block in message.as_chunks::<64>().0 {
        let words: [u32; 16] = std::array::from_fn(|i| {
            u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ])
        });
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let rotated = a
                .wrapping_add(f)
                .wrapping_add(constants[i])
                .wrapping_add(words[g])
                .rotate_left(SHIFTS[i]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(rotated);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0u8; 16];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn md5_matches_the_rfc_test_suite() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(&md5(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            )),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn bounded_values_stay_in_range() {
        let mut random = Xoroshiro::from_seed(42);
        for bound in [1, 2, 3, 7, 256, 1000] {
            for _ in 0..100 {
                assert!(random.next_bounded(bound) < bound);
            }
        }
        let f = random.next_f64();
        assert!((0.0..1.0).contains(&f));
    }
}

/// SHA-256 (FIPS 180-4), used to derive the biome zoom seed.
pub fn sha256(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = input.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((input.len() as u64).wrapping_mul(8)).to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// The seed of the fuzzy biome lookup: the first eight bytes of the SHA-256 of the
/// little-endian world seed.
pub fn biome_zoom_seed(seed: i64) -> i64 {
    let digest = sha256(&seed.to_le_bytes());
    i64::from_le_bytes(digest[..8].try_into().unwrap_or_default())
}

/// One step of the linear congruential mixer of the biome lookup.
fn lcg(state: i64, add: i64) -> i64 {
    state
        .wrapping_mul(
            state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407),
        )
        .wrapping_add(add)
}

fn fiddle(state: i64) -> f64 {
    let d = f64::from((state >> 24).rem_euclid(1024) as i32) / 1024.0;
    (d - 0.5) * 0.9
}

/// The quart position whose biome a block uses: each block picks, among the eight
/// surrounding quart corners, the one closest after a seeded jitter.
pub fn zoomed_quart(zoom_seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    let (bx, by, bz) = (x - 2, y - 2, z - 2);
    let (qx, qy, qz) = (bx >> 2, by >> 2, bz >> 2);
    let (fx, fy, fz) = (
        f64::from(bx & 3) / 4.0,
        f64::from(by & 3) / 4.0,
        f64::from(bz & 3) / 4.0,
    );
    let mut best = 0;
    let mut best_distance = f64::INFINITY;
    for corner in 0..8 {
        let (ox, oy, oz) = ((corner >> 2) & 1, (corner >> 1) & 1, corner & 1);
        let (cx, cy, cz) = (qx + ox, qy + oy, qz + oz);
        let (dx, dy, dz) = (fx - f64::from(ox), fy - f64::from(oy), fz - f64::from(oz));
        let mut s = lcg(zoom_seed, i64::from(cx));
        s = lcg(s, i64::from(cy));
        s = lcg(s, i64::from(cz));
        s = lcg(s, i64::from(cx));
        s = lcg(s, i64::from(cy));
        s = lcg(s, i64::from(cz));
        let jx = fiddle(s);
        s = lcg(s, zoom_seed);
        let jy = fiddle(s);
        s = lcg(s, zoom_seed);
        let jz = fiddle(s);
        let distance = (dz + jz) * (dz + jz) + (dy + jy) * (dy + jy) + (dx + jx) * (dx + jx);
        if best_distance > distance {
            best = corner;
            best_distance = distance;
        }
    }
    (
        qx + ((best >> 2) & 1),
        qy + ((best >> 1) & 1),
        qz + (best & 1),
    )
}

#[cfg(test)]
mod hash_tests {
    use super::sha256;

    #[test]
    fn sha256_matches_the_standard_vectors() {
        let hex = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
}
