//! The rules that need no training: key formats, names before values,
//! checksums, the archive's own keys and long random strings.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use wayrecall_core::mcp::Redaction;

use crate::{Found, Kind};

/// Which setting turns a rule on.
#[derive(Clone, Copy)]
enum Group {
    PrivateKeys,
    ArchiveKeys,
    Tokens,
    Named,
    Cards,
    Ibans,
}

impl Group {
    fn on(self, opts: &Redaction) -> bool {
        match self {
            Group::PrivateKeys => opts.private_keys,
            Group::ArchiveKeys => opts.archive_keys,
            Group::Tokens => opts.tokens,
            Group::Named => opts.named,
            Group::Cards => opts.cards,
            Group::Ibans => opts.ibans,
        }
    }
}

/// Where a pattern matches, the group named `s` is secret if there is one,
/// else the whole match; `check` may still refuse it.
struct Rule {
    re: Regex,
    kind: Kind,
    group: Group,
    check: fn(&str) -> bool,
}

fn always(_: &str) -> bool {
    true
}

fn rule(pattern: &str, kind: Kind, group: Group, check: fn(&str) -> bool) -> Rule {
    Rule {
        re: Regex::new(pattern).expect("pattern"),
        kind,
        group,
        check,
    }
}

/// Names that say the value after them is secret, at the end of a longer
/// name: DB_PASSWORD, clientSecret, aws_secret_access_key.
const NAMES: &str = r"passw(?:or)?d|passwd|pwd|passphrase|secret|token|(?:api|access|private|auth|secret)[_-]?key|apikey|credentials?";

static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\$(?:\w+|\{\w+\})$").expect("pattern"));

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    use Group::*;
    use Kind::*;
    vec![
        // OCR may lose the end of the block: up to the end of the text then.
        rule(
            r"(?s)-{3,}\s*BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?\s*-{3,}.*?(?:-{3,}\s*END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?\s*-{3,}|\z)",
            PrivateKey,
            PrivateKeys,
            always,
        ),
        // Shown in groups, which the archive accepts back.
        rule(
            r"(?i)wayrecall-recovery-1(?:[ -]?[02-9ac-hj-np-z]){50,}",
            RecoveryKey,
            ArchiveKeys,
            always,
        ),
        rule(
            r"(?i)\bage-secret-key-1[02-9ac-hj-np-z]{58}",
            RecoveryKey,
            ArchiveKeys,
            always,
        ),
        rule(
            concat!(
                r"\b(?:",
                r"gh[pousr]_[A-Za-z0-9]{36,}",
                r"|github_pat_[A-Za-z0-9_]{60,}",
                r"|glpat-[A-Za-z0-9_-]{20,}",
                r"|sk-ant-[A-Za-z0-9_-]{20,}",
                r"|sk-(?:proj-|svcacct-)?[A-Za-z0-9_-]{20,}",
                r"|(?:AKIA|ASIA)[A-Z0-9]{16}",
                r"|AIza[0-9A-Za-z_-]{35}",
                r"|xox[abposr]-[A-Za-z0-9-]{10,}",
                r"|[rs]k_(?:live|test)_[A-Za-z0-9]{16,}",
                r"|hf_[A-Za-z0-9]{30,}",
                r"|npm_[A-Za-z0-9]{36,}",
                r"|hv[sbr]\.[A-Za-z0-9_-]{20,}",
                r"|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
                r"|\d{8,10}:AA[A-Za-z0-9_-]{33}",
                r")",
            ),
            Token,
            Tokens,
            always,
        ),
        // user:password@host
        rule(
            r"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^\s/:@]+:(?P<s>[^\s/@]+)@",
            Password,
            Named,
            always,
        ),
        rule(
            r"(?i)\bauthorization:[ \t]*\w+[ \t]+(?P<s>\S+)",
            Token,
            Tokens,
            always,
        ),
        // Not "basic authentication" nor "Bearer Input/Output".
        rule(
            r"(?i)\b(?:bearer|basic)[ \t]+(?P<s>[A-Za-z0-9._~+/-]{12,}=*)",
            Token,
            Tokens,
            |v| {
                v.chars().any(|c| c.is_ascii_digit() || c == '=')
                    || (v.chars().skip(1).any(|c| c.is_ascii_uppercase()) && !wordy(v))
            },
        ),
        // password: x, DB_PASSWORD=x, "apiKey": "x", on the same line.
        // Not token::PAIR, nor a variable: $API_KEY, ${API_KEY}.
        rule(
            &format!(
                r#"(?i)(?:{NAMES})\b["']?[ \t]*(?::=|=>|(?P<loose>:)|=)[ \t]*(?P<s>"[^"\n]+"|'[^'\n]+'|[^\s,;"'=:][^\s,;"']*)(?P<more>[ \t]+\w)?"#
            ),
            Password,
            Named,
            |v| v.chars().any(char::is_alphanumeric) && !VARIABLE.is_match(v),
        ),
        // --password x, but not "--show-secrets is".
        rule(
            &format!(
                r"(?i)--(?:[\w-]*[_-])?(?:{NAMES})(?P<loose>[ \t]+)(?P<s>[^\s-]\S*)(?P<more>[ \t]+\w)?"
            ),
            Password,
            Named,
            always,
        ),
        rule(r"\b[2-6]\d(?:[ -]?\d){11,17}\b", Card, Cards, card),
        rule(r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]){11,30}\b", Iban, Ibans, iban),
    ]
});

