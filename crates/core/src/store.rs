//! The local archive folder. See DESIGN.md, section 5.4.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{bail, ensure, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::account::{Account, Credentials, SealedAccount};
use crate::control::{Forgot, LONGEST_FORGET_MINUTES};
use crate::device::{Certificate, Device, DevicePublic, DeviceReader, SealedReadKey};
use crate::epoch::{Epoch, EpochReader};
use crate::manifest::{self, Entry, Log};
use crate::pack::{self, Item, Level, Part, Writer};
use crate::record::{Info, Record};
use crate::remote::{self, Bucket};
use crate::retention::{Expired, Retention};
use crate::settings::Settings;
use crate::signed::Signed;
use crate::{time, Id};

const DIRS: [&str; 8] = [
    "account",
    "account/certificates",
    "device",
    "device/epochs",
    "device/epochs-copy",
    "manifests",
    "open",
    "packs",
];

#[derive(Clone)]
pub struct Store {
    base: PathBuf,
}

fn make_dir(path: &Path) -> Result<()> {
    DirBuilder::new()
        .mode(0o700)
        .create(path)
        .with_context(|| format!("creating {}", path.display()))
}

pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    Ok(File::open(path)?.sync_all()?)
}

/// Whole or not at all, and durable on return.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", Id::random()?));
    let written = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        sync_dir(path.parent().context("no parent directory")?)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write_private(path, &serde_json::to_vec_pretty(value)?)
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("reading {}", path.display()))
}

