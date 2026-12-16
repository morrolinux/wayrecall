//! Storage away from this PC: an S3 bucket. See DESIGN.md, section 8.
//!
//! The network is not here: a `Bucket` does the requests. What is sent, in
//! which order, and what is kept locally is decided here, without any key that
//! can read the archive.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::account::{unhex, Account, AccountPublic};
use crate::bytes::to_hex;
use crate::device::{Device, DevicePublic};
use crate::manifest::{self, Entry, Follow};
use crate::pack::Level;
use crate::retention::{Expired, Retention};
use crate::signed::{Document, Signed};
use crate::store::{read_json, write_json, write_private, Store};
use crate::{check_version, crypt, Hash, Id, VERSION};

/// What a bucket must do. Errors are for what may work when tried again;
/// what is absent is `None`.
pub trait Bucket: Send + Sync {
    /// Stores the whole body; returns once the storage has confirmed it
    /// received exactly this.
    fn put(&self, key: &str, body: &[u8]) -> Result<()>;
    /// `range` is offset and length.
    fn get(&self, key: &str, range: Option<(u64, u64)>) -> Result<Option<Vec<u8>>>;
    /// Absent already is fine.
    fn delete(&self, key: &str) -> Result<()>;
    /// Names and sizes under a prefix, all of them.
    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>>;
}

// Names in the bucket: DESIGN.md, section 8.1.

pub fn account_key() -> &'static str {
    "account/account.json"
}

pub fn certificate_key(device: &Id) -> String {
    format!("account/certificates/{device}.json")
}

pub fn epoch_key(device: &Id, epoch: &Id) -> String {
    format!("epochs/{device}/{epoch}.json")
}

pub fn manifests_prefix(device: &Id) -> String {
    format!("manifests/{device}/")
}

/// Entries `first..=last` of the chain.
pub fn manifest_key(device: &Id, first: u64, last: u64) -> String {
    format!("{}{first:020}-{last:020}.jsonl", manifests_prefix(device))
}

pub fn pack_key(entry: &Entry) -> String {
    format!(
        "packs/{}/{}/{}/{}.pack",
        entry.device,
        entry.level.name(),
        entry.day,
        entry.pack
    )
}

pub fn retention_key(device: &Id) -> String {
    format!("retention/{device}.json")
}

/// Access keys of the bucket.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub id: String,
    pub secret: String,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Key({}, …)", self.id)
    }
}

/// Where the bucket is and how to reach it: `storage.json`, readable by this
/// user only, as uploading must work without unlocking.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    v: u32,
    /// "https://host[:port]"; buckets by path.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// To upload and delete.
    pub write: Key,
    /// The key to read, encrypted to the account (an age file, in hex).
    read: String,
    /// Seconds a closed pack waits before it is sent.
    pub delay_s: u64,
    /// Recording pauses when what waits to be sent reaches this.
    pub buffer_bytes: u64,
}

/// What the key to read is bound to, inside its encryption: it is not
/// sent anywhere else.
#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct SealedRead {
    #[zeroize(skip)]
    account: Id,
    endpoint: String,
    bucket: String,
    key: Key,
}

pub const DEFAULT_BUFFER: u64 = 20 << 30;

impl Config {
    /// Needs no unlocking: the key to read is encrypted to the account's
    /// public key.
    pub fn new(
        account: &AccountPublic,
        endpoint: &str,
        region: &str,
        bucket: &str,
        write: Key,
        read: Key,
    ) -> Result<Self> {
        let config = Self {
            v: VERSION,
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            region: region.to_owned(),
            bucket: bucket.to_owned(),
            write,
            read: String::new(),
            delay_s: 0,
            buffer_bytes: DEFAULT_BUFFER,
        };
        config.check()?;
        let sealed = SealedRead {
            account: account.id(),
            endpoint: config.endpoint.clone(),
            bucket: config.bucket.clone(),
            key: read,
        };
        let plain = Zeroizing::new(serde_json::to_vec(&sealed)?);
        let read = to_hex(&crypt::encrypt(
            &crypt::parse_recipient(&account.read)?,
            &plain,
        )?);
        Ok(Self { read, ..config })
    }

