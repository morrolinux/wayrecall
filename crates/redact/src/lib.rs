//! Secrets found in text read from the screen, and that text without them.
//!
//! Rules first: key formats, `name = value` where the name says secret,
//! checksums for cards and IBANs, the archive's own passphrase and recovery
//! key, long random strings. Then, with what was read before, words more
//! surprising than those usually on screen, and words near a label such as
//! "Password". Then passwords given to be recognised.
//!
//! None of it is sure: a password made of words, alone on screen, without a
//! label and not given, goes through.

mod labels;
mod model;
mod rules;

use std::fmt;
use std::ops::Range;
use std::sync::LazyLock;

use wayrecall_core::known::{normalize, Known};
use wayrecall_core::mcp::Redaction;

pub use labels::Place;
pub use model::{Model, MIN_WORDS};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    PrivateKey,
    /// A key in a known format: GitHub, AWS, Anthropic, JWT...
    Token,
    /// The value after a name such as password, secret or token, or near a
    /// label.
    Password,
    Card,
    Iban,
    /// Six or more words of the list the archive's passphrase comes from.
    Passphrase,
    /// The archive's recovery key, or an age secret key.
    RecoveryKey,
    /// Long, mixed and irregular: probably a key nobody named.
    Random,
    /// Unlike the words usually on this screen.
    Unusual,
    /// One of the passwords given.
    Known,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::PrivateKey => "private key",
            Kind::Token => "token",
            Kind::Password => "password",
            Kind::Card => "card",
            Kind::Iban => "iban",
            Kind::Passphrase => "passphrase",
            Kind::RecoveryKey => "recovery key",
            Kind::Random => "secret",
            Kind::Unusual => "unusual",
            Kind::Known => "known password",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Bytes of the text that are secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub range: Range<usize>,
    pub kind: Kind,
}

/// A line of a screen, with where it was if known.
#[derive(Clone, Copy, Debug)]
pub struct Line<'a> {
    pub text: &'a str,
    pub place: Option<Place>,
}

#[derive(Default)]
pub struct Redactor {
    opts: Redaction,
    model: Option<Model>,
    known: Option<Known>,
}

impl Redactor {
    pub fn new(opts: Redaction) -> Self {
        Self {
            opts,
            model: None,
            known: None,
        }
    }

    /// For the unusual words and the labels: made from what was read.
    pub fn with_model(mut self, model: Model) -> Self {
        self.model = Some(model);
        self
    }

    pub fn with_known(mut self, known: Known) -> Self {
        self.known = Some(known);
        self
    }

    pub fn model(&self) -> Option<&Model> {
        self.model.as_ref()
    }

    /// What is secret in a text, in order, without overlaps. Lines after a
    /// label on its own are what it names.
    pub fn find(&self, text: &str) -> Vec<Found> {
        let mut found = Vec::new();
        self.find_in(text, &mut found);
        if self.opts.labels {
            let lines = line_ranges(text);
            for (i, line) in lines.iter().enumerate() {
                let next = lines.get(i + 1).map(|r| &text[r.clone()]);
                if let Some(next) = next.filter(|_| labels::alone(&text[line.clone()])) {
                    let start = lines[i + 1].start;
                    self.labelled(next, start, &mut found);
                }
            }
        }
        merge(found)
    }

    /// The text with each secret replaced by its kind, in brackets.
    pub fn redact(&self, text: &str) -> String {
        replace(text, &self.find(text))
    }

    /// What is secret on each line of a screen. With places, a label on its
    /// own names the line to its right or under it; without, the next one.
    pub fn page(&self, lines: &[Line]) -> Vec<Vec<Found>> {
        // Read as one text, for what spans lines: private keys.
        let joined = lines.iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        let mut found = Vec::new();
        self.find_in(&joined, &mut found);
        let mut starts = Vec::with_capacity(lines.len());
        let mut at = 0;
        for line in lines {
            starts.push(at);
            at += line.text.len() + 1;
        }
        if self.opts.labels {
            let placed: Vec<(usize, Place)> = lines
                .iter()
                .enumerate()
                .filter_map(|(i, l)| Some((i, l.place?)))
                .collect();
            for (i, line) in lines.iter().enumerate() {
                if !labels::alone(line.text) {
                    continue;
                }
                let target = match line.place {
                    Some(place) => {
                        let others: Vec<_> =
                            placed.iter().copied().filter(|&(j, _)| j != i).collect();
                        labels::pointed(place, &others)
                    }
                    None => (i + 1 < lines.len()).then_some(i + 1),
                };
                if let Some(j) = target {
                    self.labelled(lines[j].text, starts[j], &mut found);
                }
            }
        }
        // Back to each line; a secret over several is cut at their ends.
        let mut per_line = vec![Vec::new(); lines.len()];
        for f in merge(found) {
            for (i, line) in lines.iter().enumerate() {
                let (s, e) = (starts[i], starts[i] + line.text.len());
                let (from, to) = (f.range.start.max(s), f.range.end.min(e));
                if from < to {
                    per_line[i].push(Found {
                        range: from - s..to - s,
                        kind: f.kind,
                    });
                }
            }
        }
        per_line
    }

