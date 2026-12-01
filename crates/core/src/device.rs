//! A recording device: it signs without being unlocked, and cannot read.

use age::x25519::Identity;
use anyhow::{ensure, Context, Result};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::account::{unhex, Account, AccountPublic};
use crate::bytes::{from_hex, random, to_hex};
use crate::signed::{Document, Signed};
use crate::{check_version, crypt, Hash, Id, VerifyKey, VERSION};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicePublic {
    v: u32,
    pub account: Id,
    pub id: Id,
    pub sign: VerifyKey,
    /// age recipient.
    pub read: String,
}

impl DevicePublic {
    pub(crate) fn check(&self) -> Result<()> {
        check_version(self.v)?;
        crypt::parse_recipient(&self.read)?;
        Ok(())
    }

    /// For a person to compare when pairing: covers the device's keys and the
    /// whole account identity.
    pub fn fingerprint(&self, account: &AccountPublic) -> Result<String> {
        ensure!(self.account == account.id(), "device of another account");
        let hash = Hash::of(
            format!(
                "wayrecall/v1/pairing\0{}\0{}\0{}\0{}\0{}",
                account.read, account.sign, self.id, self.sign, self.read
            )
            .as_bytes(),
        );
        let hex = to_hex(&hash.0[..16]);
        let groups: Vec<_> = hex
            .as_bytes()
            .chunks(4)
            .map(String::from_utf8_lossy)
            .collect();
        Ok(groups.join("-"))
    }
}

/// Signed by the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Certificate {
    pub(crate) v: u32,
    pub device: DevicePublic,
}

impl Document for Certificate {
    const TYPE: &'static str = "device-certificate";
}

impl Certificate {
    pub fn open(signed: &Signed, account: &AccountPublic) -> Result<DevicePublic> {
        account.check()?;
        let cert: Certificate = signed.open(&account.sign)?;
        check_version(cert.v)?;
        cert.device.check()?;
        ensure!(
            cert.device.account == account.id(),
            "device of another account"
        );
        Ok(cert.device)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadKey {
    account: Id,
    device: Id,
    key: String,
}

/// The device's reading key, encrypted to the account.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedReadKey {
    v: u32,
    data: String,
}

/// What the daemon holds: it can sign, not read.
pub struct Device {
    public: DevicePublic,
    sign: SigningKey,
}

/// An unlocked reading key. Never written to disk in clear.
pub struct DeviceReader {
    pub(crate) public: DevicePublic,
    pub(crate) read: Identity,
}

impl Device {
    /// The reading key is created here and only leaves encrypted.
    pub fn create(account: &AccountPublic) -> Result<(Self, SealedReadKey)> {
        account.check()?;
        let read = Identity::generate();
        let sign = SigningKey::from_bytes(&Zeroizing::new(random::<32>()?));
        let public = DevicePublic {
            v: VERSION,
            account: account.id(),
            id: Id::random()?,
            sign: VerifyKey(sign.verifying_key().to_bytes()),
            read: read.to_public().to_string(),
        };
        let sealed = SealedReadKey {
            v: VERSION,
            data: seal_key(&account.read, &public.account, &public.id, &read)?,
        };
        Ok((Self { public, sign }, sealed))
    }

    /// The signing key as stored by the daemon, in a private file.
    pub fn to_file(&self) -> Result<Zeroizing<String>> {
        let seed = Zeroizing::new(self.sign.to_bytes());
        Ok(Zeroizing::new(serde_json::to_string(&DeviceFile {
            public: self.public.clone(),
            sign_seed: to_hex(&*seed),
        })?))
    }

    pub fn from_file(text: &str) -> Result<Self> {
        let file: DeviceFile = serde_json::from_str(text)?;
        file.public.check()?;
        let seed = Zeroizing::new(from_hex::<32>(&file.sign_seed)?);
        let sign = SigningKey::from_bytes(&seed);
        ensure!(
            sign.verifying_key().to_bytes() == file.public.sign.0,
            "device keys do not match"
        );
        Ok(Self {
            public: file.public.clone(),
            sign,
        })
    }

    pub fn public(&self) -> &DevicePublic {
        &self.public
    }

    pub(crate) fn sign<T: Document>(&self, document: &T) -> Result<Signed> {
        Signed::new(document, &self.sign)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceFile {
    public: DevicePublic,
    sign_seed: String,
}

impl Drop for DeviceFile {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.sign_seed);
    }
}

impl DeviceReader {
    pub fn unlock(
        sealed: &SealedReadKey,
        device: &DevicePublic,
        account: &Account,
    ) -> Result<Self> {
        check_version(sealed.v)?;
        let read = open_key(&sealed.data, &account.read, &device.account, &device.id)?;
        ensure!(
            read.to_public().to_string() == device.read,
            "this reading key is not the device's"
        );
        Ok(Self {
            public: device.clone(),
            read,
        })
    }
}

pub(crate) fn seal_key(to: &str, account: &Id, owner: &Id, key: &Identity) -> Result<String> {
    use age::secrecy::ExposeSecret;
    let mut inner = ReadKey {
        account: *account,
        device: *owner,
        key: key.to_string().expose_secret().to_owned(),
    };
    let plain = Zeroizing::new(serde_json::to_vec(&inner)?);
    zeroize::Zeroize::zeroize(&mut inner.key);
    Ok(to_hex(&crypt::encrypt(
        &crypt::parse_recipient(to)?,
        &plain,
    )?))
}

pub(crate) fn open_key(data: &str, with: &Identity, account: &Id, owner: &Id) -> Result<Identity> {
    let plain = crypt::decrypt(with, &unhex(data)?)?;
    let mut inner: ReadKey = serde_json::from_slice(&plain).context("key file")?;
    let matches = inner.account == *account && inner.device == *owner;
    let key = crypt::parse_identity(&inner.key);
    zeroize::Zeroize::zeroize(&mut inner.key);
    ensure!(matches, "key of another owner");
    key
}
