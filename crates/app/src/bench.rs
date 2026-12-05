//! How long the cards take to show their pictures, on a real archive, as the
//! app asks for them when it opens and then a page further down: as it is,
//! and with each way of making it quicker. Not run unless asked:
//!
//! ```sh
//! read -rs WAYRECALL_PASSPHRASE && export WAYRECALL_PASSPHRASE
//! cargo test -p wayrecall-app --release bench -- --ignored --nocapture
//! ```
//!
//! WAYRECALL_ARCHIVE: another archive. WAYRECALL_CARDS: cards on a page (16:
//! four by four, as in a window of the size it opens with).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use wayrecall_core::store::{Found, Reader, Store};
use wayrecall_view::{video, Catalog, Day, Params, Scene};
use zeroize::Zeroizing;

use crate::frames::{Frames, How};
use crate::worker::{self, Key, Size};
use crate::{home, prefs::Prefs, times};

fn cards_on_a_page() -> usize {
    std::env::var("WAYRECALL_CARDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(16)
}

#[derive(Clone, Copy)]
struct Way {
    name: &'static str,
    /// Reduced pictures for small cards too, not only tiny ones.
    reduced_small: bool,
    /// For pictures of cards at rest: only it, or its whole pack.
    how: How,
    /// Taking pictures at once, each with its own decoders.
    workers: usize,
}

const AS_IS: Way = Way {
    name: "as it is",
    reduced_small: false,
    how: How::All,
    workers: 1,
};

const WAYS: [Way; 6] = [
    AS_IS,
    Way {
        name: "1: reduced for small cards",
        reduced_small: true,
        ..AS_IS
    },
    Way {
        name: "2: only up to the picture",
        how: How::One,
        ..AS_IS
    },
    Way {
        name: "3b: 4 workers",
        workers: 4,
        ..AS_IS
    },
    Way {
        name: "2+3b",
        how: How::One,
        workers: 4,
        ..AS_IS
    },
    Way {
        name: "1+2+3b",
        reduced_small: true,
        how: How::One,
        workers: 4,
    },
];

/// What the cards of these scenes ask for, in the order they ask.
fn asked(prefs: &Prefs, cards: &[(Arc<Day>, Scene)], way: Way) -> Vec<(Key, Found)> {
    let mut all: Vec<(Key, Found)> = Vec::new();
    for (day, scene) in cards {
        let at = home::resting(day, scene);
        let (layout, size) = home::card_screens(prefs, day, scene, at);
        let reduced = size == Size::Tiny || way.reduced_small;
        for s in &layout.screens {
            if let Some(shot) = home::card_shot(day, scene, &s.name, at, reduced) {
                let key = crate::ui::key(&shot.found, size);
                if !all.iter().any(|(k, _)| *k == key) {
                    all.push((key, shot.found.clone()));
                }
            }
        }
    }
    all
}

fn ms(d: Duration) -> String {
    format!("{:>6.0} ms", d.as_secs_f64() * 1000.0)
}

/// How long until each picture is there, from when they were asked.
struct Took {
    done: Vec<Duration>,
    failed: usize,
    packs: usize,
    reading: Duration,
    decoded: usize,
    decoding: Duration,
}

fn take(reader: &Reader, frames: &mut [Frames], asked: &[(Key, Found)], how: How) -> Took {
    // Pictures of a pack go to the same worker, that reads it once.
    let mut lists: Vec<Vec<&(Key, Found)>> = vec![Vec::new(); frames.len()];
    let mut of_pack: HashMap<String, usize> = HashMap::new();
    for ask in asked {
        let next = of_pack.len() % frames.len();
        let i = *of_pack.entry(ask.0.pack.clone()).or_insert(next);
        lists[i].push(ask);
    }
    let before: Vec<_> = frames.iter().map(|f| f.stats).collect();
    let started = Instant::now();
    let results: Vec<(Vec<Duration>, usize)> = std::thread::scope(|scope| {
        let running: Vec<_> = frames
            .iter_mut()
            .zip(&lists)
            .map(|(frames, list)| {
                scope.spawn(move || {
                    let (mut done, mut failed) = (Vec::new(), 0);
                    // The worker takes the last asked first.
                    for (key, found) in list.iter().rev().copied() {
                        if worker::picture(reader, frames, found, key, how).is_err() {
                            failed += 1;
                        }
                        done.push(started.elapsed());
                    }
                    (done, failed)
                })
            })
            .collect();
        running.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut took = Took {
        done: results.iter().flat_map(|r| r.0.clone()).collect(),
        failed: results.iter().map(|r| r.1).sum(),
        packs: 0,
        reading: Duration::ZERO,
        decoded: 0,
        decoding: Duration::ZERO,
    };
    took.done.sort();
    for (f, b) in frames.iter().zip(before) {
        took.packs += f.stats.packs - b.packs;
        took.reading += f.stats.reading - b.reading;
        took.decoded += f.stats.decoded - b.decoded;
        took.decoding += f.stats.decoding - b.decoding;
    }
    took
}

fn kinds(asked: &[(Key, Found)]) -> String {
    let videos = asked
        .iter()
        .filter(|(_, f)| f.info.media == video::MEDIA)
        .count();
    let small = asked.iter().filter(|(k, _)| k.size == Size::Small).count();
    format!(
        "{} pictures: {videos} video, {} JPEG; {small} small, {} tiny",
        asked.len(),
        asked.len() - videos,
        asked.len() - small
    )
}

fn line(page: &str, asked: &[(Key, Found)], took: &Took) {
    let at = |share: f64| {
        let n = took.done.len();
        took.done
            .get(((n as f64 * share).ceil() as usize).clamp(1, n.max(1)) - 1)
            .copied()
            .unwrap_or_default()
    };
    println!(
        "  {page:<9} first {} | half {} | all {} | {:>3} packs {} | {:>5} decoded {} (CPU, all workers){}",
        ms(at(0.0)),
        ms(at(0.5)),
        ms(at(1.0)),
        took.packs,
        ms(took.reading),
        took.decoded,
        ms(took.decoding),
        match took.failed {
            0 => String::new(),
            n => format!(" | {n} failed"),
        }
    );
    let _ = asked;
}

#[test]
#[ignore = "needs a real archive and its passphrase"]
fn bench() -> Result<()> {
    let dir = match std::env::var_os("WAYRECALL_ARCHIVE") {
        Some(dir) => dir.into(),
        None => crate::archive(None)?,
    };
    let passphrase = Zeroizing::new(
        std::env::var("WAYRECALL_PASSPHRASE").context("WAYRECALL_PASSPHRASE is not set")?,
    );
    let started = Instant::now();
    let store = Store::open(&dir)?;
    let account = store.sealed_account()?.unlock(&passphrase)?;
    // From the bucket, for what is no longer here.
    let reader = wayrecall_storage::reader(&store, &account)?;
    println!("unlocked in {}", ms(started.elapsed()));

    let started = Instant::now();
    let dates = worker::dates(&reader);
    let mut catalog = Catalog::new(reader);
    let (params, prefs) = (Params::default(), Prefs::load());
    let per_page = cards_on_a_page();
    // Newest day first, and within a day the newest scene first.
    let mut cards: Vec<(Arc<Day>, Scene)> = Vec::new();
    for date in &dates {
        let (from, to) = times::bounds(*date);
        let (day, _) = catalog.day(from, to);
        let scenes = wayrecall_view::cut(&day, &params);
        cards.extend(scenes.into_iter().rev().map(|s| (day.clone(), s)));
        if cards.len() >= 2 * per_page {
            break;
        }
    }
    println!(
        "{} cards of {} days read and cut in {}",
        cards.len(),
        dates.len(),
        ms(started.elapsed())
    );
    let first = &cards[..per_page.min(cards.len())];
    let next = &cards[first.len()..(2 * per_page).min(cards.len())];
    let reader = catalog.reader();

    // Once to bring the packs into the page cache, so that every way
    // finds the disk alike.
    let mut warm = vec![Frames::default()];
    take(reader, &mut warm, &asked(&prefs, &cards, AS_IS), How::One);
    take(reader, &mut warm, &asked(&prefs, &cards, WAYS[1]), How::One);

    for way in WAYS {
        let mut frames: Vec<Frames> = (0..way.workers).map(|_| Frames::default()).collect();
        let (a, b) = (asked(&prefs, first, way), asked(&prefs, next, way));
        println!("{} — opening {}; next {}", way.name, kinds(&a), kinds(&b));
        let took = take(reader, &mut frames, &a, way.how);
        line("opening", &a, &took);
        let took = take(reader, &mut frames, &b, way.how);
        line("next page", &b, &took);
    }
    Ok(())
}