    /// The lines of a screen without their secrets.
    pub fn redact_page(&self, lines: &[Line]) -> Vec<String> {
        self.page(lines)
            .iter()
            .zip(lines)
            .map(|(found, line)| replace(line.text, found))
            .collect()
    }

    /// Everything but what needs the lines around.
    fn find_in(&self, text: &str, found: &mut Vec<Found>) {
        let opts = &self.opts;
        rules::find(text, opts, found);
        let model = self.model.as_ref().filter(|m| m.ready());
        if let Some(model) = model.filter(|_| opts.unusual) {
            for (range, word) in model::words(text) {
                if model::candidate(word) && model.surprise(word) >= opts.unusual_bits {
                    found.push(Found {
                        range,
                        kind: Kind::Unusual,
                    });
                }
            }
        }
        if opts.labels {
            for line in line_ranges(text) {
                if let Some(r) = labels::with_value(&text[line.clone()]) {
                    let word = &text[line.start + r.start..line.start + r.end];
                    if labels::likely(word, self.model.as_ref(), opts.label_bits) {
                        found.push(Found {
                            range: line.start + r.start..line.start + r.end,
                            kind: Kind::Password,
                        });
                    }
                }
            }
        }
        if let Some(known) = self.known.as_ref().filter(|k| opts.known && !k.is_empty()) {
            for line in line_ranges(text) {
                find_known(&text[line.clone()], line.start, known, found);
            }
        }
    }

    /// The word of `line` a label names, if it looks like one.
    fn labelled(&self, line: &str, start: usize, found: &mut Vec<Found>) {
        if let Some(r) = labels::value(line) {
            if labels::likely(&line[r.clone()], self.model.as_ref(), self.opts.label_bits) {
                found.push(Found {
                    range: start + r.start..start + r.end,
                    kind: Kind::Password,
                });
            }
        }
    }
}

/// Every piece of the line as long as a password given, hashed. Spaces are
/// left out: OCR puts some in long strings.
fn find_known(line: &str, start: usize, known: &Known, found: &mut Vec<Found>) {
    let (mut chars, mut spans) = (Vec::new(), Vec::new());
    for (i, c) in line.char_indices().filter(|(_, c)| !c.is_whitespace()) {
        chars.push(normalize(c));
        spans.push(i..i + c.len_utf8());
    }
    for n in known.lengths() {
        for i in 0..(chars.len() + 1).saturating_sub(n) {
            if known.contains(&chars[i..i + n]) {
                found.push(Found {
                    range: start + spans[i].start..start + spans[i + n - 1].end,
                    kind: Kind::Known,
                });
            }
        }
    }
}

fn line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut at = 0;
    text.split('\n')
        .map(|line| {
            let r = at..at + line.len();
            at += line.len() + 1;
            r
        })
        .collect()
}

/// In order and without overlaps: the secret starting first names a place,
/// then the first way that found it.
fn merge(mut found: Vec<Found>) -> Vec<Found> {
    found.sort_by_key(|f| f.range.start);
    let mut merged: Vec<Found> = Vec::with_capacity(found.len());
    for f in found {
        match merged.last_mut() {
            Some(last) if f.range.start < last.range.end => {
                last.range.end = last.range.end.max(f.range.end);
            }
            _ => merged.push(f),
        }
    }
    merged
}

fn replace(text: &str, found: &[Found]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for f in found {
        out.push_str(&text[at..f.range.start]);
        out.push_str(&format!("[{}]", f.kind));
        at = f.range.end;
    }
    out.push_str(&text[at..]);
    out
}

/// The words the measure of unusual ones is applied to.
pub fn candidates(text: &str) -> impl Iterator<Item = &str> {
    model::words(text)
        .map(|(_, w)| w)
        .filter(|w| model::candidate(w))
}

static DEFAULT: LazyLock<Redactor> = LazyLock::new(Redactor::default);

/// With every rule, without a model or passwords given.
pub fn find(text: &str) -> Vec<Found> {
    DEFAULT.find(text)
}

pub fn redact(text: &str) -> String {
    DEFAULT.redact(text)
}