fn names(dir: &Path, extension: &str) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for file in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = file?.path();
        if path.extension().is_some_and(|e| e == extension) {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// A new archive, invisible until `commit`: the credentials must reach the
/// user first.
pub struct NewStore {
    staging: PathBuf,
    base: PathBuf,
    pub credentials: Credentials,
}

impl NewStore {
    pub fn create(base: &Path) -> Result<Self> {
        ensure!(!base.exists(), "{} already exists", base.display());
        let parent = base.parent().context("no parent directory")?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let staging = base.with_extension(format!("new-{}", Id::random()?));
        make_dir(&staging)?;
        let filled = Self::fill(&staging);
        match filled {
            Ok(credentials) => Ok(Self {
                staging,
                base: base.to_owned(),
                credentials,
            }),
            Err(e) => {
                let _ = fs::remove_dir_all(&staging);
                Err(e)
            }
        }
    }

    fn fill(dir: &Path) -> Result<Credentials> {
        for name in DIRS {
            make_dir(&dir.join(name))?;
        }
        let (account, sealed, credentials) = Account::create()?;
        let (device, read_key) = Device::create(&account.public())?;
        let certificate = account.certify(device.public())?;
        let store = Store {
            base: dir.to_owned(),
        };
        write_json(&store.path("account/account.json"), &sealed)?;
        write_json(&store.certificate_path(&device.public().id), &certificate)?;
        write_json(&store.path("device/read-key.json"), &read_key)?;
        write_private(
            &store.path("device/device.json"),
            device.to_file()?.as_bytes(),
        )?;
        Ok(credentials)
    }

    /// Whether the user's copy of the passphrase works.
    pub fn passphrase_works(&self, typed: &str) -> bool {
        let store = Store {
            base: self.staging.clone(),
        };
        store
            .sealed_account()
            .is_ok_and(|s| s.unlock(typed).is_ok())
    }

    pub fn commit(self) -> Result<Store> {
        ensure!(
            !self.base.exists(),
            "{} already exists",
            self.base.display()
        );
        for name in DIRS {
            sync_dir(&self.staging.join(name))?;
        }
        sync_dir(&self.staging)?;
        fs::rename(&self.staging, &self.base)?;
        sync_dir(self.base.parent().context("no parent directory")?)?;
        Store::open(&self.base)
    }
}

impl Drop for NewStore {
    fn drop(&mut self) {
        // After a commit there is nothing left under this name.
        let _ = fs::remove_dir_all(&self.staging);
    }
}

impl Store {
    pub fn open(base: &Path) -> Result<Self> {
        let store = Self {
            base: base.to_owned(),
        };
        ensure!(
            store.path("account/account.json").exists(),
            "there is no archive in {}",
            base.display()
        );
        Ok(store)
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }

    pub(crate) fn certificate_path(&self, device: &Id) -> PathBuf {
        self.path(&format!("account/certificates/{device}.json"))
    }

    pub(crate) fn pack_path(&self, pack: &Id) -> PathBuf {
        self.path(&format!("packs/{pack}.pack"))
    }

    pub(crate) fn log_path(&self, device: &Id) -> PathBuf {
        self.path(&format!("manifests/{device}.log"))
    }

    /// Where the search index goes.
    pub fn index_path(&self) -> PathBuf {
        self.path("index/account.db")
    }

    pub fn sealed_account(&self) -> Result<SealedAccount> {
        read_json(&self.path("account/account.json"))
    }

    /// After its security keys changed; only for the same account.
    pub fn save_sealed_account(&self, sealed: &SealedAccount) -> Result<()> {
        ensure!(
            self.sealed_account()?.public == sealed.public,
            "another account"
        );
        write_json(&self.path("account/account.json"), sealed)
    }

    pub fn change_passphrase(&self, account: &Account) -> Result<NewPassphrase<'_>> {
        let mut sealed = self.sealed_account()?;
        let passphrase = account.change_passphrase(&mut sealed)?;
        Ok(NewPassphrase {
            store: self,
            sealed,
            passphrase,
        })
    }

    /// Certified devices of this account.
    ///
    /// The account's public keys are read from a file that only unlocking
    /// proves right, so without a key this detects damage, not an attacker
    /// able to rewrite the whole folder.
    pub fn devices(&self) -> Result<Vec<DevicePublic>> {
        let account = self.sealed_account()?.public;
        names(&self.path("account/certificates"), "json")?
            .iter()
            .map(|path| {
                Certificate::open(&read_json(path)?, &account)
                    .with_context(|| format!("certificate {}", path.display()))
            })
            .collect()
    }

    pub fn entries(&self, device: &DevicePublic) -> Result<Vec<Entry>> {
        manifest::load(&self.log_path(&device.id), device)
    }

    /// The defaults, where none was set.
    pub fn retention(&self) -> Result<Retention> {
        let path = self.path("retention.json");
        if !path.exists() {
            return Ok(Retention::default());
        }
        // Damaged is not the same as absent: defaults would delete data.
        let retention: Retention = read_json(&path)?;
        retention.check()?;
        Ok(retention)
    }

    /// Nothing is deleted until the recorder applies it.
    pub fn set_retention(&self, retention: &Retention) -> Result<()> {
        retention.check()?;
        retention.check_order()?;
        write_json(&self.path("retention.json"), retention)
    }

    /// The bucket, if this archive is sent to one.
    pub fn storage(&self) -> Result<Option<remote::Config>> {
        let path = self.path("storage.json");
        if !path.exists() {
            return Ok(None);
        }
        let config: remote::Config = read_json(&path)?;
        config.check()?;
        Ok(Some(config))
    }

    /// The recorder reads it when it starts.
    pub fn set_storage(&self, config: &remote::Config) -> Result<()> {
        config.check()?;
        write_json(&self.path("storage.json"), config)
    }

    /// Back to this PC only: the bucket is forgotten, with what was sent.
    pub(crate) fn forget_storage(&self) -> Result<()> {
        for name in ["storage.json", "upload.json"] {
            match fs::remove_file(self.path(name)) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        sync_dir(&self.base)
    }

    /// Taken by whoever writes the archive: the recorder, or bringing it
    /// back from the bucket. Released when dropped.
    pub fn take(&self) -> Result<File> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.path("lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(lock),
            Err(fs::TryLockError::WouldBlock) => {
                bail!("another wayrecall is already writing this archive")
            }
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// What has reached the bucket.
    pub fn upload_state(&self) -> Result<remote::State> {
        remote::State::load(self)
    }

    /// Bytes of packs kept here: all of them, or with a bucket those not
    /// sent yet.
    pub fn local_bytes(&self) -> Result<u64> {
        let mut total = 0;
        for dir in ["packs", "open"] {
            for path in names(&self.path(dir), "pack")? {
                // It may be sent or closed at any moment.
                total += fs::metadata(&path).map_or(0, |m| m.len());
            }
        }
        Ok(total)
    }

    /// What an MCP client may see; the defaults, where none was set.
    pub fn mcp(&self) -> Result<crate::mcp::Mcp> {
        let path = self.path("mcp.json");
        if !path.exists() {
            return Ok(crate::mcp::Mcp::default());
        }
        let mcp: crate::mcp::Mcp = read_json(&path)?;
        mcp.check()?;
        Ok(mcp)
    }

    pub fn set_mcp(&self, mcp: &crate::mcp::Mcp) -> Result<()> {
        mcp.check()?;
        write_json(&self.path("mcp.json"), mcp)
    }

    /// The defaults, where none was set.
    pub fn settings(&self) -> Result<Settings> {
        let path = self.path("settings.json");
        if !path.exists() {
            return Ok(Settings::default());
        }
        let settings: Settings = read_json(&path)?;
        settings.check()?;
        Ok(settings)
    }

    /// The recorder reads them when it starts.
    pub fn set_settings(&self, settings: &Settings) -> Result<()> {
        settings.check()?;
        write_json(&self.path("settings.json"), settings)
    }

    pub fn expired(&self) -> Result<Expired> {
        let path = self.path("expired.json");
        if !path.exists() {
            return Ok(Expired::default());
        }
        read_json(&path)
    }

    /// Packs the retention says to delete, as of now.
    pub fn to_expire(&self, retention: &Retention, now_ms: u64) -> Result<Vec<Entry>> {
        let mut old = Vec::new();
        for device in self.devices()? {
            for entry in self.entries(&device)? {
                let expired = retention
                    .cutoff(entry.level, now_ms)
                    .is_some_and(|day| entry.day < day);
                if expired && self.pack_path(&entry.pack).exists() {
                    old.push(entry);
                }
            }
        }
        Ok(old)
    }

    /// Packs being written, or left open by a crash: level, size and time of
    /// the last write.
    pub fn open_packs(&self) -> Result<Vec<(Level, u64, SystemTime)>> {
        let mut open = Vec::new();
        for path in names(&self.path("open"), "pack")? {
            // It may be closed and moved at any moment.
            if let (Ok(head), Ok(meta)) = (pack::head(&path), fs::metadata(&path)) {
                open.push((head.level, meta.len(), meta.modified()?));
            }
        }
        Ok(open)
    }

    /// Checks every pack listed in the manifests, without any key.
    pub fn verify(&self) -> Result<Vec<Problem>> {
        let mut problems = Vec::new();
        let expired = self.expired()?;
        let sent = self.upload_state()?.sent;
        for device in self.devices()? {
            for entry in self.entries(&device)? {
                let path = self.pack_path(&entry.pack);
                // In the bucket: `storage verify` looks there.
                if (expired.covers(&entry) || entry.seq < sent) && !path.exists() {
                    continue;
                }
                let what = match pack::describe(&path) {
                    Ok(closed) if entry.matches(&closed) => continue,
                    Ok(_) => "differs from the manifest".into(),
                    Err(_) if !path.exists() => "missing".into(),
                    Err(e) => format!("{e:#}"),
                };
                problems.push(Problem { entry, what });
            }
        }
        Ok(problems)
    }

    pub(crate) fn epochs(&self, device: &DevicePublic) -> Result<BTreeMap<Id, Signed>> {
        let mut epochs = BTreeMap::new();
        for dir in ["device/epochs", "device/epochs-copy"] {
            for path in names(&self.path(dir), "json")? {
                // Either copy will do.
                let Ok(signed) = read_json::<Signed>(&path) else {
                    continue;
                };
                if let Ok(epoch) = Epoch::open(&signed, device) {
                    epochs.entry(epoch.id).or_insert(signed);
                }
            }
        }
        Ok(epochs)
    }
}

pub struct Problem {
    pub entry: Entry,
    pub what: String,
}

/// Takes effect on `commit`, once the user has the new passphrase.
pub struct NewPassphrase<'a> {
    store: &'a Store,
    sealed: SealedAccount,
    pub passphrase: zeroize::Zeroizing<String>,
}

impl NewPassphrase<'_> {
    pub fn works(&self, typed: &str) -> bool {
        self.sealed.unlock(typed).is_ok()
    }

    pub fn commit(self) -> Result<()> {
        write_json(&self.store.path("account/account.json"), &self.sealed)
    }
}

