//! Commands on the encrypted archive.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use clap::Args;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use wayrecall_core::account::Account;
use wayrecall_core::manifest::Entry;
use wayrecall_core::pack::Level;
use wayrecall_core::store::{Found, NewStore, Problem, Reader, Recorder, Store};

use crate::prompt::{self, Terminal};

#[derive(Args)]
pub struct Location {
    /// Archive folder [default: $XDG_DATA_HOME/wayrecall]
    #[arg(long, global = true)]
    archive: Option<PathBuf>,
}

impl Location {
    pub fn path(&self) -> Result<PathBuf> {
        if let Some(path) = &self.archive {
            return Ok(std::path::absolute(path)?);
        }
        let base = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                .join(".local/share"),
        };
        Ok(base.join("wayrecall"))
    }

    pub fn open(&self) -> Result<Store> {
        Store::open(&self.path()?).context("create one with `wayrecall init`")
    }
}

#[derive(Args)]
pub struct Unlock {
    /// Unlock with the recovery key instead of the passphrase.
    #[arg(long)]
    recovery: bool,
}

impl Unlock {
    fn account(&self, store: &Store) -> Result<Account> {
        let sealed = store.sealed_account()?;
        if self.recovery {
            sealed.recover(&prompt::secret("Recovery key: ")?)
        } else {
            sealed.unlock(&prompt::secret("Passphrase: ")?)
        }
    }
}

#[derive(Args)]
pub struct RetentionChange {
    /// Days to keep full pictures, or "forever".
    #[arg(long, value_parser = days)]
    full: Option<Days>,
    /// Days to keep reduced pictures.
    #[arg(long, value_parser = days)]
    thin: Option<Days>,
    #[arg(long, value_parser = days)]
    audio: Option<Days>,
    #[arg(long, value_parser = days)]
    text: Option<Days>,
    /// Delete now what is past its time, instead of at the next recording.
    #[arg(long)]
    apply: bool,
}

#[derive(Clone, Copy)]
struct Days(Option<u32>);

fn days(text: &str) -> Result<Days> {
    if text == "forever" {
        return Ok(Days(None));
    }
    let days = text.parse().context("a number of days, or \"forever\"")?;
    ensure!(days > 0, "keep at least one day");
    Ok(Days(Some(days)))
}

pub fn retention(location: &Location, change: &RetentionChange) -> Result<()> {
    let store = location.open()?;
    let mut retention = store.retention()?;
    let changes = [
        (Level::Full, change.full),
        (Level::Thin, change.thin),
        (Level::Audio, change.audio),
        (Level::Text, change.text),
    ];
    for (level, days) in changes {
        if let Some(Days(days)) = days {
            retention.set(level, days)?;
        }
    }
    if changes.iter().any(|(_, days)| days.is_some()) {
        store.set_retention(&retention)?;
    }
    for level in Level::ALL {
        match retention.days(level) {
            Some(days) => println!("{}: {days} days", level.name()),
            None => println!("{}: forever", level.name()),
        }
    }
    let now = crate::now_ms()?;
    if change.apply {
        let (mut recorder, notes) =
            Recorder::open(store).context("a running recorder applies it by itself")?;
        for note in notes {
            eprintln!("{note}");
        }
        let old = recorder.expire(now)?;
        recorder.finish()?;
        println!("{} packs deleted, {}", old.len(), mib(&old));
    } else {
        let old = store.to_expire(&retention, now)?;
        if !old.is_empty() {
            println!(
                "{} packs past their time, {}: deleted at the next recording, or with --apply",
                old.len(),
                mib(&old)
            );
        }
    }
    Ok(())
}

fn mib(entries: &[Entry]) -> String {
    let bytes: u64 = entries.iter().map(|e| e.len).sum();
    format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
}

#[derive(Args)]
pub struct Period {
    /// Local day (YYYY-MM-DD) or time (YYYY-MM-DDTHH:MM); today by default.
    #[arg(long)]
    from: Option<String>,
    /// Up to this time, or to the end of this day. Without it: the whole day
    /// of --from, or until now if that is a time.
    #[arg(long)]
    to: Option<String>,
    /// Only this level: full, thin, audio or text.
    #[arg(long, value_parser = level)]
    level: Option<Level>,
}

