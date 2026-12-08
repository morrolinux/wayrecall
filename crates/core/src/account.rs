//! The account: one secret that opens everything and authorises devices.

use age::x25519::Identity;
use anyhow::{ensure, Context, Result};
use bech32::{Bech32m, Hrp};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::bytes::random;
use crate::device::{Certificate, DevicePublic};
use crate::passphrase::{self, Kdf};
use crate::signed::Signed;
use crate::{check_version, crypt, Hash, Id, VerifyKey, VERSION};

const RECOVERY_HRP: &str = "wayrecall-recovery-";

/// What recording devices need to know of the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountPublic {
    v: u32,
    /// age recipient.
    pub read: String,
    pub sign: VerifyKey,
}

impl AccountPublic {
    /// Depends on both keys, so replacing either changes it.
    pub fn id(&self) -> Id {
        let hash =
            Hash::of(format!("wayrecall/v1/account\0{}\0{}", self.read, self.sign).as_bytes());
        let mut id = [0; 16];
        id.copy_from_slice(&hash.0[..16]);
        Id(id)
    }

    pub(crate) fn check(&self) -> Result<()> {
        check_version(self.v)?;
        crypt::parse_recipient(&self.read)?;
        Ok(())
    }
}

/// The account secret, encrypted twice. Safe to store on the server.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedAccount {
    v: u32,
    pub public: AccountPublic,
    kdf: Kdf,
    /// age files, in hex.
    by_passphrase: String,
    by_recovery: String,
    /// Absent until a key is added, so that files without keys stay as
    /// they were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by_keys: Option<SecurityKeys>,
}

/// Security keys (FIDO2) that open the account, each with its PIN.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityKeys {
    /// Asked of every key, in hex: it is not secret, and one salt lets a
    /// single touch find which key is plugged in.
    salt: String,
    keys: Vec<SealedByKey>,
}

/// The account secret, encrypted with what one key gives for its credential.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedByKey {
    pub name: String,
    /// The credential's id, in hex; the key needs it, as it keeps none.
    credential: String,
    /// age file, in hex.
    sealed: String,
}

/// What a key gave for a credential made on it, to add it.
pub struct NewKey {
    pub name: String,
    pub credential: Vec<u8>,
    pub secret: Zeroizing<[u8; 32]>,
}

/// An unlocked account. Never written to disk.
pub struct Account {
    secret: Zeroizing<[u8; 32]>,
    pub(crate) read: Identity,
    sign: SigningKey,
}

/// Shown to the user once.
pub struct Credentials {
    pub passphrase: Zeroizing<String>,
    pub recovery: Zeroizing<String>,
}

impl Account {
    pub fn create() -> Result<(Self, SealedAccount, Credentials)> {
        let account = Self::from_secret(Zeroizing::new(random()?))?;
        let passphrase = passphrase::generate()?;
        let recovery_secret = Zeroizing::new(random::<32>()?);
        let kdf = Kdf::new()?;
        let sealed = SealedAccount {
            v: VERSION,
            public: account.public(),
            by_passphrase: account.seal(&kdf.identity(&passphrase)?)?,
            by_recovery: account.seal(&recovery_identity(&recovery_secret)?)?,
            by_keys: None,
            kdf,
        };
        let recovery = Zeroizing::new(bech32::encode_upper::<Bech32m>(
            Hrp::parse(RECOVERY_HRP)?,
            &*recovery_secret,
        )?);
        Ok((
            account,
            sealed,
            Credentials {
                passphrase,
                recovery,
            },
        ))
    }

    pub(crate) fn from_secret(secret: Zeroizing<[u8; 32]>) -> Result<Self> {
        Ok(Self {
            read: crypt::identity_from(&*crypt::derive(&*secret, "account-read")?)?,
            sign: SigningKey::from_bytes(&*crypt::derive(&*secret, "account-sign")?),
            secret,
        })
    }

    /// Key of the search index. It only protects a copy of the archive, so it
    /// may change without losing anything.
    pub fn index_key(&self) -> Result<Zeroizing<[u8; 32]>> {
        crypt::derive(&*self.secret, "index")
    }

    pub fn public(&self) -> AccountPublic {
        AccountPublic {
            v: VERSION,
            read: self.read.to_public().to_string(),
            sign: VerifyKey(self.sign.verifying_key().to_bytes()),
        }
    }

    fn seal(&self, to: &Identity) -> Result<String> {
        Ok(crate::bytes::to_hex(&crypt::encrypt(
            &to.to_public(),
            &*self.secret,
        )?))
    }

    /// Replaces the passphrase. Old copies still open with the old one.
    pub fn change_passphrase(&self, sealed: &mut SealedAccount) -> Result<Zeroizing<String>> {
        ensure!(sealed.public == self.public(), "another account");
        let passphrase = passphrase::generate()?;
        let kdf = Kdf::new()?;
        sealed.by_passphrase = self.seal(&kdf.identity(&passphrase)?)?;
        sealed.kdf = kdf;
        Ok(passphrase)
    }