    pub fn check(&self) -> Result<()> {
        check_version(self.v)?;
        let rest = self
            .endpoint
            .strip_prefix("https://")
            .or_else(|| self.endpoint.strip_prefix("http://"))
            .context("the endpoint must start with https://")?;
        ensure!(
            !rest.is_empty() && !rest.contains(['/', '?', '#', '@']),
            "the endpoint is only https://host or https://host:port"
        );
        ensure!(
            !self.bucket.is_empty()
                && self
                    .bucket
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b)),
            "bucket names are lowercase letters, digits, - and ."
        );
        ensure!(!self.region.is_empty(), "no region");
        ensure!(
            !self.write.id.is_empty() && !self.write.secret.is_empty(),
            "no key to write"
        );
        ensure!(self.buffer_bytes > 0, "a buffer of nothing");
        Ok(())
    }

    /// The key to read, for an unlocked account.
    pub fn read_key(&self, account: &Account) -> Result<Key> {
        let plain = crypt::decrypt(&account.read, &unhex(&self.read)?)
            .context("the key to read the bucket is not of this account")?;
        let sealed: SealedRead = serde_json::from_slice(&plain)?;
        ensure!(
            sealed.account == account.public().id()
                && sealed.endpoint == self.endpoint
                && sealed.bucket == self.bucket,
            "the key to read was made for another bucket"
        );
        Ok(sealed.key.clone())
    }
}

/// How long each level is kept on the bucket, published so that a reader
/// can tell what was deleted on purpose from what is missing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    v: u32,
    pub account: Id,
    pub device: Id,
    pub unix_ms: u64,
    pub retention: Retention,
}

impl Document for Rule {
    const TYPE: &'static str = "retention-rule";
}

impl Rule {
    pub fn open(signed: &Signed, device: &DevicePublic) -> Result<Self> {
        let rule: Rule = signed.open(&device.sign)?;
        check_version(rule.v)?;
        ensure!(
            rule.account == device.account && rule.device == device.id,
            "retention rule of another device"
        );
        Ok(rule)
    }
}

/// What has reached the bucket: `upload.json`. Losing it means sending some
/// things again, never losing them.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// Packs of the entries before this one were sent, or deleted here
    /// before they could be.
    pub sent: u64,
    /// The manifest objects in the bucket.
    objects: Vec<[u64; 2]>,
    /// Those before this are merged ones.
    merged: usize,
    epochs: BTreeSet<Id>,
    account: Option<Hash>,
    certificate: Option<Hash>,
    rule: Option<Hash>,
    /// Deleted from the bucket.
    deleted: Expired,
    /// When something was last sent.
    pub last_ms: Option<u64>,
}

impl State {
    pub fn load(store: &Store) -> Result<Self> {
        let path = store.path("upload.json");
        if !path.exists() {
            return Ok(Self::default());
        }
        read_json(&path)
    }

    /// Entries listed in the bucket's manifest.
    pub fn listed(&self) -> u64 {
        self.objects.last().map_or(0, |[_, last]| last + 1)
    }
}

/// Manifest objects merged into one when this many have been sent: about
/// a day, with packs closed every 5 minutes.
const MERGE_AFTER: usize = 288;

/// How far one `step` went.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub packs: usize,
    pub bytes: u64,
    pub deleted: usize,
    /// Nothing left to send now.
    pub done: bool,
}

/// Sends what the recorder writes, then deletes the local copy of packs.
pub struct Uploader {
    store: Store,
    bucket: Arc<dyn Bucket>,
    device: Device,
    log: Follow,
    state: State,
    delay: Duration,
}

