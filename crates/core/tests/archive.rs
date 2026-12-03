//! Whole-archive tests: round trips, tampering, crashes, hostile storage.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;
use tempfile::TempDir;
use wayrecall_core::account::{Account, AccountPublic, Credentials, SealedAccount};
use wayrecall_core::device::{Certificate, Device, DevicePublic, DeviceReader, SealedReadKey};
use wayrecall_core::epoch::{Epoch, EpochReader};
use wayrecall_core::manifest::{self, Entry, Log, Tip};
use wayrecall_core::pack::{self, Closed, Level, Writer};
use wayrecall_core::record::Info;
use wayrecall_core::signed::Signed;
use wayrecall_core::Id;

/// 2026-12-01 10:00:00 UTC
const T: u64 = 1_796_119_200_000;

struct World {
    account: Account,
    sealed: SealedAccount,
    credentials: Credentials,
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        let (account, sealed, credentials) = Account::create().unwrap();
        World {
            account,
            sealed,
            credentials,
        }
    })
}

struct Pc {
    device: Device,
    cert: Signed,
    read_key: SealedReadKey,
    epoch: Signed,
    dir: TempDir,
}

impl Pc {
    fn new() -> Self {
        let account = &world().account;
        let (device, read_key) = Device::create(&account.public()).unwrap();
        Self {
            cert: account.certify(device.public()).unwrap(),
            epoch: Epoch::create(&device, "2026-12").unwrap(),
            device,
            read_key,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn public(&self) -> DevicePublic {
        Certificate::open(&self.cert, &world().account.public()).unwrap()
    }

    fn epoch(&self) -> Epoch {
        Epoch::open(&self.epoch, &self.public()).unwrap()
    }

    fn reader(&self) -> EpochReader {
        let device =
            DeviceReader::unlock(&self.read_key, &self.public(), &world().account).unwrap();
        EpochReader::unlock(&self.epoch, &device).unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn pack(&self, name: &str, contents: &[&[u8]]) -> Closed {
        let mut w = Writer::create(&self.path("open"), &self.epoch(), Level::Full, T).unwrap();
        for (i, data) in contents.iter().enumerate() {
            w.append(info(T + i as u64 * 5000), data).unwrap();
        }
        w.close(&self.path(name)).unwrap()
    }

    fn log(&self) -> Log {
        Log::open(&self.path("log"), &self.public()).unwrap()
    }

    fn entry(&self, closed: &Closed) -> Entry {
        let mut log = self.log();
        log.append(&self.device, closed).unwrap();
        let all = manifest::verify(log.chain(), &self.public(), None).unwrap();
        all.into_iter()
            .find(|e| e.pack == closed.head.pack)
            .unwrap()
    }
}

fn info(unix_ms: u64) -> Info {
    Info {
        unix_ms,
        media: "image/jpeg".into(),
        source: "eDP-1".into(),
        key: false,
    }
}

fn flip_everywhere(bytes: &[u8], mut accepted: impl FnMut(&[u8]) -> bool) {
    for i in 0..bytes.len() {
        let mut bad = bytes.to_vec();
        bad[i] ^= 1;
        assert!(
            !accepted(&bad),
            "byte {i} of {} changed unnoticed",
            bytes.len()
        );
    }
}

#[test]
fn account_unlocks_with_both_secrets_only() {
    let w = world();
    let text = serde_json::to_string(&w.sealed).unwrap();
    let sealed: SealedAccount = serde_json::from_str(&text).unwrap();
    assert_eq!(
        sealed.unlock(&w.credentials.passphrase).unwrap().public(),
        w.account.public()
    );
    assert_eq!(
        sealed.recover(&w.credentials.recovery).unwrap().public(),
        w.account.public()
    );
    assert_eq!(
        sealed
            .recover(&w.credentials.recovery.to_lowercase())
            .unwrap()
            .public(),
        w.account.public()
    );
    assert!(sealed
        .unlock("abacus abdomen abdominal abide abiding ability ablaze")
        .is_err());

    let mut typo = w.credentials.recovery.to_string();
    let last = typo.pop().unwrap();
    typo.push(if last == 'Q' { 'P' } else { 'Q' });
    let e = sealed.recover(&typo).err().unwrap();
    assert!(format!("{e:#}").contains("mistyped"), "{e:#}");
    // Neither the passphrase nor the recovery key is in what gets stored.
    assert!(!text.contains(w.credentials.passphrase.as_str()));
    assert!(!text.contains(&*w.credentials.recovery));
}

#[test]
fn swapped_account_keys_are_refused() {
    let (other, _, _) = Account::create().unwrap();
    let mut v: Value = serde_json::to_value(&world().sealed).unwrap();
    v["public"] = serde_json::to_value(other.public()).unwrap();
    let sealed: SealedAccount = serde_json::from_value(v).unwrap();
    let e = sealed.recover(&world().credentials.recovery).err().unwrap();
    assert!(format!("{e:#}").contains("do not match"), "{e:#}");
}

#[test]
fn weak_parameters_from_storage_are_refused() {
    let mut v: Value = serde_json::to_value(&world().sealed).unwrap();
    v["kdf"]["memory_kib"] = 8.into();
    let sealed: SealedAccount = serde_json::from_value(v).unwrap();
    let e = sealed
        .unlock(&world().credentials.passphrase)
        .err()
        .unwrap();
    assert!(format!("{e:#}").contains("unacceptable"), "{e:#}");
}

#[test]
fn changing_the_passphrase() {
    let w = world();
    let mut sealed = w.sealed.clone();
    let new = w.account.change_passphrase(&mut sealed).unwrap();
    assert!(sealed.unlock(&w.credentials.passphrase).is_err());
    assert_eq!(sealed.unlock(&new).unwrap().public(), w.account.public());
    assert!(sealed.recover(&w.credentials.recovery).is_ok());
}

#[test]
fn only_the_account_admits_devices() {
    let pc = Pc::new();
    let mine: AccountPublic = world().account.public();
    let (other, _, _) = Account::create().unwrap();
    assert!(other.certify(pc.device.public()).is_err());
    assert!(Certificate::open(&pc.cert, &other.public()).is_err());
    // A signature for one kind of document is no good for another.
    assert!(Certificate::open(&pc.epoch, &mine).is_err());
    assert!(Epoch::open(&pc.cert, &pc.public()).is_err());
    assert!(pc.device.public().fingerprint(&other.public()).is_err());
    let (second, _) = Device::create(&mine).unwrap();
    assert_ne!(
        pc.device.public().fingerprint(&mine).unwrap(),
        second.public().fingerprint(&mine).unwrap()
    );
}

#[test]
fn device_file_round_trip_and_damage() {
    let pc = Pc::new();
    let text = pc.device.to_file().unwrap();
    assert_eq!(
        Device::from_file(&text).unwrap().public(),
        pc.device.public()
    );
    let mut v: Value = serde_json::from_str(&text).unwrap();
    v["sign_seed"] = "00".repeat(32).into();
    assert!(Device::from_file(&v.to_string()).is_err());
}

#[test]
fn keys_of_one_device_do_not_open_another() {
    let (a, b) = (Pc::new(), Pc::new());
    let account = &world().account;
    assert!(DeviceReader::unlock(&a.read_key, &b.public(), account).is_err());
    let reader_b = DeviceReader::unlock(&b.read_key, &b.public(), account).unwrap();
    assert!(EpochReader::unlock(&a.epoch, &reader_b).is_err());
    let closed = a.pack("p", &[b"x"]);
    let entry = a.entry(&closed);
    let bytes = fs::read(a.path("p")).unwrap();
    assert!(pack::read(&bytes, &entry, &b.reader()).is_err());
}

#[test]
fn round_trip_whole_and_partial() {
    let pc = Pc::new();
    let big = vec![7u8; 400_000];
    let contents: [&[u8]; 4] = [b"first", b"", &big, b"last"];
    let closed = pc.pack("p", &contents);
    // What the writer claims is what is really on disk.
    assert_eq!(closed, pack::describe(&pc.path("p")).unwrap());
    let entry = pc.entry(&closed);
    let bytes = fs::read(pc.path("p")).unwrap();
    let reader = pc.reader();

    let records = pack::read(&bytes, &entry, &reader).unwrap();
    assert_eq!(records.len(), 4);
    for (i, (record, data)) in records.iter().zip(contents).enumerate() {
        assert_eq!(*record.data, data);
        assert_eq!(record.info, info(T + i as u64 * 5000));
    }

    let part = |p: &pack::Part| &bytes[p.at as usize..(p.at + p.len) as usize];
    let items = pack::read_index(part(&entry.index.unwrap()), &entry, &reader).unwrap();
    assert_eq!(items.len(), 4);
    for (i, data) in contents.iter().enumerate() {
        let record = pack::read_one(part(&items[i].part), i, &items, &entry, &reader).unwrap();
        assert_eq!(*record.data, *data);
    }
    // The wrong piece, though genuine, is refused.
    assert!(pack::read_one(part(&items[0].part), 1, &items, &entry, &reader).is_err());
}

#[test]
fn every_changed_byte_of_a_pack_is_noticed() {
    let pc = Pc::new();
    let closed = pc.pack("p", &[b"one", b"two"]);
    let entry = pc.entry(&closed);
    let bytes = fs::read(pc.path("p")).unwrap();
    let reader = pc.reader();
    flip_everywhere(&bytes, |bad| pack::read(bad, &entry, &reader).is_ok());
    for len in 0..bytes.len() {
        assert!(pack::read(&bytes[..len], &entry, &reader).is_err());
    }
    let part = entry.index.unwrap();
    let index = &bytes[part.at as usize..];
    flip_everywhere(index, |bad| pack::read_index(bad, &entry, &reader).is_ok());
}

#[test]
fn every_changed_byte_of_a_signed_document_is_noticed() {
    let pc = Pc::new();
    let public = world().account.public();
    let text = serde_json::to_string(&pc.cert).unwrap();
    flip_everywhere(text.as_bytes(), |bad| {
        serde_json::from_slice::<Signed>(bad).is_ok_and(|s| Certificate::open(&s, &public).is_ok())
    });
}

/// Someone who knows the public monthly key can encrypt, so encryption alone
/// must never be enough.
#[test]
fn forged_and_moved_records_are_refused() {
    let pc = Pc::new();
    let reader = pc.reader();
    let a = pc.pack("a", &[b"aaaa", b"bbbb"]);
    let b = pc.pack("b", &[b"cccc", b"dddd"]);
    let (ea, eb) = (pc.entry(&a), pc.entry(&b));
    let (ba, bb) = (
        fs::read(pc.path("a")).unwrap(),
        fs::read(pc.path("b")).unwrap(),
    );
    assert!(pack::read(&bb, &ea, &reader).is_err());
    assert!(pack::read(&ba, &eb, &reader).is_err());
    assert!(pack::read(&ba, &ea, &reader).is_ok());

    // Even a device signing a spliced pack cannot pass a record off as
    // belonging to another place.
    let items = |bytes: &[u8], e: &Entry| {
        let p = e.index.unwrap();
        pack::read_index(&bytes[p.at as usize..(p.at + p.len) as usize], e, &reader).unwrap()
    };
    let (ia, ib) = (items(&ba, &ea), items(&bb, &eb));
    let part =
        |bytes: &[u8], p: &pack::Part| bytes[p.at as usize..(p.at + p.len) as usize].to_vec();
    let first = &ia[0].part;
    let mut spliced = ba[..first.at as usize - 4].to_vec();
    for sealed in [part(&ba, &ia[0].part), part(&bb, &ib[1].part)] {
        spliced.extend((sealed.len() as u32).to_le_bytes());
        spliced.extend(sealed);
    }
    spliced.extend(0u32.to_le_bytes());
    let other = Pc {
        dir: tempfile::tempdir().unwrap(),
        ..clone(&pc)
    };
    fs::write(other.path("s"), &spliced).unwrap();
    let entry = other.entry(&pack::describe(&other.path("s")).unwrap());
    let e = pack::read(&spliced, &entry, &reader).err().unwrap();
    assert!(format!("{e:#}").contains("moved"), "{e:#}");
}

fn clone(pc: &Pc) -> Pc {
    Pc {
        device: Device::from_file(&pc.device.to_file().unwrap()).unwrap(),
        cert: pc.cert.clone(),
        read_key: pc.read_key.clone(),
        epoch: pc.epoch.clone(),
        dir: tempfile::tempdir().unwrap(),
    }
}

#[test]
fn a_crash_loses_at_most_the_record_being_written() {
    let pc = Pc::new();
    let reader = pc.reader();
    let contents: [&[u8]; 3] = [b"one", b"two", b"three"];
    let mut ends = Vec::new();
    let mut w = Writer::create(&pc.path("live"), &pc.epoch(), Level::Text, T).unwrap();
    let head_end = fs::metadata(pc.path("live")).unwrap().len() as usize;
    for data in contents {
        w.append(info(T), data).unwrap();
        ends.push(fs::metadata(pc.path("live")).unwrap().len() as usize);
    }
    w.close(&pc.path("full")).unwrap();
    let bytes = fs::read(pc.path("full")).unwrap();

    for cut in 0..=bytes.len() {
        let case = clone(&pc);
        fs::write(case.path("cut"), &bytes[..cut]).unwrap();
        let recovered = pack::recover(&case.path("cut"), &case.path("done")).unwrap();
        let Some(closed) = recovered else {
            assert!(cut < head_end, "lost everything at {cut}");
            continue;
        };
        let want = ends.iter().filter(|e| **e <= cut).count();
        let entry = case.entry(&closed);
        let done = fs::read(case.path("done")).unwrap();
        let records = pack::read(&done, &entry, &reader).unwrap();
        assert_eq!(records.len(), want, "cut at {cut}");
        for (record, data) in records.iter().zip(contents) {
            assert_eq!(*record.data, data);
        }
        assert!(!case.path("cut").exists());
    }
}

#[test]
fn a_pack_takes_only_its_own_slot_and_month() {
    let pc = Pc::new();
    let mut w = Writer::create(&pc.path("w"), &pc.epoch(), Level::Full, T).unwrap();
    assert!(w.append(info(T + 299_999), b"x").is_ok());
    assert!(w.append(info(T + 300_000), b"x").is_err());
    assert!(w.append(info(T - 1), b"x").is_err());
    let january = T + 40 * 86_400_000;
    assert!(Writer::create(&pc.path("j"), &pc.epoch(), Level::Full, january).is_err());
    // An existing pack is never overwritten.
    assert!(Writer::create(&pc.path("w"), &pc.epoch(), Level::Full, T).is_err());
    fs::write(pc.path("taken"), b"x").unwrap();
    assert!(w.close(&pc.path("taken")).is_err());
}

#[test]
fn files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let pc = Pc::new();
    let closed = pc.pack("p", &[b"x"]);
    pc.entry(&closed);
    for name in ["p", "log"] {
        let mode = fs::metadata(pc.path(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

#[test]
fn chain_tampering() {
    let pc = Pc::new();
    let mut log = pc.log();
    for i in 0..4 {
        let closed = pc.pack(&format!("p{i}"), &[b"x"]);
        log.append(&pc.device, &closed).unwrap();
        // Listing it again changes nothing.
        log.append(&pc.device, &closed).unwrap();
    }
    let chain = log.chain().to_vec();
    let public = pc.public();
    let ok = |c: &[Signed], known: Option<Tip>| manifest::verify(c, &public, known).is_ok();
    let tip = log.tip();
    assert!(ok(&chain, None) && ok(&chain, tip));
    assert_eq!(chain.len(), 4);

    for i in 0..4 {
        let mut missing = chain.clone();
        missing.remove(i);
        // Without the last one it is merely shorter, unless it was seen before.
        assert_eq!(ok(&missing, None), i == 3);
        assert!(!ok(&missing, tip));
        let mut repeated = chain.clone();
        repeated.insert(i, chain[i].clone());
        assert!(!ok(&repeated, None));
    }
    let mut swapped = chain.clone();
    swapped.swap(1, 2);
    assert!(!ok(&swapped, None));
    assert!(!ok(&[], tip));

    // A device that rewrites its own history after a tip was seen.
    let rewritten = clone(&pc);
    let mut log2 = rewritten.log();
    for i in 0..5 {
        let closed = rewritten.pack(&format!("q{i}"), &[b"y"]);
        log2.append(&rewritten.device, &closed).unwrap();
    }
    assert!(ok(log2.chain(), None));
    assert!(!ok(log2.chain(), tip));

    // Another device's chain.
    assert!(manifest::verify(&chain, &Pc::new().public(), None).is_err());
}

#[test]
fn log_survives_a_crash_at_any_byte() {
    let pc = Pc::new();
    let mut log = pc.log();
    let closed: Vec<_> = (0..2).map(|i| pc.pack(&format!("p{i}"), &[b"x"])).collect();
    for c in &closed {
        log.append(&pc.device, c).unwrap();
    }
    let bytes = fs::read(pc.path("log")).unwrap();
    for cut in 0..=bytes.len() {
        let case = clone(&pc);
        fs::write(case.path("log"), &bytes[..cut]).unwrap();
        let mut log = case.log();
        for c in &closed {
            log.append(&case.device, c).unwrap();
        }
        drop(log);
        assert_eq!(case.log().entries().len(), 2, "cut at {cut}");
    }
    // Damage that is not a cut is not silently dropped.
    let mut bad = bytes.clone();
    bad[10] ^= 1;
    fs::write(pc.path("log"), &bad).unwrap();
    assert!(Log::open(&pc.path("log"), &pc.public()).is_err());
}

/// What the daemon stores must not contain any key that decrypts.
#[test]
fn the_daemon_cannot_read() {
    let pc = Pc::new();
    let closed = pc.pack("p", &[b"SECRET CONTENT"]);
    pc.entry(&closed);
    let mut stored = vec![
        pc.device.to_file().unwrap().as_bytes().to_vec(),
        serde_json::to_vec(&pc.cert).unwrap(),
        serde_json::to_vec(&pc.read_key).unwrap(),
        serde_json::to_vec(&pc.epoch).unwrap(),
        serde_json::to_vec(&world().sealed).unwrap(),
    ];
    for file in fs::read_dir(pc.dir.path()).unwrap() {
        stored.push(fs::read(file.unwrap().path()).unwrap());
    }
    assert!(stored.len() >= 7);
    for bytes in stored {
        let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
        assert!(!has(b"AGE-SECRET-KEY-") && !has(b"SECRET CONTENT"));
    }
}

/// The data must stay readable without wayrecall: the age tool decrypts a
/// record with the monthly key.
#[test]
fn the_age_tool_agrees() {
    let Ok(version) = std::process::Command::new("age").arg("--version").output() else {
        assert!(
            std::env::var_os("REQUIRE_AGE").is_none(),
            "age is not installed"
        );
        eprintln!("skipped: age is not installed");
        return;
    };
    eprintln!("age {}", String::from_utf8_lossy(&version.stdout));
    let pc = Pc::new();
    // Encrypt with the tool to the epoch's public key, and put it in a pack.
    let theirs = run_age(&["-r", &pc.epoch().write], b"from the tool", pc.dir.path());
    assert!(theirs.starts_with(b"age-encryption.org/v1\n"));
    assert!(wayrecall_core::epoch::decrypt_raw(&pc.reader(), &theirs).unwrap() == b"from the tool");

    // And the other way round, with the key exported from the reader.
    let closed = pc.pack("p", &[b"from wayrecall"]);
    let bytes = fs::read(pc.path("p")).unwrap();
    let items = {
        let e = pc.entry(&closed);
        let p = e.index.unwrap();
        pack::read_index(
            &bytes[p.at as usize..(p.at + p.len) as usize],
            &e,
            &pc.reader(),
        )
        .unwrap()
    };
    let p = &items[0].part;
    fs::write(pc.path("key"), pc.reader().export().as_bytes()).unwrap();
    let key = pc.path("key");
    let plain = run_age(
        &["-d", "-i", key.to_str().unwrap()],
        &bytes[p.at as usize..(p.at + p.len) as usize],
        pc.dir.path(),
    );
    assert!(plain.ends_with(b"from wayrecall"));
}

fn run_age(args: &[&str], input: &[u8], dir: &Path) -> Vec<u8> {
    let file = dir.join(format!("age-in-{}", Id::random().unwrap()));
    fs::write(&file, input).unwrap();
    let out = std::process::Command::new("age")
        .args(args)
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// The monthly public key is no secret for the server: it can encrypt
/// perfectly valid records. Only the signed hashes stop it.
#[test]
fn records_encrypted_by_an_outsider_are_refused() {
    let pc = Pc::new();
    let reader = pc.reader();
    let closed = pc.pack("p", &[b"true"]);
    let entry = pc.entry(&closed);
    let bytes = fs::read(pc.path("p")).unwrap();
    let index_part = entry.index.unwrap();
    let cut = |p: &pack::Part| &bytes[p.at as usize..(p.at + p.len) as usize];
    let items = pack::read_index(cut(&index_part), &entry, &reader).unwrap();
    let genuine = &items[0].part;

    let to: age::x25519::Recipient = pc.epoch().write.parse().unwrap();
    let header = serde_json::json!({ "pack": entry.pack, "seq": 0, "info": info(T) }).to_string();
    let mut plain = (header.len() as u32).to_le_bytes().to_vec();
    plain.extend(header.as_bytes());
    plain.extend(b"fake");
    // age headers vary in length; take one that fits in place.
    let forged = (0..100_000)
        .map(|_| age::encrypt(&to, &plain).unwrap())
        .find(|f| f.len() as u64 == genuine.len)
        .unwrap();
    // The forgery decrypts: it is not refused for being malformed.
    assert!(wayrecall_core::epoch::decrypt_raw(&reader, &forged)
        .unwrap()
        .ends_with(b"fake"));

    let mut swapped = bytes.clone();
    swapped[genuine.at as usize..(genuine.at + genuine.len) as usize].copy_from_slice(&forged);
    assert!(pack::read(&swapped, &entry, &reader).is_err());
    assert!(pack::read_one(&forged, 0, &items, &entry, &reader).is_err());

    let index = serde_json::json!({ "pack": entry.pack, "items": [] }).to_string();
    let forged_index = age::encrypt(&to, index.as_bytes()).unwrap();
    assert!(pack::read_index(&forged_index, &entry, &reader).is_err());
}

#[test]
fn two_histories_of_one_device_do_not_mix() {
    let pc = Pc::new();
    let other = clone(&pc);
    let build = |pc: &Pc| {
        let mut log = pc.log();
        for i in 0..3 {
            let closed = pc.pack(&format!("p{i}"), &[b"x"]);
            log.append(&pc.device, &closed).unwrap();
        }
        log.chain().to_vec()
    };
    let (a, b) = (build(&pc), build(&other));
    assert!(manifest::verify(
        &[a[0].clone(), a[1].clone(), a[2].clone()],
        &pc.public(),
        None
    )
    .is_ok());
    // Right numbers and signatures, different past.
    let mixed = [a[0].clone(), b[1].clone(), b[2].clone()];
    assert!(manifest::verify(&mixed, &pc.public(), None).is_err());
}

/// A dishonest device can sign anything: a day or epoch that does not match
/// the content is still refused.
#[test]
fn a_pack_relabelled_by_its_device_is_refused() {
    let pc = Pc::new();
    let closed = pc.pack("p", &[b"x"]);
    let bytes = fs::read(pc.path("p")).unwrap();
    let relabel = |change: &dyn Fn(&mut Closed)| {
        let case = clone(&pc);
        let mut closed = closed.clone();
        change(&mut closed);
        let entry = case.entry(&closed);
        pack::read(&bytes, &entry, &case.reader()).is_err()
    };
    assert!(!relabel(&|_| ()));
    assert!(relabel(&|c| c.head.day = "2026-12-02".into()));
    assert!(relabel(&|c| c.head.level = Level::Text));
    assert!(relabel(&|c| c.head.pack = Id::random().unwrap()));
    assert!(relabel(&|c| c.head.epoch = Id::random().unwrap()));
    assert!(relabel(&|c| c.index = None));

    // The head changed as well, so it agrees with the manifest but not with
    // the encrypted records.
    let at = bytes.windows(10).position(|w| w == b"2026-12-01").unwrap();
    let mut moved = bytes.clone();
    moved[at..at + 10].copy_from_slice(b"2026-12-02");
    let case = clone(&pc);
    fs::write(case.path("m"), &moved).unwrap();
    let entry = case.entry(&pack::describe(&case.path("m")).unwrap());
    let e = pack::read(&moved, &entry, &case.reader()).err().unwrap();
    assert!(format!("{e:#}").contains("another day"), "{e:#}");
}

#[test]
fn a_pack_is_listed_once() {
    let pc = Pc::new();
    let closed = pc.pack("p", &[b"x"]);
    let mut log = pc.log();
    log.append(&pc.device, &closed).unwrap();
    let mut changed = closed.clone();
    changed.hash = wayrecall_core::Hash::of(b"other");
    assert!(log.append(&pc.device, &changed).is_err());
    assert_eq!(log.entries().len(), 1);
    assert!(log.append(&Pc::new().device, &closed).is_err());
}

/// The server can encrypt a reading key of its own to the account.
#[test]
fn a_reading_key_made_by_an_outsider_is_refused() {
    let pc = Pc::new();
    let public = world().account.public();
    let to: age::x25519::Recipient = public.read.parse().unwrap();
    let theirs = age::x25519::Identity::generate();
    let text = {
        use age::secrecy::ExposeSecret;
        theirs.to_string().expose_secret().to_owned()
    };
    let inner =
        serde_json::json!({ "account": public.id(), "device": pc.public().id, "key": text });
    let sealed = age::encrypt(&to, inner.to_string().as_bytes()).unwrap();
    let hex: String = sealed.iter().map(|b| format!("{b:02x}")).collect();
    let forged: SealedReadKey =
        serde_json::from_value(serde_json::json!({ "v": 1, "data": hex })).unwrap();
    let e = DeviceReader::unlock(&forged, &pc.public(), &world().account)
        .err()
        .unwrap();
    assert!(format!("{e:#}").contains("not the device's"), "{e:#}");
}

#[test]
fn certifying_a_device_of_another_account_is_refused() {
    let (other, _, _) = Account::create().unwrap();
    let pc = Pc::new();
    let e = other.certify(pc.device.public()).err().unwrap();
    assert!(format!("{e:#}").contains("another account"), "{e:#}");
}