/// Text is ready some time after what it was read from: its packs wait, as
/// many small ones would be made otherwise.
const TEXT_GRACE_MS: u64 = 60 * 1000;

/// The oldest time slot whose pack stays open.
fn oldest(level: Level, now: u64, slot_ms: u64) -> u64 {
    match level {
        Level::Text => time::slot(now.saturating_sub(TEXT_GRACE_MS), slot_ms),
        _ => time::slot(now, slot_ms),
    }
}

/// A pack written lately, and the times it may hold: the manifest and the
/// pack say only the day. Kept here only, as long as can be forgotten.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recent {
    pack: Id,
    /// Start of its time slot: no record is older.
    from_ms: u64,
    /// Its latest record, once closed. Absent while open, and in one left
    /// open by a crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newest_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recents {
    v: u32,
    packs: Vec<Recent>,
}

/// Writes the archive. Holds no key that can read it.
pub struct Recorder {
    store: Store,
    device: Device,
    log: Log,
    /// By level and time slot.
    open: HashMap<(Level, u64), Writer>,
    /// Packs opened lately, oldest first.
    recent: Vec<Recent>,
    epoch: Option<Epoch>,
    slot_ms: u64,
    // Released when dropped.
    _lock: File,
}

impl Recorder {
    /// Takes the archive for writing and repairs what a crash left behind.
    /// Returns what was repaired, for the user to know.
    pub fn open(store: Store) -> Result<(Self, Vec<String>)> {
        let lock = store.take()?;
        let text = zeroize::Zeroizing::new(fs::read_to_string(store.path("device/device.json"))?);
        let device = Device::from_file(&text)?;
        let account = store.sealed_account()?.public;
        let certified = Certificate::open(
            &read_json(&store.certificate_path(&device.public().id))?,
            &account,
        )?;
        ensure!(
            certified == *device.public(),
            "this device is not certified"
        );
        let log = Log::open(&store.log_path(&device.public().id), device.public())?;
        let slot_ms = store.settings()?.slot_ms();
        let recent = match read_json::<Recents>(&store.path("recent.json")) {
            Ok(recents) if recents.v == crate::VERSION => recents.packs,
            _ => Vec::new(),
        };
        let mut recorder = Self {
            slot_ms,
            recent,
            store,
            device,
            log,
            open: HashMap::new(),
            epoch: None,
            _lock: lock,
        };
        let notes = recorder.repair()?;
        Ok((recorder, notes))
    }

