//! Sending the archive to a bucket, and reading it back from there.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use tempfile::TempDir;
use wayrecall_core::account::Account;
use wayrecall_core::manifest::Tip;
use wayrecall_core::pack::Level;
use wayrecall_core::record::Info;
use wayrecall_core::remote::{self, Bucket, Config, Key, Uploader};
use wayrecall_core::store::{NewStore, Reader, Recorder, Store};

/// 2026-12-01 10:00:00 UTC
const T: u64 = 1_796_119_200_000;
const SLOT: u64 = 5 * 60 * 1000;
const DAY: u64 = 86_400_000;

/// A bucket in memory that can be told to fail, and remembers the order of
/// what was put.
#[derive(Default)]
struct Memory {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    puts: Mutex<Vec<String>>,
    gets: AtomicUsize,
    /// Puts that succeed before the rest fail.
    fail_after: AtomicUsize,
}

impl Memory {
    fn new() -> Arc<Self> {
        let memory = Self::default();
        memory.fail_after.store(usize::MAX, Ordering::SeqCst);
        Arc::new(memory)
    }

    fn keys(&self, prefix: &str) -> Vec<String> {
        let objects = self.objects.lock().unwrap();
        objects
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect()
    }

    fn change(&self, key: &str, f: impl FnOnce(&mut Vec<u8>)) {
        f(self.objects.lock().unwrap().get_mut(key).unwrap());
    }
}

impl Bucket for Memory {
    fn put(&self, key: &str, body: &[u8]) -> Result<()> {
        let left = self.fail_after.load(Ordering::SeqCst);
        if left == 0 {
            bail!("no network");
        }
        self.fail_after
            .store(left.saturating_sub(1), Ordering::SeqCst);
        self.puts.lock().unwrap().push(key.to_owned());
        self.objects
            .lock()
            .unwrap()
            .insert(key.to_owned(), body.to_vec());
        Ok(())
    }

    fn get(&self, key: &str, range: Option<(u64, u64)>) -> Result<Option<Vec<u8>>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        let objects = self.objects.lock().unwrap();
        Ok(objects.get(key).map(|body| match range {
            Some((at, len)) => body[at as usize..(at + len) as usize].to_vec(),
            None => body.clone(),
        }))
    }

    fn delete(&self, key: &str) -> Result<()> {
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>> {
        let objects = self.objects.lock().unwrap();
        Ok(objects
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.clone(), v.len() as u64))
            .collect())
    }
}

struct Case {
    _dir: TempDir,
    base: PathBuf,
    account: Account,
    bucket: Arc<Memory>,
}

impl Case {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("wayrecall");
        let new = NewStore::create(&base).unwrap();
        let passphrase = new.credentials.passphrase.clone();
        let store = new.commit().unwrap();
        let account = store.sealed_account().unwrap().unlock(&passphrase).unwrap();
        let config = Config::new(
            &account.public(),
            "https://s3.example.org",
            "garage",
            "wayrecall-pc",
            key("write"),
            key("read"),
        )
        .unwrap();
        store.set_storage(&config).unwrap();
        Self {
            _dir: dir,
            base,
            account,
            bucket: Memory::new(),
        }
    }

    fn store(&self) -> Store {
        Store::open(&self.base).unwrap()
    }

    fn uploader(&self) -> Uploader {
        let store = self.store();
        let config = store.storage().unwrap().unwrap();
        Uploader::open(&store, &config, self.bucket.clone()).unwrap()
    }

    fn step(&self) -> remote::Progress {
        self.uploader().step(Duration::from_secs(60)).unwrap()
    }

    /// One text pack per slot, each closed.
    fn record(&self, from: u64, slots: u64) {
        let mut r = Recorder::open(self.store()).unwrap().0;
        for i in 0..slots {
            add(&mut r, Level::Text, from + i * SLOT, &format!("text {i}"));
        }
        r.finish().unwrap();
    }

    fn reader(&self, remote: bool) -> Reader {
        let mut reader = Reader::unlock(&self.store(), &self.account).unwrap();
        if remote {
            reader.set_remote(self.bucket.clone());
        }
        reader
    }

    fn texts(&self, reader: &Reader) -> Vec<String> {
        let (found, problems) = reader.find(0, u64::MAX / 2);
        assert!(problems.is_empty(), "{}", problems[0].what);
        found
            .iter()
            .map(|f| String::from_utf8(reader.read(f).unwrap().data.to_vec()).unwrap())
            .collect()
    }

    fn local_packs(&self) -> usize {
        std::fs::read_dir(self.base.join("packs")).unwrap().count()
    }

    fn device(&self) -> wayrecall_core::device::DevicePublic {
        self.store().devices().unwrap().remove(0)
    }
}

