//! Handshake state.

use vanadite_protocol::VarInt;

use crate::ids::handshake::serverbound as sb;
use crate::packet;

/// Intent values of the handshake.
pub mod intent {
    pub const STATUS: i32 = 1;
    pub const LOGIN: i32 = 2;
    pub const TRANSFER: i32 = 3;
}

packet!(Intention = sb::INTENTION; {
    protocol_version: VarInt,
    host: String,
    port: u16,
    intent: VarInt,
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        crate::round_trip(&Intention {
            protocol_version: VarInt(vanadite_data::PROTOCOL_VERSION),
            host: "localhost".into(),
            port: 25565,
            intent: VarInt(intent::LOGIN),
        });
    }
}