    fn repair(&mut self) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        for path in names(&self.store.path("open"), "pack")? {
            let to = self
                .store
                .path("packs")
                .join(path.file_name().context("file name")?);
            match pack::recover(&path, &to) {
                Ok(Some(_)) => notes.push(format!("recovered {}", path.display())),
                // Not even its head was written, so it holds nothing.
                Ok(None) => fs::remove_file(&path)?,
                Err(e) => notes.push(format!("cannot recover {}: {e:#}", path.display())),
            }
        }
        for path in names(&self.store.path("packs"), "pack")? {
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if id.parse().is_ok_and(|id: Id| self.log.contains(&id)) {
                continue;
            }
            // Closed, but the crash came before the manifest was written.
            let listed = pack::describe(&path).and_then(|closed| {
                ensure!(closed.head.pack.to_string() == id, "misnamed pack");
                self.log.append(&self.device, &closed)
            });
            if let Err(e) = listed {
                notes.push(format!("cannot list {}: {e:#}", path.display()));
            }
        }
        Ok(notes)
    }

    /// The key for a month; a new one is stored, twice, before it is used.
    fn epoch_for(&mut self, month: &str) -> Result<Epoch> {
        if let Some(epoch) = self.epoch.as_ref().filter(|e| e.month == month) {
            return Ok(epoch.clone());
        }
        let public = self.device.public().clone();
        for signed in self.store.epochs(&public)?.values() {
            let epoch = Epoch::open(signed, &public)?;
            if epoch.month == month {
                self.epoch = Some(epoch.clone());
                return Ok(epoch);
            }
        }
        let signed = Epoch::create(&self.device, month)?;
        let epoch = Epoch::open(&signed, &public)?;
        for dir in ["device/epochs", "device/epochs-copy"] {
            let path = self.store.path(&format!("{dir}/{month}-{}.json", epoch.id));
            write_json(&path, &signed)?;
            ensure!(
                read_json::<Signed>(&path)? == signed,
                "the key was not stored"
            );
        }
        self.epoch = Some(epoch.clone());
        Ok(epoch)
    }

    /// Length of the time slots, as set when it was opened.
    pub fn slot_ms(&self) -> u64 {
        self.slot_ms
    }

    pub fn record(&mut self, level: Level, info: Info, data: &[u8]) -> Result<()> {
        let now = info.unix_ms;
        let slot_ms = self.slot_ms;
        let slot = time::slot(now, slot_ms);
        // Not the later ones: this may just be late.
        self.close_where(|l, s| l == level && s < oldest(l, now, slot_ms))?;
        if !self.open.contains_key(&(level, slot)) {
            let epoch = self.epoch_for(&time::month(now))?;
            let dir = self.store.path("open");
            let writer = Writer::create_in(&dir, &epoch, level, now, slot_ms)?;
            // Before any record: one left by a crash is known as well.
            self.recent.push(Recent {
                pack: writer.head().pack,
                from_ms: writer.slot_start_ms(),
                newest_ms: None,
            });
            self.save_recent(now)?;
            self.open.insert((level, slot), writer);
        }
        let writer = self.open.get_mut(&(level, slot)).context("no open pack")?;
        writer.append(info, data)
    }

    /// Closes the packs whose time slot is over, even with nothing to add.
    pub fn tick(&mut self, unix_ms: u64) -> Result<()> {
        // Later slots as well: the clock was set back.
        let slot_ms = self.slot_ms;
        let current = time::slot(unix_ms, slot_ms);
        self.close_where(|level, slot| !(oldest(level, unix_ms, slot_ms)..=current).contains(&slot))
    }

    fn close_where(&mut self, which: impl Fn(Level, u64) -> bool) -> Result<()> {
        let mut closing: Vec<(Level, u64)> = self
            .open
            .keys()
            .copied()
            .filter(|(level, slot)| which(*level, *slot))
            .collect();
        closing.sort_unstable();
        closing.into_iter().try_for_each(|key| self.close(key))
    }

    /// Deletes what is past its retention. The manifest keeps listing it.
    pub fn expire(&mut self, now_ms: u64) -> Result<Vec<Entry>> {
        let retention = self.store.retention()?;
        let old = self.store.to_expire(&retention, now_ms)?;
        let mut expired = self.store.expired()?;
        let mut changed = false;
        // For every level, even with nothing here to delete: packs already
        // sent to the bucket are deleted there by this.
        for level in Level::ALL {
            if let Some(day) = retention.cutoff(level, now_ms) {
                changed |= expired.advance(level, &day);
            }
        }
        // First, so that a crash in between does not look like damage.
        if changed {
            write_json(&self.store.path("expired.json"), &expired)?;
        }
        for entry in &old {
            fs::remove_file(self.store.pack_path(&entry.pack))?;
        }
        if !old.is_empty() {
            sync_dir(&self.store.path("packs"))?;
        }
        Ok(old)
    }

    pub fn finish(mut self) -> Result<()> {
        self.close_where(|_, _| true)
    }

    fn close(&mut self, key: (Level, u64)) -> Result<()> {
        let Some(writer) = self.open.remove(&key) else {
            return Ok(());
        };
        let (pack, newest) = (writer.head().pack, writer.newest_ms());
        let to = self.store.pack_path(&pack);
        // On failure the file stays where it is, for the next start to repair.
        let closed = writer.close(&to)?;
        self.log.append(&self.device, &closed)?;
        if let Some(newest) = newest {
            if let Some(recent) = self.recent.iter_mut().find(|r| r.pack == pack) {
                recent.newest_ms = Some(newest);
            }
            self.save_recent(newest)?;
        }
        Ok(())
    }

    /// The latest record a pack may hold.
    fn newest(&self, recent: &Recent) -> u64 {
        recent
            .newest_ms
            .unwrap_or(recent.from_ms + self.slot_ms + TEXT_GRACE_MS)
    }

    /// Drops what is too old to be forgotten.
    fn save_recent(&mut self, now_ms: u64) -> Result<()> {
        let oldest = now_ms.saturating_sub(u64::from(LONGEST_FORGET_MINUTES) * 60_000);
        let recent: Vec<Recent> = self
            .recent
            .iter()
            .filter(|r| self.newest(r) >= oldest)
            .cloned()
            .collect();
        self.recent = recent;
        write_json(
            &self.store.path("recent.json"),
            &Recents {
                v: crate::VERSION,
                packs: self.recent.clone(),
            },
        )
    }

    /// Deletes every pack that may hold a record from `from_ms` on, those
    /// being written too: whole time slots, so also some time before.
    /// Says from when nothing is left.
    pub fn forget(&mut self, from_ms: u64, now_ms: u64) -> Result<Forgot> {
        let open: Vec<(Level, u64)> = self
            .open
            .iter()
            .filter(|(_, w)| w.newest_ms().is_none_or(|n| n >= from_ms))
            .map(|(key, _)| *key)
            .collect();
        let open_packs: BTreeSet<Id> = self.open.values().map(|w| w.head().pack).collect();
        let closed: Vec<Recent> = self
            .recent
            .iter()
            .filter(|r| !open_packs.contains(&r.pack) && self.newest(r) >= from_ms)
            .cloned()
            .collect();
        let start = open
            .iter()
            .filter_map(|key| self.open.get(key).map(Writer::slot_start_ms))
            .chain(closed.iter().map(|r| r.from_ms))
            .fold(from_ms, u64::min);
        let listed: Vec<Id> = closed
            .iter()
            .map(|r| r.pack)
            .filter(|p| self.log.contains(p))
            .collect();
        // First, so that a crash in between does not look like damage.
        let mut expired = self.store.expired()?;
        expired.forget(listed.iter().copied(), Some([start, now_ms]));
        write_json(&self.store.path("expired.json"), &expired)?;
        let mut gone: BTreeSet<Id> = closed.iter().map(|r| r.pack).collect();
        let mut deleted = 0;
        for key in open {
            if let Some(writer) = self.open.remove(&key) {
                gone.insert(writer.head().pack);
                writer.discard()?;
                deleted += 1;
            }
        }
        for pack in &listed {
            match fs::remove_file(self.store.pack_path(pack)) {
                // Sent to the bucket, or past its retention.
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e).context("deleting a pack"),
                Ok(()) => {}
            }
            deleted += 1;
        }
        sync_dir(&self.store.path("packs"))?;
        self.recent.retain(|r| !gone.contains(&r.pack));
        self.save_recent(now_ms)?;
        Ok(Forgot {
            from_ms: start,
            to_ms: now_ms,
            packs: deleted,
        })
    }
}

