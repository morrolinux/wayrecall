//! Encrypted full-text index. It holds nothing that is not in the archive,
//! and can be deleted and built again at any time.
//!
//! The same line stays on a screen for a long time, so it is stored once,
//! with the spans of time in which it was seen.

mod query;

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use wayrecall_core::store::{Problem, Reader};
use wayrecall_core::Id;
use wayrecall_core::{speech, text};
use zeroize::Zeroizing;

pub use query::{Hit, Span};

const FORMAT: i64 = 1;
/// A recorder saves at least every 5 minutes: a longer silence is a pause, and
/// what was on screen before it is not known to have stayed.
const GAP_MS: u64 = 6 * 60 * 1000;

pub struct Index {
    db: Connection,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Update {
    pub packs: usize,
    pub pages: usize,
}

impl Index {
    /// Opens the index, or starts a new one if there is none, the key is
    /// another one or it is damaged.
    pub fn open(path: &Path, key: &[u8; 32]) -> Result<Self> {
        let dir = path.parent().context("no parent directory")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        if let Ok(index) = Self::connect(path, key) {
            return Ok(index);
        }
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            match fs::remove_file(&name) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Self::connect(path, key)
    }

    fn connect(path: &Path, key: &[u8; 32]) -> Result<Self> {
        // SQLite would create it with the default permissions.
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        let db = Connection::open(path)?;
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let hex = Zeroizing::new(hex);
        let pragma = Zeroizing::new(format!("PRAGMA key = \"x'{}'\";", *hex));
        // A wrong key is dealt with here, not a reason to print.
        db.execute_batch("PRAGMA cipher_log_level = NONE;")?;
        db.execute_batch(&pragma)?;
        db.execute_batch(
            "PRAGMA temp_store = MEMORY;
             PRAGMA secure_delete = ON;
             PRAGMA foreign_keys = ON;",
        )?;
        // Fails with the wrong key.
        let format: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let mut index = Self { db };
        match format {
            FORMAT => {}
            0 => index.create()?,
            other => anyhow::bail!("index format {other}"),
        }
        Ok(index)
    }

    fn create(&mut self) -> Result<()> {
        let cipher: Option<String> = self
            .db
            .query_row("PRAGMA cipher_version", [], |r| r.get(0))
            .optional()?;
        cipher.context("SQLite without encryption")?;
        let tx = self.db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE packs (id TEXT PRIMARY KEY, day TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE screens (
                 id INTEGER PRIMARY KEY,
                 device TEXT NOT NULL,
                 source TEXT NOT NULL,
                 last INTEGER NOT NULL,
                 UNIQUE (device, source));
             CREATE TABLE lines (id INTEGER PRIMARY KEY, text TEXT NOT NULL UNIQUE);
             CREATE TABLE spans (
                 id INTEGER PRIMARY KEY,
                 line INTEGER NOT NULL REFERENCES lines,
                 screen INTEGER NOT NULL REFERENCES screens,
                 first INTEGER NOT NULL,
                 last INTEGER NOT NULL);
             CREATE INDEX spans_by_line ON spans (line);
             CREATE INDEX spans_by_time ON spans (screen, last);
             CREATE INDEX spans_by_end ON spans (last);
             CREATE VIRTUAL TABLE words USING fts5(
                 text, content = 'lines', content_rowid = 'id',
                 tokenize = 'unicode61 remove_diacritics 2', prefix = '2 3');
             INSERT INTO words (words, rank) VALUES ('secure-delete', 1);",
        )?;
        tx.pragma_update(None, "user_version", FORMAT)?;
        tx.commit()?;
        Ok(())
    }

