//! AES-128 in CFB8 mode, the stream cipher used by the protocol after login encryption.
//! Since 26.4 each direction has its own key and initial vector, both derived during login.

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};

/// One direction of an encrypted connection.
pub struct Cfb8 {
    cipher: Aes128,
    register: [u8; 16],
    decrypt: bool,
}

impl std::fmt::Debug for Cfb8 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cfb8")
            .field("decrypt", &self.decrypt)
            .finish_non_exhaustive()
    }
}

impl Cfb8 {
    pub fn encryptor(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self::new(key, iv, false)
    }

    pub fn decryptor(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self::new(key, iv, true)
    }

    fn new(key: &[u8; 16], iv: &[u8; 16], decrypt: bool) -> Self {
        Self {
            cipher: Aes128::new(key.into()),
            register: *iv,
            decrypt,
        }
    }

    /// Encrypts or decrypts `data` in place.
    pub fn apply(&mut self, data: &mut [u8]) {
        for byte in data {
            let mut block = self.register.into();
            self.cipher.encrypt_block(&mut block);
            let keystream: [u8; 16] = block.into();
            let input = *byte;
            *byte ^= keystream[0];
            let cipher_byte = if self.decrypt { input } else { *byte };
            self.register.copy_within(1.., 0);
            self.register[15] = cipher_byte;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_across_chunk_boundaries() {
        let secret = [0x42u8; 16];
        let plain: Vec<u8> = (0..1000u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut data = plain.clone();
        let mut enc = Cfb8::encryptor(&secret, &[7; 16]);
        enc.apply(&mut data[..10]);
        enc.apply(&mut data[10..]);
        assert_ne!(data, plain);
        let mut dec = Cfb8::decryptor(&secret, &[7; 16]);
        for chunk in data.chunks_mut(7) {
            dec.apply(chunk);
        }
        assert_eq!(data, plain);
    }

    #[test]
    fn matches_nist_cfb8_vector() {
        // NIST SP 800-38A F.3.7 CFB8-AES128.Encrypt (first bytes).
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv: [u8; 16] = std::array::from_fn(|i| i as u8);
        let mut c = Cfb8 {
            cipher: Aes128::new((&key).into()),
            register: iv,
            decrypt: false,
        };
        let mut data = [0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96];
        c.apply(&mut data);
        assert_eq!(data, [0x3b, 0x79, 0x42, 0x4c, 0x9c, 0x0d, 0xd4, 0x36]);
    }
}
