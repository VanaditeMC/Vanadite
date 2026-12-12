//! Login state.
//!
//! Since 26.4 the key exchange uses X25519 (see `KeyRequest` and `KeyResponse`), and
//! encryption and compression are switched on through "connection options":
//! after a successful key exchange the server sends `ApplyOptions(ENCRYPTION)` and enables the
//! cipher once the client answers with `OptionsApplied`; compression is announced by the
//! `options` byte of `LoginFinished` and takes effect from `LoginAcknowledged` on.

use vanadite_protocol::Uuid;
use vanadite_protocol::types::{ByteArray, RemainingBytes};

use crate::ids::login::{clientbound as cb, serverbound as sb};
use crate::{GameProfile, packet};

/// Bits of the connection options byte.
pub mod options {
    pub const ENCRYPTION: u8 = 1;
    pub const COMPRESSION: u8 = 2;
}

packet!(Hello = sb::HELLO; { name: String, profile_id: Uuid });
packet!(
    /// The client's X25519 public key (X.509 encoded) and the HMAC-SHA256 integrity digest of the
    /// key exchange.
    KeyResponse = sb::KEY; { public_key: ByteArray, signature: [u8; 32] });
packet!(
    /// Answer to a login plugin request; `None` if the client did not understand it.
    CustomQueryAnswer = sb::CUSTOM_QUERY_ANSWER; {
    transaction_id: vanadite_protocol::VarInt,
    data: Option<RemainingBytes>,
});
packet!(OptionsApplied = sb::OPTIONS_APPLIED; {});
packet!(LoginAcknowledged = sb::LOGIN_ACKNOWLEDGED; {});

packet!(
    /// Starts the key exchange: a per-connection salt, the server's name in the exchange, its
    /// X25519 public key (X.509 encoded) and whether the client must authenticate with Mojang.
    KeyRequest = cb::KEY; {
    salt: i64,
    server_id: String,
    public_key: ByteArray,
    should_authenticate: bool,
});
packet!(
    /// Login plugin request; used for proxy player info forwarding.
    CustomQuery = cb::CUSTOM_QUERY; {
    transaction_id: vanadite_protocol::VarInt,
    channel: String,
    data: RemainingBytes,
});
packet!(ApplyOptions = cb::APPLY_OPTIONS; { options: u8 });
packet!(SetupCompression = cb::SETUP_COMPRESSION; { threshold: vanadite_protocol::VarInt });
packet!(LoginFinished = cb::LOGIN_FINISHED; { profile: GameProfile, session_id: Uuid, options: u8 });
packet!(
    /// Disconnect during login; the reason is a JSON text component.
    LoginDisconnect = cb::LOGIN_DISCONNECT; { reason_json: String });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProfileProperty;

    #[test]
    fn round_trip() {
        crate::round_trip(&Hello {
            name: "Steve".into(),
            profile_id: Uuid(42),
        });
        crate::round_trip(&KeyResponse {
            public_key: ByteArray(vec![1; 44]),
            signature: [2; 32],
        });
        crate::round_trip(&KeyRequest {
            salt: -5,
            server_id: "server".into(),
            public_key: ByteArray(vec![3; 44]),
            should_authenticate: true,
        });
        crate::round_trip(&ApplyOptions {
            options: options::ENCRYPTION,
        });
        crate::round_trip(&LoginFinished {
            profile: GameProfile {
                id: Uuid(7),
                name: "Alex".into(),
                properties: vec![ProfileProperty {
                    name: "textures".into(),
                    value: "e30=".into(),
                    signature: None,
                }],
            },
            session_id: Uuid(9),
            options: options::COMPRESSION,
        });
    }
}
