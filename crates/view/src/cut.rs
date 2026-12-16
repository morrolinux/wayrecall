//! Cuts a day into scenes.
//!
//! Where recording stopped, or the screens were moved, there is always a cut.
//! In between, what is written on the screens before and after a moment is
//! compared: where they have little in common, something else began. Words
//! that a screen nearly always shows (menus, bars, a system monitor) do not
//! count, nor do those read only now and then, as small changing text is
//! read wrong a little differently each time. Conversations are not cut, and
//! a screen on which nothing changes is not cut either, however long.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use wayrecall_core::event::Event;

use crate::catalog::Day;

const MIN_MS: u64 = 60_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    /// Below this likeness, from 0 to 1, it is something else.
    pub alike: f64,
    /// Minutes compared, before and after.
    pub window: u64,
    /// Scenes are at least and at most this long, in minutes.
    pub shortest: u64,
    pub longest: u64,
    /// Without anything recorded for this long, in minutes, there is a gap.
    pub gap: u64,
    /// Somebody talking at least this long, in minutes, is a conversation.
    pub talk: u64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            alike: 0.25,
            window: 3,
            shortest: 2,
            longest: 30,
            // Unchanged screens are stored every 5 minutes.
            gap: 6,
            talk: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    /// The end is not part of it.
    pub start: u64,
    pub end: u64,
    /// Screens with pictures or text in it, the one that showed most news first.
    pub screens: Vec<String>,
    /// Index in `shots`: what stands for the scene.
    pub cover: Option<usize>,
    /// Tracks on which somebody spoke.
    pub tracks: Vec<String>,
}

impl Scene {
    pub fn contains(&self, at: u64) -> bool {
        (self.start..self.end).contains(&at)
    }

    pub fn minutes(&self) -> u64 {
        (self.end - self.start).div_ceil(MIN_MS)
    }
}

type Word = u64;

fn word(text: &str) -> Word {
    let mut hasher = DefaultHasher::new();
    text.to_lowercase().hash(&mut hasher);
    hasher.finish()
}

/// Letters only: numbers are clocks, counters and noise.
fn words(line: &str) -> impl Iterator<Item = Word> + '_ {
    line.split(|c: char| !c.is_alphabetic())
        .filter(|w| w.chars().count() >= 4)
        .map(word)
}

/// Words, and how much each tells.
type Bag = HashMap<Word, f64>;

/// The words of a page that says something new.
struct Text {
    at: u64,
    screen: String,
    words: Bag,
    /// How much of it was not there just before.
    news: f64,
}

/// Pages of a screen read this close in time to one are its neighbours.
const STEADY_MS: u64 = 30_000;

/// The words of each page that are also on at least half of its screen's
/// pages around it. Others were read wrong: small text that keeps changing,
/// as in a system monitor, is read differently almost every time, and those
/// words, never seen before, would seem the most telling of all.
fn steady(day: &Day) -> Vec<HashSet<Word>> {
    let read: Vec<HashSet<Word>> = day
        .pages
        .iter()
        .map(|p| p.lines.iter().flat_map(|l| words(&l.text)).collect())
        .collect();
    let mut by_screen: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, page) in day.pages.iter().enumerate() {
        by_screen.entry(&page.screen).or_default().push(i);
    }
    let mut out = vec![HashSet::new(); read.len()];
    for pages in by_screen.values() {
        // How many pages of the window have each word.
        let mut count: HashMap<Word, usize> = HashMap::new();
        let (mut first, mut next) = (0, 0);
        for &i in pages {
            let at = day.pages[i].unix_ms;
            while next < pages.len() && day.pages[pages[next]].unix_ms <= at + STEADY_MS {
                for w in &read[pages[next]] {
                    *count.entry(*w).or_default() += 1;
                }
                next += 1;
            }
            while day.pages[pages[first]].unix_ms + STEADY_MS < at {
                for w in &read[pages[first]] {
                    let n = count.get_mut(w).expect("counted when it came in");
                    *n -= 1;
                    if *n == 0 {
                        count.remove(w);
                    }
                }
                first += 1;
            }
            let around = next - first;
            out[i] = read[i]
                .iter()
                .filter(|w| 2 * count[*w] >= around)
                .copied()
                .collect();
        }
    }
    out
}