fn key(name: &str) -> Key {
    Key {
        id: format!("{name}-id"),
        secret: format!("{name}-secret"),
    }
}

fn add(r: &mut Recorder, level: Level, unix_ms: u64, text: &str) {
    let info = Info {
        unix_ms,
        media: "text/plain".into(),
        source: "eDP-1".into(),
        key: false,
    };
    r.record(level, info, text.as_bytes()).unwrap();
}

#[test]
fn sent_in_order_then_freed_here_and_read_from_the_bucket() {
    let case = Case::new();
    case.record(T, 3);
    assert_eq!(case.local_packs(), 3);
    let before = case.texts(&case.reader(false));

    let progress = case.step();
    assert_eq!((progress.packs, progress.done), (3, true));
    assert_eq!(case.local_packs(), 0);

    let puts = case.bucket.puts.lock().unwrap().clone();
    let at = |prefix: &str| puts.iter().position(|k| k.starts_with(prefix)).unwrap();
    let last = |prefix: &str| puts.iter().rposition(|k| k.starts_with(prefix)).unwrap();
    // The month's key before the packs, the packs before the manifest.
    assert!(at("account/account.json") < at("epochs/"));
    assert!(last("epochs/") < at("packs/"));
    assert!(last("packs/") < at("manifests/"));
    assert_eq!(case.bucket.keys("retention/").len(), 1);

    // Local entries, the bucket's chain: the same.
    let device = case.device();
    let remote = remote::manifest(case.bucket.as_ref(), &device, None).unwrap();
    assert_eq!(remote, case.store().entries(&device).unwrap());

    assert_eq!(case.texts(&case.reader(true)), before);
    // Not there without the bucket.
    let (_, problems) = case.reader(false).find(0, u64::MAX / 2);
    assert_eq!(problems.len(), 3);
    // Not missing for the check without keys either.
    assert!(case.store().verify().unwrap().is_empty());

    // Nothing more to do; nothing sent twice.
    let n = case.bucket.puts.lock().unwrap().len();
    assert_eq!(case.step().packs, 0);
    assert_eq!(case.bucket.puts.lock().unwrap().len(), n);
}

#[test]
fn a_failure_keeps_the_rest_here_for_later() {
    let case = Case::new();
    case.record(T, 4);
    // Account, certificate, rule, month's key, then 2 packs.
    case.bucket.fail_after.store(6, Ordering::SeqCst);
    let mut uploader = case.uploader();
    assert!(uploader.step(Duration::from_secs(60)).is_err());
    assert_eq!(case.local_packs(), 2);
    // Only what arrived is listed.
    let device = case.device();
    assert_eq!(
        remote::manifest(case.bucket.as_ref(), &device, None)
            .unwrap()
            .len(),
        0
    );

    case.bucket.fail_after.store(usize::MAX, Ordering::SeqCst);
    assert!(uploader.step(Duration::from_secs(60)).unwrap().done);
    assert_eq!(case.local_packs(), 0);
    assert_eq!(
        remote::manifest(case.bucket.as_ref(), &device, None).unwrap(),
        case.store().entries(&device).unwrap()
    );
    assert_eq!(case.texts(&case.reader(true)).len(), 4);
}

#[test]
fn losing_the_state_sends_again_and_loses_nothing() {
    let case = Case::new();
    case.record(T, 2);
    case.step();
    std::fs::remove_file(case.base.join("upload.json")).unwrap();
    case.record(T + 10 * SLOT, 2);
    assert!(case.step().done);
    let device = case.device();
    // Overlapping manifest objects are fine.
    assert!(case.bucket.keys("manifests/").len() >= 2);
    assert_eq!(
        remote::manifest(case.bucket.as_ref(), &device, None).unwrap(),
        case.store().entries(&device).unwrap()
    );
    assert_eq!(case.texts(&case.reader(true)).len(), 4);
}

