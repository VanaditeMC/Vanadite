//! Player info forwarding from a proxy (VanaRelay or Velocity).
//!
//! The backend asks for the player's identity with a login plugin request. The proxy answers
//! with an HMAC-SHA256 signature followed by the player data. See `docs/forwarding.md`.
//!
//! - **VanaRelay** (`vanarelay:player_info`): the request carries the version byte and a fresh
//!   32-byte challenge; the signature covers `challenge || data`, so a captured answer cannot be
//!   replayed on another connection.
//! - **Velocity** (`velocity:player_info`, modern forwarding): the request carries the version
//!   byte; the signature covers `data`.

use aws_lc_rs::hmac;
use vanadite_packets::{GameProfile, ProfileProperty};
use vanadite_protocol::{Reader, Uuid};

use crate::config::ProxyMode;

pub const VANARELAY_CHANNEL: &str = "vanarelay:player_info";
pub const VELOCITY_CHANNEL: &str = "velocity:player_info";
/// Forwarding data version requested from the proxy.
pub const VERSION: u8 = 1;
const SIGNATURE_LEN: usize = 32;
const CHALLENGE_LEN: usize = 32;
const MAX_PROPERTIES: usize = 16;

/// A login plugin request to send and what is needed to check the answer.
#[derive(Debug, Clone)]
pub struct Request {
    pub channel: &'static str,
    pub payload: Vec<u8>,
    challenge: Option<[u8; CHALLENGE_LEN]>,
}

/// The verified identity of a forwarded player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    /// The player's own address as seen by the proxy.
    pub address: String,
    pub profile: GameProfile,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ForwardingError {
    #[error("the connection did not come through the configured proxy")]
    NotForwarded,
    #[error("the forwarding signature is invalid (check that the secrets match)")]
    BadSignature,
    #[error("unsupported forwarding version {0}")]
    UnsupportedVersion(i32),
    #[error("malformed forwarding data: {0}")]
    Malformed(String),
}

/// Builds the request for `mode`; `None` when no proxy is configured.
pub fn request(mode: ProxyMode) -> Option<Request> {
    match mode {
        ProxyMode::None => None,
        ProxyMode::Vanarelay => {
            let challenge = crate::auth::random_bytes::<CHALLENGE_LEN>();
            let mut payload = vec![VERSION];
            payload.extend_from_slice(&challenge);
            Some(Request {
                channel: VANARELAY_CHANNEL,
                payload,
                challenge: Some(challenge),
            })
        }
        ProxyMode::Velocity => Some(Request {
            channel: VELOCITY_CHANNEL,
            payload: vec![VERSION],
            challenge: None,
        }),
    }
}

impl Request {
    /// Verifies the proxy's answer (`None` if the client did not understand the request).
    pub fn verify(
        &self,
        secret: &str,
        answer: Option<&[u8]>,
    ) -> Result<Forwarded, ForwardingError> {
        let answer = answer.ok_or(ForwardingError::NotForwarded)?;
        if answer.len() < SIGNATURE_LEN {
            return Err(ForwardingError::Malformed("answer too short".into()));
        }
        let (signature, data) = answer.split_at(SIGNATURE_LEN);
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let mut signed = Vec::with_capacity(CHALLENGE_LEN + data.len());
        if let Some(challenge) = &self.challenge {
            signed.extend_from_slice(challenge);
        }
        signed.extend_from_slice(data);
        hmac::verify(&key, &signed, signature).map_err(|_| ForwardingError::BadSignature)?;
        parse(data)
    }
}

fn parse(data: &[u8]) -> Result<Forwarded, ForwardingError> {
    let malformed = |e: vanadite_protocol::ProtocolError| ForwardingError::Malformed(e.to_string());
    let mut r = Reader::new(data);
    let version = r.var_int().map_err(malformed)?;
    if version != i32::from(VERSION) {
        return Err(ForwardingError::UnsupportedVersion(version));
    }
    let address = r.string(64).map_err(malformed)?;
    let id = Uuid(u128::from_be_bytes(r.array().map_err(malformed)?));
    let name = r.string(16).map_err(malformed)?;
    if !crate::auth::valid_name(&name) {
        return Err(ForwardingError::Malformed(format!(
            "invalid player name {name:?}"
        )));
    }
    let count = r.length(MAX_PROPERTIES).map_err(malformed)?;
    let mut properties = Vec::with_capacity(count);
    for _ in 0..count {
        let name = r.string(64).map_err(malformed)?;
        let value = r.string(32767).map_err(malformed)?;
        let signature = if r.u8().map_err(malformed)? != 0 {
            Some(r.string(1024).map_err(malformed)?)
        } else {
            None
        };
        properties.push(ProfileProperty {
            name,
            value,
            signature,
        });
    }
    if !r.is_empty() {
        return Err(ForwardingError::Malformed("trailing bytes".into()));
    }
    Ok(Forwarded {
        address,
        profile: GameProfile {
            id,
            name,
            properties,
        },
    })
}