/// Reads the archive.
pub struct Reader {
    store: Store,
    /// Where packs no longer kept here are.
    remote: Option<Arc<dyn Bucket>>,
    devices: Vec<DeviceArchive>,
    /// Closed packs never change.
    indexes: Mutex<HashMap<Id, Arc<Vec<Item>>>>,
    /// Text packs from the bucket, whole: small, and read a record at a
    /// time, which would be a request each.
    texts: Mutex<Texts>,
}

/// Text packs fetched, the least recently used dropped beyond a size.
#[derive(Default)]
struct Texts {
    packs: HashMap<Id, (Arc<Vec<u8>>, u64)>,
    bytes: u64,
    clock: u64,
}

/// Room for text packs from the bucket.
const TEXTS_BYTES: u64 = 256 << 20;
/// Requests to the bucket at once, to find what a period holds.
const FETCHING: usize = 16;

impl Texts {
    fn get(&mut self, pack: &Id) -> Option<Arc<Vec<u8>>> {
        self.clock += 1;
        let clock = self.clock;
        self.packs.get_mut(pack).map(|(bytes, used)| {
            *used = clock;
            bytes.clone()
        })
    }

    fn put(&mut self, pack: Id, bytes: Arc<Vec<u8>>) {
        self.clock += 1;
        self.bytes += bytes.len() as u64;
        if let Some((old, _)) = self.packs.insert(pack, (bytes, self.clock)) {
            self.bytes -= old.len() as u64;
        }
        while self.bytes > TEXTS_BYTES {
            let Some(oldest) = self
                .packs
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(id, _)| *id)
            else {
                break;
            };
            if let Some((gone, _)) = self.packs.remove(&oldest) {
                self.bytes -= gone.len() as u64;
            }
        }
    }
}