#[test]
fn small_manifest_objects_are_merged() {
    let case = Case::new();
    let mut uploader = case.uploader();
    let mut r = Recorder::open(case.store()).unwrap().0;
    for i in 0..300 {
        add(&mut r, Level::Text, T + i * SLOT, "x");
        r.tick(T + (i + 1) * SLOT + 61_000).unwrap();
        uploader.step(Duration::from_secs(60)).unwrap();
    }
    r.finish().unwrap();
    uploader.step(Duration::from_secs(60)).unwrap();
    let objects = case.bucket.keys("manifests/");
    assert!(objects.len() < 20, "{} objects", objects.len());
    let device = case.device();
    assert_eq!(
        remote::manifest(case.bucket.as_ref(), &device, None)
            .unwrap()
            .len(),
        300
    );
}

#[test]
fn the_retention_deletes_in_the_bucket_too() {
    let case = Case::new();
    let mut r = Recorder::open(case.store()).unwrap().0;
    add(&mut r, Level::Full, T, "old picture");
    add(&mut r, Level::Text, T, "old text");
    add(&mut r, Level::Full, T + 3 * DAY, "new picture");
    r.finish().unwrap();
    case.step();
    assert_eq!(case.bucket.keys("packs/").len(), 3);

    // Pictures are kept 5 days.
    let mut r = Recorder::open(case.store()).unwrap().0;
    r.expire(T + 7 * DAY).unwrap();
    drop(r);
    assert_eq!(case.step().deleted, 1);
    let left = case.bucket.keys("packs/");
    assert_eq!(left.len(), 2);
    assert!(left.iter().all(|k| !k.contains("/full/2026-12-01/")));
    // Deleted on purpose: not reported missing.
    let reader = case.reader(true);
    assert_eq!(case.texts(&reader), vec!["old text", "new picture"]);
    // Nothing else goes.
    assert_eq!(case.step().deleted, 0);
}

#[test]
fn what_is_forgotten_goes_from_the_bucket_too() {
    let case = Case::new();
    case.record(T, 3);
    assert_eq!(case.step().packs, 3);
    let mut r = Recorder::open(case.store()).unwrap().0;
    add(&mut r, Level::Text, T + 3 * SLOT, "not sent yet");
    r.tick(T + 5 * SLOT).unwrap();
    // The last sent and the one not sent yet.
    let forgot = r.forget(T + 2 * SLOT, T + 5 * SLOT).unwrap();
    assert_eq!(forgot.packs, 2);
    drop(r);
    let progress = case.step();
    assert_eq!(
        (progress.packs, progress.deleted, progress.done),
        (0, 1, true)
    );
    assert_eq!(case.bucket.keys("packs/").len(), 2);
    assert_eq!(case.texts(&case.reader(true)), vec!["text 0", "text 1"]);
    assert!(case.store().verify().unwrap().is_empty());
    // Once.
    assert_eq!(case.step().deleted, 0);
    let (packs, _) = remote::in_bucket(&case.store()).unwrap();
    assert_eq!(packs, 2);
}

#[test]
fn what_the_bucket_changes_is_refused() {
    let case = Case::new();
    case.record(T, 2);
    case.step();
    let device = case.device();
    let packs = case.bucket.keys("packs/");

    // A changed pack.
    case.bucket.change(&packs[0], |b| {
        let n = b.len();
        b[n - 1] ^= 1
    });
    let reader = case.reader(true);
    let (_, problems) = reader.find(0, u64::MAX / 2);
    let read_all = reader.verify();
    assert!(!problems.is_empty() || !read_all.1.is_empty());

    // A pack sent under another's name.
    let body = case.bucket.get(&packs[1], None).unwrap().unwrap();
    case.bucket.put(&packs[0], &body).unwrap();
    assert!(!case.reader(true).verify().1.is_empty());

    // A changed manifest.
    let manifest = case.bucket.keys("manifests/").remove(0);
    case.bucket.change(&manifest, |b| b[20] ^= 1);
    assert!(remote::manifest(case.bucket.as_ref(), &device, None).is_err());
}

