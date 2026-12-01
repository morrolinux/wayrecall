//! Monthly keys. The daemon keeps only the public half.

use age::x25519::{Identity, Recipient};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::device::{open_key, seal_key, Device, DevicePublic, DeviceReader};
use crate::signed::{Document, Signed};
use crate::{check_version, crypt, Id, VERSION};

/// Signed by the device. Must be stored durably before the key is used: if
/// it is lost, everything written with that key is unreadable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Epoch {
    v: u32,
    pub account: Id,
    pub device: Id,
    pub id: Id,
    /// "YYYY-MM"
    pub month: String,
    /// age recipient.
    pub write: String,
    /// The private half, encrypted to the device's reading key.
    sealed: String,
}

impl Document for Epoch {
    const TYPE: &'static str = "epoch";
}

impl Epoch {
    pub fn create(device: &Device, month: &str) -> Result<Signed> {
        let public = device.public();
        let key = Identity::generate();
        let id = Id::random()?;
        device.sign(&Epoch {
            v: VERSION,
            account: public.account,
            device: public.id,
            id,
            month: month.to_owned(),
            write: key.to_public().to_string(),
            sealed: seal_key(&public.read, &public.account, &id, &key)?,
        })
    }

    pub fn open(signed: &Signed, device: &DevicePublic) -> Result<Self> {
        let epoch: Epoch = signed.open(&device.sign)?;
        check_version(epoch.v)?;
        ensure!(
            epoch.account == device.account && epoch.device == device.id,
            "epoch of another device"
        );
        crypt::parse_recipient(&epoch.write)?;
        Ok(epoch)
    }

    pub(crate) fn recipient(&self) -> Result<Recipient> {
        crypt::parse_recipient(&self.write)
    }
}

/// An unlocked monthly key.
pub struct EpochReader {
    pub(crate) epoch: Epoch,
    pub(crate) read: Identity,
}

impl EpochReader {
    pub fn unlock(signed: &Signed, reader: &DeviceReader) -> Result<Self> {
        let epoch = Epoch::open(signed, &reader.public)?;
        let read = open_key(&epoch.sealed, &reader.read, &epoch.account, &epoch.id)?;
        ensure!(
            read.to_public().to_string() == epoch.write,
            "epoch keys do not match"
        );
        Ok(Self { epoch, read })
    }

    /// The key in age's own format, to read the data with other tools.
    pub fn export(&self) -> Zeroizing<String> {
        use age::secrecy::ExposeSecret;
        Zeroizing::new(self.read.to_string().expose_secret().to_owned())
    }
}

/// Decrypts without verifying who wrote it. Only for tests and recovery.
#[doc(hidden)]
pub fn decrypt_raw(reader: &EpochReader, sealed: &[u8]) -> Result<Vec<u8>> {
    Ok(crypt::decrypt(&reader.read, sealed)?.to_vec())
}
