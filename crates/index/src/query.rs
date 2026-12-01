//! Finding the moments when all the words were on one screen.

use std::collections::BTreeMap;

use anyhow::{ensure, Result};
use rusqlite::{params, Connection};

/// Moments closer than this are shown as one.
const JOIN_MS: u64 = 60 * 1000;
const MAX_LINES: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub device: String,
    pub source: String,
    /// Times of the first and last capture showing the words.
    pub first: u64,
    pub last: u64,
    /// Lines with the words. Not trusted: it is whatever was on screen.
    pub lines: Vec<String>,
}

/// Words seen or heard for some time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub device: String,
    pub source: String,
    pub first: u64,
    pub last: u64,
    /// Not trusted.
    pub text: String,
}

/// FTS5 expressions, one per word or quoted phrase.
fn terms(words: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for (i, part) in words.split('"').enumerate() {
        // Odd parts were between quotes.
        let (pieces, suffix): (Vec<&str>, &str) = if i % 2 == 1 {
            (vec![part], "")
        } else {
            (part.split_whitespace().collect(), " *")
        };
        for piece in pieces {
            // Without letters or digits there is nothing to look up.
            if piece.chars().any(char::is_alphanumeric) {
                terms.push(format!("\"{piece}\"{suffix}"));
            }
        }
    }
    terms
}

pub fn spans(db: &Connection, words: &str, from: u64, to: u64) -> Result<Vec<Vec<Span>>> {
    let terms = terms(words);
    ensure!(!terms.is_empty(), "nothing to search for");
    let (from, to) = (from.min(i64::MAX as u64), to.min(i64::MAX as u64));
    let mut matches = Vec::new();
    for term in &terms {
        let mut spans = Vec::new();
        let mut statement = db.prepare_cached(
            "SELECT c.device, c.source, s.first, s.last, l.text
             FROM words w
             JOIN lines l ON l.id = w.rowid
             JOIN spans s ON s.line = l.id
             JOIN screens c ON c.id = s.screen
             WHERE words MATCH ?1 AND s.last >= ?2 AND s.first < ?3
             ORDER BY s.first",
        )?;
        let mut rows = statement.query(params![term, from as i64, to as i64])?;
        while let Some(row) = rows.next()? {
            spans.push(Span {
                device: row.get(0)?,
                source: row.get(1)?,
                first: u64::try_from(row.get::<_, i64>(2)?)?,
                last: u64::try_from(row.get::<_, i64>(3)?)?,
                text: row.get(4)?,
            });
        }
        matches.push(spans);
    }
    Ok(matches)
}

pub fn search(db: &Connection, words: &str, from: u64, to: u64, limit: usize) -> Result<Vec<Hit>> {
    let (from, to) = (from.min(i64::MAX as u64), to.min(i64::MAX as u64));
    // Per term and screen, the spans that match.
    let matches: Vec<BTreeMap<(String, String), Vec<Span>>> = spans(db, words, from, to)?
        .into_iter()
        .map(|spans| {
            let mut screens: BTreeMap<_, Vec<Span>> = BTreeMap::new();
            for span in spans {
                screens
                    .entry((span.device.clone(), span.source.clone()))
                    .or_default()
                    .push(span);
            }
            screens
        })
        .collect();

    let mut hits = Vec::new();
    for (screen, spans) in &matches[0] {
        let mut moments = union(spans);
        for other in &matches[1..] {
            let with = other.get(screen).map(|s| union(s)).unwrap_or_default();
            moments = intersect(&moments, &with);
        }
        for (first, last) in join(moments) {
            let (first, last) = (first.max(from), last.min(to.saturating_sub(1)));
            let mut lines: Vec<String> = Vec::new();
            for spans in matches.iter().filter_map(|m| m.get(screen)) {
                let mut taken = 0;
                for span in spans {
                    let overlaps = span.first <= last && span.last >= first;
                    if overlaps && taken < MAX_LINES && !lines.contains(&span.text) {
                        lines.push(span.text.clone());
                        taken += 1;
                    }
                }
            }
            hits.push(Hit {
                device: screen.0.clone(),
                source: screen.1.clone(),
                first,
                last,
                lines,
            });
        }
    }
    hits.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.source.cmp(&b.source)));
    hits.truncate(limit);
    Ok(hits)
}

/// Overlapping spans, sorted by start, as separate intervals.
fn union(spans: &[Span]) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for s in spans {
        match out.last_mut() {
            Some((_, last)) if s.first <= *last => *last = (*last).max(s.last),
            _ => out.push((s.first, s.last)),
        }
    }
    out
}

fn intersect(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() && j < b.len() {
        let (first, last) = (a[i].0.max(b[j].0), a[i].1.min(b[j].1));
        if first <= last {
            out.push((first, last));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn join(moments: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (first, last) in moments {
        match out.last_mut() {
            Some((_, end)) if first <= *end + JOIN_MS => *end = (*end).max(last),
            _ => out.push((first, last)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting_the_words() {
        assert_eq!(
            terms("fattura 2026/0412"),
            ["\"fattura\" *", "\"2026/0412\" *"]
        );
        assert_eq!(terms("a \"b c\" d"), ["\"a\" *", "\"b c\"", "\"d\" *"]);
        assert!(terms(" € - \"\" ").is_empty());
        // Nothing the user types becomes query syntax.
        assert_eq!(
            terms("a* OR NEAR(b"),
            ["\"a*\" *", "\"OR\" *", "\"NEAR(b\" *"]
        );
    }

    #[test]
    fn intervals() {
        assert_eq!(
            intersect(&[(0, 10), (20, 30)], &[(5, 25)]),
            [(5, 10), (20, 25)]
        );
        assert_eq!(intersect(&[(0, 5)], &[(5, 9)]), [(5, 5)]);
        assert!(intersect(&[(0, 4)], &[(5, 9)]).is_empty());
        // A minute apart is one moment, more is two.
        assert_eq!(join(vec![(0, 1), (60_001, 60_005)]), [(0, 60_005)]);
        assert_eq!(join(vec![(0, 1), (60_002, 60_005)]).len(), 2);
    }
}
