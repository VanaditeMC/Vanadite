//! The online-mode key exchange used since Minecraft 26.4.
//!
//! Both sides generate an X25519 key pair. The shared secret is fed into HKDF-SHA256 together
//! with a per-connection salt, which yields:
//!
//! - one AES-128 key per direction for the CFB8 stream cipher;
//! - an HMAC-SHA256 key for the *integrity digest*. The client sends this digest so the server
//!   can check that both sides saw the same exchange. Its `Arrays.hashCode` also seeds the
//!   `java.util.Random` that produces the two initial vectors;
//! - an HMAC-SHA256 key for the *authentication digest*. This is sent to Mojang's session
//!   server as the server id, in place of the SHA-1 "server hash" of older versions.
//!
//! The server is side "A" of the exchange and is named `server`. The client is side "B" and is
//! named after the requested user name.

use aws_lc_rs::agreement::{self, PrivateKey, UnparsedPublicKey, X25519};
use aws_lc_rs::{hkdf, hmac};

/// Name of the server side in the exchange; also sent as `server_id` in the key request.
pub const SERVER_NAME: &str = "server";

/// DER prefix of an X.509 `SubjectPublicKeyInfo` holding an X25519 key (RFC 8410).
const X25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];

/// Fixed part of the HKDF salt (three big-endian 64-bit constants of the protocol).
const PROTOCOL_SALT: [i64; 3] = [
    3_195_254_534_265_565_831,
    8_302_438_179_253_405_948,
    6_794_457_759_077_931_664,
];

const SEPARATOR: u8 = b'+';

#[derive(Debug, thiserror::Error)]
pub enum KeyExchangeError {
    #[error("could not generate a key")]
    KeyGeneration,
    #[error("the client's public key is not an X.509 encoded X25519 key")]
    BadPublicKey,
    #[error("key agreement failed")]
    Agreement,
    #[error("the key exchange signature does not match")]
    SignatureMismatch,
}

/// Wraps a raw X25519 public key in an X.509 `SubjectPublicKeyInfo` structure.
pub fn encode_public_key(raw: &[u8; 32]) -> Vec<u8> {
    let mut der = X25519_SPKI_PREFIX.to_vec();
    der.extend_from_slice(raw);
    der
}

/// Extracts the raw key from an X.509 encoded X25519 public key.
pub fn decode_public_key(der: &[u8]) -> Result<[u8; 32], KeyExchangeError> {
    der.strip_prefix(&X25519_SPKI_PREFIX[..])
        .and_then(|raw| raw.try_into().ok())
        .ok_or(KeyExchangeError::BadPublicKey)
}

/// Key and initial vector of one direction of the stream cipher.
#[derive(Clone, PartialEq, Eq)]
pub struct CipherParams {
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

impl std::fmt::Debug for CipherParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CipherParams(..)")
    }
}

/// Everything the server needs once the exchange has been verified.
#[derive(Debug)]
pub struct SessionKeys {
    /// Server id for Mojang's `hasJoined` check.
    pub auth_digest: String,
    /// Decrypts what the client sends.
    pub inbound: CipherParams,
    /// Encrypts what the server sends.
    pub outbound: CipherParams,
}

/// Values that both peers agree on before the exchange.
#[derive(Debug, Clone, Copy)]
pub struct CommonInfo {
    pub protocol_version: i32,
    pub salt: i64,
    pub authentication_requested: bool,
}

impl CommonInfo {
    fn digest_input(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.protocol_version.to_be_bytes());
        out.push(SEPARATOR);
        out.extend_from_slice(&self.salt.to_be_bytes());
        out.push(SEPARATOR);
        out.push(if self.authentication_requested { 1 } else { 2 });
    }
}

/// The server's half of one exchange. A new one is created for every login attempt.
pub struct ServerExchange {
    private: PrivateKey,
    public_der: Vec<u8>,
    common: CommonInfo,
}

impl std::fmt::Debug for ServerExchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerExchange")
            .field("common", &self.common)
            .finish_non_exhaustive()
    }
}

impl ServerExchange {
    /// Starts an exchange with a fresh key pair and a random salt.
    pub fn new(protocol_version: i32) -> Result<Self, KeyExchangeError> {
        let private = PrivateKey::generate(&X25519).map_err(|_| KeyExchangeError::KeyGeneration)?;
        let salt = i64::from_be_bytes(crate::auth::random_bytes::<8>());
        Self::from_parts(private, protocol_version, salt)
    }