/// Proxy side of the exchange, for tests and the reference description in the docs.
#[doc(hidden)]
pub mod proxy {
    use super::*;
    use vanadite_protocol::codec::{write_string, write_var_int};

    /// Encodes player data (version 1) and signs it like a proxy would.
    pub fn answer(
        secret: &str,
        request_payload: &[u8],
        address: &str,
        profile: &GameProfile,
    ) -> Vec<u8> {
        let mut data = Vec::new();
        write_var_int(&mut data, i32::from(VERSION));
        write_string(&mut data, address);
        data.extend_from_slice(&profile.id.0.to_be_bytes());
        write_string(&mut data, &profile.name);
        write_var_int(&mut data, profile.properties.len() as i32);
        for p in &profile.properties {
            write_string(&mut data, &p.name);
            write_string(&mut data, &p.value);
            match &p.signature {
                Some(s) => {
                    data.push(1);
                    write_string(&mut data, s);
                }
                None => data.push(0),
            }
        }
        // VanaRelay requests carry a challenge after the version byte; it is signed first.
        let mut signed = request_payload.get(1..).unwrap_or_default().to_vec();
        signed.extend_from_slice(&data);
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let mut out = hmac::sign(&key, &signed).as_ref().to_vec();
        out.extend_from_slice(&data);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn profile() -> GameProfile {
        GameProfile {
            id: Uuid(0x069a79f444e94726a5befca90e38aaf5),
            name: "Notch".into(),
            properties: vec![ProfileProperty {
                name: "textures".into(),
                value: "e30=".into(),
                signature: Some("c2ln".into()),
            }],
        }
    }

    #[test]
    fn vanarelay_answer_is_accepted_and_bound_to_the_challenge() {
        let req = request(ProxyMode::Vanarelay).expect("request");
        assert_eq!(req.channel, VANARELAY_CHANNEL);
        assert_eq!(req.payload.len(), 1 + CHALLENGE_LEN);
        let answer = proxy::answer(SECRET, &req.payload, "203.0.113.7", &profile());
        let f = req.verify(SECRET, Some(&answer)).expect("valid");
        assert_eq!(f.profile, profile());
        assert_eq!(f.address, "203.0.113.7");

        // The same answer on another connection (another challenge) is rejected.
        let other = request(ProxyMode::Vanarelay).expect("request");
        assert_eq!(
            other.verify(SECRET, Some(&answer)),
            Err(ForwardingError::BadSignature)
        );
    }

    #[test]
    fn wrong_secret_tampering_and_direct_clients_are_rejected() {
        let req = request(ProxyMode::Vanarelay).expect("request");
        let answer = proxy::answer(SECRET, &req.payload, "203.0.113.7", &profile());
        assert_eq!(
            req.verify("another-secret-another-secret-xx", Some(&answer)),
            Err(ForwardingError::BadSignature)
        );
        let mut tampered = answer.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert_eq!(
            req.verify(SECRET, Some(&tampered)),
            Err(ForwardingError::BadSignature)
        );
        assert_eq!(req.verify(SECRET, None), Err(ForwardingError::NotForwarded));
    }

    #[test]
    fn velocity_signs_the_data_only() {
        let req = request(ProxyMode::Velocity).expect("request");
        assert_eq!(req.payload, [VERSION]);
        let answer = proxy::answer(SECRET, &req.payload, "198.51.100.1", &profile());
        assert_eq!(
            req.verify(SECRET, Some(&answer)).expect("valid").profile,
            profile()
        );
        assert!(request(ProxyMode::None).is_none());
    }
}
