//! `Encode`/`Decode` traits and a bounds-checked reader.

use crate::{ProtocolError, Result};

/// Maximum string length in UTF-16 code units allowed by the protocol.
pub const MAX_STRING_CHARS: usize = 32767;

/// A cursor over received packet data. All reads are bounds-checked.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn remaining(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.data.len() {
            return Err(ProtocolError::UnexpectedEof);
        }
        let (head, tail) = self.data.split_at(n);
        self.data = tail;
        Ok(head)
    }

    pub fn take_rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.data)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    pub fn var_int(&mut self) -> Result<i32> {
        let mut value: u32 = 0;
        for i in 0..5 {
            let byte = self.u8()?;
            value |= u32::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value as i32);
            }
        }
        Err(ProtocolError::VarIntTooLong)
    }

    pub fn var_long(&mut self) -> Result<i64> {
        let mut value: u64 = 0;
        for i in 0..10 {
            let byte = self.u8()?;
            value |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value as i64);
            }
        }
        Err(ProtocolError::VarIntTooLong)
    }

    /// Reads a VarInt length and checks it against `max`.
    pub fn length(&mut self, max: usize) -> Result<usize> {
        let len = self.var_int()?;
        if len < 0 {
            return Err(ProtocolError::NegativeLength(len.into()));
        }
        let len = len as usize;
        if len > max {
            return Err(ProtocolError::TooLong(len, max));
        }
        Ok(len)
    }

    pub fn string(&mut self, max_chars: usize) -> Result<String> {
        // A UTF-16 code unit needs at most 3 UTF-8 bytes.
        let len = self.length(max_chars * 3)?;
        let bytes = self.take(len)?;
        let s = std::str::from_utf8(bytes).map_err(|_| ProtocolError::InvalidUtf8)?;
        if s.encode_utf16().count() > max_chars {
            return Err(ProtocolError::TooLong(s.len(), max_chars));
        }
        Ok(s.to_owned())
    }

    /// Fails if any data is left, so that layout mismatches are detected instead of ignored.
    pub fn finish(self) -> Result<()> {
        if self.data.is_empty() {
            Ok(())
        } else {
            Err(ProtocolError::TrailingBytes(self.data.len()))
        }
    }
}

/// Serializes a value into the wire format.
pub trait Encode {
    fn encode(&self, out: &mut Vec<u8>);
}

/// Parses a value from the wire format.
pub trait Decode: Sized {
    fn decode(r: &mut Reader<'_>) -> Result<Self>;
}

macro_rules! be_number {
    ($($t:ty),*) => {$(
        impl Encode for $t {
            fn encode(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_be_bytes());
            }
        }
        impl Decode for $t {
            fn decode(r: &mut Reader<'_>) -> Result<Self> {
                Ok(<$t>::from_be_bytes(r.array()?))
            }
        }
    )*};
}
be_number!(i8, u8, i16, u16, i32, u32, i64, u64, f32, f64, u128);

/// A fixed number of bytes without a length prefix.
impl<const N: usize> Encode for [u8; N] {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self);
    }
}

impl<const N: usize> Decode for [u8; N] {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        r.array()
    }
}

impl Encode for bool {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
}

impl Decode for bool {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        match r.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ProtocolError::InvalidValue("boolean")),
        }
    }
}

pub fn write_var_int(out: &mut Vec<u8>, value: i32) {
    let mut v = value as u32;
    loop {
        if v & !0x7f == 0 {
            out.push(v as u8);
            return;
        }
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

pub fn var_int_len(value: i32) -> usize {
    let v = value as u32;
    match v {
        0..=0x7f => 1,
        0x80..=0x3fff => 2,
        0x4000..=0x1f_ffff => 3,
        0x20_0000..=0xfff_ffff => 4,
        _ => 5,
    }
}

pub fn write_var_long(out: &mut Vec<u8>, value: i64) {
    let mut v = value as u64;
    loop {
        if v & !0x7f == 0 {
            out.push(v as u8);
            return;
        }
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

pub fn write_string(out: &mut Vec<u8>, s: &str) {
    write_var_int(out, s.len() as i32);
    out.extend_from_slice(s.as_bytes());
}

impl Encode for String {
    fn encode(&self, out: &mut Vec<u8>) {
        write_string(out, self);
    }
}

impl Decode for String {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        r.string(MAX_STRING_CHARS)
    }
}

impl Encode for str {
    fn encode(&self, out: &mut Vec<u8>) {
        write_string(out, self);
    }
}

/// Length-prefixed list.
impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, out: &mut Vec<u8>) {
        write_var_int(out, self.len() as i32);
        for item in self {
            item.encode(out);
        }
    }
}

/// Upper bound on element counts for decoded lists, protecting against allocation attacks.
pub const MAX_LIST_LEN: usize = 1 << 20;

impl<T: Decode> Decode for Vec<T> {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let len = r.length(MAX_LIST_LEN.min(r.remaining()))?;
        (0..len).map(|_| T::decode(r)).collect()
    }
}

