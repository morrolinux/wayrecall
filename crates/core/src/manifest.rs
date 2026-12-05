//! The signed list of everything a device has written.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::device::{Device, DevicePublic};
use crate::pack::{Closed, Head, Level, Part};
use crate::signed::{Document, Signed};
use crate::{check_version, Hash, Id, VERSION};

/// In clear, for the server; signed by the device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    v: u32,
    pub account: Id,
    pub device: Id,
    /// 0 for the first one, then without gaps.
    pub seq: u64,
    /// Hash of the previous entry; absent in the first.
    pub prev: Option<Hash>,
    pub epoch: Id,
    pub pack: Id,
    pub level: Level,
    pub day: String,
    pub len: u64,
    pub hash: Hash,
    /// Where the pack's index is; absent in a pack recovered after a crash.
    pub index: Option<Part>,
}

impl Document for Entry {
    const TYPE: &'static str = "manifest-entry";
}

impl Entry {
    pub(crate) fn matches(&self, pack: &Closed) -> bool {
        self.describes(&pack.head)
            && self.len == pack.len
            && self.hash == pack.hash
            && self.index == pack.index
    }

    pub(crate) fn describes(&self, head: &Head) -> bool {
        self.account == head.account
            && self.device == head.device
            && self.epoch == head.epoch
            && self.pack == head.pack
            && self.level == head.level
            && self.day == head.day
    }
}

/// Last known point of a chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tip {
    pub seq: u64,
    pub hash: Hash,
}

/// Checks a chain one entry at a time: signatures, order, no gaps, no pack
/// listed twice.
pub(crate) struct Check<'a> {
    device: &'a DevicePublic,
    packs: HashSet<Id>,
    prev: Option<Hash>,
    next: u64,
}

impl<'a> Check<'a> {
    pub(crate) fn new(device: &'a DevicePublic) -> Self {
        Self {
            device,
            packs: HashSet::new(),
            prev: None,
            next: 0,
        }
    }

    pub(crate) fn push(&mut self, signed: &Signed) -> Result<(Entry, Hash)> {
        let i = self.next;
        let entry: Entry = signed
            .open(&self.device.sign)
            .with_context(|| format!("manifest entry {i}"))?;
        check_version(entry.v)?;
        ensure!(
            entry.account == self.device.account && entry.device == self.device.id,
            "manifest entry {i} is of another device"
        );
        ensure!(
            entry.seq == i && entry.prev == self.prev,
            "the manifest is not continuous at entry {i}"
        );
        ensure!(self.packs.insert(entry.pack), "a pack is listed twice");
        let hash = signed.hash::<Entry>();
        self.prev = Some(hash);
        self.next += 1;
        Ok((entry, hash))
    }
}

/// Verifies a whole chain: signatures, order, no gaps, no pack listed twice.
///
/// A missing tail looks like a shorter chain, so `known` is the newest point
/// already seen: the chain must contain it.
pub fn verify(chain: &[Signed], device: &DevicePublic, known: Option<Tip>) -> Result<Vec<Entry>> {
    let mut entries = Vec::with_capacity(chain.len());
    let mut check = Check::new(device);
    let mut seen_known = known.is_none();
    for signed in chain {
        let (entry, hash) = check.push(signed)?;
        seen_known |= known
            == Some(Tip {
                seq: entry.seq,
                hash,
            });
        entries.push(entry);
    }
    ensure!(
        seen_known,
        "the manifest is older than, or differs from, one seen before"
    );
    Ok(entries)
}

/// Lines of a manifest, as stored locally and in the bucket.
pub fn to_lines(chain: &[Signed]) -> Result<Vec<u8>> {
    let mut text = Vec::new();
    for signed in chain {
        text.extend(serde_json::to_vec(signed)?);
        text.push(b'\n');
    }
    Ok(text)
}

/// Complete lines only.
pub fn from_lines(text: &[u8]) -> Result<Vec<Signed>> {
    let (chain, end) = parse(text)?;
    ensure!(end == text.len(), "a manifest line is incomplete");
    Ok(chain)
}

/// Another process's log, read as it grows.
pub struct Follow {
    path: std::path::PathBuf,
    device: DevicePublic,
    end: u64,
    packs: HashSet<Id>,
    prev: Option<Hash>,
    pub chain: Vec<Signed>,
    pub entries: Vec<Entry>,
}

impl Follow {
    pub fn new(path: &Path, device: &DevicePublic) -> Self {
        Self {
            path: path.to_owned(),
            device: device.clone(),
            end: 0,
            packs: HashSet::new(),
            prev: None,
            chain: Vec::new(),
            entries: Vec::new(),
        }
    }