fn texts(day: &Day) -> Vec<Text> {
    let steady = steady(day);
    let mut last: HashMap<&str, HashSet<Word>> = HashMap::new();
    let mut pages: Vec<(u64, &str, HashSet<Word>)> = Vec::new();
    for (page, words) in day.pages.iter().zip(steady) {
        // A screen that only sits there says nothing about what goes on.
        if last.get(page.screen.as_str()) == Some(&words) {
            continue;
        }
        last.insert(&page.screen, words.clone());
        pages.push((page.unix_ms, &page.screen, words));
    }
    // Words on most pages of a screen tell nothing: its bars and menus, or all
    // of it, as with a system monitor.
    let mut total: HashMap<&str, f64> = HashMap::new();
    let mut count: HashMap<(&str, Word), f64> = HashMap::new();
    for (_, screen, words) in &pages {
        *total.entry(screen).or_default() += 1.0;
        for w in words {
            *count.entry((screen, *w)).or_default() += 1.0;
        }
    }
    let mut recent: HashMap<&str, VecDeque<HashSet<Word>>> = HashMap::new();
    pages
        .into_iter()
        .map(|(at, screen, words)| {
            let bag: Bag = words
                .iter()
                .map(|w| (*w, (total[screen] / count[&(screen, *w)]).ln()))
                .collect();
            let before = recent.entry(screen).or_default();
            let news = bag
                .iter()
                .filter(|(w, _)| !before.iter().any(|b| b.contains(w)))
                .map(|(_, weight)| weight)
                .sum();
            before.push_back(words);
            if before.len() > RECENT {
                before.pop_front();
            }
            Text {
                at,
                screen: screen.to_owned(),
                words: bag,
                news,
            }
        })
        .collect()
}

/// Pages of a screen that a new one is compared with.
const RECENT: usize = 6;

fn weigh(bag: &Bag) -> f64 {
    bag.values().sum()
}

/// Of the words of the smaller side, the share also on the other.
fn likeness(a: &Bag, b: &Bag) -> Option<f64> {
    let smaller = weigh(a).min(weigh(b));
    let common: f64 = a.iter().filter_map(|(w, x)| Some(x.min(*b.get(w)?))).sum();
    // Too little to tell.
    (smaller > 5.0).then(|| common / smaller)
}

/// With every word as telling as where it tells most.
fn join(bag: &mut Bag, words: &Bag) {
    for (w, weight) in words {
        let known = bag.entry(*w).or_default();
        *known = known.max(*weight);
    }
}

/// Stretches with something recorded, between which there is nothing.
fn stretches(day: &Day, params: &Params) -> Vec<(u64, u64)> {
    let mut times: Vec<(u64, u64)> = day.shots.iter().map(|s| (s.unix_ms, 1)).collect();
    times.extend(day.pages.iter().map(|p| (p.unix_ms, 1)));
    times.extend(day.said.iter().map(|s| (s.unix_ms, u64::from(s.ms))));
    times.extend(day.sounds.iter().map(|s| (s.unix_ms, 1)));
    times.sort_unstable();
    // Recording ended here for a reason.
    let mut ends: Vec<u64> = Vec::new();
    let mut screens = None;
    for (at, event) in &day.events {
        match event {
            Event::Started
            | Event::Paused(_)
            | Event::Stopped
            | Event::Resumed
            | Event::Forgotten { .. } => ends.push(*at),
            Event::Screens(now) => {
                if screens.as_ref().is_some_and(|before| before != now) {
                    ends.push(*at);
                }
                screens = Some(now.clone());
            }
        }
    }
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (from, ms) in times {
        let to = from + ms;
        if let Some((_, end)) = out.last_mut() {
            let cut = ends.iter().any(|e| (*end..=from).contains(e));
            if !cut && from <= *end + params.gap * MIN_MS {
                *end = (*end).max(to);
                continue;
            }
        }
        out.push((from, to));
    }
    out
}

