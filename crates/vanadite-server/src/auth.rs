//! Online-mode authentication: RSA key exchange and Mojang session verification.

use md5::Md5;
use rsa::pkcs8::EncodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use sha1::{Digest, Sha1};
use vanadite_packets::{GameProfile, ProfileProperty};
use vanadite_protocol::Uuid;

const SESSION_URL: &str = "https://sessionserver.mojang.com/session/minecraft/hasJoined";

/// The server's RSA key pair for the login handshake (regenerated at every start, like vanilla).
pub struct ServerKey {
    private: RsaPrivateKey,
    public_der: Vec<u8>,
}

impl std::fmt::Debug for ServerKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServerKey(..)")
    }
}

impl ServerKey {
    pub fn generate() -> anyhow::Result<Self> {
        let private = RsaPrivateKey::new(&mut rand_core::OsRng, 1024)?;
        let public_der = private
            .to_public_key()
            .to_public_key_der()?
            .as_bytes()
            .to_vec();
        Ok(Self {
            private,
            public_der,
        })
    }

    pub fn public_der(&self) -> &[u8] {
        &self.public_der
    }

    pub fn decrypt(&self, data: &[u8]) -> Option<Vec<u8>> {
        self.private.decrypt(Pkcs1v15Encrypt, data).ok()
    }
}

/// Random bytes from the operating system.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    use rand_core::RngCore;
    let mut b = [0u8; N];
    rand_core::OsRng.fill_bytes(&mut b);
    b
}

/// Minecraft's server hash: SHA-1 as a signed two's-complement hex number.
pub fn server_hash(server_id: &str, secret: &[u8], public_der: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(server_id.as_bytes());
    h.update(secret);
    h.update(public_der);
    let mut digest: [u8; 20] = h.finalize().into();
    let negative = digest[0] & 0x80 != 0;
    if negative {
        let mut carry = true;
        for b in digest.iter_mut().rev() {
            *b = !*b;
            if carry {
                let (v, c) = b.overflowing_add(1);
                *b = v;
                carry = c;
            }
        }
    }
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let trimmed = hex.trim_start_matches('0');
    let trimmed = if trimmed.is_empty() { "0" } else { trimmed };
    if negative {
        format!("-{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// UUID used for a name in offline mode (compatible with other implementations).
pub fn offline_uuid(name: &str) -> Uuid {
    let digest: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    Uuid::from_md5_digest(digest)
}

pub fn valid_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("Failed to verify username")]
    NotAuthenticated,
    #[error("Authentication servers are unreachable: {0}")]
    Unreachable(String),
    #[error("Invalid response from authentication servers")]
    BadResponse,
}

fn http_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .user_agent(concat!("Vanadite/", env!("CARGO_PKG_VERSION")))
            .build()
            .new_agent()
    })
}

/// Asks Mojang's session server whether `name` joined with `hash`. Blocking.
pub fn has_joined(name: &str, hash: &str) -> Result<GameProfile, AuthError> {
    let mut response = http_agent()
        .get(SESSION_URL)
        .query("username", name)
        .query("serverId", hash)
        .call()
        .map_err(|e| AuthError::Unreachable(e.to_string()))?;
    if response.status() == 204 {
        return Err(AuthError::NotAuthenticated);
    }
    if response.status() != 200 {
        return Err(AuthError::Unreachable(format!(
            "HTTP {}",
            response.status()
        )));
    }
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|e| AuthError::Unreachable(e.to_string()))?;
    parse_profile(&text).ok_or(AuthError::BadResponse)
}

fn parse_profile(text: &str) -> Option<GameProfile> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let id = Uuid::parse(v.get("id")?.as_str()?)?;
    let name = v.get("name")?.as_str()?.to_string();
    if !valid_name(&name) {
        return None;
    }
    let properties = v
        .get("properties")
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    Some(ProfileProperty {
                        name: p.get("name")?.as_str()?.to_string(),
                        value: p.get("value")?.as_str()?.to_string(),
                        signature: p
                            .get("signature")
                            .and_then(|s| s.as_str())
                            .map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(GameProfile {
        id,
        name,
        properties,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_hash_matches_known_values() {
        // Well-known reference values for SHA-1 of the bare names.
        assert_eq!(
            server_hash("Notch", &[], &[]),
            "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48"
        );
        assert_eq!(
            server_hash("jeb_", &[], &[]),
            "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1"
        );
        assert_eq!(
            server_hash("simon", &[], &[]),
            "88e16a1019277b15d58faf0541e11910eb756f6"
        );
    }

    #[test]
    fn offline_uuid_is_version_3() {
        let u = offline_uuid("Steve");
        assert_eq!(u.to_hyphenated().as_bytes()[14], b'3');
        assert_eq!(u, offline_uuid("Steve"));
        assert_ne!(u, offline_uuid("Alex"));
    }

    #[test]
    fn names_are_validated() {
        assert!(valid_name("Steve_123"));
        assert!(!valid_name(""));
        assert!(!valid_name("seventeen_chars__"));
        assert!(!valid_name("bad name"));
    }

    #[test]
    fn rsa_round_trip() {
        let key = ServerKey::generate().expect("key");
        let public = rsa::RsaPublicKey::from(&key.private);
        let secret = random_bytes::<16>();
        let enc = public
            .encrypt(&mut rand_core::OsRng, Pkcs1v15Encrypt, &secret)
            .expect("encrypt");
        assert_eq!(key.decrypt(&enc).as_deref(), Some(&secret[..]));
        assert!(key.public_der().len() > 100);
    }

    #[test]
    fn parses_session_profiles() {
        let p = parse_profile(
            r#"{"id":"069a79f444e94726a5befca90e38aaf5","name":"Notch","properties":[{"name":"textures","value":"abc","signature":"sig"}]}"#,
        )
        .expect("profile");
        assert_eq!(p.name, "Notch");
        assert_eq!(p.properties.len(), 1);
        assert_eq!(p.id.to_hyphenated(), "069a79f4-44e9-4726-a5be-fca90e38aaf5");
    }
}

#[cfg(test)]
mod network_tests {
    /// Contacts Mojang's real session server; run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs internet access"]
    fn session_server_rejects_unknown_join() {
        let r = super::has_joined("Notch", "vanadite-test-not-a-real-hash");
        assert!(
            matches!(r, Err(super::AuthError::NotAuthenticated)),
            "{r:?}"
        );
    }
}
