//! Generated passphrases and the keys derived from them.

use age::x25519::Identity;
use anyhow::{anyhow, ensure, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::bytes::{from_hex, random, to_hex};
use crate::crypt;

/// The EFF large wordlist (CC BY 3.0 US), 7776 words.
pub const WORDLIST: &str = include_str!("wordlist.txt");
const WORDS: usize = 7;

/// About 90 bits.
pub fn generate() -> Result<Zeroizing<String>> {
    let list: Vec<&str> = WORDLIST.lines().collect();
    ensure!(list.len() == 7776, "broken word list");
    let mut words = Vec::with_capacity(WORDS);
    while words.len() < WORDS {
        let n = usize::from(u16::from_le_bytes(random()?));
        // Rejecting the remainder keeps every word equally likely.
        if n < 65_536 / list.len() * list.len() {
            words.push(list[n % list.len()]);
        }
    }
    Ok(Zeroizing::new(words.join(" ")))
}

fn normalize(passphrase: &str) -> Zeroizing<String> {
    let words: Vec<_> = passphrase.split_whitespace().collect();
    Zeroizing::new(words.join(" ").to_lowercase())
}

/// Stored next to the encrypted secret, and possibly on the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kdf {
    algorithm: String,
    memory_kib: u32,
    passes: u32,
    lanes: u32,
    salt: String,
}

const ALGORITHM: &str = "argon2id";
const MIN_MEMORY_KIB: u32 = 256 * 1024;
const MIN_PASSES: u32 = 3;

impl Kdf {
    pub fn new() -> Result<Self> {
        Ok(Self {
            algorithm: ALGORITHM.into(),
            memory_kib: MIN_MEMORY_KIB,
            passes: MIN_PASSES,
            lanes: 4,
            salt: to_hex(&random::<16>()?),
        })
    }

    /// The parameters are not trusted: weak ones would expose the passphrase
    /// and huge ones would hang the app.
    fn check(&self) -> Result<[u8; 16]> {
        ensure!(self.algorithm == ALGORITHM, "unknown key derivation");
        ensure!(
            (MIN_MEMORY_KIB..=4 * 1024 * 1024).contains(&self.memory_kib)
                && (MIN_PASSES..=20).contains(&self.passes)
                && (1..=16).contains(&self.lanes),
            "unacceptable key derivation parameters"
        );
        from_hex(&self.salt)
    }

    fn stretch(&self, passphrase: &str) -> Result<Zeroizing<[u8; 32]>> {
        let salt = self.check()?;
        let params = Params::new(self.memory_kib, self.passes, self.lanes, Some(32))
            .map_err(|e| anyhow!("argon2: {e}"))?;
        let mut out = Zeroizing::new([0; 32]);
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(normalize(passphrase).as_bytes(), &salt, &mut *out)
            .map_err(|e| anyhow!("argon2: {e}"))?;
        Ok(out)
    }

    pub(crate) fn identity(&self, passphrase: &str) -> Result<Identity> {
        let stretched = self.stretch(passphrase)?;
        crypt::identity_from(&*crypt::derive(&*stretched, "passphrase-wrap")?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_passphrases() {
        let a = generate().unwrap();
        assert_eq!(a.split(' ').count(), WORDS);
        assert_ne!(*a, *generate().unwrap());
        assert_eq!(*normalize("  Abacus\tZOOM\n yo-yo "), "abacus zoom yo-yo");
    }

    #[test]
    fn rejects_weak_or_absurd_parameters() {
        let good = Kdf::new().unwrap();
        assert!(good.check().is_ok());
        for bad in [
            Kdf {
                memory_kib: 1024,
                ..good.clone()
            },
            Kdf {
                memory_kib: u32::MAX,
                ..good.clone()
            },
            Kdf {
                passes: 1,
                ..good.clone()
            },
            Kdf {
                passes: 1000,
                ..good.clone()
            },
            Kdf {
                lanes: 0,
                ..good.clone()
            },
            Kdf {
                algorithm: "argon2i".into(),
                ..good.clone()
            },
            Kdf {
                salt: "00".into(),
                ..good.clone()
            },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    /// Expected value from the reference argon2 tool.
    #[test]
    fn matches_the_reference_argon2() {
        let kdf = Kdf {
            salt: to_hex(b"0123456789abcdef"),
            ..Kdf::new().unwrap()
        };
        assert_eq!(
            to_hex(&*kdf.stretch("Abacus zoom  yo-yo").unwrap()),
            "3c3c8b0643969ccb88de61e333a7799ea7c282c4c3124e30c5736eecfe2a5ce3"
        );
    }
}