#[test]
fn a_hidden_tail_is_noticed_by_who_saw_it() {
    let case = Case::new();
    case.record(T, 1);
    case.step();
    let device = case.device();
    let entries = remote::manifest(case.bucket.as_ref(), &device, None).unwrap();
    let chain = remote::manifest(case.bucket.as_ref(), &device, None).unwrap();
    assert_eq!(chain, entries);
    case.record(T + 10 * SLOT, 1);
    case.step();
    let log = case.store().entries(&device).unwrap();
    let tip_hash = {
        // The newest point, as a reader that saw it would remember it.
        let text = std::fs::read_to_string(case.base.join(format!("manifests/{}.log", device.id)))
            .unwrap();
        let last: wayrecall_core::signed::Signed =
            serde_json::from_str(text.lines().last().unwrap()).unwrap();
        last.hash::<wayrecall_core::manifest::Entry>()
    };
    let tip = Tip {
        seq: log.last().unwrap().seq,
        hash: tip_hash,
    };
    assert!(remote::manifest(case.bucket.as_ref(), &device, Some(tip)).is_ok());
    // The storage hides the newest object.
    let newest = case.bucket.keys("manifests/").pop().unwrap();
    case.bucket.delete(&newest).unwrap();
    assert!(remote::manifest(case.bucket.as_ref(), &device, None).is_ok());
    assert!(remote::manifest(case.bucket.as_ref(), &device, Some(tip)).is_err());
}

#[test]
fn a_gap_in_the_middle_is_an_error() {
    let case = Case::new();
    for i in 0..3 {
        case.record(T + i * 10 * SLOT, 1);
        case.step();
    }
    let device = case.device();
    let middle = case.bucket.keys("manifests/").remove(1);
    case.bucket.delete(&middle).unwrap();
    let e = remote::manifest(case.bucket.as_ref(), &device, None).unwrap_err();
    assert!(format!("{e:#}").contains("gap"), "{e:#}");
}

#[test]
fn the_key_to_read_opens_only_for_its_account_and_bucket() {
    let case = Case::new();
    let config = case.store().storage().unwrap().unwrap();
    assert_eq!(
        config.read_key(&case.account).unwrap().secret,
        "read-secret"
    );
    // Moved to another bucket or endpoint by whoever can edit the file.
    let mut moved = config.clone();
    moved.bucket = "elsewhere".into();
    assert!(moved.read_key(&case.account).is_err());
    let mut moved = config.clone();
    moved.endpoint = "https://attacker.example".into();
    assert!(moved.read_key(&case.account).is_err());
    // Another account.
    let other = Case::new();
    assert!(config.read_key(&other.account).is_err());
    // Readable by this user only, like the device's key.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(case.base.join("storage.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0);
}

#[test]
fn a_delay_keeps_packs_here_for_a_while() {
    let case = Case::new();
    let store = case.store();
    let mut config = store.storage().unwrap().unwrap();
    config.delay_s = 3600;
    store.set_storage(&config).unwrap();
    case.record(T, 1);
    let progress = case.step();
    assert_eq!((progress.packs, progress.done), (0, false));
    assert_eq!(case.local_packs(), 1);
    assert!(case.bucket.keys("packs/").is_empty());
}