fn level(text: &str) -> Result<Level> {
    Level::ALL
        .into_iter()
        .find(|l| l.name() == text)
        .context("one of: full, thin, audio, text")
}

/// Start and end of what the text means: a whole day, or an instant.
fn parse_when(text: &str) -> Result<(Timestamp, Timestamp)> {
    let zone = TimeZone::system();
    if let Ok(day) = text.parse::<Date>() {
        let start = day.to_zoned(zone.clone())?;
        let end = day.tomorrow()?.to_zoned(zone)?;
        return Ok((start.timestamp(), end.timestamp()));
    }
    let at = text
        .replace(' ', "T")
        .parse::<DateTime>()
        .with_context(|| format!("not a day or time: {text}"))?
        .to_zoned(zone)?
        .timestamp();
    Ok((at, at))
}

impl Period {
    fn bounds(&self) -> Result<(u64, u64)> {
        let today = jiff::Zoned::now().date().to_string();
        let (from, from_end) = parse_when(self.from.as_deref().unwrap_or(&today))?;
        let to = match &self.to {
            Some(to) => parse_when(to)?.1,
            // A single day, or everything since an instant.
            None if from != from_end => from_end,
            None => Timestamp::now() + 1.second(),
        };
        ensure!(from < to, "the period is empty");
        Ok((
            u64::try_from(from.as_millisecond())?,
            u64::try_from(to.as_millisecond())?,
        ))
    }
}

fn local(unix_ms: u64) -> Result<jiff::Zoned> {
    Ok(Timestamp::from_millisecond(i64::try_from(unix_ms)?)?.to_zoned(TimeZone::system()))
}

pub fn init(location: &Location) -> Result<()> {
    let path = location.path()?;
    ensure!(!path.exists(), "{} already exists", path.display());
    let mut terminal = Terminal::open()?;
    let new = NewStore::create(&path)?;
    terminal.show(&format!(
        "\nWrite these down, on paper or in a password manager. They are shown only now.\n\
         Without both, the archive cannot be read by anyone, ever.\n\n\
         Passphrase:   {}\n\
         Recovery key: {}\n\n",
        *new.credentials.passphrase, *new.credentials.recovery
    ))?;
    confirm(&mut terminal, |typed| new.passphrase_works(typed))?;
    new.commit()?;
    println!("archive created in {}", path.display());
    Ok(())
}

fn confirm(terminal: &mut Terminal, works: impl Fn(&str) -> bool) -> Result<()> {
    for _ in 0..3 {
        let typed = terminal.ask_secret("Type the passphrase to confirm you have it: ")?;
        if works(&typed) {
            return terminal.clear();
        }
        terminal.show("That is not it.\n")?;
    }
    bail!("not confirmed, nothing was changed")
}

pub fn change_passphrase(location: &Location, unlock: &Unlock) -> Result<()> {
    let store = location.open()?;
    let account = unlock.account(&store)?;
    let mut terminal = Terminal::open()?;
    let new = store.change_passphrase(&account)?;
    terminal.show(&format!("\nNew passphrase: {}\n\n", *new.passphrase))?;
    confirm(&mut terminal, |typed| new.works(typed))?;
    new.commit()?;
    println!("passphrase changed; copies of the old account file still open with the old one");
    Ok(())
}

pub fn status(location: &Location) -> Result<()> {
    let path = location.path()?;
    let store = location.open()?;
    println!("archive: {}", path.display());
    let expired = store.expired()?;
    for device in store.devices()? {
        let entries = store.entries(&device)?;
        println!("device {}", device.id);
        for level in Level::ALL {
            let (kept, gone): (Vec<Entry>, Vec<Entry>) = entries
                .iter()
                .filter(|e| e.level == level)
                .cloned()
                .partition(|e| !expired.covers(e));
            if !kept.is_empty() || !gone.is_empty() {
                println!(
                    "  {}: {} packs, {}; {} expired",
                    level.name(),
                    kept.len(),
                    mib(&kept),
                    gone.len()
                );
            }
        }
        if let (Some(first), Some(last)) = (
            entries.iter().map(|e| &e.day).min(),
            entries.iter().map(|e| &e.day).max(),
        ) {
            println!("  from {first} to {last} (UTC days)");
        }
    }
    status_open(&store)
}

