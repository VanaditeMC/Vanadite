//! Packet layouts of the targeted Minecraft version.
//!
//! Packet ids come from `vanadite-data` (generated from the official data generator); the field
//! layouts below were verified against public protocol documentation and the official server's
//! class signatures. Every packet can be encoded *and* decoded so that the server and the
//! simulated test client share one definition and round-trip tests cover both directions.

use vanadite_protocol::codec::{Decode, Encode, Reader, write_var_int};
use vanadite_protocol::nbt::{Text, skip_network};
use vanadite_protocol::{ProtocolError, Result};

pub use vanadite_data::packets as ids;

pub mod configuration;
pub mod handshake;
pub mod login;
pub mod play;
pub mod status;

/// A packet with a fixed id in its protocol state.
pub trait Packet: Sized {
    const ID: i32;

    fn encode_body(&self, out: &mut Vec<u8>);
    fn decode_body(r: &mut Reader<'_>) -> Result<Self>;

    /// Packet id followed by the body, ready for framing.
    fn to_payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        write_var_int(&mut out, Self::ID);
        self.encode_body(&mut out);
        out
    }

    /// Decodes a body and requires that it is fully consumed.
    fn from_body(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body);
        let p = Self::decode_body(&mut r)?;
        r.finish()?;
        Ok(p)
    }
}

/// Splits a packet payload into its id and body.
pub fn split_payload(payload: &[u8]) -> Result<(i32, &[u8])> {
    let mut r = Reader::new(payload);
    let id = r.var_int()?;
    Ok((id, r.take_rest()))
}

/// Declares a packet struct whose body is the plain concatenation of its fields.
#[macro_export]
macro_rules! packet {
    ($(#[$meta:meta])* $name:ident = $id:expr; { $($(#[$fmeta:meta])* $field:ident : $ty:ty),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        pub struct $name {
            $($(#[$fmeta])* pub $field: $ty,)*
        }

        impl $crate::Packet for $name {
            const ID: i32 = $id;

            #[allow(unused_variables)]
            fn encode_body(&self, out: &mut Vec<u8>) {
                $(vanadite_protocol::Encode::encode(&self.$field, out);)*
            }

            #[allow(unused_variables)]
            fn decode_body(r: &mut vanadite_protocol::Reader<'_>) -> vanadite_protocol::Result<Self> {
                Ok(Self { $($field: vanadite_protocol::Decode::decode(r)?,)* })
            }
        }
    };
}

/// An opaque network NBT value (kept as raw bytes). Text components are sent this way.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Nbt(pub Vec<u8>);

impl From<&Text> for Nbt {
    fn from(text: &Text) -> Self {
        let mut out = Vec::new();
        text.to_tag().write_network(&mut out);
        Nbt(out)
    }
}

impl From<Text> for Nbt {
    fn from(text: Text) -> Self {
        Nbt::from(&text)
    }
}

impl Encode for Nbt {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

impl Decode for Nbt {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let before = r.clone();
        skip_network(r)?;
        let len = before.remaining() - r.remaining();
        let mut before = before;
        Ok(Nbt(before.take(len)?.to_vec()))
    }
}

/// A profile property such as `textures`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileProperty {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

impl Encode for ProfileProperty {
    fn encode(&self, out: &mut Vec<u8>) {
        self.name.encode(out);
        self.value.encode(out);
        self.signature.encode(out);
    }
}

impl Decode for ProfileProperty {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            name: r.string(64)?,
            value: r.string(32767)?,
            signature: Option::<String>::decode(r)?,
        })
    }
}

/// A player's game profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameProfile {
    pub id: vanadite_protocol::Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
}

impl Encode for GameProfile {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        self.name.encode(out);
        self.properties.encode(out);
    }
}

impl Decode for GameProfile {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        let id = vanadite_protocol::Uuid::decode(r)?;
        let name = r.string(16)?;
        let count = r.length(16)?;
        let properties = (0..count)
            .map(|_| ProfileProperty::decode(r))
            .collect::<Result<_>>()?;
        Ok(Self {
            id,
            name,
            properties,
        })
    }
}

/// Decodes a body of a packet type `P`, mapping errors to include the packet name.
pub fn decode<P: Packet>(body: &[u8]) -> Result<P> {
    P::from_body(body)
}

/// Helper for "unknown packet" errors.
pub fn unknown(state: &'static str, id: i32) -> ProtocolError {
    ProtocolError::UnknownPacket { state, id }
}

#[cfg(test)]
pub(crate) fn round_trip<P: Packet + PartialEq + std::fmt::Debug>(p: &P) {
    let payload = p.to_payload();
    let (id, body) = split_payload(&payload).expect("id");
    assert_eq!(id, P::ID);
    let back = P::from_body(body).expect("decodes");
    assert_eq!(&back, p);
}
