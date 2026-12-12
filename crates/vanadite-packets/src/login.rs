//! Login state.
//!
//! Since 26.4 encryption and compression are switched on through "connection options":
//! after a successful key exchange the server sends `ApplyOptions(ENCRYPTION)` and enables the
//! cipher once the client answers with `OptionsApplied`; compression is announced by the
//! `options` byte of `LoginFinished` and takes effect from `LoginAcknowledged` on.

use vanadite_protocol::Uuid;
use vanadite_protocol::types::ByteArray;

use crate::ids::login::{clientbound as cb, serverbound as sb};
use crate::{GameProfile, packet};

/// Bits of the connection options byte.
pub mod options {
    pub const ENCRYPTION: u8 = 1;
    pub const COMPRESSION: u8 = 2;
}

packet!(Hello = sb::HELLO; { name: String, profile_id: Uuid });
packet!(KeyResponse = sb::KEY; { shared_secret: ByteArray, verify_token: ByteArray });
packet!(OptionsApplied = sb::OPTIONS_APPLIED; {});
packet!(LoginAcknowledged = sb::LOGIN_ACKNOWLEDGED; {});

packet!(
    /// Encryption request.
    KeyRequest = cb::KEY; {
    server_id: String,
    public_key: ByteArray,
    verify_token: ByteArray,
    should_authenticate: bool,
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
            shared_secret: ByteArray(vec![1; 128]),
            verify_token: ByteArray(vec![2; 128]),
        });
        crate::round_trip(&KeyRequest {
            server_id: String::new(),
            public_key: ByteArray(vec![3; 162]),
            verify_token: ByteArray(vec![4; 4]),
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