/// Boolean-prefixed optional value.
impl<T: Encode> Encode for Option<T> {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Some(v) => {
                out.push(1);
                v.encode(out);
            }
            None => out.push(0),
        }
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        if bool::decode(r)? {
            Ok(Some(T::decode(r)?))
        } else {
            Ok(None)
        }
    }
}

impl<A: Encode, B: Encode> Encode for (A, B) {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.encode(out);
    }
}

impl<A: Decode, B: Decode> Decode for (A, B) {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok((A::decode(r)?, B::decode(r)?))
    }
}

impl<A: Encode, B: Encode, C: Encode> Encode for (A, B, C) {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.encode(out);
        self.2.encode(out);
    }
}

impl<A: Decode, B: Decode, C: Decode> Decode for (A, B, C) {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok((A::decode(r)?, B::decode(r)?, C::decode(r)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn var_int_known_values() {
        let cases: &[(i32, &[u8])] = &[
            (0, &[0x00]),
            (1, &[0x01]),
            (127, &[0x7f]),
            (128, &[0x80, 0x01]),
            (255, &[0xff, 0x01]),
            (25565, &[0xdd, 0xc7, 0x01]),
            (2097151, &[0xff, 0xff, 0x7f]),
            (i32::MAX, &[0xff, 0xff, 0xff, 0xff, 0x07]),
            (-1, &[0xff, 0xff, 0xff, 0xff, 0x0f]),
            (i32::MIN, &[0x80, 0x80, 0x80, 0x80, 0x08]),
        ];
        for (value, bytes) in cases {
            let mut out = Vec::new();
            write_var_int(&mut out, *value);
            assert_eq!(&out, bytes, "encode {value}");
            assert_eq!(var_int_len(*value), bytes.len());
            assert_eq!(
                Reader::new(bytes).var_int().ok(),
                Some(*value),
                "decode {value}"
            );
        }
    }

    #[test]
    fn var_int_rejects_overlong() {
        assert!(matches!(
            Reader::new(&[0xff; 6]).var_int(),
            Err(ProtocolError::VarIntTooLong)
        ));
    }

    #[test]
    fn var_long_round_trip() {
        for v in [0i64, 1, -1, i64::MAX, i64::MIN, 1 << 40] {
            let mut out = Vec::new();
            write_var_long(&mut out, v);
            assert_eq!(Reader::new(&out).var_long().ok(), Some(v));
        }
    }

    #[test]
    fn string_limits_are_enforced() {
        let mut out = Vec::new();
        write_string(&mut out, "Vanadite");
        assert_eq!(
            Reader::new(&out).string(16).ok().as_deref(),
            Some("Vanadite")
        );
        assert!(Reader::new(&out).string(4).is_err());
        assert!(
            Reader::new(&[0x05, b'a']).string(16).is_err(),
            "truncated string"
        );
    }

    #[test]
    fn list_length_cannot_exceed_data() {
        // Claims 1,000,000 entries with no data: must fail fast without allocating.
        let mut out = Vec::new();
        write_var_int(&mut out, 1_000_000);
        assert!(Vec::<i64>::decode(&mut Reader::new(&out)).is_err());
    }

    #[test]
    fn finish_detects_trailing_bytes() {
        let mut r = Reader::new(&[1, 2]);
        let _ = r.u8();
        assert!(r.finish().is_err());
    }
}