    fn from_parts(
        private: PrivateKey,
        protocol_version: i32,
        salt: i64,
    ) -> Result<Self, KeyExchangeError> {
        let public = private
            .compute_public_key()
            .map_err(|_| KeyExchangeError::KeyGeneration)?;
        let raw: [u8; 32] = public
            .as_ref()
            .try_into()
            .map_err(|_| KeyExchangeError::KeyGeneration)?;
        Ok(Self {
            private,
            public_der: encode_public_key(&raw),
            common: CommonInfo {
                protocol_version,
                salt,
                authentication_requested: true,
            },
        })
    }

    pub fn salt(&self) -> i64 {
        self.common.salt
    }

    /// The server's public key, X.509 encoded.
    pub fn public_key(&self) -> &[u8] {
        &self.public_der
    }

    /// Completes the exchange with the client's key response and checks its signature.
    pub fn finish(
        &self,
        client_name: &str,
        client_public_der: &[u8],
        signature: &[u8; 32],
    ) -> Result<SessionKeys, KeyExchangeError> {
        let client_raw = decode_public_key(client_public_der)?;
        let derived = derive(
            &self.private,
            &client_raw,
            &self.common,
            Peer {
                name: SERVER_NAME,
                public_der: &self.public_der,
            },
            Peer {
                name: client_name,
                public_der: client_public_der,
            },
        )?;
        hmac::verify(&derived.integrity_key, &derived.integrity_input, signature)
            .map_err(|_| KeyExchangeError::SignatureMismatch)?;
        let (server_to_client, client_to_server) = initial_vectors(signature);
        Ok(SessionKeys {
            auth_digest: derived.auth_digest,
            inbound: CipherParams {
                key: derived.b_to_a,
                iv: client_to_server,
            },
            outbound: CipherParams {
                key: derived.a_to_b,
                iv: server_to_client,
            },
        })
    }
}

#[derive(Clone, Copy)]
struct Peer<'a> {
    name: &'a str,
    public_der: &'a [u8],
}

impl Peer<'_> {
    fn digest_input(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.name.as_bytes());
        out.push(SEPARATOR);
        out.extend_from_slice(self.public_der);
    }
}

struct Derived {
    a_to_b: [u8; 16],
    b_to_a: [u8; 16],
    integrity_key: hmac::Key,
    integrity_input: Vec<u8>,
    auth_digest: String,
}

struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand<const N: usize>(prk: &hkdf::Prk, info: &str) -> Result<[u8; N], KeyExchangeError> {
    let mut out = [0u8; N];
    prk.expand(&[info.as_bytes()], Len(N))
        .and_then(|okm| okm.fill(&mut out))
        .map_err(|_| KeyExchangeError::Agreement)?;
    Ok(out)
}

/// Runs the agreement and derives every key. `a` is the server side, `b` the client side.
fn derive(
    own_private: &PrivateKey,
    peer_raw: &[u8; 32],
    common: &CommonInfo,
    a: Peer<'_>,
    b: Peer<'_>,
) -> Result<Derived, KeyExchangeError> {
    let shared = agreement::agree(
        own_private,
        UnparsedPublicKey::new(&X25519, peer_raw),
        KeyExchangeError::Agreement,
        |secret| Ok(secret.to_vec()),
    )?;

    let mut salt = common.salt.to_be_bytes().to_vec();
    for part in PROTOCOL_SALT {
        salt.extend_from_slice(&part.to_be_bytes());
    }
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&shared);

    let connection = format!(
        "a={};b={};protocol={}",
        a.name, b.name, common.protocol_version
    );
    let auth = format!("a={};b={}", a.name, b.name);
    let a_to_b = expand::<16>(&prk, &format!("a_to_b;{connection}"))?;
    let b_to_a = expand::<16>(&prk, &format!("b_to_a;{connection}"))?;
    let auth_key = expand::<32>(&prk, &format!("authenticate;{auth}"))?;
    let integrity_key = expand::<32>(&prk, &format!("verify;{auth}"))?;

    let mut auth_input = a.public_der.to_vec();
    auth_input.push(SEPARATOR);
    auth_input.extend_from_slice(b.public_der);
    let auth_tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &auth_key), &auth_input);
    let auth_digest = base32_hex(&auth_tag.as_ref()[..25]);

    let mut integrity_input = Vec::new();
    common.digest_input(&mut integrity_input);
    integrity_input.push(SEPARATOR);
    a.digest_input(&mut integrity_input);
    integrity_input.push(SEPARATOR);
    b.digest_input(&mut integrity_input);

    Ok(Derived {
        a_to_b,
        b_to_a,
        integrity_key: hmac::Key::new(hmac::HMAC_SHA256, &integrity_key),
        integrity_input,
        auth_digest,
    })
}