/// Conversations: from the first to the last word.
fn talks(day: &Day, params: &Params) -> Vec<(u64, u64)> {
    const SILENCE: u64 = 90_000;
    let mut out: Vec<(u64, u64)> = Vec::new();
    for s in &day.said {
        match out.last_mut() {
            Some((_, end)) if s.unix_ms <= *end + SILENCE => *end = (*end).max(s.end()),
            _ => out.push((s.unix_ms, s.end())),
        }
    }
    out.retain(|(from, to)| to - from >= params.talk * MIN_MS);
    out
}

/// Every minute in which to cut, and how alike both sides are. Minutes about
/// which nothing can be told are not there.
fn candidates((from, to): (u64, u64), texts: &[Text], params: &Params) -> Vec<(u64, f64)> {
    let window = params.window.max(1) * MIN_MS;
    let bag = |from: u64, to: u64| -> Bag {
        let mut bag = Bag::new();
        for text in texts.iter().filter(|t| t.at >= from && t.at < to) {
            join(&mut bag, &text.words);
        }
        bag
    };
    // Where a text begins: something else begins with its first page.
    let mut out = Vec::new();
    let mut last = 0;
    for text in texts.iter().filter(|t| t.at > from && t.at < to) {
        let at = text.at;
        // Pages close together have almost the same sides.
        if at < last + 5_000 {
            continue;
        }
        last = at;
        let mut before = bag(at.saturating_sub(window).max(from), at);
        // What it took the place of, however long that was there.
        let replaced = texts
            .iter()
            .rev()
            .find(|t| t.at < at && t.at >= from && t.screen == text.screen);
        if let Some(replaced) = replaced {
            join(&mut before, &replaced.words);
        }
        let after = bag(at, (at + window).min(to));
        if let Some(alike) = likeness(&before, &after) {
            out.push((at, alike));
        }
    }
    out
}

fn cuts((from, to): (u64, u64), texts: &[Text], talks: &[(u64, u64)], params: &Params) -> Vec<u64> {
    let mut candidates = candidates((from, to), texts, params);
    candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
    let shortest = params.shortest.max(1) * MIN_MS;
    let mut cuts: Vec<u64> = vec![from, to];
    let far = |cuts: &[u64], at: u64| cuts.iter().all(|c| c.abs_diff(at) >= shortest);
    // The clearest first.
    for (at, alike) in &candidates {
        let talking = talks.iter().any(|(a, b)| (*a..*b).contains(at));
        if *alike < params.alike && !talking && far(&cuts, *at) {
            cuts.push(*at);
        }
    }
    // Too long: at the least alike point there is; in the middle only while
    // somebody talks. Where nothing changes, nothing is cut: hours of an idle
    // screen are one scene.
    let longest = params.longest.max(2 * params.shortest) * MIN_MS;
    let mut whole: Vec<u64> = Vec::new();
    loop {
        cuts.sort_unstable();
        let Some(long) = cuts
            .windows(2)
            .find(|w| w[1] - w[0] > longest && !whole.contains(&w[0]))
        else {
            break;
        };
        let (a, b) = (long[0], long[1]);
        let best = candidates
            .iter()
            .map(|(at, _)| *at)
            .find(|at| at.saturating_sub(a) >= shortest && b.saturating_sub(*at) >= shortest);
        let talking = talks.iter().any(|(x, y)| *x < b && *y > a);
        match best {
            Some(at) => cuts.push(at),
            None if talking => cuts.push(a + longest.min((b - a) / 2)),
            None => whole.push(a),
        }
    }
    cuts
}

pub fn cut(day: &Day, params: &Params) -> Vec<Scene> {
    let texts = texts(day);
    let talks = talks(day, params);
    let mut scenes = Vec::new();
    for stretch in stretches(day, params) {
        let cuts = cuts(stretch, &texts, &talks, params);
        for w in cuts.windows(2) {
            scenes.push(describe(day, w[0], w[1], &texts));
        }
    }
    scenes
}

