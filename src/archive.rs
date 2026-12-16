//! Commands on the encrypted archive.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use clap::Args;
use image::ImageEncoder;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use wayrecall_core::account::Account;
use wayrecall_core::manifest::Entry;
use wayrecall_core::pack::Level;
use wayrecall_core::settings::{AudioSource, Codec, Settings};
use wayrecall_core::speech;
use wayrecall_core::store::{Found, NewStore, Problem, Reader, Recorder, Store};
use wayrecall_index::{Hit, Index};
use wayrecall_view::printable;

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
    #[arg(long, conflicts_with = "key")]
    recovery: bool,
    /// Unlock with a security key (FIDO2) and its PIN instead of the
    /// passphrase; see `wayrecall key`.
    #[arg(long)]
    key: bool,
}

impl Unlock {
    pub fn account(&self, store: &Store) -> Result<Account> {
        let sealed = store.sealed_account()?;
        if self.recovery {
            sealed.recover(&prompt::secret("Recovery key: ")?)
        } else if self.key {
            ensure!(
                !sealed.keys().is_empty(),
                "no security key opens this archive: add one with `wayrecall key add`"
            );
            let pin = prompt::secret("PIN of the security key: ")?;
            wayrecall_fido::unlock(&sealed, pin.trim_end_matches(['\r', '\n']), &mut || {
                eprintln!("Touch the security key.")
            })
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

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

/// What to change in the settings; only what is given.
#[derive(Args, Default)]
pub struct SettingsChange {
    /// Minutes after which what was recorded can be read: 1, 2, 5 or 10.
    #[arg(long, value_name = "MINUTES")]
    pub slot: Option<u64>,
    /// Screens to capture, by name (`wayrecall probe` lists them), or
    /// "all".
    #[arg(long, value_name = "NAMES", value_delimiter = ',')]
    pub screens: Vec<String>,
    /// Seconds between screenshots.
    #[arg(long, value_name = "SECONDS")]
    pub interval: Option<f64>,
    /// Read the text on the screen, to search it.
    #[arg(long, value_enum)]
    pub ocr: Option<OnOff>,
    /// How full pictures are stored: av1 (video, a fifth of the space) or
    /// jpeg (one picture each).
    #[arg(long, value_name = "CODEC")]
    pub codec: Option<String>,
    /// JPEG quality, 1 to 100.
    #[arg(long)]
    pub quality: Option<u8>,
    /// Audio to record: mic, system, both, or "none". Other people are
    /// recorded too.
    #[arg(long, value_name = "SOURCES", value_delimiter = ',')]
    pub audio: Vec<String>,
    /// Write down what is said.
    #[arg(long, value_enum)]
    pub transcription: Option<OnOff>,
    /// Minutes offered to pause recording, in the tray and the app.
    #[arg(long, value_name = "MINUTES", value_delimiter = ',')]
    pub pause_minutes: Vec<u32>,
    /// Minutes offered to forget.
    #[arg(long, value_name = "MINUTES", value_delimiter = ',')]
    pub forget_minutes: Vec<u32>,
}

impl SettingsChange {
    fn any(&self) -> bool {
        self.slot.is_some()
            || !self.screens.is_empty()
            || self.interval.is_some()
            || self.ocr.is_some()
            || self.codec.is_some()
            || self.quality.is_some()
            || !self.audio.is_empty()
            || self.transcription.is_some()
            || !self.pause_minutes.is_empty()
            || !self.forget_minutes.is_empty()
    }

    /// Changes them; checked when written.
    pub fn apply(&self, settings: &mut Settings) -> Result<()> {
        if let Some(minutes) = self.slot {
            settings.slot_minutes = minutes;
        }
        if !self.screens.is_empty() {
            let all = self.screens.iter().any(|s| s == "all");
            ensure!(!all || self.screens.len() == 1, "either all, or some names");
            settings.screens = if all {
                Vec::new()
            } else {
                self.screens.clone()
            };
        }
        if let Some(seconds) = self.interval {
            settings.interval_seconds = seconds;
        }
        if let Some(ocr) = self.ocr {
            settings.ocr = ocr == OnOff::On;
        }
        if let Some(codec) = &self.codec {
            settings.codec = match codec.as_str() {
                "av1" => Codec::Av1,
                "jpeg" => Codec::Jpeg,
                _ => bail!("{codec}: the codecs are av1 and jpeg"),
            };
        }
        if let Some(quality) = self.quality {
            settings.quality = quality;
        }
        if !self.audio.is_empty() {
            let none = self.audio.iter().any(|s| s == "none");
            ensure!(
                !none || self.audio.len() == 1,
                "either none, or some sources"
            );
            settings.audio = Vec::new();
            for name in self.audio.iter().filter(|_| !none) {
                settings.audio.push(match name.as_str() {
                    "mic" => AudioSource::Mic,
                    "system" => AudioSource::System,
                    _ => bail!("{name}: the sources are mic and system"),
                });
            }
        }
        if let Some(transcription) = self.transcription {
            settings.transcription = transcription == OnOff::On;
        }
        if !self.pause_minutes.is_empty() {
            settings.pause_minutes = self.pause_minutes.clone();
        }
        if !self.forget_minutes.is_empty() {
            settings.forget_minutes = self.forget_minutes.clone();
        }
        Ok(())
    }
}

pub fn settings(location: &Location, change: &SettingsChange) -> Result<()> {
    let store = location.open()?;
    let mut settings = store.settings()?;
    if change.any() {
        change.apply(&mut settings)?;
        // One that is not connected now may be later.
        if let Ok(globals) = crate::capture::wayland::probe() {
            for name in &settings.screens {
                if !globals.outputs.iter().any(|o| o.name == *name) {
                    eprintln!("{name} is not connected now");
                }
            }
        }
        store.set_settings(&settings)?;
    }
    let on = |b| if b { "on" } else { "off" };
    println!("slot: {} minutes", settings.slot_minutes);
    if settings.screens.is_empty() {
        println!("screens: all");
    } else {
        println!("screens: {}", settings.screens.join(", "));
    }
    println!("interval: {} seconds", settings.interval_seconds);
    println!("ocr: {}", on(settings.ocr));
    println!("codec: {}", settings.codec.name());
    println!("quality: {}", settings.quality);
    let audio: Vec<_> = settings
        .audio
        .iter()
        .map(|s| crate::audio::Source::from(*s).option())
        .collect();
    if audio.is_empty() {
        println!("audio: none");
    } else {
        println!("audio: {}", audio.join(","));
    }
    println!("transcription: {}", on(settings.transcription));
    let minutes = |m: &[u32]| m.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    println!("pause minutes: {}", minutes(&settings.pause_minutes));
    println!("forget minutes: {}", minutes(&settings.forget_minutes));
    if change.any() {
        println!("a running recorder uses them from its next start");
    }
    Ok(())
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
pub(crate) fn parse_when(text: &str) -> Result<(Timestamp, Timestamp)> {
    let zone = TimeZone::system();
    // A date with a time would be taken as a date, without the time.
    let day = text.trim().len() <= "2026-12-01".len();
    if let Some(day) = day.then(|| text.trim().parse::<Date>().ok()).flatten() {
        let start = day.to_zoned(zone.clone())?;
        let end = day.tomorrow()?.to_zoned(zone)?;
        return Ok((start.timestamp(), end.timestamp()));
    }
    let at = text
        .trim()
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

pub(crate) fn local(unix_ms: u64) -> Result<jiff::Zoned> {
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
            "  {}: {:.1} MiB being recorded, last write {}; readable when its time slot is over",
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
        let reader = wayrecall_storage::reader(&store, &account)?;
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
    let reader = wayrecall_storage::reader(&store, &account)?;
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
        eprintln!("what is being recorded is not shown yet");
    }
    report(&problems);
    ensure!(problems.is_empty(), "{} unreadable packs", problems.len());
    Ok(())
}

#[derive(Args)]
pub struct Search {
    /// Words that were on the screen together; "quoted" ones in that order.
    /// Each matches from its beginning, whatever the accents.
    #[arg(required = true)]
    words: Vec<String>,
    /// Newest moments to show.
    #[arg(long, default_value_t = 20)]
    limit: usize,
    /// Local day or time to search from; everything by default.
    #[arg(long)]
    from: Option<String>,
    /// Up to this time, or to the end of this day.
    #[arg(long)]
    to: Option<String>,
    /// Also save the picture or the sound of each moment here, as plain files.
    #[arg(long, value_name = "DIR")]
    export: Option<PathBuf>,
    /// Show passwords, keys and the like found in the text as [password],
    /// [token]..., as an MCP client would see them: see `wayrecall redact`.
    /// The words searched for still find them.
    #[arg(long)]
    redact: bool,
}

/// The words as typed: the shell took the quotes of "two words".
pub(crate) fn query(words: &[String]) -> String {
    words
        .iter()
        .map(|w| {
            if w.contains(char::is_whitespace) && !w.contains('"') {
                format!("\"{w}\"")
            } else {
                w.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn search(location: &Location, unlock: &Unlock, search: &Search) -> Result<()> {
    let from = match &search.from {
        Some(text) => u64::try_from(parse_when(text)?.0.as_millisecond())?,
        None => 0,
    };
    let to = match &search.to {
        Some(text) => u64::try_from(parse_when(text)?.1.as_millisecond())?,
        None => u64::MAX,
    };
    let store = location.open()?;
    let account = unlock.account(&store)?;
    let reader = wayrecall_storage::reader(&store, &account)?;
    let key = account.index_key()?;
    let mut index = Index::open(&store.index_path(), &key)?;
    let since = store.retention()?.start(Level::Text, crate::now_ms()?);
    index.expire(since)?;
    let (_, problems) = index.update(&reader, since)?;
    let hits = index.search(&query(&search.words), from, to, search.limit)?;
    let redactor = match search.redact {
        true => Some(crate::redaction::redactor(&store, &account, &index)?),
        false => None,
    };
    let shown = |text: &str| match &redactor {
        Some(r) => r.redact(text),
        None => text.to_owned(),
    };
    for hit in &hits {
        let (first, last) = (local(hit.first)?, local(hit.last)?);
        let until = match (hit.first == hit.last, first.date() == last.date()) {
            (true, _) => String::new(),
            (_, true) => format!(" - {}", last.strftime("%T")),
            _ => format!(" - {}", last.strftime("%F %T")),
        };
        println!(
            "{}{until}  {}",
            first.strftime("%F %T"),
            printable(&shown(&hit.source))
        );
        for line in &hit.lines {
            println!("    {}", printable(&shown(line)));
        }
    }
    eprintln!("{} moments", hits.len());
    if !store.open_packs()?.is_empty() {
        eprintln!("what is being recorded is not searched yet");
    }
    if let Some(out) = &search.export {
        export_hits(&reader, &hits, out)?;
    }
    report(&problems);
    ensure!(problems.is_empty(), "{} unreadable packs", problems.len());
    Ok(())
}

/// A reduced picture may be up to this much older than the moment.
const THIN_MARGIN_MS: u64 = 10 * 60 * 1000;

fn export_hits(reader: &Reader, hits: &[Hit], out: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(out)?;
    let mut saved = 0;
    for hit in hits {
        let (found, _) = reader.find(hit.first.saturating_sub(THIN_MARGIN_MS), hit.last + 1);
        let on_screen = |level| {
            found.iter().filter(move |f| {
                f.entry.level == level
                    && f.info.source == hit.source
                    && f.entry.device.to_string() == hit.device
            })
        };
        // The full picture the text was read from, while it is kept; then
        // the reduced one closest to it.
        let picture = on_screen(Level::Full)
            .find(|f| f.info.unix_ms >= hit.first)
            .or_else(|| on_screen(Level::Thin).find(|f| f.info.unix_ms >= hit.first))
            .or_else(|| on_screen(Level::Thin).next_back());
        let mut wanted: Vec<&Found> = picture.into_iter().collect();
        // Of what was heard, every piece it is in.
        wanted.extend(on_screen(Level::Audio).filter(|f| {
            f.info.unix_ms + wayrecall_audio::LONGEST_MS > hit.first && f.info.unix_ms <= hit.last
        }));
        if wanted.is_empty() {
            eprintln!(
                "{}: no picture or sound any more",
                local(hit.first)?.strftime("%F %T")
            );
        }
        for f in wanted {
            if f.info.media == wayrecall_view::video::MEDIA {
                let mut problems = Vec::new();
                saved += export_video(reader, std::slice::from_ref(f), out, &mut problems)?;
                for p in problems {
                    eprintln!("{}: {}", local(hit.first)?.strftime("%F %T"), p.what);
                }
                continue;
            }
            match file_name(f).and_then(|name| Ok((name, reader.read(f)?))) {
                Ok((name, record)) => {
                    crate::write_private(out, &name, &record.data)?;
                    saved += 1;
                }
                Err(e) => eprintln!("{}: {e:#}", local(hit.first)?.strftime("%F %T")),
            }
        }
    }
    eprintln!(
        "{saved} files in {}, NOT encrypted: delete them when done",
        out.display()
    );
    Ok(())
}

pub fn export(location: &Location, unlock: &Unlock, period: &Period, out: &Path) -> Result<()> {
    let (from, to) = period.bounds()?;
    let store = location.open()?;
    let account = unlock.account(&store)?;
    let reader = wayrecall_storage::reader(&store, &account)?;
    let (mut found, mut problems) = reader.find(from, to);
    found.retain(|f| period.level.is_none_or(|l| f.entry.level == l));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(out)?;
    let mut saved = 0;
    let (video, found): (Vec<Found>, Vec<Found>) = found
        .into_iter()
        .partition(|f| f.info.media == wayrecall_view::video::MEDIA);
    saved += export_video(&reader, &video, out, &mut problems)?;
    for f in &found {
        match reader.read(f) {
            Ok(record) => {
                let data = match f.info.media.as_str() {
                    wayrecall_core::text::MEDIA => plain_text(&record.data),
                    speech::MEDIA => plain_speech(&record.data),
                    _ => Ok(record.data.to_vec()),
                };
                match data {
                    Ok(data) => {
                        crate::write_private(out, &file_name(f)?, &data)?;
                        saved += 1;
                    }
                    Err(e) => problems.push(Problem {
                        entry: f.entry.clone(),
                        what: format!("{e:#}"),
                    }),
                }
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

/// Each picture as PNG. Decoding starts at the key picture of its pack,
/// which may be before the period asked for.
fn export_video(
    reader: &Reader,
    video: &[Found],
    out: &Path,
    problems: &mut Vec<Problem>,
) -> Result<usize> {
    let mut saved = 0;
    let mut done: Vec<&Entry> = Vec::new();
    for f in video {
        if done.iter().any(|e| e.pack == f.entry.pack) {
            continue;
        }
        done.push(&f.entry);
        let records = match reader.read_pack(&f.entry) {
            Ok(records) => records,
            Err(e) => {
                problems.push(Problem {
                    entry: f.entry.clone(),
                    what: format!("{e:#}"),
                });
                continue;
            }
        };
        let mut failed = None;
        wayrecall_view::video::each_picture(&records, u32::MAX, |info, rgb| {
            let Some(wanted) = video.iter().find(|w| {
                w.entry.pack == f.entry.pack
                    && w.info.unix_ms == info.unix_ms
                    && w.info.source == info.source
            }) else {
                return;
            };
            let written = rgb.and_then(|rgb| {
                let mut png = Vec::new();
                image::codecs::png::PngEncoder::new(&mut png).write_image(
                    &rgb.data,
                    rgb.width,
                    rgb.height,
                    image::ExtendedColorType::Rgb8,
                )?;
                crate::write_private(out, &file_name(wanted)?, &png)
            });
            match written {
                Ok(()) => saved += 1,
                Err(e) => {
                    failed.get_or_insert_with(|| format!("{e:#}"));
                }
            }
        });
        if let Some(what) = failed {
            problems.push(Problem {
                entry: f.entry.clone(),
                what,
            });
        }
    }
    Ok(saved)
}

fn plain_text(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = String::new();
    for line in wayrecall_core::text::decode(data)? {
        out.push_str(&line.text);
        out.push('\n');
    }
    Ok(out.into_bytes())
}

fn plain_speech(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = String::new();
    for u in speech::decode(data)? {
        out.push_str(&format!(
            "{}  {}\n",
            local(u.unix_ms)?.strftime("%T"),
            printable(&u.text)
        ));
    }
    Ok(out.into_bytes())
}

fn file_name(f: &Found) -> Result<String> {
    let extension = match f.info.media.as_str() {
        "image/jpeg" => "jpg",
        wayrecall_view::video::MEDIA => "png",
        "text/plain" | wayrecall_core::text::MEDIA | speech::MEDIA => "txt",
        wayrecall_audio::MEDIA => "ogg",
        wayrecall_core::event::MEDIA => "json",
        _ => "bin",
    };
    Ok(format!(
        "{}-{}-{}.{extension}",
        local(f.info.unix_ms)?.strftime("%Y%m%d-%H%M%S%.3f%z"),
        crate::file_safe(&f.info.source),
        f.entry.level.name()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_times() {
        let (from, to) = parse_when("2026-12-01").unwrap();
        assert_eq!(to.as_second() - from.as_second(), 86_400);
        for text in [
            "2026-12-01T10:30",
            "2026-12-01 10:30",
            "2026-12-01T10:30:00",
        ] {
            let (at, end) = parse_when(text).unwrap();
            assert_eq!(at, end, "{text}");
            assert_eq!(at.as_second() - from.as_second(), 10 * 3600 + 30 * 60);
        }
        for text in ["", "yesterday", "2026-13-01", "10:30"] {
            assert!(parse_when(text).is_err(), "{text}");
        }
    }
}