/// The server-to-client and client-to-server initial vectors. They are drawn from a
/// `java.util.Random` seeded with the Java `Arrays.hashCode` of the integrity digest.
fn initial_vectors(signature: &[u8; 32]) -> ([u8; 16], [u8; 16]) {
    let hash = signature.iter().fold(1i32, |h, &b| {
        h.wrapping_mul(31).wrapping_add(i32::from(b as i8))
    });
    let mut random = JavaRandom::new(i64::from(hash));
    let mut server_to_client = [0u8; 16];
    let mut client_to_server = [0u8; 16];
    random.next_bytes(&mut server_to_client);
    random.next_bytes(&mut client_to_server);
    (server_to_client, client_to_server)
}

/// The linear congruential generator specified for `java.util.Random`.
struct JavaRandom {
    seed: u64,
}

impl JavaRandom {
    const MULTIPLIER: u64 = 0x5_DEEC_E66D;
    const MASK: u64 = (1 << 48) - 1;

    fn new(seed: i64) -> Self {
        Self {
            seed: (seed as u64 ^ Self::MULTIPLIER) & Self::MASK,
        }
    }

    fn next_int(&mut self) -> i32 {
        self.seed = (self.seed.wrapping_mul(Self::MULTIPLIER).wrapping_add(0xB)) & Self::MASK;
        (self.seed >> 16) as u32 as i32
    }

    fn next_bytes(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(4) {
            let mut value = self.next_int();
            for byte in chunk {
                *byte = value as u8;
                value >>= 8;
            }
        }
    }
}

