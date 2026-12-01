//! Thin layer over age, the only encryption used in the archive.

use age::x25519::{Identity, Recipient};
use anyhow::{anyhow, Context, Result};
use bech32::{Bech32, Hrp};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

/// 32 bytes for one purpose. `label` keeps purposes apart.
pub fn derive(secret: &[u8], label: &str) -> Result<Zeroizing<[u8; 32]>> {
    let mut out = Zeroizing::new([0; 32]);
    Hkdf::<Sha256>::new(None, secret)
        .expand(format!("wayrecall/v1/{label}").as_bytes(), &mut *out)
        .map_err(|e| anyhow!("deriving a key: {e}"))?;
    Ok(out)
}

/// An age X25519 key from 32 secret bytes, through age's own text form.
pub fn identity_from(secret: &[u8; 32]) -> Result<Identity> {
    let hrp = Hrp::parse("age-secret-key-")?;
    let text = Zeroizing::new(bech32::encode_upper::<Bech32>(hrp, secret)?);
    parse_identity(&text)
}

pub fn parse_identity(text: &str) -> Result<Identity> {
    text.parse().map_err(|e: &str| anyhow!("age key: {e}"))
}

pub fn parse_recipient(text: &str) -> Result<Recipient> {
    let recipient: Recipient = text.parse().map_err(|e: &str| anyhow!("age key: {e}"))?;
    anyhow::ensure!(
        recipient.to_string() == text,
        "age key not in its normal form"
    );
    Ok(recipient)
}

pub fn encrypt(to: &Recipient, plaintext: &[u8]) -> Result<Vec<u8>> {
    age::encrypt(to, plaintext).context("encrypting")
}

pub fn decrypt(identity: &Identity, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    age::decrypt(identity, ciphertext)
        .map(Zeroizing::new)
        .context("decrypting")
}