fn luhn(digits: &[u32]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| match (i % 2, d * 2) {
            (0, _) => d,
            (_, x) if x > 9 => x - 9,
            (_, x) => x,
        })
        .sum();
    sum.is_multiple_of(10)
}

/// Visa, Mastercard, Amex, Diners, Discover, by their first digits and
/// length, written whole or in their groups. Not times in milliseconds,
/// which start with 1.
fn card(text: &str) -> bool {
    let digits: Vec<u32> = text.chars().filter_map(|c| c.to_digit(10)).collect();
    let length_fits = matches!(
        (digits[0], digits[1], digits.len()),
        (4, _, 13 | 16 | 19)
            | (5, 1..=5, 16)
            | (2, 2..=7, 16)
            | (3, 4 | 7, 15)
            | (3, 0 | 6 | 8, 14)
            | (6, _, 16..=19)
    );
    let groups: Vec<usize> = text.split([' ', '-']).map(str::len).collect();
    let grouped = groups.len() == 1
        || groups[..groups.len() - 1].iter().all(|&g| g == 4)
        || groups == [4, 6, 5]
        || groups == [4, 6, 4];
    length_fits && grouped && luhn(&digits)
}

/// Countries using IBANs, with the length of theirs.
const IBAN_LENGTHS: &str = "AD24 AE23 AL28 AT20 AZ28 BA20 BE16 BG22 BH22 BR29 BY28 CH21 CR22 CY28 CZ24 DE22 DK18 DO28 EE20 EG29 ES24 FI18 FO18 FR27 GB22 GE22 GI23 GL18 GR27 GT28 HR21 HU28 IE22 IL23 IQ23 IS26 IT27 JO30 KW30 KZ20 LB28 LC32 LI21 LT20 LU20 LV21 LY25 MC27 MD24 ME22 MK19 MR27 MT31 MU30 NL18 NO15 PK24 PL28 PS29 PT25 QA29 RO24 RS22 SA24 SC31 SE24 SI19 SK24 SM27 ST25 SV28 TL23 TN24 TR26 UA29 VA22 VG24 XK20";

fn iban(text: &str) -> bool {
    let compact: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let country: String = compact[..2].iter().collect();
    let expected = IBAN_LENGTHS
        .split(' ')
        .find(|c| c.starts_with(&country))
        .and_then(|c| c[2..].parse::<usize>().ok());
    if expected != Some(compact.len()) {
        return false;
    }
    let moved = compact[4..].iter().chain(&compact[..4]);
    let mut rest = 0u32;
    for c in moved {
        let Some(v) = c.to_digit(36) else {
            return false;
        };
        rest = (if v < 10 {
            rest * 10 + v
        } else {
            rest * 100 + v
        }) % 97;
    }
    rest == 1
}

static WORDS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| wayrecall_core::passphrase::WORDLIST.lines().collect());

/// The archive's passphrase is 7 of these words; OCR may lose one.
const PASSPHRASE_WORDS: usize = 6;

fn passphrases(text: &str, found: &mut Vec<Found>) {
    let mut run: Option<(usize, usize, usize)> = None; // start, end, words
    let end_run = |run: &mut Option<(usize, usize, usize)>, found: &mut Vec<Found>| {
        if let Some((start, end, n)) = run.take() {
            if n >= PASSPHRASE_WORDS {
                found.push(Found {
                    range: start..end,
                    kind: Kind::Passphrase,
                });
            }
        }
    };
    let mut last_end = 0;
    for (start, word) in words(text) {
        let end = start + word.len();
        let gap = &text[last_end..start];
        let joined = run.is_some() && gap.len() <= 2 && gap.chars().all(|c| c == ' ' || c == '-');
        if !joined {
            end_run(&mut run, found);
        }
        if WORDS.contains(word.to_lowercase().as_str()) {
            run = Some(match run {
                Some((s, _, n)) if joined => (s, end, n + 1),
                _ => (start, end, 1),
            });
        } else {
            end_run(&mut run, found);
        }
        last_end = end;
    }
    end_run(&mut run, found);
}

/// Runs of ASCII letters, with where they start.
fn words(text: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (c.is_ascii_alphabetic(), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                words.push((s, &text[s..i]));
                start = None;
            }
            _ => {}
        }
    }
    words
}

/// Characters of keys written in base64, base62 or the like.
fn keyish(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '_' | '-' | '=')
}

/// Words of names: Pixel, Layout, LAYOUT. Random strings have few this long.
static WORDISH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[A-Z][a-z]{3,}|[a-z]{4,}|[A-Z]{5,}").expect("pattern"));