impl Uploader {
    pub fn open(store: &Store, config: &Config, bucket: Arc<dyn Bucket>) -> Result<Self> {
        let text = Zeroizing::new(fs::read_to_string(store.path("device/device.json"))?);
        let device = Device::from_file(&text)?;
        let log = Follow::new(&store.log_path(&device.public().id), device.public());
        Ok(Self {
            state: State::load(store)?,
            store: store.clone(),
            bucket,
            device,
            log,
            delay: Duration::from_secs(config.delay_s),
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    fn save(&self) -> Result<()> {
        write_json(&self.store.path("upload.json"), &self.state)
    }

    /// Sends what can be sent now, for about `budget`, and deletes from the
    /// bucket what the retention deleted here.
    pub fn step(&mut self, budget: Duration) -> Result<Progress> {
        let until = Instant::now() + budget;
        self.log.update()?;
        let mut progress = Progress::default();
        self.send_account()?;
        self.send_epochs()?;
        let sent = self.send_packs(until, &mut progress);
        // What was sent is listed even if something failed after it.
        let listed = self.send_manifest();
        sent?;
        listed?;
        self.merge()?;
        progress.deleted = self.delete_expired()? + self.delete_forgotten()?;
        progress.done = self.state.sent == self.log.entries.len() as u64;
        Ok(progress)
    }

    /// Sends a small file when it changed.
    fn send_if_changed(
        &mut self,
        key: &str,
        body: &[u8],
        which: fn(&mut State) -> &mut Option<Hash>,
    ) -> Result<()> {
        let hash = Hash::of(body);
        if *which(&mut self.state) != Some(hash) {
            self.bucket.put(key, body)?;
            *which(&mut self.state) = Some(hash);
            self.save()?;
        }
        Ok(())
    }

    fn send_account(&mut self) -> Result<()> {
        let id = self.device.public().id;
        let account = fs::read(self.store.path("account/account.json"))?;
        self.send_if_changed(account_key(), &account, |s| &mut s.account)?;
        let certificate = fs::read(self.store.certificate_path(&id))?;
        self.send_if_changed(&certificate_key(&id), &certificate, |s| &mut s.certificate)?;
        // The same rule signed again would differ by its time.
        let retention = self.store.retention()?;
        let hash = Hash::of(&serde_json::to_vec(&retention)?);
        if self.state.rule != Some(hash) {
            let public = self.device.public();
            let rule = self.device.sign(&Rule {
                v: VERSION,
                account: public.account,
                device: public.id,
                unix_ms: unix_ms()?,
                retention,
            })?;
            self.bucket
                .put(&retention_key(&id), &serde_json::to_vec_pretty(&rule)?)?;
            self.state.rule = Some(hash);
            self.save()?;
        }
        Ok(())
    }

    /// Keys of months are sent before anything written with them.
    fn send_epochs(&mut self) -> Result<()> {
        let public = self.device.public().clone();
        for (id, signed) in self.store.epochs(&public)? {
            if !self.state.epochs.contains(&id) {
                self.bucket.put(
                    &epoch_key(&public.id, &id),
                    &serde_json::to_vec_pretty(&signed)?,
                )?;
                self.state.epochs.insert(id);
                self.save()?;
            }
        }
        Ok(())
    }

    fn send_packs(&mut self, until: Instant, progress: &mut Progress) -> Result<()> {
        let expired = self.store.expired()?;
        let mut moved = false;
        let result = (|| {
            while let Some(entry) = self.log.entries.get(self.state.sent as usize).cloned() {
                if Instant::now() >= until {
                    break;
                }
                let path = self.store.pack_path(&entry.pack);
                // Deleted here before it could be sent: by the retention, or
                // on purpose.
                if expired.covers(&entry) || !path.exists() {
                    if expired.forgotten().contains(&entry.pack) {
                        // Never in the bucket: nothing to delete there.
                        self.state.deleted.forget([entry.pack], None);
                    }
                    self.state.sent += 1;
                    moved = true;
                    continue;
                }
                let age = fs::metadata(&path)?
                    .modified()?
                    .elapsed()
                    .unwrap_or_default();
                if age < self.delay {
                    break;
                }
                ensure!(
                    self.state.epochs.contains(&entry.epoch),
                    "the key of a month was not sent"
                );
                let body = match fs::read(&path) {
                    Ok(body) => body,
                    // Deleted meanwhile by the retention.
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        self.state.sent += 1;
                        moved = true;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                ensure!(
                    body.len() as u64 == entry.len && Hash::of(&body) == entry.hash,
                    "pack {} differs from the manifest: not sent",
                    entry.pack
                );
                self.bucket.put(&pack_key(&entry), &body)?;
                // Sent, so the local copy goes; a crash before the state is
                // saved finds it gone, and moves on. Forgotten meanwhile, it is
                // deleted from the bucket next.
                match fs::remove_file(&path) {
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    done => done?,
                }
                self.state.sent += 1;
                self.state.last_ms = Some(unix_ms()?);
                moved = true;
                progress.packs += 1;
                progress.bytes += entry.len;
            }
            Ok(())
        })();
        if moved {
            self.save()?;
        }
        result
    }

    fn send_manifest(&mut self) -> Result<()> {
        let (first, end) = (self.state.listed(), self.state.sent);
        if first >= end {
            return Ok(());
        }
        let chain = &self.log.chain[first as usize..end as usize];
        let id = self.device.public().id;
        self.bucket.put(
            &manifest_key(&id, first, end - 1),
            &manifest::to_lines(chain)?,
        )?;
        self.state.objects.push([first, end - 1]);
        self.save()
    }

    /// Many small manifest objects become one, so that readers list and
    /// fetch few.
    fn merge(&mut self) -> Result<()> {
        let small = &self.state.objects[self.state.merged..];
        if small.len() < MERGE_AFTER {
            return Ok(());
        }
        let (first, last) = (small[0][0], small[small.len() - 1][1]);
        let id = self.device.public().id;
        let chain = &self.log.chain[first as usize..=last as usize];
        self.bucket
            .put(&manifest_key(&id, first, last), &manifest::to_lines(chain)?)?;
        let old: Vec<[u64; 2]> = self.state.objects.drain(self.state.merged..).collect();
        self.state.objects.push([first, last]);
        self.state.merged = self.state.objects.len();
        self.save()?;
        // Left behind, they only overlap the merged one.
        for [a, b] in old {
            self.bucket.delete(&manifest_key(&id, a, b))?;
        }
        Ok(())
    }

    /// What was forgotten here after it was sent goes from the bucket too;
    /// what was not sent yet never will be.
    fn delete_forgotten(&mut self) -> Result<usize> {
        let expired = self.store.expired()?;
        let sent = &self.log.entries[..self.state.sent as usize];
        let mut deleted = 0;
        for pack in expired.forgotten() {
            if self.state.deleted.forgotten().contains(pack) {
                continue;
            }
            let Some(entry) = sent.iter().find(|e| e.pack == *pack) else {
                // Not reached yet: skipped when it is, as it is not here.
                continue;
            };
            self.bucket.delete(&pack_key(entry))?;
            self.state.deleted.forget([*pack], None);
            self.save()?;
            deleted += 1;
        }
        Ok(deleted)
    }

    /// What the retention deleted here goes from the bucket too.
    fn delete_expired(&mut self) -> Result<usize> {
        let expired = self.store.expired()?;
        let mut deleted = 0;
        for level in Level::ALL {
            let Some(until) = expired.before(level) else {
                continue;
            };
            let from = self.state.deleted.before(level).map(str::to_owned);
            if from.as_deref() >= Some(until) {
                continue;
            }
            for entry in &self.log.entries[..self.state.sent as usize] {
                let old = from.as_deref().is_none_or(|from| *entry.day >= *from);
                if entry.level == level && old && *entry.day < *until {
                    self.bucket.delete(&pack_key(entry))?;
                    deleted += 1;
                }
            }
            self.state.deleted.advance(level, until);
            self.save()?;
        }
        Ok(deleted)
    }
}

/// How far bringing the archive back has gone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Back {
    pub fetched: usize,
    pub to_fetch: usize,
    pub bytes: u64,
    pub to_bytes: u64,
    pub deleted: usize,
    pub to_delete: usize,
}

/// What bringing the archive back did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Left {
    pub fetched: usize,
    pub bytes: u64,
    /// Listed here, not expired, yet in neither place: deleted here before
    /// they could be sent.
    pub missing: usize,
    /// Objects of this PC that nothing here accounts for, left in the bucket.
    pub left_behind: usize,
}

/// Requests to the bucket at once, bringing the archive back.
const BACK_AT_ONCE: usize = 8;

/// Room kept free, beyond what comes back.
const MARGIN: u64 = 1 << 30;

/// What waits in the bucket for this PC: packs and their bytes. Without
/// network or keys, from what was sent.
pub fn in_bucket(store: &Store) -> Result<(usize, u64)> {
    let state = State::load(store)?;
    let expired = store.expired()?;
    let (mut packs, mut bytes) = (0, 0);
    for device in store.devices()? {
        for entry in store.entries(&device)?.iter().take(state.sent as usize) {
            if !expired.covers(entry) && !store.pack_path(&entry.pack).exists() {
                packs += 1;
                bytes += entry.len;
            }
        }
    }
    Ok((packs, bytes))
}

/// Bytes free where the packs go.
pub fn free_here(store: &Store) -> Result<u64> {
    let s = rustix::fs::statvfs(store.path("packs"))?;
    Ok(s.f_bavail.saturating_mul(s.f_frsize))
}

/// Back to this PC only: every pack of this PC in the bucket comes back
/// here, checked against the manifest; then what this PC put in the bucket
/// is deleted, and the bucket forgotten. With `read` the key to read, and
/// `write` the key to write, of the bucket set.
///
/// Nothing in the bucket is deleted before everything is here. Stopped
/// halfway, it can be done again: what is here already is not fetched,
/// and the bucket is forgotten only at the end. The recorder must not run.
pub fn leave(
    store: &Store,
    read: &dyn Bucket,
    write: &dyn Bucket,
    report: &(dyn Fn(Back) + Sync),
) -> Result<Left> {
    let _lock = store
        .take()
        .context("the recorder is running: stop it first")?;
    ensure!(
        store.storage()?.is_some(),
        "the archive is not sent to a bucket"
    );
    let text = Zeroizing::new(fs::read_to_string(store.path("device/device.json"))?);
    let device = Device::from_file(&text)?;
    let id = device.public().id;
    let entries = store.entries(device.public())?;
    let expired = store.expired()?;
    let packs: HashMap<String, u64> = read.list(&format!("packs/{id}/"))?.into_iter().collect();

    let mut left = Left::default();
    let mut fetch = Vec::new();
    for entry in &entries {
        if expired.covers(entry) || store.pack_path(&entry.pack).exists() {
            continue;
        }
        match packs.get(&pack_key(entry)) {
            Some(len) if *len == entry.len => fetch.push(entry),
            _ => left.missing += 1,
        }
    }
    let to_bytes: u64 = fetch.iter().map(|e| e.len).sum();
    let free = free_here(store)?;
    ensure!(
        free >= to_bytes.saturating_add(MARGIN),
        "{} MiB to bring back, and only {} MiB free here",
        to_bytes >> 20,
        free >> 20
    );

    let back = Mutex::new(Back {
        to_fetch: fetch.len(),
        to_bytes,
        ..Back::default()
    });
    let tell = |change: &dyn Fn(&mut Back)| {
        let mut back = back.lock().unwrap_or_else(|e| e.into_inner());
        change(&mut back);
        report(*back);
    };
    tell(&|_| {});
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let next = AtomicUsize::new(0);
    let fetch_one = |entry: &Entry| -> Result<()> {
        let key = pack_key(entry);
        let body = read
            .get(&key, None)?
            .with_context(|| format!("{key} vanished"))?;
        ensure!(
            body.len() as u64 == entry.len && Hash::of(&body) == entry.hash,
            "{key} differs from the manifest"
        );
        write_private(&store.pack_path(&entry.pack), &body)
    };
    at_once(&fetch, &next, &failed, |entry| {
        fetch_one(entry)?;
        tell(&|b| {
            b.fetched += 1;
            b.bytes += entry.len;
        });
        Ok(())
    });
    if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(e.context("bringing the archive back: nothing was deleted from the bucket"));
    }
    left.fetched = fetch.len();
    left.bytes = to_bytes;

    // Only what is here, or was meant to go, is deleted.
    let by_key: HashMap<String, &Entry> = entries.iter().map(|e| (pack_key(e), e)).collect();
    let mut delete: Vec<String> = Vec::new();
    for key in packs.keys() {
        match by_key.get(key) {
            Some(e) if expired.covers(e) || store.pack_path(&e.pack).exists() => {
                delete.push(key.clone());
            }
            _ => left.left_behind += 1,
        }
    }
    for prefix in [manifests_prefix(&id), format!("epochs/{id}/")] {
        delete.extend(read.list(&prefix)?.into_iter().map(|(key, _)| key));
    }
    delete.extend([retention_key(&id), certificate_key(&id)]);
    tell(&|b| b.to_delete = delete.len());
    let next = AtomicUsize::new(0);
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    at_once(&delete, &next, &failed, |key| {
        write.delete(key)?;
        tell(&|b| b.deleted += 1);
        Ok(())
    });
    if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(e.context("emptying the bucket: everything is here, try again"));
    }
    // The account goes with the last of its PCs.
    if left.left_behind == 0
        && read.list("account/certificates/")?.is_empty()
        && read.list("packs/")?.is_empty()
    {
        write.delete(account_key())?;
    }
    store.forget_storage()?;
    Ok(left)
}

