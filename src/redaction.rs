//! The `redact` command: passwords to recognise on screen, and how much each
//! way of finding secrets finds in what was read.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, IsTerminal};
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use clap::Subcommand;
use wayrecall_core::account::Account;
use wayrecall_core::known::{fold, MIN_CHARS};
use wayrecall_core::pack::Level;
use wayrecall_core::store::Store;
use wayrecall_index::Index;
use wayrecall_redact::{Model, Redactor};
use zeroize::Zeroizing;

use crate::archive::{Location, Unlock};
use crate::prompt;

/// Lines the model of unusual words is made from: the last read.
const TRAINING_LINES: usize = 300_000;
/// Lines looked at for `stats`.
const SAMPLE_LINES: usize = 100_000;

#[derive(Subcommand)]
pub enum Action {
    /// Give a password to hide wherever it is read on screen. Asked without
    /// showing it; kept only as a keyed hash, encrypted to the account. Needs
    /// no passphrase.
    Add {
        /// Read one password a line from stdin instead.
        #[arg(long)]
        stdin: bool,
    },
    /// Give the passwords of a CSV export of a password manager (KeePassXC,
    /// Bitwarden, Firefox, Chrome...): those of the column named password.
    /// Delete the export when done.
    Import {
        file: PathBuf,
        /// The column with the passwords, if not "password" or
        /// "login_password".
        #[arg(long)]
        column: Option<String>,
    },
    /// Forget one password given.
    Remove {
        #[command(flatten)]
        unlock: Unlock,
    },
    /// Forget every password given.
    Forget,
    /// How many passwords were given, and which ways of finding secrets are
    /// on.
    Status,
    /// How much each way finds in the text read so far, every 1000 lines:
    /// to choose the thresholds. Shows counts, nothing that was read.
    Stats {
        #[command(flatten)]
        unlock: Unlock,
    },
}

pub fn run(action: &Action, location: &Location) -> Result<()> {
    let store = location.open()?;
    match action {
        Action::Add { stdin } => add(&store, *stdin),
        Action::Import { file, column } => import(&store, file, column.as_deref()),
        Action::Remove { unlock } => {
            let account = unlock.account(&store)?;
            let password = prompt::secret("Password to forget: ")?;
            let removed = store.remove_known(&account, password.trim_end_matches(['\r', '\n']))?;
            ensure!(removed > 0, "that password was not given");
            println!("forgotten; {} left", store.known_count()?);
            Ok(())
        }
        Action::Forget => {
            store.forget_known()?;
            println!("every password given is forgotten");
            Ok(())
        }
        Action::Status => status(&store),
        Action::Stats { unlock } => stats(&store, unlock),
    }
}

fn add(store: &Store, stdin: bool) -> Result<()> {
    let account = store.sealed_account()?.public;
    if stdin {
        let (mut given, mut short) = (0, 0);
        for line in std::io::stdin().lock().lines() {
            let line = Zeroizing::new(line?);
            match fold(&line).len() {
                0 => {}
                n if n < MIN_CHARS => short += 1,
                _ => {
                    store.add_known(&account, &line)?;
                    given += 1;
                }
            }
        }
        return report(store, given, short);
    }
    ensure!(
        std::io::stdin().is_terminal(),
        "no terminal to ask in: use --stdin"
    );
    let password = prompt::secret("Password to hide: ")?;
    let again = prompt::secret("Again: ")?;
    ensure!(*password == *again, "the two are not the same");
    store.add_known(&account, &password)?;
    report(store, 1, 0)
}

fn report(store: &Store, given: usize, short: usize) -> Result<()> {
    println!("{given} given, {} in all", store.known_count()?);
    if short > 0 {
        println!("{short} shorter than {MIN_CHARS} characters left out: they are found everywhere");
    }
    Ok(())
}

fn import(store: &Store, file: &PathBuf, column: Option<&str>) -> Result<()> {
    let account = store.sealed_account()?.public;
    let text = Zeroizing::new(
        fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?,
    );
    let rows = csv(&text);
    let header = rows.first().context("an empty file")?;
    let wanted: Vec<String> = match column {
        Some(c) => vec![c.to_lowercase()],
        None => vec!["password".into(), "login_password".into()],
    };
    let at = header
        .iter()
        .position(|h| wanted.contains(&h.trim().to_lowercase()))
        .with_context(|| format!("no column named {}", wanted.join(" or ")))?;
    let (mut given, mut short) = (0, 0);
    for row in &rows[1..] {
        let Some(password) = row.get(at).filter(|p| !p.is_empty()) else {
            continue;
        };
        if fold(password).len() < MIN_CHARS {
            short += 1;
            continue;
        }
        store.add_known(&account, password)?;
        given += 1;
    }
    report(store, given, short)?;
    println!("delete {} now: it is not encrypted", file.display());
    Ok(())
}

