//! Passwords given to be recognised on screen, kept as keyed hashes only.
//!
//! Each is a file of its own, encrypted to the account: giving one needs no
//! passphrase, as with the keys of a bucket, and reading them needs the
//! account. Inside, a BLAKE3 hash keyed with a salt of this archive: fast,
//! as every piece of every line on screen is hashed to look for them, so
//! safe only because it is encrypted.

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::account::{Account, AccountPublic};
use crate::bytes::{from_hex, random, to_hex};
use crate::store::{sync_dir, write_private, Store};
use crate::{check_version, crypt, VERSION};

/// Shorter ones would be found in too much else: a PIN of 4 digits is any
/// year.
pub const MIN_CHARS: usize = 6;
pub const MAX_CHARS: usize = 256;

/// What OCR mistakes for each other is taken as the same: O and 0, l, I and
/// 1, and letters that look the same in capitals. One character for one, so
/// that lengths do not change.
pub fn normalize(c: char) -> char {
    match c {
        'O' | 'o' => '0',
        'I' | 'l' | '|' => '1',
        'C' | 'S' | 'V' | 'W' | 'X' | 'Z' | 'P' | 'K' | 'U' => c.to_ascii_lowercase(),
        c => c,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    v: u32,
    chars: usize,
    print: String,
}

/// The passwords to recognise, while the archive is open.
pub struct Known {
    salt: Zeroizing<[u8; 32]>,
    prints: HashSet<[u8; 32]>,
    lengths: BTreeSet<usize>,
}

impl Known {
    pub fn len(&self) -> usize {
        self.prints.len()
    }

    pub fn is_empty(&self) -> bool {
        self.prints.is_empty()
    }

    /// The lengths in characters of the passwords: only pieces of text this
    /// long need hashing.
    pub fn lengths(&self) -> impl Iterator<Item = usize> + '_ {
        self.lengths.iter().copied()
    }

    /// Whether these characters, already normalized, are one of them.
    pub fn contains(&self, normalized: &[char]) -> bool {
        self.lengths.contains(&normalized.len())
            && self.prints.contains(&print(&self.salt, normalized))
    }
}

fn print(salt: &[u8; 32], normalized: &[char]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_keyed(salt);
    let mut buf = [0; 4];
    for c in normalized {
        hasher.update(c.encode_utf8(&mut buf).as_bytes());
    }
    *hasher.finalize().as_bytes()
}

impl Store {
    fn known_dir(&self) -> PathBuf {
        self.path("known")
    }

    /// Made on the first password given.
    fn known_salt(&self, create: bool) -> Result<Option<Zeroizing<[u8; 32]>>> {
        let path = self.known_dir().join("salt");
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(Zeroizing::new(from_hex::<32>(text.trim())?))),
            Err(e) if e.kind() == ErrorKind::NotFound && create => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(self.known_dir())?;
                let salt = Zeroizing::new(random::<32>()?);
                write_private(&path, to_hex(&*salt).as_bytes())?;
                Ok(Some(salt))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn known_files(&self) -> Result<Vec<PathBuf>> {
        match fs::read_dir(self.known_dir()) {
            Ok(dir) => {
                let mut files = Vec::new();
                for entry in dir {
                    let path = entry?.path();
                    if path.extension().is_some_and(|e| e == "age") {
                        files.push(path);
                    }
                }
                files.sort();
                Ok(files)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    /// Gives a password to recognise. Needs no passphrase.
    pub fn add_known(&self, account: &AccountPublic, password: &str) -> Result<()> {
        let chars: Vec<char> = password.chars().map(normalize).collect();
        ensure!(
            chars.len() >= MIN_CHARS,
            "at least {MIN_CHARS} characters: shorter ones are found everywhere"
        );
        ensure!(chars.len() <= MAX_CHARS, "at most {MAX_CHARS} characters");
        let salt = self.known_salt(true)?.context("no salt")?;
        let entry = Entry {
            v: VERSION,
            chars: chars.len(),
            print: to_hex(&print(&salt, &chars)),
        };
        let json = Zeroizing::new(serde_json::to_vec(&entry)?);
        let sealed = crypt::encrypt(&crypt::parse_recipient(&account.read)?, &json)?;
        let name = format!("{}.age", to_hex(&random::<16>()?));
        write_private(&self.known_dir().join(name), &sealed)
    }

    /// How many were given. Needs no passphrase.
    pub fn known_count(&self) -> Result<usize> {
        Ok(self.known_files()?.len())
    }

    /// All the passwords given, to recognise them.
    pub fn known(&self, account: &Account) -> Result<Known> {
        let mut known = Known {
            salt: self.known_salt(false)?.unwrap_or_default(),
            prints: HashSet::new(),
            lengths: BTreeSet::new(),
        };
        for (path, entry) in self.known_entries(account)? {
            let print =
                from_hex::<32>(&entry.print).with_context(|| format!("{}", path.display()))?;
            known.prints.insert(print);
            known.lengths.insert(entry.chars);
        }
        Ok(known)
    }

    fn known_entries(&self, account: &Account) -> Result<Vec<(PathBuf, Entry)>> {
        let mut entries = Vec::new();
        for path in self.known_files()? {
            let opened = (|| {
                let plain = crypt::decrypt(&account.read, &fs::read(&path)?)?;
                let entry: Entry = serde_json::from_slice(&plain)?;
                check_version(entry.v)?;
                Ok::<_, anyhow::Error>(entry)
            })();
            entries.push((
                path.clone(),
                opened.with_context(|| format!("{}", path.display()))?,
            ));
        }
        Ok(entries)
    }

    /// Forgets one password; how many files had it.
    pub fn remove_known(&self, account: &Account, password: &str) -> Result<usize> {
        let Some(salt) = self.known_salt(false)? else {
            return Ok(0);
        };
        let chars: Vec<char> = password.chars().map(normalize).collect();
        let wanted = to_hex(&print(&salt, &chars));
        let mut removed = 0;
        for (path, entry) in self.known_entries(account)? {
            if entry.print == wanted {
                fs::remove_file(&path)?;
                removed += 1;
            }
        }
        sync_dir(&self.known_dir())?;
        Ok(removed)
    }

    /// Forgets them all, and the salt: given again, they hash differently.
    pub fn forget_known(&self) -> Result<()> {
        match fs::remove_dir_all(self.known_dir()) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => sync_dir(&self.path("")),
        }
    }
}