    /// Lets a security key open the account. Old copies of the file do not
    /// know it.
    pub fn add_key(&self, sealed: &mut SealedAccount, key: NewKey) -> Result<()> {
        ensure!(sealed.public == self.public(), "another account");
        let name = key.name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 64 && !name.chars().any(char::is_control),
            "a key's name is 1 to 64 characters, on one line"
        );
        ensure!(!key.credential.is_empty(), "a key without credential");
        let keys = sealed.by_keys.get_or_insert_with(|| SecurityKeys {
            salt: String::new(),
            keys: Vec::new(),
        });
        ensure!(
            keys.keys.iter().all(|k| k.name != name),
            "a key named \"{name}\" already opens this account"
        );
        let credential = crate::bytes::to_hex(&key.credential);
        ensure!(
            keys.keys.iter().all(|k| k.credential != credential),
            "this key already opens this account"
        );
        keys.keys.push(SealedByKey {
            name: name.to_owned(),
            credential,
            sealed: self.seal(&key_identity(&key.secret)?)?,
        });
        Ok(())
    }

    /// Admits a device, after its fingerprint was compared by a person.
    pub fn certify(&self, device: &DevicePublic) -> Result<Signed> {
        device.check()?;
        ensure!(
            device.account == self.public().id(),
            "device of another account"
        );
        Signed::new(
            &Certificate {
                v: VERSION,
                device: device.clone(),
            },
            &self.sign,
        )
    }
}

fn key_identity(secret: &[u8; 32]) -> Result<Identity> {
    crypt::identity_from(&*crypt::derive(secret, "security-key-wrap")?)
}

fn recovery_identity(secret: &[u8; 32]) -> Result<Identity> {
    crypt::identity_from(&*crypt::derive(secret, "recovery-wrap")?)
}

impl SealedAccount {
    pub fn unlock(&self, passphrase: &str) -> Result<Account> {
        check_version(self.v)?;
        let identity = self.kdf.identity(passphrase)?;
        self.open(&self.by_passphrase, &identity)
            .context("wrong passphrase, or damaged account file")
    }

    pub fn recover(&self, recovery: &str) -> Result<Account> {
        check_version(self.v)?;
        let compact: Zeroizing<String> =
            Zeroizing::new(recovery.chars().filter(|c| !c.is_whitespace()).collect());
        let parsed = bech32::primitives::decode::CheckedHrpstring::new::<Bech32m>(&compact)
            .context("mistyped recovery key")?;
        ensure!(
            parsed.hrp() == Hrp::parse(RECOVERY_HRP)?,
            "this is not a recovery key"
        );
        let bytes = Zeroizing::new(parsed.byte_iter().collect::<Vec<u8>>());
        let secret =
            Zeroizing::new(<[u8; 32]>::try_from(bytes.as_slice()).context("recovery key length")?);
        self.open(&self.by_recovery, &recovery_identity(&secret)?)
            .context("wrong recovery key, or damaged account file")
    }

    /// Keys that open the account, by name.
    pub fn keys(&self) -> Vec<&str> {
        self.by_keys
            .iter()
            .flat_map(|k| &k.keys)
            .map(|k| k.name.as_str())
            .collect()
    }

    /// What to ask of a key: the ids of the credentials, and the salt. The
    /// salt is made the first time.
    pub fn key_request(&mut self) -> Result<(Vec<Vec<u8>>, [u8; 32])> {
        let keys = self.by_keys.get_or_insert_with(|| SecurityKeys {
            salt: String::new(),
            keys: Vec::new(),
        });
        if keys.salt.is_empty() {
            keys.salt = crate::bytes::to_hex(&random::<32>()?);
        }
        let salt = crate::bytes::from_hex::<32>(&keys.salt)?;
        let ids = keys
            .keys
            .iter()
            .map(|k| unhex(&k.credential))
            .collect::<Result<_>>()?;
        Ok((ids, salt))
    }

    /// With what a key gave for the credential at `which` of `key_request`.
    pub fn unlock_with_key(&self, which: usize, secret: &[u8; 32]) -> Result<Account> {
        check_version(self.v)?;
        let key = self
            .by_keys
            .as_ref()
            .and_then(|k| k.keys.get(which))
            .context("no such security key")?;
        self.open(&key.sealed, &key_identity(secret)?)
            .with_context(|| format!("the key \"{}\" did not open the account", key.name))
    }

    /// The key no longer opens this file; copies made before still open
    /// with it.
    pub fn remove_key(&mut self, name: &str) -> Result<()> {
        let keys = self
            .by_keys
            .as_mut()
            .filter(|k| k.keys.iter().any(|k| k.name == name))
            .with_context(|| format!("no key named \"{name}\""))?;
        keys.keys.retain(|k| k.name != name);
        if keys.keys.is_empty() {
            self.by_keys = None;
        }
        Ok(())
    }

    fn open(&self, sealed: &str, identity: &Identity) -> Result<Account> {
        let secret = crypt::decrypt(identity, &unhex(sealed)?)?;
        let secret = Zeroizing::new(<[u8; 32]>::try_from(secret.as_slice())?);
        let account = Account::from_secret(secret)?;
        // The public part is stored in clear: do not let it be swapped.
        ensure!(account.public() == self.public, "account keys do not match");
        Ok(account)
    }
}

pub(crate) fn unhex(text: &str) -> Result<Vec<u8>> {
    ensure!(text.len().is_multiple_of(2), "odd hex length");
    text.as_bytes()
        .chunks(2)
        .map(|pair| from_pair(std::str::from_utf8(pair)?))
        .collect()
}

fn from_pair(pair: &str) -> Result<u8> {
    Ok(crate::bytes::from_hex::<1>(pair)?[0])
}