/// Says what cannot be seen yet.
fn status_open(store: &Store) -> Result<()> {
    for (level, size, written) in store.open_packs()? {
        println!(
            "  {}: {:.1} MiB being recorded, last write {}; readable when its 10 minutes are over",
            level.name(),
            size as f64 / 1_048_576.0,
            jiff::Zoned::try_from(written)?.strftime("%T")
        );
    }
    Ok(())
}

fn report(problems: &[Problem]) {
    for p in problems {
        eprintln!("pack {} of {}: {}", p.entry.pack, p.entry.day, p.what);
    }
}

pub fn verify(location: &Location, unlock: &Unlock, deep: bool) -> Result<()> {
    let store = location.open()?;
    let problems = if deep {
        let account = unlock.account(&store)?;
        let reader = Reader::unlock(&store, &account)?;
        let (good, problems) = reader.verify();
        println!("{good} records decrypted and checked");
        problems
    } else {
        store.verify()?
    };
    report(&problems);
    ensure!(problems.is_empty(), "{} damaged packs", problems.len());
    println!("no damage found");
    Ok(())
}

pub fn list(location: &Location, unlock: &Unlock, period: &Period) -> Result<()> {
    let (from, to) = period.bounds()?;
    let store = location.open()?;
    let account = unlock.account(&store)?;
    let reader = Reader::unlock(&store, &account)?;
    let (mut found, problems) = reader.find(from, to);
    found.retain(|f| period.level.is_none_or(|l| f.entry.level == l));
    for f in &found {
        println!(
            "{}  {}  {}  {}  {}",
            local(f.info.unix_ms)?.strftime("%F %T%.3f"),
            f.entry.level.name(),
            f.info.source,
            f.info.media,
            f.size().map_or("?".into(), |s| format!("{} KiB", s / 1024))
        );
    }
    eprintln!("{} records", found.len());
    if !store.open_packs()?.is_empty() {
        eprintln!("the 10 minutes being recorded are not shown yet");
    }
    report(&problems);
    ensure!(problems.is_empty(), "{} unreadable packs", problems.len());
    Ok(())
}

pub fn export(location: &Location, unlock: &Unlock, period: &Period, out: &Path) -> Result<()> {
    let (from, to) = period.bounds()?;
    let store = location.open()?;
    let account = unlock.account(&store)?;
    let reader = Reader::unlock(&store, &account)?;
    let (mut found, mut problems) = reader.find(from, to);
    found.retain(|f| period.level.is_none_or(|l| f.entry.level == l));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(out)?;
    let mut saved = 0;
    for f in &found {
        match reader.read(f) {
            Ok(record) => {
                crate::write_private(out, &file_name(f)?, &record.data)?;
                saved += 1;
            }
            Err(e) => problems.push(Problem {
                entry: f.entry.clone(),
                what: format!("{e:#}"),
            }),
        }
    }
    eprintln!(
        "{saved} files in {}, NOT encrypted: delete them when done",
        out.display()
    );
    report(&problems);
    ensure!(
        problems.is_empty(),
        "{} unreadable packs or records",
        problems.len()
    );
    Ok(())
}

fn file_name(f: &Found) -> Result<String> {
    let extension = match f.info.media.as_str() {
        "image/jpeg" => "jpg",
        "text/plain" => "txt",
        _ => "bin",
    };
    Ok(format!(
        "{}-{}-{}.{extension}",
        local(f.info.unix_ms)?.strftime("%Y%m%d-%H%M%S%.3f%z"),
        crate::file_safe(&f.info.source),
        f.entry.level.name()
    ))
}