struct DeviceArchive {
    public: DevicePublic,
    key: DeviceReader,
    entries: Vec<Entry>,
    by_pack: HashMap<Id, usize>,
    epochs: HashMap<Id, EpochReader>,
}

impl DeviceArchive {
    fn update(&mut self, store: &Store) -> Result<()> {
        let expired = store.expired()?;
        let mut entries = store.entries(&self.public)?;
        // Deleted on purpose.
        entries.retain(|e| !expired.covers(e) || store.pack_path(&e.pack).exists());
        for (id, signed) in &store.epochs(&self.public)? {
            if !self.epochs.contains_key(id) {
                self.epochs
                    .insert(*id, EpochReader::unlock(signed, &self.key)?);
            }
        }
        self.by_pack = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.pack, i))
            .collect();
        self.entries = entries;
        Ok(())
    }

    /// Whether the (verified) manifest has exactly this.
    fn lists(&self, entry: &Entry) -> bool {
        self.by_pack
            .get(&entry.pack)
            .is_some_and(|i| self.entries[*i] == *entry)
    }
}

/// One record, located but not read yet.
#[derive(Clone)]
pub struct Found {
    pub entry: Entry,
    pub info: Info,
    place: Place,
}

#[derive(Clone)]
enum Place {
    Indexed {
        seq: usize,
        items: Arc<Vec<Item>>,
    },
    /// A pack recovered after a crash: the record's number.
    Whole(usize),
}

impl Found {
    /// Encrypted size, when known without reading the record.
    pub fn size(&self) -> Option<u64> {
        match &self.place {
            Place::Indexed { seq, items } => Some(items[*seq].part.len),
            Place::Whole(_) => None,
        }
    }
}

