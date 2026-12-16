//! A pack: the records of one level in one time slot.
//!
//! ```text
//! magic | frame(head) | frame(age file) ... | frame of length 0 | [frame(index)]
//! frame = length (u32, little endian) | bytes
//! ```
//!
//! The head is in clear. Records are encrypted and synced one by one, so a
//! crash loses at most the one being written. A closed pack never changes;
//! its hash is in the signed manifest.
//!
//! The index is an age file too. It holds the place and hash of every record,
//! and its own hash is in the manifest, so a single record can be fetched and
//! still be verified: encryption alone does not prove who wrote it. A pack
//! recovered after a crash has no index and is read whole.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use age::x25519::Recipient;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::epoch::{Epoch, EpochReader};
use crate::manifest::Entry;
use crate::record::{self, Header, Info, Record, MAX_RECORD};
use crate::{check_version, crypt, time, Hash, Id, VERSION};

const MAGIC: &[u8; 8] = b"WRPACK1\n";
const MAX_HEAD: usize = 4096;
/// age adds a header and 16 bytes per 64 KiB.
const MAX_FRAME: usize = MAX_RECORD + MAX_RECORD / 1024 + 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Full,
    Thin,
    Audio,
    Text,
}

impl Level {
    pub const ALL: [Self; 4] = [Self::Full, Self::Thin, Self::Audio, Self::Text];

    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Thin => "thin",
            Self::Audio => "audio",
            Self::Text => "text",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    v: u32,
    pub account: Id,
    pub device: Id,
    pub epoch: Id,
    pub pack: Id,
    pub level: Level,
    /// "YYYY-MM-DD", all the server needs for retention.
    pub day: String,
}

impl Head {
    fn check(&self) -> Result<()> {
        check_version(self.v)
    }
}

/// A finished pack, ready for the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closed {
    pub head: Head,
    pub len: u64,
    pub hash: Hash,
    pub index: Option<Part>,
}

/// A frame's content within a pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub at: u64,
    pub len: u64,
    pub hash: Hash,
}