/// `work` on each item, `BACK_AT_ONCE` at a time, until one fails.
fn at_once<T: Sync>(
    items: &[T],
    next: &AtomicUsize,
    failed: &Mutex<Option<anyhow::Error>>,
    work: impl Fn(&T) -> Result<()> + Sync,
) {
    std::thread::scope(|s| {
        for _ in 0..BACK_AT_ONCE.min(items.len()) {
            s.spawn(|| loop {
                if failed.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                    return;
                }
                let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    return;
                };
                if let Err(e) = work(item) {
                    failed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert(e);
                    return;
                }
            });
        }
    });
}

fn unix_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_millis(),
    )?)
}

/// A device's chain as the bucket has it, verified. `known` as in
/// `manifest::verify`.
pub fn manifest(
    bucket: &dyn Bucket,
    device: &DevicePublic,
    known: Option<manifest::Tip>,
) -> Result<Vec<Entry>> {
    let prefix = manifests_prefix(&device.id);
    let mut objects: BTreeMap<u64, (u64, String)> = BTreeMap::new();
    for (key, _) in bucket.list(&prefix)? {
        let name = key
            .strip_prefix(&prefix)
            .and_then(|n| n.strip_suffix(".jsonl"));
        let range = name.and_then(|n| {
            let (a, b) = n.split_once('-')?;
            Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))
        });
        // Anything else in there is not ours to judge: the chain is.
        let Some((first, last)) = range.filter(|(a, b)| a <= b) else {
            continue;
        };
        let longest = objects.get(&first).is_none_or(|(l, _)| *l < last);
        if longest {
            objects.insert(first, (last, key));
        }
    }
    let mut chain = Vec::new();
    loop {
        let next = chain.len() as u64;
        // The object reaching furthest among those that continue the chain.
        let Some((first, (_, key))) = objects
            .range(..=next)
            .filter(|(_, (last, _))| *last >= next)
            .max_by_key(|(_, (last, _))| *last)
        else {
            break;
        };
        let (first, key) = (*first, key.clone());
        let text = bucket
            .get(&key, None)?
            .with_context(|| format!("{key} vanished"))?;
        let part = manifest::from_lines(&text).with_context(|| key.clone())?;
        let skip = usize::try_from(next - first)?;
        ensure!(part.len() > skip, "{key} is shorter than its name");
        chain.extend(part.into_iter().skip(skip));
    }
    if objects.keys().any(|first| *first >= chain.len() as u64) {
        bail!(
            "the bucket's manifest has a gap after entry {}",
            chain.len()
        );
    }
    manifest::verify(&chain, device, known)
}
