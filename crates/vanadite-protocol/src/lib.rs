//! Version-independent building blocks of the Minecraft Java Edition protocol:
//! data types, bounds-checked reading, packet framing, zlib compression and AES/CFB8 encryption.
//!
//! Nothing in this crate knows packet ids or layouts; those live in `vanadite-packets`.

pub mod codec;
pub mod crypto;
pub mod frame;
pub mod nbt;
pub mod types;

pub use codec::{Decode, Encode, Reader};
pub use types::{BitSet, LpVec3, Position, Uuid, VarInt, VarLong};

/// Errors produced while decoding protocol data. Every variant is safe to report to a peer:
/// malformed input never panics.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("unexpected end of packet data")]
    UnexpectedEof,
    #[error("VarInt is too long")]
    VarIntTooLong,
    #[error("length {0} exceeds the allowed maximum of {1}")]
    TooLong(usize, usize),
    #[error("negative length {0}")]
    NegativeLength(i64),
    #[error("invalid UTF-8 in string")]
    InvalidUtf8,
    #[error("invalid value for {0}")]
    InvalidValue(&'static str),
    #[error("packet has {0} unread trailing bytes")]
    TrailingBytes(usize),
    #[error("compression error: {0}")]
    Compression(String),
    #[error("unknown packet id {id:#04x} in state {state}")]
    UnknownPacket { state: &'static str, id: i32 },
}

pub type Result<T> = std::result::Result<T, ProtocolError>;