fn describe(day: &Day, start: u64, end: u64, texts: &[Text]) -> Scene {
    let within = |at: u64| at >= start && at < end;
    let texts: Vec<&Text> = texts.iter().filter(|t| within(t.at)).collect();
    // How much new each screen showed; then how often it changed.
    let mut shown: HashMap<&str, (f64, usize)> = HashMap::new();
    for shot in day.shots.iter().filter(|s| within(s.unix_ms)) {
        shown.entry(&shot.screen).or_default().1 += usize::from(shot.full);
    }
    for page in day.pages.iter().filter(|p| within(p.unix_ms)) {
        shown.entry(&page.screen).or_default();
    }
    for text in &texts {
        shown.entry(&text.screen).or_default().0 += text.news;
    }
    let mut screens: Vec<(&str, (f64, usize))> = shown.into_iter().collect();
    screens.sort_by(|(a, x), (b, y)| y.0.total_cmp(&x.0).then(y.1.cmp(&x.1)).then(a.cmp(b)));

    let mut tracks: Vec<String> = Vec::new();
    for said in day.said.iter().filter(|s| within(s.unix_ms)) {
        if !tracks.contains(&said.track) {
            tracks.push(said.track.clone());
        }
    }
    tracks.sort();

    let main = screens.first().map(|s| s.0);
    Scene {
        start,
        end,
        cover: main.and_then(|main| cover(day, (start, end), main, &texts)),
        screens: screens.iter().map(|s| s.0.to_owned()).collect(),
        tracks,
    }
}

