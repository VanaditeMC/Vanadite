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