impl Part {
    fn check(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() as u64 == self.len && Hash::of(bytes) == self.hash,
            "part of a pack differs from what was signed"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub part: Part,
    pub info: Info,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    pack: Id,
    items: Vec<Item>,
}

pub struct Writer {
    file: File,
    path: PathBuf,
    head: Head,
    to: Recipient,
    slot_ms: u64,
    slot: u64,
    items: Vec<Item>,
    /// Time of the latest record, if any.
    newest_ms: Option<u64>,
    hasher: blake3::Hasher,
    end: u64,
    broken: bool,
}

fn frame(file: &mut impl Write, bytes: &[u8]) -> Result<()> {
    file.write_all(&u32::try_from(bytes.len())?.to_le_bytes())?;
    file.write_all(bytes)?;
    Ok(())
}

/// Makes a new or renamed file survive a power cut.
fn sync_dir(path: &Path) -> Result<()> {
    let dir = path.parent().context("no parent directory")?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

impl Writer {
    /// Creates the pack in a directory, named after its id.
    pub fn create_in(
        dir: &Path,
        epoch: &Epoch,
        level: Level,
        unix_ms: u64,
        slot_ms: u64,
    ) -> Result<Self> {
        let id = Id::random()?;
        let path = dir.join(format!("{id}.pack"));
        Self::start(&path, id, epoch, level, unix_ms, slot_ms)
    }

    pub fn create(path: &Path, epoch: &Epoch, level: Level, unix_ms: u64) -> Result<Self> {
        Self::start(path, Id::random()?, epoch, level, unix_ms, time::SLOT_MS)
    }

    fn start(
        path: &Path,
        id: Id,
        epoch: &Epoch,
        level: Level,
        unix_ms: u64,
        slot_ms: u64,
    ) -> Result<Self> {
        ensure!(
            time::month(unix_ms) == epoch.month,
            "the epoch is for {}",
            epoch.month
        );
        let head = Head {
            v: VERSION,
            account: epoch.account,
            device: epoch.device,
            epoch: epoch.id,
            pack: id,
            level,
            day: time::day(unix_ms),
        };
        let mut start = MAGIC.to_vec();
        frame(&mut start, &serde_json::to_vec(&head)?)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(&start)?;
        file.sync_all()?;
        sync_dir(path)?;
        Ok(Self {
            file,
            path: path.to_owned(),
            head,
            to: epoch.recipient()?,
            slot_ms,
            slot: time::slot(unix_ms, slot_ms),
            items: Vec::new(),
            newest_ms: None,
            hasher: {
                let mut hasher = blake3::Hasher::new();
                hasher.update(&start);
                hasher
            },
            end: start.len() as u64,
            broken: false,
        })
    }

    pub fn head(&self) -> &Head {
        &self.head
    }

    /// When its time slot starts: no record is older.
    pub fn slot_start_ms(&self) -> u64 {
        self.slot * self.slot_ms
    }

    /// Time of the latest record, if any.
    pub fn newest_ms(&self) -> Option<u64> {
        self.newest_ms
    }

    /// Deletes the pack, never listed.
    pub fn discard(self) -> Result<()> {
        drop(self.file);
        std::fs::remove_file(&self.path)
            .with_context(|| format!("deleting {}", self.path.display()))?;
        sync_dir(&self.path)
    }

    /// Whether a record taken at that time goes into this pack.
    pub fn accepts(&self, unix_ms: u64) -> bool {
        time::slot(unix_ms, self.slot_ms) == self.slot
    }

    pub fn append(&mut self, info: Info, data: &[u8]) -> Result<()> {
        ensure!(
            !self.broken,
            "the pack could not be repaired after an error"
        );
        ensure!(self.accepts(info.unix_ms), "record of another time slot");
        let header = Header {
            pack: self.head.pack,
            seq: u32::try_from(self.items.len())?,
            info: info.clone(),
        };
        let sealed = crypt::encrypt(&self.to, &record::encode(&header, data)?)?;
        let mut bytes = Vec::with_capacity(sealed.len() + 4);
        frame(&mut bytes, &sealed)?;
        let written = self
            .file
            .write_all(&bytes)
            .and_then(|()| self.file.sync_data());
        if let Err(e) = written {
            // Disk full, typically: drop the partial frame.
            let rewound = self
                .file
                .set_len(self.end)
                .and_then(|()| self.file.seek(SeekFrom::Start(self.end)));
            self.broken = rewound.is_err();
            return Err(e).context("writing a record");
        }
        self.hasher.update(&bytes);
        self.items.push(Item {
            part: Part {
                at: self.end + 4,
                len: sealed.len() as u64,
                hash: Hash::of(&sealed),
            },
            info,
        });
        self.newest_ms = self.newest_ms.max(Some(header.info.unix_ms));
        self.end += bytes.len() as u64;
        Ok(())
    }

    /// Closes the pack and moves it to `to`.
    pub fn close(mut self, to: &Path) -> Result<Closed> {
        ensure!(
            !self.broken,
            "the pack could not be repaired after an error"
        );
        let index = Index {
            pack: self.head.pack,
            items: std::mem::take(&mut self.items),
        };
        let sealed = crypt::encrypt(&self.to, &serde_json::to_vec(&index)?)?;
        let mut tail = Vec::with_capacity(sealed.len() + 8);
        frame(&mut tail, &[])?;
        frame(&mut tail, &sealed)?;
        self.file.write_all(&tail)?;
        self.file.sync_all()?;
        publish(&self.path, to)?;
        self.hasher.update(&tail);
        Ok(Closed {
            head: self.head,
            len: self.end + tail.len() as u64,
            hash: Hash(*self.hasher.finalize().as_bytes()),
            index: Some(Part {
                at: self.end + 8,
                len: sealed.len() as u64,
                hash: Hash::of(&sealed),
            }),
        })
    }
}

fn publish(from: &Path, to: &Path) -> Result<()> {
    ensure!(!to.exists(), "{} already exists", to.display());
    std::fs::rename(from, to)?;
    sync_dir(to)?;
    sync_dir(from)
}

/// Closes a pack left open by a crash, without any key: keeps the complete
/// frames and drops a partial last one. `None` if not even the head is there.
pub fn recover(from: &Path, to: &Path) -> Result<Option<Closed>> {
    let bytes = std::fs::read(from)?;
    let mut scan = Scan::new(&bytes);
    if scan.head().is_err() {
        return Ok(None);
    }
    let mut end = scan.at;
    while let Ok(Some(_)) = scan.record() {
        end = scan.at;
    }
    let mut file = OpenOptions::new().write(true).open(from)?;
    file.set_len(end as u64)?;
    file.seek(SeekFrom::End(0))?;
    frame(&mut file, &[])?;
    file.sync_all()?;
    publish(from, to)?;
    describe(to).map(Some)
}

/// What the manifest says of a closed pack, computed from the file.
pub fn describe(path: &Path) -> Result<Closed> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    let mut scan = Scan::new(&bytes);
    let head = scan.head()?;
    while scan.record()?.is_some() {}
    let index = scan.index()?;
    Ok(Closed {
        head,
        index,
        len: bytes.len() as u64,
        hash: Hash::of(&bytes),
    })
}

/// The head of a pack, closed or not.
pub fn head(path: &Path) -> Result<Head> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAGIC.len() + 4 + MAX_HEAD) as u64)
        .read_to_end(&mut bytes)?;
    Scan::new(&bytes).head()
}