/// Random strings change between capitals, small letters and digits at
/// most characters, or between capitals and small letters when made of
/// letters only; words and hashes in hex hardly do. camelCase names
/// change often too, but are mostly words: random strings are not.
fn random_looking(s: &str, min: usize) -> bool {
    if s.len() < min {
        return false;
    }
    let class = |c: char| {
        if c.is_ascii_uppercase() {
            0
        } else if c.is_ascii_lowercase() {
            1
        } else if c.is_ascii_digit() {
            2
        } else {
            3
        }
    };
    let classes: Vec<u8> = s.chars().map(class).collect();
    let has = |k| classes.contains(&k);
    if !(has(0) && has(1)) {
        return false;
    }
    // Capitals and small letters alone, at random, change at half the
    // characters: less often than with digits too, so the bar is lower.
    let percent = if has(2) { 40 } else { 30 };
    let changes = classes.windows(2).filter(|w| w[0] != w[1]).count();
    let words = wordy(s) || (!has(2) && spoken(s));
    changes * 100 >= (classes.len() - 1) * percent && !words
}

pub(crate) fn wordy(s: &str) -> bool {
    WORDISH.find_iter(s).map(|m| m.len()).sum::<usize>() * 2 >= s.len()
}

/// Whether letters alone look like names joined: cut where a capital
/// starts a word, each piece of a name has a vowel, but acronyms. Letters
/// drawn at random give pieces without one at least as often as with.
fn spoken(s: &str) -> bool {
    let vowel = |c: char| "aeiouyAEIOUY".contains(c);
    let (mut pieces, mut silent) = (0, 0);
    for m in PIECE.find_iter(s) {
        pieces += 1;
        if !m.as_str().chars().any(vowel) {
            silent += 1;
        }
    }
    silent * 5 < pieces * 2
}

/// Pieces of names: Word, word, ACRONYM before a Word.
static PIECE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[A-Z]?[a-z]+|[A-Z]+").expect("pattern"));

/// Names join their words with `_` or `-`: TPM2_CC_PolicyAuthValue. A key
/// rarely holds them, and then in long pieces.
/// `min` is the shortest key found; a piece between dashes may be a little
/// shorter.
fn random_part(part: &str, min: usize) -> bool {
    if part.contains(['_', '-']) {
        part.split(['_', '-'])
            .any(|p| random_looking(p, (min * 4 / 5).max(12)))
    } else {
        random_looking(part, min)
    }
}

/// A key in base64 may hold a slash or an `=`, a path or a query holds
/// several, between words, hex and numbers: the whole run counts only if
/// none of its parts is like those.
fn random_run(run: &str, min: usize) -> bool {
    let run = run.trim_end_matches('=');
    let parts: Vec<&str> = run.split(['/', '=']).collect();
    if parts.iter().any(|p| random_part(p, min)) {
        return true;
    }
    let plain = |p: &&str| {
        p.len() >= 4
            && (wordy(p)
                || p.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
                || !p.chars().any(|c| c.is_ascii_uppercase()))
    };
    parts.len() <= 3 && !parts.iter().any(plain) && random_part(run, min)
}

fn randoms(text: &str, min: usize, found: &mut Vec<Found>) {
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (keyish(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if random_run(&text[s..i], min) {
                    found.push(Found {
                        range: s..i,
                        kind: Kind::Random,
                    });
                }
                start = None;
            }
            _ => {}
        }
    }
}

/// Where the longest valid part of a match ends. A number or an IBAN may run
/// into the next one when only a space is between them: then a shorter part,
/// ending before a space or a dash, may be the one that checks.
fn valid_end(m: &str, check: fn(&str) -> bool) -> Option<usize> {
    if check(m) {
        return Some(m.len());
    }
    m.char_indices()
        .rev()
        .filter(|&(_, c)| c == ' ' || c == '-')
        .map(|(i, _)| i)
        .find(|&i| check(&m[..i]))
}

/// What the rules find, overlapping, in no order.
pub(crate) fn find(text: &str, opts: &Redaction, found: &mut Vec<Found>) {
    for rule in RULES.iter().filter(|r| r.group.on(opts)) {
        for caps in rule.re.captures_iter(text) {
            let m = caps
                .name("s")
                .unwrap_or_else(|| caps.get(0).expect("match"));
            // "passwd: Try harder" and "--passwd to check" are sentences
            // about the password; a single word after them may be one.
            let words = caps.name("loose").is_some() && caps.name("more").is_some();
            if words && m.as_str().chars().all(|c| c.is_alphabetic()) {
                continue;
            }
            if let Some(end) = valid_end(m.as_str(), rule.check) {
                found.push(Found {
                    range: m.start()..m.start() + end,
                    kind: rule.kind,
                });
            }
        }
    }
    if opts.archive_keys {
        passphrases(text, found);
    }
    if opts.random {
        randoms(text, opts.random_chars as usize, found);
    }
}