/// Rows of a CSV file: fields between commas, in quotes if they hold
/// commas, quotes or line ends.
fn csv(text: &str) -> Vec<Vec<Zeroizing<String>>> {
    let mut rows = Vec::new();
    let (mut row, mut field) = (Vec::new(), Zeroizing::new(String::new()));
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', true) => quoted = false,
            ('"', false) if field.is_empty() => quoted = true,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\r', false) => {}
            ('\n', false) => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (c, _) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn status(store: &Store) -> Result<()> {
    let r = store.mcp()?.redaction;
    println!("passwords given: {}", store.known_count()?);
    let on = |b: bool| if b { "on" } else { "off" };
    for (name, enabled, more) in [
        ("private keys", r.private_keys, String::new()),
        ("tokens", r.tokens, String::new()),
        ("named values", r.named, String::new()),
        ("cards", r.cards, String::new()),
        ("IBANs", r.ibans, String::new()),
        ("archive keys", r.archive_keys, String::new()),
        (
            "random strings",
            r.random,
            format!(", from {} characters", r.random_chars),
        ),
        (
            "unusual words",
            r.unusual,
            format!(", from {} bits a character", r.unusual_bits),
        ),
        (
            "near labels",
            r.labels,
            format!(", from {} bits a character", r.label_bits),
        ),
        ("passwords given", r.known, String::new()),
    ] {
        println!(
            "{name}: {}{}",
            on(enabled),
            if enabled { more } else { String::new() }
        );
    }
    Ok(())
}

/// The redactor as set for MCP, with what it needs from the archive.
pub fn redactor(store: &Store, account: &Account, index: &Index) -> Result<Redactor> {
    let opts = store.mcp()?.redaction;
    let (learn, known) = (opts.unusual || opts.labels, opts.known);
    let mut redactor = Redactor::new(opts);
    if learn {
        let lines = index.recent_lines(TRAINING_LINES)?;
        let model = Model::train(lines.iter().map(String::as_str));
        if !model.ready() {
            eprintln!(
                "{} different words read so far: unusual words are looked for from {}",
                model.words(),
                wayrecall_redact::MIN_WORDS
            );
        }
        redactor = redactor.with_model(model);
    }
    if known {
        let known = store.known(account)?;
        if known.stale() > 0 {
            eprintln!(
                "{} passwords given with an older version are not recognised: \
                 run `wayrecall redact forget` and give them again",
                known.stale()
            );
        }
        redactor = redactor.with_known(known);
    }
    Ok(redactor)
}

fn stats(store: &Store, unlock: &Unlock) -> Result<()> {
    let account = unlock.account(store)?;
    let mut index = Index::open(&store.index_path(), &*account.index_key()?)?;
    // What was recorded since the last search counts too.
    let reader = wayrecall_storage::reader(store, &account)?;
    let since = store.retention()?.start(Level::Text, crate::now_ms()?);
    index.expire(since)?;
    index.update(&reader, since)?;
    let redactor = redactor(store, &account, &index)?;
    let lines = index.recent_lines(SAMPLE_LINES)?;
    ensure!(!lines.is_empty(), "nothing read yet");
    let per_k = |n: usize| n as f64 * 1000.0 / lines.len() as f64;
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for line in &lines {
        for found in redactor.find(line) {
            *kinds.entry(found.kind.name()).or_default() += 1;
        }
    }
    println!("{} lines, the last read", lines.len());
    println!("found every 1000 lines, as set now:");
    for (kind, n) in &kinds {
        println!("  {kind:<16} {:8.1}", per_k(*n));
    }
    if kinds.is_empty() {
        println!("  nothing");
    }
    if let Some(model) = redactor.model().filter(|m| m.ready()) {
        println!(
            "unusual words every 1000 lines, by threshold ({} words learned):",
            model.words()
        );
        let scores: Vec<f64> = lines
            .iter()
            .flat_map(|l| wayrecall_redact::candidates(l))
            .map(|w| model.surprise(w))
            .collect();
        for bits in [5.0, 5.5, 6.0, 6.5, 7.0, 8.0] {
            let n = scores.iter().filter(|&&s| s >= bits).count();
            println!("  from {bits:.1} bits {:8.1}", per_k(n));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_fields() {
        let text = "Title,Password\n\"a, b\",\"x\"\"y,z\"\nplain,p\r\nlast,\"multi\nline\"";
        let rows: Vec<Vec<String>> = csv(text)
            .into_iter()
            .map(|r| r.into_iter().map(|f| f.to_string()).collect())
            .collect();
        assert_eq!(
            rows,
            [
                vec!["Title", "Password"],
                vec!["a, b", "x\"y,z"],
                vec!["plain", "p"],
                vec!["last", "multi\nline"],
            ]
        );
    }
}
