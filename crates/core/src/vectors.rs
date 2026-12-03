//! Fixed values: an archive written today must stay readable.

use age::x25519::Identity;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::account::{unhex, Account};
use crate::bytes::to_hex;
use crate::device::{Certificate, Device, DeviceReader, SealedReadKey};
use crate::epoch::{Epoch, EpochReader};
use crate::manifest::{self, Log};
use crate::pack::{self, Level, Writer};
use crate::record::Info;
use crate::signed::Signed;
use crate::{bytes::from_hex, crypt};

const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/archive-v1.json");
const T: u64 = 1_796_119_200_000;

fn secret() -> Zeroizing<[u8; 32]> {
    Zeroizing::new(std::array::from_fn(|i| i as u8))
}

/// Expected values computed with Python (HKDF, bech32) and OpenSSL (public
/// keys), not with this crate.
#[test]
fn derivations() {
    for (label, want) in [
        (
            "account-read",
            "d9b63e15d94ae7bca7c95add0bcc97c19a5a3b58c76ac890efebf2077551ab46",
        ),
        (
            "account-sign",
            "3be189ae9b97167f913ba8c5fe2bbe1ba977b473a618ab7c4ab50c01d2b07339",
        ),
        (
            "recovery-wrap",
            "6747c41c888d03918899888785cf44000a4ecf7ed6282c276422096d69eb7a90",
        ),
    ] {
        assert_eq!(to_hex(&*crypt::derive(&*secret(), label).unwrap()), want);
    }
    let public = Account::from_secret(secret()).unwrap().public();
    assert_eq!(
        public.read,
        "age179sdn05r59dkrefzr2el0vpc002qnch3q4sktr5hsaxe8zr2jcrstwwcht"
    );
    assert_eq!(
        public.sign.to_string(),
        "38cd55d46e9a0a3700244075d03d71e1a403dcb6adefe674e0f09bf1824a13b3"
    );
    let key: Identity = crypt::identity_from(
        &from_hex("d9b63e15d94ae7bca7c95add0bcc97c19a5a3b58c76ac890efebf2077551ab46").unwrap(),
    )
    .unwrap();
    assert_eq!(key.to_public().to_string(), public.read);
}

#[derive(Serialize, Deserialize)]
struct Archive {
    certificate: Signed,
    read_key: SealedReadKey,
    epoch: Signed,
    chain: Vec<Signed>,
    pack: String,
}

#[test]
fn old_archive_is_still_readable() {
    let archive: Archive = serde_json::from_str(&std::fs::read_to_string(PATH).unwrap()).unwrap();
    let account = Account::from_secret(secret()).unwrap();
    let device = Certificate::open(&archive.certificate, &account.public()).unwrap();
    let reader = DeviceReader::unlock(&archive.read_key, &device, &account).unwrap();
    let epoch = EpochReader::unlock(&archive.epoch, &reader).unwrap();
    let entries = manifest::verify(&archive.chain, &device, None).unwrap();
    let bytes = unhex(&archive.pack).unwrap();
    let records = pack::read(&bytes, &entries[0], &epoch).unwrap();
    let texts: Vec<&[u8]> = records.iter().map(|r| r.data.as_slice()).collect();
    assert_eq!(texts, [b"hello".as_slice(), "perch\u{e9}".as_bytes()]);
    assert_eq!(records[1].info.unix_ms, T + 5000);
    let part = entries[0].index.unwrap();
    let index = &bytes[part.at as usize..(part.at + part.len) as usize];
    assert_eq!(
        pack::read_index(index, &entries[0], &epoch).unwrap().len(),
        2
    );
}

/// Only for a new format version, never to make the test above pass:
/// cargo test -p wayrecall-core write_vector -- --ignored
#[test]
#[ignore]
fn write_vector() {
    let dir = tempfile::tempdir().unwrap();
    let account = Account::from_secret(secret()).unwrap();
    let (device, read_key) = Device::create(&account.public()).unwrap();
    let epoch = Epoch::create(&device, "2026-12").unwrap();
    let opened = Epoch::open(&epoch, device.public()).unwrap();
    let mut w = Writer::create(&dir.path().join("o"), &opened, Level::Text, T).unwrap();
    for (i, text) in ["hello", "perch\u{e9}"].iter().enumerate() {
        let info = Info {
            unix_ms: T + i as u64 * 5000,
            media: "text/plain".into(),
            source: "eDP-1".into(),
            key: false,
        };
        w.append(info, text.as_bytes()).unwrap();
    }
    let path = dir.path().join("p");
    let closed = w.close(&path).unwrap();
    let mut log = Log::open(&dir.path().join("log"), device.public()).unwrap();
    log.append(&device, &closed).unwrap();
    let archive = Archive {
        certificate: account.certify(device.public()).unwrap(),
        read_key,
        epoch,
        chain: log.chain().to_vec(),
        pack: to_hex(&std::fs::read(path).unwrap()),
    };
    let text = serde_json::to_string_pretty(&archive).unwrap() + "\n";
    let mut file = std::fs::OpenOptions::new();
    use std::io::Write as _;
    file.write(true)
        .create_new(true)
        .open(PATH)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}