struct Scan<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Scan<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(len).context("truncated pack")?;
        let part = self.bytes.get(self.at..end).context("truncated pack")?;
        self.at = end;
        Ok(part)
    }

    fn frame(&mut self, max: usize) -> Result<&'a [u8]> {
        let len = u32::from_le_bytes(self.take(4)?.try_into()?) as usize;
        ensure!(len <= max, "oversized frame");
        self.take(len)
    }

    fn head(&mut self) -> Result<Head> {
        ensure!(self.take(MAGIC.len())? == MAGIC, "not a pack");
        let head: Head = serde_json::from_slice(self.frame(MAX_HEAD)?).context("pack head")?;
        head.check()?;
        Ok(head)
    }

    /// The next encrypted record, or `None` after the last.
    fn record(&mut self) -> Result<Option<&'a [u8]>> {
        let frame = self.frame(MAX_FRAME)?;
        Ok((!frame.is_empty()).then_some(frame))
    }

    /// What follows the records: an index, or nothing in a recovered pack.
    fn index(&mut self) -> Result<Option<Part>> {
        if self.at == self.bytes.len() {
            return Ok(None);
        }
        let sealed = self.frame(MAX_FRAME)?;
        ensure!(
            self.at == self.bytes.len(),
            "data after the end of the pack"
        );
        Ok(Some(Part {
            at: (self.at - sealed.len()) as u64,
            len: sealed.len() as u64,
            hash: Hash::of(sealed),
        }))
    }
}

/// Decrypts a pack, after checking it against its (already verified) manifest
/// entry. Nothing is returned unless all of it is right.
pub fn read(bytes: &[u8], entry: &Entry, epoch: &EpochReader) -> Result<Vec<Record>> {
    ensure!(
        bytes.len() as u64 == entry.len && Hash::of(bytes) == entry.hash,
        "the pack differs from its manifest"
    );
    let mut scan = Scan::new(bytes);
    let head = scan.head()?;
    ensure!(entry.describes(&head), "the pack belongs elsewhere");
    check_epoch(entry, epoch)?;
    let mut records = Vec::new();
    while let Some(sealed) = scan.record()? {
        records.push(open_record(sealed, records.len(), entry, epoch)?);
    }
    ensure!(
        scan.index()? == entry.index,
        "the index differs from its manifest"
    );
    Ok(records)
}

fn check_epoch(entry: &Entry, epoch: &EpochReader) -> Result<()> {
    ensure!(
        entry.epoch == epoch.epoch.id
            && entry.device == epoch.epoch.device
            && entry.account == epoch.epoch.account
            && entry.day.starts_with(&epoch.epoch.month),
        "wrong epoch key"
    );
    Ok(())
}

fn open_record(sealed: &[u8], seq: usize, entry: &Entry, epoch: &EpochReader) -> Result<Record> {
    let (header, record) = record::decode(&crypt::decrypt(&epoch.read, sealed)?)?;
    ensure!(
        header.pack == entry.pack && header.seq as usize == seq,
        "a record was moved"
    );
    ensure!(
        time::day(header.info.unix_ms) == entry.day,
        "a record is from another day"
    );
    Ok(record)
}

/// Opens the bytes at `entry.index`, fetched on their own.
pub fn read_index(bytes: &[u8], entry: &Entry, epoch: &EpochReader) -> Result<Vec<Item>> {
    check_epoch(entry, epoch)?;
    entry
        .index
        .context("this pack has no index")?
        .check(bytes)?;
    let index: Index = serde_json::from_slice(&crypt::decrypt(&epoch.read, bytes)?)?;
    ensure!(index.pack == entry.pack, "index of another pack");
    Ok(index.items)
}

/// Opens record number `seq`, given the bytes at its place in the index.
pub fn read_one(
    bytes: &[u8],
    seq: usize,
    items: &[Item],
    entry: &Entry,
    epoch: &EpochReader,
) -> Result<Record> {
    check_epoch(entry, epoch)?;
    let item = items.get(seq).context("no such record")?;
    item.part.check(bytes)?;
    let record = open_record(bytes, seq, entry, epoch)?;
    ensure!(
        record.info == item.info,
        "the record differs from the index"
    );
    Ok(record)
}
