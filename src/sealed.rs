//! Encrypts the few secrets the app must show again (people's agent keys), with the server's `KEY_SECRET`.

use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, KeyInit},
};

/// A 32-byte secret for sealing; keep it out of the database so a copy of the database alone reveals no keys.
#[derive(Clone)]
pub struct Sealer(ChaCha20Poly1305);

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer(..)")
    }
}

impl Sealer {
    pub fn new(secret: [u8; 32]) -> Self {
        Self(ChaCha20Poly1305::new(&Key::from(secret)))
    }

    /// From 64 hex characters.
    pub fn from_hex(hex_secret: &str) -> anyhow::Result<Self> {
        let bytes: [u8; 32] = hex::decode(hex_secret.trim())
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| anyhow::anyhow!("KEY_SECRET must be 64 hex characters (32 bytes)"))?;
        Ok(Self::new(bytes))
    }

    /// The nonce followed by the ciphertext.
    pub fn seal(&self, plain: &str) -> Vec<u8> {
        let nonce: [u8; 12] = rand::random();
        let mut out = nonce.to_vec();
        out.extend(self.0.encrypt(&Nonce::from(nonce), plain.as_bytes()).expect("encryption does not fail"));
        out
    }

    /// `None` if it was sealed with another secret or is damaged.
    pub fn open(&self, sealed: &[u8]) -> Option<String> {
        let (nonce, data) = sealed.split_at_checked(12)?;
        let nonce: [u8; 12] = nonce.try_into().ok()?;
        String::from_utf8(self.0.decrypt(&Nonce::from(nonce), data).ok()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let sealer = Sealer::new([7; 32]);
        let sealed = sealer.seal("ecm_u_secret");
        assert_eq!(sealer.open(&sealed).as_deref(), Some("ecm_u_secret"));
        assert_eq!(Sealer::new([8; 32]).open(&sealed), None);
        assert_eq!(sealer.open(&sealed[..5]), None);
    }
}