/// Base32 with the "extended hex" alphabet of RFC 4648, upper case, with padding.
fn base32_hex(data: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
    let mut out = String::with_capacity(data.len().div_ceil(5) * 8);
    for group in data.chunks(5) {
        let mut buf = [0u8; 5];
        buf[..group.len()].copy_from_slice(group);
        let bits = buf.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
        let symbols = (group.len() * 8).div_ceil(5);
        for i in 0..8 {
            if i < symbols {
                let index = (bits >> (35 - i * 5)) & 0x1f;
                out.push(ALPHABET[index as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The client's half of the exchange, used by Vanadite's tests and test client.
#[doc(hidden)]
pub mod client {
    use super::*;

    /// What a client sends back, and what it derives for itself.
    #[derive(Debug)]
    pub struct ClientResult {
        pub public_der: Vec<u8>,
        pub signature: [u8; 32],
        pub auth_digest: String,
        /// Encrypts what the client sends.
        pub outbound: CipherParams,
        /// Decrypts what the server sends.
        pub inbound: CipherParams,
    }

    /// Answers a key request the way a client does.
    pub fn respond(
        private: &PrivateKey,
        name: &str,
        protocol_version: i32,
        salt: i64,
        server_name: &str,
        server_public_der: &[u8],
    ) -> Result<ClientResult, KeyExchangeError> {
        let public = private
            .compute_public_key()
            .map_err(|_| KeyExchangeError::KeyGeneration)?;
        let raw: [u8; 32] = public
            .as_ref()
            .try_into()
            .map_err(|_| KeyExchangeError::KeyGeneration)?;
        let public_der = encode_public_key(&raw);
        let server_raw = decode_public_key(server_public_der)?;
        let common = CommonInfo {
            protocol_version,
            salt,
            authentication_requested: true,
        };
        let derived = derive(
            private,
            &server_raw,
            &common,
            Peer {
                name: server_name,
                public_der: server_public_der,
            },
            Peer {
                name,
                public_der: &public_der,
            },
        )?;
        let tag = hmac::sign(&derived.integrity_key, &derived.integrity_input);
        let signature: [u8; 32] = tag
            .as_ref()
            .try_into()
            .map_err(|_| KeyExchangeError::Agreement)?;
        let (server_to_client, client_to_server) = initial_vectors(&signature);
        Ok(ClientResult {
            public_der,
            signature,
            auth_digest: derived.auth_digest,
            outbound: CipherParams {
                key: derived.b_to_a,
                iv: client_to_server,
            },
            inbound: CipherParams {
                key: derived.a_to_b,
                iv: server_to_client,
            },
        })
    }

    /// Generates a client key pair.
    pub fn generate_key() -> Result<PrivateKey, KeyExchangeError> {
        PrivateKey::generate(&X25519).map_err(|_| KeyExchangeError::KeyGeneration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_random_matches_reference_sequence() {
        // `new java.util.Random(42).nextInt()` twice, as documented by the JDK algorithm.
        let mut r = JavaRandom::new(42);
        assert_eq!(r.next_int(), -1_170_105_035);
        assert_eq!(r.next_int(), 234_785_527);
    }

    #[test]
    fn base32_hex_follows_rfc_4648_test_vectors() {
        assert_eq!(base32_hex(b""), "");
        assert_eq!(base32_hex(b"f"), "CO======");
        assert_eq!(base32_hex(b"fo"), "CPNG====");
        assert_eq!(base32_hex(b"foo"), "CPNMU===");
        assert_eq!(base32_hex(b"foob"), "CPNMUOG=");
        assert_eq!(base32_hex(b"fooba"), "CPNMUOJ1");
        assert_eq!(base32_hex(b"foobar"), "CPNMUOJ1E8======");
        assert_eq!(base32_hex(&[0u8; 25]).len(), 40);
    }

    #[test]
    fn public_keys_round_trip_and_reject_other_encodings() {
        let raw = [9u8; 32];
        let der = encode_public_key(&raw);
        assert_eq!(der.len(), 44);
        assert_eq!(decode_public_key(&der).expect("decode"), raw);
        assert!(decode_public_key(&raw).is_err());
        assert!(decode_public_key(&der[..43]).is_err());
    }

    #[test]
    fn server_and_client_agree_on_all_keys() {
        let server = ServerExchange::new(778).expect("server");
        let client_key = client::generate_key().expect("client key");
        let reply = client::respond(
            &client_key,
            "Steve",
            778,
            server.salt(),
            SERVER_NAME,
            server.public_key(),
        )
        .expect("client");
        let keys = server
            .finish("Steve", &reply.public_der, &reply.signature)
            .expect("server keys");
        assert_eq!(keys.auth_digest, reply.auth_digest);
        assert_eq!(keys.auth_digest.len(), 40);
        assert_eq!(keys.inbound, reply.outbound);
        assert_eq!(keys.outbound, reply.inbound);
        assert_ne!(keys.inbound.key, keys.outbound.key);
        assert_ne!(keys.inbound.iv, keys.outbound.iv);
    }

    fn unhex<const N: usize>(s: &str) -> [u8; N] {
        let bytes: Vec<u8> = (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect();
        bytes.try_into().expect("length")
    }

    /// Reference values recorded from the official 26.4 server's own key exchange classes
    /// (run locally against the official jar), with random X25519 keys and a fixed salt.
    #[test]
    fn matches_the_official_implementation() {
        let server_scalar: [u8; 32] =
            unhex("860fad527757964709b43227bf45b4cc47bc3586ae4464fc432996d2b4a7dfd4");
        let server_spki: [u8; 44] = unhex(
            "302a300506032b656e0321003c961289bb914eda1d3ca1168bf16853b35012ee9532b9a03421a01720291a5f",
        );
        let client_spki: [u8; 44] = unhex(
            "302a300506032b656e0321007ab97f0739b81a5b24e118ea1efcf3a5446795b4c4381613c9496d221246537b",
        );
        let signature: [u8; 32] =
            unhex("26e63c4ed82098b16c28e71477dd5df475a36a4eb77ddf26e43147fcbd8a5ae4");

        let private = PrivateKey::from_private_key(&X25519, &server_scalar).expect("scalar");
        let server =
            ServerExchange::from_parts(private, 778, -6_917_529_027_641_069_511).expect("server");
        assert_eq!(server.public_key(), &server_spki[..]);

        let keys = server
            .finish("Steve", &client_spki, &signature)
            .expect("the official client signature must verify");
        assert_eq!(keys.auth_digest, "27BFKP8AF56O95J4EVJ30JC17NJ4BEK9KLJJC8IF");
        assert_eq!(keys.outbound.key, unhex("d24def0276d53f47c54887a504a24e71"));
        assert_eq!(keys.inbound.key, unhex("b81db7e0a18c258bc4dfd06900a4630b"));
        assert_eq!(keys.outbound.iv, unhex("e54470bcfc4efa1505d4c6aa247beafb"));
        assert_eq!(keys.inbound.iv, unhex("46e45986752f199d899a0bb6c9b8283d"));
    }

    #[test]
    fn tampered_exchanges_are_rejected() {
        let server = ServerExchange::new(778).expect("server");
        let client_key = client::generate_key().expect("client key");
        let reply = client::respond(
            &client_key,
            "Steve",
            778,
            server.salt(),
            SERVER_NAME,
            server.public_key(),
        )
        .expect("client");
        // A different user name, a flipped signature bit or another salt must all fail.
        assert!(matches!(
            server.finish("Alex", &reply.public_der, &reply.signature),
            Err(KeyExchangeError::SignatureMismatch)
        ));
        let mut signature = reply.signature;
        signature[0] ^= 1;
        assert!(
            server
                .finish("Steve", &reply.public_der, &signature)
                .is_err()
        );
        let other_salt = client::respond(
            &client_key,
            "Steve",
            778,
            server.salt().wrapping_add(1),
            SERVER_NAME,
            server.public_key(),
        )
        .expect("client");
        assert!(
            server
                .finish("Steve", &other_salt.public_der, &other_salt.signature)
                .is_err()
        );
    }
}