impl Reader {
    /// `account` must come from this store's sealed account, which proves
    /// that the public keys beside it are the right ones.
    pub fn unlock(store: &Store, account: &Account) -> Result<Self> {
        ensure!(
            store.sealed_account()?.public == account.public(),
            "another account"
        );
        let mut devices = Vec::new();
        for public in store.devices()? {
            let sealed: SealedReadKey = read_json(&store.path("device/read-key.json"))?;
            let mut device = DeviceArchive {
                key: DeviceReader::unlock(&sealed, &public, account)?,
                public,
                entries: Vec::new(),
                by_pack: HashMap::new(),
                epochs: HashMap::new(),
            };
            device.update(store)?;
            devices.push(device);
        }
        Ok(Self {
            store: store.clone(),
            remote: None,
            devices,
            indexes: Mutex::default(),
            texts: Mutex::default(),
        })
    }

    /// Packs missing here are read from the bucket: they are verified the
    /// same way.
    pub fn set_remote(&mut self, bucket: Arc<dyn Bucket>) {
        self.remote = Some(bucket);
    }

    /// From the bucket, when it is not here. Text packs whole, kept.
    fn fetch(&self, entry: &Entry, range: Option<(u64, u64)>) -> Result<Vec<u8>> {
        if entry.level == Level::Text {
            let whole = self.text_pack(entry)?;
            return Ok(match range {
                // Checked against the entry's length by the callers.
                Some((at, len)) => whole[at as usize..(at + len) as usize].to_vec(),
                None => whole.to_vec(),
            });
        }
        self.fetch_range(entry, range)
    }