/// Of the main screen, the picture whose text is most like all the rest.
fn cover(day: &Day, (start, end): (u64, u64), screen: &str, texts: &[&Text]) -> Option<usize> {
    let shots: Vec<usize> = (0..day.shots.len())
        .filter(|i| {
            let s = &day.shots[*i];
            s.screen == screen && s.unix_ms >= start && s.unix_ms < end
        })
        .collect();
    let mut seen: HashMap<Word, usize> = HashMap::new();
    let own: Vec<&&Text> = texts.iter().filter(|t| t.screen == screen).collect();
    for w in own.iter().flat_map(|t| t.words.keys()) {
        *seen.entry(*w).or_default() += 1;
    }
    let worth = |t: &Text| -> f64 {
        t.words
            .iter()
            .map(|(w, weight)| weight * seen[w] as f64)
            .sum()
    };
    let at = own
        .iter()
        .max_by(|a, b| worth(a).total_cmp(&worth(b)))
        .map_or(start + (end - start) / 2, |t| t.at);
    shots
        .into_iter()
        .min_by_key(|i| (day.shots[*i].unix_ms.abs_diff(at), !day.shots[*i].full))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Page, Said};
    use wayrecall_core::event::{Reason, Screen};
    use wayrecall_core::text::Line;

    const T: u64 = 1_796_119_200_000;

    /// A text about something: its own words, and the bar of every page.
    fn about(topic: &str, n: u64) -> String {
        // Letters, as numbers do not count.
        let letters = |mut n: u64| {
            let mut s = String::new();
            for _ in 0..4 {
                s.push(char::from(b'a' + (n % 26) as u8));
                n /= 26;
            }
            s
        };
        // Scrolls: most of a page is also on the next.
        (n..n + 20)
            .map(|i| format!("{topic}{}", letters(i)))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[derive(Default)]
    struct Case(Day);

    impl Case {
        fn page(&mut self, screen: &str, minute: f64, text: &str) {
            self.0.pages.push(Page {
                unix_ms: T + (minute * 60_000.0) as u64,
                screen: screen.into(),
                lines: vec![Line {
                    place: [0, 0, 1, 1],
                    text: format!("Applications Places Settings 10:32 {text}"),
                }],
            });
        }

        /// A page every 20 seconds.
        fn work(&mut self, screen: &str, topic: &str, from: u64, to: u64) {
            for i in 0..(to - from) * 3 {
                let text = about(topic, i);
                self.page(screen, from as f64 + i as f64 / 3.0, &text);
            }
        }

        fn say(&mut self, from: u64, to: u64) {
            for i in 0..(to - from) * 6 {
                self.0.said.push(Said {
                    unix_ms: T + from * 60_000 + i * 10_000,
                    ms: 5000,
                    track: "microphone".into(),
                    text: "parole".into(),
                });
            }
        }

        fn event(&mut self, minute: u64, event: Event) {
            self.0.events.push((T + minute * 60_000, event));
        }

        /// Start and length, in minutes.
        fn scenes(mut self) -> Vec<(u64, u64)> {
            self.0.sort();
            cut(&self.0, &Params::default())
                .iter()
                .map(|s| ((s.start - T + 30_000) / 60_000, s.minutes()))
                .collect()
        }
    }

    #[test]
    fn another_topic_is_another_scene() {
        let mut c = Case::default();
        c.work("A", "mail", 0, 10);
        c.work("A", "code", 10, 25);
        c.work("A", "shop", 25, 35);
        assert_eq!(c.scenes(), [(0, 10), (10, 15), (25, 10)]);
    }

    #[test]
    fn a_page_looked_at_for_long_ends_as_well() {
        let mut c = Case::default();
        for i in 0..20u64 {
            let topic = if i < 10 { "article" } else { "manual" };
            c.page("A", i as f64, &about(topic, 0));
        }
        assert_eq!(c.scenes(), [(0, 10), (10, 10)]);
    }

    #[test]
    fn scrolling_is_not_another_topic() {
        let mut c = Case::default();
        c.work("A", "code", 0, 28);
        assert_eq!(c.scenes().len(), 1);
    }

    #[test]
    fn going_back_and_forth_is_one_scene() {
        let mut c = Case::default();
        for i in 0..20u64 {
            let topic = if i % 2 == 0 { "code" } else { "docs" };
            c.page("A", i as f64, &about(topic, i / 2));
            c.page("A", i as f64 + 0.5, &about(topic, i / 2 + 1));
        }
        assert_eq!(c.scenes().len(), 1);
    }

    #[test]
    fn a_still_screen_hides_nothing() {
        let mut c = Case::default();
        c.work("A", "mail", 0, 10);
        c.work("A", "code", 10, 20);
        // The same all the time, stored again every 5 minutes.
        for i in 0..4 {
            c.page("B", i as f64 * 5.0, &about("chat", 0));
        }
        assert_eq!(c.scenes(), [(0, 10), (10, 10)]);
    }

    /// A system monitor: always other numbers, and some of the same names.
    fn monitor(c: &mut Case, screen: &str, minutes: u64, every: f64) {
        for i in 0..(minutes as f64 * 60.0 / every) as u64 {
            let names: Vec<String> = (0..60)
                .filter(|n| (n * 7 + i * 3) % 5 != 0)
                .map(|n| format!("{}{}", about("proc", n).replace(' ', ""), i * n))
                .collect();
            c.page(screen, i as f64 * every / 60.0, &names.join(" "));
        }
    }

    #[test]
    fn a_restless_screen_neither_hides_nor_leads() {
        // Read at every capture, or as rarely as a busy PC allows.
        for every in [5.0, 20.0, 45.0] {
            let mut c = Case::default();
            c.work("A", "mail", 0, 10);
            c.work("A", "code", 10, 20);
            monitor(&mut c, "M", 20, every);
            c.0.sort();
            let scenes = cut(&c.0, &Params::default());
            assert!(scenes.iter().all(|s| s.screens[0] == "A"), "{scenes:?}");
            let starts: Vec<u64> = c.scenes().iter().map(|s| s.0).collect();
            assert_eq!(starts, [0, 10], "{every}");
        }
        // By itself, it is one thing.
        let mut c = Case::default();
        monitor(&mut c, "M", 20, 5.0);
        assert_eq!(c.scenes().len(), 1);
    }

    /// Letters that the reader makes of a small, changing picture: other ones
    /// almost every time.
    fn misread(n: u64) -> String {
        let mut x = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (0..3)
            .map(|_| {
                x = x
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let letters: String = (0..5)
                    .map(|i| char::from(b'a' + ((x >> (i * 5 + 20)) % 26) as u8))
                    .collect();
                letters
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn a_still_screen_with_a_widget_is_one_scene() {
        // Hours of the same desktop, read again at every change of a small
        // monitor on it: the same labels, other numbers, and a few words
        // read wrong each time.
        let mut c = Case::default();
        let mut i = 0;
        for minute in 0..8 * 60 {
            for second in (0..60).step_by(5) {
                i += 1;
                let text = format!("Memory Network Processes {} {}", i * 7, misread(i));
                c.page("A", minute as f64 + second as f64 / 60.0, &text);
            }
        }
        assert_eq!(c.scenes(), [(0, 480)]);
    }

    #[test]
    fn misread_words_do_not_hide_a_change() {
        let mut c = Case::default();
        for i in 0..20 * 12 {
            let minute = i as f64 / 12.0;
            let topic = if minute < 10.0 { "mail" } else { "code" };
            let text = format!("{} {}", about(topic, i / 12), misread(i));
            c.page("A", minute, &text);
        }
        assert_eq!(c.scenes(), [(0, 10), (10, 10)]);
    }

    #[test]
    fn conversations_stay_whole() {
        let mut c = Case::default();
        c.work("A", "mail", 0, 10);
        c.work("A", "code", 10, 20);
        c.say(5, 15);
        assert_eq!(c.scenes().len(), 1);
        // A few words are not a conversation.
        let mut c = Case::default();
        c.work("A", "mail", 0, 10);
        c.work("A", "code", 10, 20);
        c.say(9, 11);
        assert_eq!(c.scenes().len(), 2);
    }

    #[test]
    fn long_scenes_are_divided() {
        let mut c = Case::default();
        c.work("A", "code", 0, 100);
        let scenes = c.scenes();
        assert!(scenes.iter().all(|(_, n)| *n <= 30), "{scenes:?}");
        assert!((100..=104).contains(&scenes.iter().map(|s| s.1).sum::<u64>()));
        // Also when there is nothing to read.
        let mut c = Case::default();
        c.say(0, 100);
        assert!(c.scenes().iter().all(|(_, n)| *n <= 30));
    }

    #[test]
    fn pauses_gaps_and_moved_screens_cut() {
        let mut c = Case::default();
        c.work("A", "code", 0, 5);
        c.event(5, Event::Paused(Reason::Locked));
        c.event(6, Event::Resumed);
        c.work("A", "code", 6, 10);
        // Nothing noted: a crash, perhaps.
        c.work("A", "code", 20, 25);
        let screens = |x| {
            vec![Screen {
                name: "A".into(),
                place: [x, 0, 100, 100],
                pixels: [100, 100],
            }]
        };
        c.event(0, Event::Screens(screens(0)));
        c.event(22, Event::Screens(screens(0)));
        assert_eq!(c.scenes(), [(0, 5), (6, 4), (20, 5)]);

        let mut c = Case::default();
        c.event(0, Event::Screens(screens(0)));
        c.work("A", "code", 0, 10);
        c.event(5, Event::Screens(screens(50)));
        assert_eq!(c.scenes().len(), 2);
    }

    #[test]
    fn scenes_neither_overlap_nor_leave_anything_out() {
        let mut c = Case::default();
        c.work("A", "mail", 0, 40);
        c.work("B", "code", 13, 70);
        c.say(30, 50);
        c.0.sort();
        let scenes = cut(&c.0, &Params::default());
        assert!(scenes.windows(2).all(|w| w[0].end <= w[1].start));
        for page in &c.0.pages {
            assert_eq!(
                scenes.iter().filter(|s| s.contains(page.unix_ms)).count(),
                1
            );
        }
        // The screen that changes most comes first.
        assert_eq!(scenes.last().unwrap().screens[0], "B");
        assert!(cut(&Day::default(), &Params::default()).is_empty());
    }
}
