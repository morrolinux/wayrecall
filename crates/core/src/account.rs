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
