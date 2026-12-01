//! One search over everything: what was on the screens and what was said.

use std::collections::BTreeMap;

use anyhow::Result as Outcome;
use wayrecall_index::{Index, Span};

use crate::cut::Scene;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    pub from: u64,
    /// Zero: no end.
    pub to: u64,
    /// Screens and tracks to leave out.
    pub without: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub source: String,
    pub first: u64,
    pub last: u64,
    /// Not trusted: whatever was on the screen.
    pub text: String,
    /// Which of the words, by their order.
    pub term: usize,
}

/// A scene with every word in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Result {
    pub scene: Scene,
    pub matches: Vec<Match>,
    /// All the words on one screen or track.
    pub together: bool,
}

/// Spans with the words, in no scene yet.
pub fn spans(index: &Index, words: &str, filter: &Filter) -> Outcome<Vec<Match>> {
    let to = if filter.to == 0 { u64::MAX } else { filter.to };
    let mut out = Vec::new();
    for (term, spans) in index.spans(words, filter.from, to)?.into_iter().enumerate() {
        out.extend(
            spans
                .into_iter()
                .filter(|s| !filter.without.contains(&s.source))
                .map(|s: Span| Match {
                    source: s.source,
                    first: s.first,
                    last: s.last,
                    text: s.text,
                    term,
                }),
        );
    }
    Ok(out)
}

/// Those scenes in which every word is, wherever; first those with all of them
/// in the same place, then the newest.
pub fn search(matches: &[Match], scenes: &[Scene]) -> Vec<Result> {
    let terms = matches.iter().map(|m| m.term + 1).max().unwrap_or(0);
    let mut out = Vec::new();
    for scene in scenes {
        let inside: Vec<&Match> = matches
            .iter()
            .filter(|m| m.first < scene.end && m.last >= scene.start)
            .collect();
        let has = |term: usize, source: Option<&str>| {
            inside
                .iter()
                .any(|m| m.term == term && source.is_none_or(|s| m.source == s))
        };
        if terms == 0 || !(0..terms).all(|t| has(t, None)) {
            continue;
        }
        let mut sources: BTreeMap<&str, ()> = BTreeMap::new();
        for m in &inside {
            sources.insert(&m.source, ());
        }
        let together = sources.keys().any(|s| (0..terms).all(|t| has(t, Some(s))));
        out.push(Result {
            scene: scene.clone(),
            matches: inside.into_iter().cloned().collect(),
            together,
        });
    }
    out.sort_by(|a, b| {
        b.together
            .cmp(&a.together)
            .then(b.scene.start.cmp(&a.scene.start))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(start: u64) -> Scene {
        Scene {
            start,
            end: start + 100,
            screens: Vec::new(),
            cover: None,
            tracks: Vec::new(),
        }
    }

    fn at(term: usize, source: &str, first: u64, last: u64) -> Match {
        Match {
            source: source.into(),
            first,
            last,
            text: String::new(),
            term,
        }
    }

    #[test]
    fn words_seen_and_heard_in_one_scene() {
        let scenes = [scene(0), scene(100), scene(200), scene(300)];
        let matches = [
            // Seen and heard.
            at(0, "DP-1", 10, 20),
            at(1, "microphone", 50, 60),
            // Only one of the two.
            at(0, "DP-1", 110, 120),
            // On the same screen.
            at(0, "DP-1", 210, 220),
            at(1, "DP-1", 290, 290),
            // Neither does the end of a scene belong to it.
            at(1, "DP-1", 300, 300),
        ];
        let found = search(&matches, &scenes);
        let starts: Vec<(u64, bool)> = found.iter().map(|r| (r.scene.start, r.together)).collect();
        assert_eq!(starts, [(200, true), (0, false)]);
        assert!(search(&[], &scenes).is_empty());
        // What was there all the time is in every scene.
        assert_eq!(search(&[at(0, "A", 0, 1000)], &scenes).len(), 4);
    }
}
