//! Signed JSON documents.
//!
//! The exact text that was signed is stored, so there is no canonical form to
//! agree on. The document type is part of what is signed: a signature made
//! for one type is never valid for another.

use anyhow::{Context, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::bytes::{from_hex, to_hex};
use crate::{Hash, VerifyKey};

pub trait Document: Serialize + DeserializeOwned {
    const TYPE: &'static str;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    body: String,
    sig: String,
}

fn message<T: Document>(body: &str) -> Vec<u8> {
    format!("wayrecall/v1/{}\0{body}", T::TYPE).into_bytes()
}

impl Signed {
    pub fn new<T: Document>(document: &T, key: &SigningKey) -> Result<Self> {
        let body = serde_json::to_string(document)?;
        let sig = to_hex(&key.sign(&message::<T>(&body)).to_bytes());
        Ok(Self { body, sig })
    }

    /// The document, if `key` signed it.
    pub fn open<T: Document>(&self, key: &VerifyKey) -> Result<T> {
        let key = VerifyingKey::from_bytes(&key.0).context("invalid public key")?;
        let sig = Signature::from_bytes(&from_hex(&self.sig)?);
        key.verify_strict(&message::<T>(&self.body), &sig)
            .with_context(|| format!("bad signature on a {}", T::TYPE))?;
        Ok(serde_json::from_str(&self.body)?)
    }

    /// Identifies the signed content.
    pub fn hash<T: Document>(&self) -> Hash {
        Hash::of(&message::<T>(&self.body))
    }
}