    /// Adds what is new in the archive. `since` is the retention: older packs
    /// are not worth adding.
    /// What was forgotten goes first.
    pub fn update(&mut self, reader: &Reader, since: u64) -> Result<(Update, Vec<Problem>)> {
        self.forget(&reader.forgotten()?)?;
        let (mut update, mut problems) = (Update::default(), Vec::new());
        let first_day = wayrecall_core::time::day(since);
        let mut packs = reader.text_packs();
        packs.retain(|e| e.day >= first_day);
        for entry in packs {
            let id = entry.pack.to_string();
            let known: Option<i64> = self
                .db
                .query_row("SELECT 1 FROM packs WHERE id = ?1", [&id], |r| r.get(0))
                .optional()?;
            if known.is_some() {
                continue;
            }
            let pages = reader.read_pack(&entry).and_then(|records| {
                let mut pages = Vec::new();
                for r in &records {
                    let (source, unix_ms) = (r.info.source.clone(), r.info.unix_ms);
                    let content = match r.info.media.as_str() {
                        text::MEDIA => Content::Screen(
                            text::decode(&r.data)?.into_iter().map(|l| l.text).collect(),
                        ),
                        speech::MEDIA => Content::Speech(speech::decode(&r.data)?),
                        _ => continue,
                    };
                    pages.push(Page {
                        source,
                        unix_ms,
                        content,
                    });
                }
                Ok(pages)
            });
            match pages {
                Ok(pages) => {
                    self.add(&id, &entry.device, &entry.day, pages, &mut update)?;
                    update.packs += 1;
                }
                Err(e) => problems.push(Problem {
                    entry,
                    what: format!("{e:#}"),
                }),
            }
        }
        Ok((update, problems))
    }

    /// One pack, entirely or not at all.
    fn add(
        &mut self,
        pack: &str,
        device: &Id,
        day: &str,
        mut pages: Vec<Page>,
        update: &mut Update,
    ) -> Result<()> {
        pages.sort_by_key(|p| p.unix_ms);
        let tx = self.db.transaction()?;
        let mut screens: HashMap<String, Screen> = HashMap::new();
        for page in &pages {
            let screen = match screens.get_mut(&page.source) {
                Some(screen) => screen,
                None => screens.entry(page.source.clone()).or_insert(Screen::load(
                    &tx,
                    device,
                    &page.source,
                )?),
            };
            match &page.content {
                Content::Screen(lines) => screen.add(&tx, page.unix_ms, lines)?,
                Content::Speech(said) => screen.hear(&tx, said)?,
            }
            update.pages += 1;
        }
        tx.execute("INSERT INTO packs VALUES (?1, ?2)", params![pack, day])?;
        tx.commit()?;
        Ok(())
    }

    /// Forgets what was last seen before that time.
    pub fn expire(&mut self, before: u64) -> Result<()> {
        let before = i64::try_from(before)?;
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM spans WHERE last < ?1", [before])?;
        tx.execute("UPDATE spans SET first = ?1 WHERE first < ?1", [before])?;
        drop_unseen(&tx)?;
        let day = wayrecall_core::time::day(u64::try_from(before)?);
        tx.execute("DELETE FROM packs WHERE day < ?1", [day])?;
        tx.commit()?;
        Ok(())
    }