    fn text_pack(&self, entry: &Entry) -> Result<Arc<Vec<u8>>> {
        let known = self
            .texts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&entry.pack);
        if let Some(bytes) = known {
            return Ok(bytes);
        }
        let bytes = Arc::new(self.fetch_range(entry, None)?);
        self.texts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(entry.pack, bytes.clone());
        Ok(bytes)
    }

    fn fetch_range(&self, entry: &Entry, range: Option<(u64, u64)>) -> Result<Vec<u8>> {
        let bucket = self.remote.as_ref().context("missing")?;
        let bytes = bucket
            .get(&remote::pack_key(entry), range)?
            .context("missing, also from the bucket")?;
        let expected = range.map_or(entry.len, |(_, len)| len);
        ensure!(
            bytes.len() as u64 == expected,
            "the bucket sent another size"
        );
        Ok(bytes)
    }

    /// Times forgotten by the user, oldest first.
    pub fn forgotten(&self) -> Result<Vec<[u64; 2]>> {
        Ok(self.store.expired()?.spans().to_vec())
    }

    /// Takes in what was recorded since.
    pub fn refresh(&mut self) -> Result<()> {
        let store = &self.store;
        self.devices.iter_mut().try_for_each(|d| d.update(store))
    }

    /// Days with something recorded at that level, oldest first.
    pub fn days(&self, levels: &[Level]) -> Vec<String> {
        let days: BTreeSet<&String> = self
            .devices
            .iter()
            .flat_map(|d| &d.entries)
            .filter(|e| levels.contains(&e.level))
            .map(|e| &e.day)
            .collect();
        days.into_iter().cloned().collect()
    }

    /// Records taken in `from..to`, oldest first, and the packs that could
    /// not be read.
    pub fn find(&self, from: u64, to: u64) -> (Vec<Found>, Vec<Problem>) {
        let (mut found, mut problems) = (Vec::new(), Vec::new());
        let (first_day, last_day) = (time::day(from), time::day(to));
        self.prefetch(&first_day, &last_day);
        for device in &self.devices {
            for entry in &device.entries {
                if entry.day < first_day || entry.day > last_day {
                    continue;
                }
                match self.locate(device, entry) {
                    Ok(records) => found.extend(
                        records
                            .into_iter()
                            .filter(|f| (from..to).contains(&f.info.unix_ms)),
                    ),
                    Err(e) => problems.push(Problem {
                        entry: entry.clone(),
                        what: format!("{e:#}"),
                    }),
                }
            }
        }
        found.sort_by(|a, b| {
            (a.info.unix_ms, &a.info.source).cmp(&(b.info.unix_ms, &b.info.source))
        });
        (found, problems)
    }

    /// What the bucket has of these days, fetched at once rather than one
    /// request after the other. Failures are found again, and reported, by
    /// whoever reads.
    fn prefetch(&self, first_day: &str, last_day: &str) {
        if self.remote.is_none() {
            return;
        }
        let missing: Vec<(&DeviceArchive, &Entry)> = self
            .devices
            .iter()
            .flat_map(|d| d.entries.iter().map(move |e| (d, e)))
            .filter(|(_, e)| *e.day >= *first_day && *e.day <= *last_day)
            // Without an index only text, which is kept: not whole pictures.
            .filter(|(_, e)| e.index.is_some() || e.level == Level::Text)
            .filter(|(_, e)| !self.indexes().contains_key(&e.pack))
            .filter(|(_, e)| !self.store.pack_path(&e.pack).exists())
            .collect();
        if missing.len() < 2 {
            return;
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..FETCHING.min(missing.len()) {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((device, entry)) = missing.get(i) else {
                        return;
                    };
                    let _ = self.locate(device, entry);
                });
            }
        });
    }

    fn epoch<'d>(&self, device: &'d DeviceArchive, entry: &Entry) -> Result<&'d EpochReader> {
        device
            .epochs
            .get(&entry.epoch)
            .context("the key of this month is missing")
    }

    fn indexes(&self) -> std::sync::MutexGuard<'_, HashMap<Id, Arc<Vec<Item>>>> {
        self.indexes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn locate(&self, device: &DeviceArchive, entry: &Entry) -> Result<Vec<Found>> {
        let epoch = self.epoch(device, entry)?;
        let found = |info: &Info, place| Found {
            entry: entry.clone(),
            info: info.clone(),
            place,
        };
        if let Some(part) = entry.index {
            let known = self.indexes().get(&entry.pack).cloned();
            let items = match known {
                Some(items) => items,
                None => {
                    let bytes = self.part(entry, &part)?;
                    let items = Arc::new(pack::read_index(&bytes, entry, epoch)?);
                    self.indexes().insert(entry.pack, items.clone());
                    items
                }
            };
            return Ok((0..items.len())
                .map(|seq| {
                    let items = items.clone();
                    found(&items[seq].info.clone(), Place::Indexed { seq, items })
                })
                .collect());
        }
        let records = self.whole(entry, epoch)?;
        Ok(records
            .iter()
            .enumerate()
            .map(|(i, r)| found(&r.info, Place::Whole(i)))
            .collect())
    }

    fn whole(&self, entry: &Entry, epoch: &EpochReader) -> Result<Vec<Record>> {
        let bytes = match fs::read(self.store.pack_path(&entry.pack)) {
            Err(e) if e.kind() == ErrorKind::NotFound => self.fetch(entry, None)?,
            read => read?,
        };
        pack::read(&bytes, entry, epoch)
    }

    fn part(&self, entry: &Entry, part: &Part) -> Result<Vec<u8>> {
        let mut file = match File::open(self.store.pack_path(&entry.pack)) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                ensure!(
                    part.at
                        .checked_add(part.len)
                        .is_some_and(|end| end <= entry.len),
                    "truncated pack"
                );
                return self.fetch(entry, Some((part.at, part.len)));
            }
            file => file?,
        };
        let size = file.metadata()?.len();
        ensure!(
            part.at.checked_add(part.len).is_some_and(|end| end <= size),
            "truncated pack"
        );
        file.seek(SeekFrom::Start(part.at))?;
        let mut bytes = vec![0; usize::try_from(part.len)?];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// Text packs, oldest first as far as the manifests tell.
    pub fn text_packs(&self) -> Vec<Entry> {
        let mut packs: Vec<Entry> = self
            .devices
            .iter()
            .flat_map(|d| &d.entries)
            .filter(|e| e.level == Level::Text)
            .cloned()
            .collect();
        packs.sort_by_key(|e| (e.device, e.seq));
        packs
    }

    pub fn read_pack(&self, entry: &Entry) -> Result<Vec<Record>> {
        let device = self
            .devices
            .iter()
            .find(|d| d.lists(entry))
            .context("pack of another archive")?;
        self.whole(entry, self.epoch(device, entry)?)
    }

    pub fn read(&self, found: &Found) -> Result<Record> {
        let entry = &found.entry;
        let device = self
            .devices
            .iter()
            .find(|d| d.lists(entry))
            .context("record of another archive")?;
        let epoch = self.epoch(device, entry)?;
        match &found.place {
            Place::Indexed { seq, items } => {
                let bytes = self.part(entry, &items[*seq].part)?;
                pack::read_one(&bytes, *seq, items, entry, epoch)
            }
            Place::Whole(i) => self
                .whole(entry, epoch)?
                .into_iter()
                .nth(*i)
                .context("no such record"),
        }
    }

    /// Reads and checks everything, with the keys.
    pub fn verify(&self) -> (usize, Vec<Problem>) {
        let (mut good, mut problems) = (0, Vec::new());
        for device in &self.devices {
            for entry in &device.entries {
                let read = self
                    .epoch(device, entry)
                    .and_then(|epoch| self.whole(entry, epoch));
                match read {
                    Ok(records) => good += records.len(),
                    Err(e) => problems.push(Problem {
                        entry: entry.clone(),
                        what: format!("{e:#}"),
                    }),
                }
            }
        }
        (good, problems)
    }
}
