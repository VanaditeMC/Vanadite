//! Online-mode authentication with Mojang's session server, offline UUIDs and name checks.
//! The key exchange itself lives in [`crate::key_exchange`].

use md5::{Digest, Md5};
use vanadite_packets::{GameProfile, ProfileProperty};
use vanadite_protocol::Uuid;

const SESSION_URL: &str = "https://sessionserver.mojang.com/session/minecraft/hasJoined";

/// Random bytes from the operating system's secure generator.
///
/// # Panics
/// Panics if the system random number generator fails, which leaves no safe way to continue.
#[allow(clippy::expect_used)]
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    aws_lc_rs::rand::fill(&mut b).expect("the system random number generator failed");
    b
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