    /// Drops what was seen within these times, from and to included: what
    /// was seen also before or after stays, for that time only. Doing it
    /// again changes nothing.
    pub fn forget(&mut self, spans: &[[u64; 2]]) -> Result<()> {
        let tx = self.db.transaction()?;
        for [from, to] in spans {
            let (from, to) = (i64::try_from(*from)?, i64::try_from(*to)?);
            // Seen before and after: two spans.
            tx.execute(
                "INSERT INTO spans (line, screen, first, last)
                 SELECT line, screen, ?2 + 1, last FROM spans WHERE first < ?1 AND last > ?2",
                [from, to],
            )?;
            tx.execute(
                "UPDATE spans SET last = ?1 - 1 WHERE first < ?1 AND last >= ?1",
                [from],
            )?;
            tx.execute(
                "UPDATE spans SET first = ?2 + 1 WHERE first >= ?1 AND first <= ?2 AND last > ?2",
                [from, to],
            )?;
            tx.execute(
                "DELETE FROM spans WHERE first >= ?1 AND last <= ?2",
                [from, to],
            )?;
        }
        drop_unseen(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Moments when every word was on the same screen, newest first. Words
    /// match from their beginning, whatever the accents; "quoted words" match
    /// in that order.
    /// The last lines read or heard, each once, at most `limit`: to learn
    /// what is usual on this screen.
    pub fn recent_lines(&self, limit: usize) -> Result<Vec<String>> {
        let mut statement = self
            .db
            .prepare("SELECT text FROM lines ORDER BY id DESC LIMIT ?1")?;
        let lines = statement
            .query_map([i64::try_from(limit)?], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(lines)
    }

    pub fn search(&self, words: &str, from: u64, to: u64, limit: usize) -> Result<Vec<Hit>> {
        query::search(&self.db, words, from, to, limit)
    }

    /// For each of the words, when and where it was.
    pub fn spans(&self, words: &str, from: u64, to: u64) -> Result<Vec<Vec<Span>>> {
        query::spans(&self.db, words, from, to)
    }
}

struct Page {
    source: String,
    unix_ms: u64,
    content: Content,
}

enum Content {
    /// Lines that stay until the next page.
    Screen(Vec<String>),
    /// Each with its own time.
    Speech(Vec<speech::Utterance>),
}

/// What is on a screen while a pack is added.
struct Screen {
    id: i64,
    last: u64,
    /// Line to span, of those still showing.
    showing: HashMap<i64, i64>,
}

impl Screen {
    fn load(tx: &Transaction, device: &Id, source: &str) -> Result<Self> {
        let device = device.to_string();
        tx.execute(
            "INSERT OR IGNORE INTO screens (device, source, last) VALUES (?1, ?2, 0)",
            params![device, source],
        )?;
        let (id, last): (i64, i64) = tx.query_row(
            "SELECT id, last FROM screens WHERE device = ?1 AND source = ?2",
            params![device, source],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut showing = HashMap::new();
        let mut statement =
            tx.prepare("SELECT line, id FROM spans WHERE screen = ?1 AND last = ?2")?;
        let mut rows = statement.query(params![id, last])?;
        while let Some(row) = rows.next()? {
            showing.insert(row.get(0)?, row.get(1)?);
        }
        Ok(Self {
            id,
            last: u64::try_from(last)?,
            showing,
        })
    }

    /// On an audio track, what is said is not there any more afterwards.
    fn hear(&self, tx: &Transaction, said: &[speech::Utterance]) -> Result<()> {
        for u in said {
            let first = i64::try_from(u.unix_ms)?;
            let last = first.saturating_add(i64::from(u.ms));
            tx.prepare_cached(
                "INSERT INTO spans (line, screen, first, last) VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![line_id(tx, &u.text)?, self.id, first, last])?;
        }
        Ok(())
    }

    fn add(&mut self, tx: &Transaction, unix_ms: u64, lines: &[String]) -> Result<()> {
        let now = i64::try_from(unix_ms)?;
        // A pack that arrives late does not continue anything.
        let late = unix_ms <= self.last;
        if !late && unix_ms - self.last > GAP_MS {
            self.showing.clear();
        }
        let mut showing = HashMap::new();
        for text in lines {
            let line = line_id(tx, text)?;
            if showing.contains_key(&line) {
                continue;
            }
            let span = match self.showing.get(&line).filter(|_| !late) {
                Some(span) => {
                    tx.prepare_cached("UPDATE spans SET last = ?2 WHERE id = ?1")?
                        .execute(params![span, now])?;
                    *span
                }
                None => {
                    tx.prepare_cached(
                        "INSERT INTO spans (line, screen, first, last) VALUES (?1, ?2, ?3, ?3)",
                    )?
                    .execute(params![line, self.id, now])?;
                    tx.last_insert_rowid()
                }
            };
            showing.insert(line, span);
        }
        if !late {
            self.showing = showing;
            self.last = unix_ms;
            tx.execute(
                "UPDATE screens SET last = ?2 WHERE id = ?1",
                params![self.id, now],
            )?;
        }
        Ok(())
    }
}

fn line_id(tx: &Transaction, text: &str) -> Result<i64> {
    let known: Option<i64> = tx
        .prepare_cached("SELECT id FROM lines WHERE text = ?1")?
        .query_row([text], |r| r.get(0))
        .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    tx.prepare_cached("INSERT INTO lines (text) VALUES (?1)")?
        .execute([text])?;
    let id = tx.last_insert_rowid();
    tx.prepare_cached("INSERT INTO words (rowid, text) VALUES (?1, ?2)")?
        .execute(params![id, text])?;
    Ok(id)
}

/// Lines no span refers to any more, out of the full-text index too.
fn drop_unseen(tx: &Transaction) -> Result<()> {
    let mut gone = tx.prepare(
        "SELECT id, text FROM lines
         WHERE NOT EXISTS (SELECT 1 FROM spans WHERE line = lines.id)",
    )?;
    let mut rows = gone.query([])?;
    let mut forgotten = Vec::new();
    while let Some(row) = rows.next()? {
        forgotten.push((row.get::<_, i64>(0)?, row.get::<_, String>(1)?));
    }
    for (id, text) in forgotten {
        tx.execute(
            "INSERT INTO words (words, rowid, text) VALUES ('delete', ?1, ?2)",
            params![id, text],
        )?;
        tx.execute("DELETE FROM lines WHERE id = ?1", [id])?;
    }
    Ok(())
}