    /// Reads and checks what was added since the last time.
    pub fn update(&mut self) -> Result<()> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let size = file.metadata()?.len();
        ensure!(size >= self.end, "the manifest got shorter");
        file.seek(SeekFrom::Start(self.end))?;
        let mut text = Vec::new();
        file.take(size - self.end).read_to_end(&mut text)?;
        let (chain, end) = parse(&text)?;
        let mut check = Check {
            device: &self.device,
            packs: std::mem::take(&mut self.packs),
            prev: self.prev,
            next: self.entries.len() as u64,
        };
        let mut added = Vec::with_capacity(chain.len());
        let checked = chain.iter().try_for_each(|signed| {
            added.push(check.push(signed)?.0);
            Ok::<_, anyhow::Error>(())
        });
        // Even on error: what was checked stays checked.
        let n = added.len();
        self.packs = check.packs;
        self.prev = check.prev;
        self.chain.extend(chain.into_iter().take(n));
        self.entries.extend(added);
        if checked.is_ok() {
            self.end += end as u64;
        } else {
            // Only what was checked counts: next time from there.
            self.end += to_lines(&self.chain[self.chain.len() - n..])?.len() as u64;
        }
        checked
    }
}

/// The chain in a log file and the length of its complete lines.
fn parse(text: &[u8]) -> Result<(Vec<Signed>, usize)> {
    let end = text.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let chain = text[..end]
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(serde_json::from_slice)
        .collect::<Result<Vec<Signed>, _>>()
        .context("manifest log")?;
    Ok((chain, end))
}

/// Reads a log without touching it, possibly while it is being written.
pub fn load(path: &Path, device: &DevicePublic) -> Result<Vec<Entry>> {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    verify(&parse(&text)?.0, device, None)
}

/// The device's own chain, one JSON document per line.
pub struct Log {
    file: File,
    chain: Vec<Signed>,
    entries: Vec<Entry>,
    packs: HashSet<Id>,
    end: u64,
    broken: bool,
}

impl Log {
    /// Opens or creates the log; a partial last line, left by a crash, is
    /// dropped. Anything else wrong is an error.
    pub fn open(path: &Path, device: &DevicePublic) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let mut text = Vec::new();
        file.read_to_end(&mut text)?;
        let (chain, end) = parse(&text)?;
        let entries = verify(&chain, device, None)?;
        if end < text.len() {
            file.set_len(end as u64)?;
        }
        file.seek(SeekFrom::Start(end as u64))?;
        file.sync_all()?;
        let dir = path.parent().context("no parent directory")?;
        File::open(dir)?.sync_all()?;
        Ok(Self {
            packs: entries.iter().map(|e| e.pack).collect(),
            file,
            chain,
            entries,
            end: end as u64,
            broken: false,
        })
    }

    pub fn chain(&self) -> &[Signed] {
        &self.chain
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn tip(&self) -> Option<Tip> {
        Some(Tip {
            seq: self.entries.last()?.seq,
            hash: self.chain.last()?.hash::<Entry>(),
        })
    }

    pub fn contains(&self, pack: &Id) -> bool {
        self.packs.contains(pack)
    }

    /// Adds a closed pack. Adding it again, after a crash between closing the
    /// pack and writing the log, changes nothing.
    pub fn append(&mut self, device: &Device, pack: &Closed) -> Result<()> {
        ensure!(!self.broken, "the log could not be repaired after an error");
        let public = device.public();
        ensure!(
            pack.head.account == public.account && pack.head.device == public.id,
            "pack of another device"
        );
        if let Some(known) = self.entries.iter().find(|e| e.pack == pack.head.pack) {
            ensure!(
                known.hash == pack.hash,
                "the pack changed after it was listed"
            );
            return Ok(());
        }
        let entry = Entry {
            v: VERSION,
            account: public.account,
            device: public.id,
            seq: self.entries.len() as u64,
            prev: self.tip().map(|t| t.hash),
            epoch: pack.head.epoch,
            pack: pack.head.pack,
            level: pack.head.level,
            day: pack.head.day.clone(),
            len: pack.len,
            hash: pack.hash,
            index: pack.index,
        };
        let signed = device.sign(&entry)?;
        let mut line = serde_json::to_vec(&signed)?;
        line.push(b'\n');
        let written = self
            .file
            .write_all(&line)
            .and_then(|()| self.file.sync_data());
        if let Err(e) = written {
            let rewound = self
                .file
                .set_len(self.end)
                .and_then(|()| self.file.seek(SeekFrom::Start(self.end)));
            self.broken = rewound.is_err();
            return Err(e).context("writing the manifest");
        }
        self.end += line.len() as u64;
        self.chain.push(signed);
        self.packs.insert(entry.pack);
        self.entries.push(entry);
        Ok(())
    }
}