#[test]
fn a_damaged_pack_is_neither_sent_nor_deleted() {
    let case = Case::new();
    case.record(T, 1);
    let path = std::fs::read_dir(case.base.join("packs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut body = std::fs::read(&path).unwrap();
    let n = body.len();
    body[n - 3] ^= 1;
    std::fs::write(&path, &body).unwrap();
    assert!(case.uploader().step(Duration::from_secs(60)).is_err());
    assert!(path.exists());
    assert!(case.bucket.keys("packs/").is_empty());
}

#[test]
fn reading_asks_the_bucket_once_for_each_pack() {
    let case = Case::new();
    let mut r = Recorder::open(case.store()).unwrap().0;
    for slot in 0..4 {
        for i in 0..20 {
            add(
                &mut r,
                Level::Text,
                T + slot * SLOT + i * 1000,
                &format!("t{slot}-{i}"),
            );
            add(
                &mut r,
                Level::Full,
                T + slot * SLOT + i * 1000,
                &format!("p{slot}-{i}"),
            );
        }
    }
    r.finish().unwrap();
    case.step();
    let reader = case.reader(true);
    let before = case.bucket.gets.load(Ordering::SeqCst);
    let (found, problems) = reader.find(0, u64::MAX / 2);
    assert!(problems.is_empty());
    assert_eq!(found.len(), 160);
    // 8 packs: the index of each picture pack, each text pack whole.
    assert_eq!(case.bucket.gets.load(Ordering::SeqCst) - before, 8);
    for f in found.iter().filter(|f| f.entry.level == Level::Text) {
        reader.read(f).unwrap();
    }
    // Text records come from the packs already fetched.
    assert_eq!(case.bucket.gets.load(Ordering::SeqCst) - before, 8);
    // And they are what was written.
    assert_eq!(case.texts(&reader).len(), 160);
}

#[test]
fn leaving_brings_everything_back_then_empties_the_bucket() {
    let case = Case::new();
    case.record(T, 5);
    let before = case.texts(&case.reader(false));
    case.step();
    assert_eq!(case.local_packs(), 0);
    let store = case.store();
    let (packs, bytes) = remote::in_bucket(&store).unwrap();
    assert_eq!(packs, 5);
    assert!(bytes > 0);

    let seen = Mutex::new(Vec::new());
    let report = |b: remote::Back| seen.lock().unwrap().push(b);
    let left = remote::leave(&store, case.bucket.as_ref(), case.bucket.as_ref(), &report).unwrap();
    assert_eq!(
        (left.fetched, left.bytes, left.missing, left.left_behind),
        (5, bytes, 0, 0)
    );
    let last = *seen.lock().unwrap().last().unwrap();
    assert_eq!((last.fetched, last.to_fetch, last.bytes), (5, 5, bytes));
    assert_eq!(last.deleted, last.to_delete);

    // Here, readable without the bucket; nothing of it there; forgotten.
    assert_eq!(case.local_packs(), 5);
    assert_eq!(case.texts(&case.reader(false)), before);
    assert!(case.store().verify().unwrap().is_empty());
    assert!(
        case.bucket.keys("").is_empty(),
        "{:?}",
        case.bucket.keys("")
    );
    assert!(case.store().storage().unwrap().is_none());
    assert_eq!(remote::in_bucket(&case.store()).unwrap(), (0, 0));

    // Recording goes on here.
    case.record(T + DAY, 2);
    assert_eq!(case.local_packs(), 7);
}

#[test]
fn leaving_deletes_nothing_until_all_is_here() {
    let case = Case::new();
    case.record(T, 4);
    case.step();
    let damaged = case.bucket.keys("packs/")[2].clone();
    case.bucket.change(&damaged, |b| b[10] ^= 1);
    let n = case.bucket.keys("").len();
    let store = case.store();
    let e = remote::leave(&store, case.bucket.as_ref(), case.bucket.as_ref(), &|_| {}).unwrap_err();
    assert!(
        format!("{e:#}").contains("differs from the manifest"),
        "{e:#}"
    );
    assert_eq!(case.bucket.keys("").len(), n);
    assert!(case.store().storage().unwrap().is_some());

    // Mended, done again: what came back already is not fetched again.
    case.bucket.change(&damaged, |b| b[10] ^= 1);
    let here = case.local_packs();
    let left = remote::leave(&store, case.bucket.as_ref(), case.bucket.as_ref(), &|_| {}).unwrap();
    assert_eq!(left.fetched, 4 - here);
    assert_eq!(case.local_packs(), 4);
    assert!(case.bucket.keys("").is_empty());
}

#[test]
fn leaving_waits_for_the_recorder_to_stop() {
    let case = Case::new();
    case.record(T, 2);
    case.step();
    let recorder = Recorder::open(case.store()).unwrap();
    let e = remote::leave(
        &case.store(),
        case.bucket.as_ref(),
        case.bucket.as_ref(),
        &|_| {},
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("stop it first"), "{e:#}");
    drop(recorder);
    assert!(!case.bucket.keys("packs/").is_empty());
}

#[test]
fn leaving_keeps_what_another_pc_put_in_the_bucket() {
    let case = Case::new();
    case.record(T, 2);
    case.step();
    case.bucket
        .put("account/certificates/other.json", b"{}")
        .unwrap();
    case.bucket
        .put("packs/other/text/2026-12-01/x.pack", b"x")
        .unwrap();
    remote::leave(
        &case.store(),
        case.bucket.as_ref(),
        case.bucket.as_ref(),
        &|_| {},
    )
    .unwrap();
    assert_eq!(
        case.bucket.keys(""),
        [
            "account/account.json",
            "account/certificates/other.json",
            "packs/other/text/2026-12-01/x.pack"
        ]
    );
}
