//! Protocol data types that need more than a primitive encoding.

use crate::codec::{Decode, Encode, Reader, write_var_int, write_var_long};
use crate::{ProtocolError, Result};

/// A VarInt-encoded `i32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct VarInt(pub i32);

impl Encode for VarInt {
    fn encode(&self, out: &mut Vec<u8>) {
        write_var_int(out, self.0);
    }
}

impl Decode for VarInt {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        r.var_int().map(VarInt)
    }
}

/// A VarLong-encoded `i64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct VarLong(pub i64);

impl Encode for VarLong {
    fn encode(&self, out: &mut Vec<u8>) {
        write_var_long(out, self.0);
    }
}

impl Decode for VarLong {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        r.var_long().map(VarLong)
    }
}

/// A 128-bit UUID, stored most significant bits first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct Uuid(pub u128);

impl Uuid {
    pub const NIL: Uuid = Uuid(0);

    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Uuid(u128::from_be_bytes(bytes))
    }

    pub fn to_bytes(self) -> [u8; 16] {
        self.0.to_be_bytes()
    }

    /// Name-based UUID (version 3) from an MD5 digest of the name, as used for offline players.
    pub fn from_md5_digest(mut digest: [u8; 16]) -> Self {
        digest[6] = (digest[6] & 0x0f) | 0x30;
        digest[8] = (digest[8] & 0x3f) | 0x80;
        Uuid::from_bytes(digest)
    }

    /// Random UUID (version 4) from 16 random bytes.
    pub fn from_random_bytes(mut bytes: [u8; 16]) -> Self {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes)
    }

    /// Parses both the hyphenated and the compact 32-hex-digit form.
    pub fn parse(text: &str) -> Option<Self> {
        let hex: String = text.chars().filter(|c| *c != '-').collect();
        if hex.len() != 32 {
            return None;
        }
        u128::from_str_radix(&hex, 16).ok().map(Uuid)
    }

    pub fn to_hyphenated(self) -> String {
        let h = format!("{:032x}", self.0);
        format!(
            "{}-{}-{}-{}-{}",
            &h[0..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..32]
        )
    }
}

impl std::fmt::Display for Uuid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hyphenated())
    }
}

impl Encode for Uuid {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_bytes());
    }
}

impl Decode for Uuid {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Uuid::from_bytes(r.array()?))
    }
}

/// A block position packed into 64 bits (x: 26, z: 26, y: 12 bits, all signed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Position {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl Position {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    pub fn pack(self) -> i64 {
        ((i64::from(self.x) & 0x3ff_ffff) << 38)
            | ((i64::from(self.z) & 0x3ff_ffff) << 12)
            | (i64::from(self.y) & 0xfff)
    }

    pub fn unpack(v: i64) -> Self {
        Self {
            x: (v >> 38) as i32,
            y: ((v << 52) >> 52) as i32,
            z: ((v << 26) >> 38) as i32,
        }
    }

    /// Neighbour in the direction of a protocol face id (0 -Y, 1 +Y, 2 -Z, 3 +Z, 4 -X, 5 +X).
    pub fn offset_face(self, face: i32) -> Option<Self> {
        let (dx, dy, dz) = match face {
            0 => (0, -1, 0),
            1 => (0, 1, 0),
            2 => (0, 0, -1),
            3 => (0, 0, 1),
            4 => (-1, 0, 0),
            5 => (1, 0, 0),
            _ => return None,
        };
        Some(Self::new(self.x + dx, self.y + dy, self.z + dz))
    }
}

impl Encode for Position {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pack().encode(out);
    }
}

impl Decode for Position {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Position::unpack(i64::decode(r)?))
    }
}

/// A VarInt-length-prefixed array of longs representing a bit set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BitSet(pub Vec<u64>);

impl BitSet {
    pub fn with_bits(bits: usize) -> Self {
        BitSet(vec![0; bits.div_ceil(64)])
    }

    pub fn set(&mut self, bit: usize) {
        let word = bit / 64;
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1 << (bit % 64);
    }

    pub fn get(&self, bit: usize) -> bool {
        self.0
            .get(bit / 64)
            .is_some_and(|w| w & (1 << (bit % 64)) != 0)
    }

    /// Drops trailing zero words, matching what the vanilla implementation transmits.
    pub fn trimmed(mut self) -> Self {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
        self
    }
}

impl Encode for BitSet {
    fn encode(&self, out: &mut Vec<u8>) {
        write_var_int(out, self.0.len() as i32);
        for w in &self.0 {
            w.encode(out);
        }
    }
}

impl Decode for BitSet {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let len = r.length(r.remaining() / 8)?;
        Ok(BitSet(
            (0..len).map(|_| u64::decode(r)).collect::<Result<_>>()?,
        ))
    }
}

/// A byte array prefixed with its VarInt length.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ByteArray(pub Vec<u8>);

impl Encode for ByteArray {
    fn encode(&self, out: &mut Vec<u8>) {
        write_var_int(out, self.0.len() as i32);
        out.extend_from_slice(&self.0);
    }
}

impl Decode for ByteArray {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let len = r.length(r.remaining())?;
        Ok(ByteArray(r.take(len)?.to_vec()))
    }
}

/// All remaining bytes of a packet, without a length prefix.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemainingBytes(pub Vec<u8>);

impl Encode for RemainingBytes {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

impl Decode for RemainingBytes {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(RemainingBytes(r.take_rest().to_vec()))
    }
}

/// Fixed-size bit set (`ceil(n / 8)` bytes, no length prefix).
pub fn decode_fixed_bitset(r: &mut Reader<'_>, bits: usize) -> Result<Vec<u8>> {
    Ok(r.take(bits.div_ceil(8))?.to_vec())
}

/// Validates an identifier (`namespace:path`) according to the vanilla character rules.
pub fn validate_identifier(id: &str) -> Result<()> {
    let (ns, path) = id.split_once(':').unwrap_or(("minecraft", id));
    let ns_ok = !ns.is_empty()
        && ns
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.'));
    let path_ok = !path.is_empty()
        && path
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b'/'));
    if ns_ok && path_ok {
        Ok(())
    } else {
        Err(ProtocolError::InvalidValue("identifier"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_round_trip_including_negatives() {
        for p in [
            Position::new(0, 0, 0),
            Position::new(-1, -64, -1),
            Position::new(33_554_431, 2047, -33_554_432),
            Position::new(18_357_644, 831, -20_882_616),
        ] {
            assert_eq!(Position::unpack(p.pack()), p);
        }
    }

    #[test]
    fn uuid_formats() {
        let u = Uuid::parse("069a79f4-44e9-4726-a5be-fca90e38aaf5").expect("valid");
        assert_eq!(u.to_hyphenated(), "069a79f4-44e9-4726-a5be-fca90e38aaf5");
        assert_eq!(Uuid::parse("069a79f444e94726a5befca90e38aaf5"), Some(u));
        assert_eq!(Uuid::parse("nope"), None);
    }

    #[test]
    fn bitset_set_get() {
        let mut b = BitSet::with_bits(26);
        b.set(0);
        b.set(25);
        assert!(b.get(0) && b.get(25) && !b.get(1));
        assert_eq!(b.0.len(), 1);
    }

    #[test]
    fn identifiers() {
        assert!(validate_identifier("minecraft:stone").is_ok());
        assert!(validate_identifier("stone").is_ok());
        assert!(validate_identifier("Minecraft:Stone").is_err());
        assert!(validate_identifier("minecraft:").is_err());
    }
}
