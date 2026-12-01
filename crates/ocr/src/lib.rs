//! Reads the text on a screenshot.
//!
//! Two small networks, PP-OCRv6 tiny: one finds the lines, the other reads
//! them one by one. Lines already read are recognised by their pixels and not
//! read again, which on a screen is most of them.

mod cache;
mod detect;
mod engine;
mod resize;
mod snap;

use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{ensure, Result};

use cache::Cache;
use engine::{Detector, Recognizer};

/// 8-bit RGB without padding.
#[derive(Clone, Copy)]
pub struct Picture<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
}

/// Pixels, right and bottom excluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}

impl Rect {
    fn width(&self) -> usize {
        self.right - self.left
    }

    fn height(&self) -> usize {
        self.bottom - self.top
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub place: Rect,
    pub text: String,
}

/// Below this average confidence it is rarely text at all.
const MIN_CONFIDENCE: f32 = 0.5;

pub struct Ocr {
    detector: Detector,
    /// One per thread.
    recognizers: Vec<Recognizer>,
    cache: Cache,
    read: usize,
}

impl Ocr {
    pub fn new(threads: usize) -> Result<Self> {
        ensure!((1..=64).contains(&threads), "between 1 and 64 threads");
        let environment = engine::environment()?;
        Ok(Self {
            detector: Detector::new(environment, threads)?,
            recognizers: (0..threads)
                .map(|_| Recognizer::new(environment))
                .collect::<Result<_>>()?,
            cache: Cache::default(),
            read: 0,
        })
    }

    /// Lines actually read by the last call, and not remembered.
    pub fn lines_read(&self) -> usize {
        self.read
    }

    /// The text, from top to bottom.
    pub fn read(&mut self, picture: &Picture) -> Result<Vec<Line>> {
        ensure!(
            picture.width > 0
                && picture.height > 0
                && picture.data.len() == picture.width * picture.height * 3,
            "picture size"
        );
        let places = snap::lines(picture, &self.detector.find(picture)?);
        let keys: Vec<u128> = places.iter().map(|p| cache::key(picture, p)).collect();
        self.cache.next_picture();
        let mut texts: Vec<Option<String>> = keys.iter().map(|k| self.cache.get(*k)).collect();
        // Widest first, so that the threads finish together.
        let mut todo: Vec<usize> = (0..places.len()).filter(|i| texts[*i].is_none()).collect();
        todo.sort_by_key(|i| std::cmp::Reverse(places[*i].width() * 100 / places[*i].height()));
        self.read = todo.len();

        let next = AtomicUsize::new(0);
        let done: Vec<Vec<(usize, String)>> = std::thread::scope(|scope| {
            let workers: Vec<_> = self
                .recognizers
                .iter_mut()
                .map(|recognizer| {
                    let (next, todo, places) = (&next, &todo, &places);
                    scope.spawn(move || -> Result<Vec<(usize, String)>> {
                        let mut done = Vec::new();
                        while let Some(i) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let (text, confidence) = recognizer
                                .read(picture, &snap::with_margin(picture, &places[*i]))?;
                            let keep = confidence >= MIN_CONFIDENCE;
                            done.push((*i, if keep { text } else { String::new() }));
                        }
                        Ok(done)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().map_err(|_| anyhow::anyhow!("reading panicked"))?)
                .collect::<Result<_>>()
        })?;
        for (i, text) in done.into_iter().flatten() {
            self.cache.put(keys[i], text.clone());
            texts[i] = Some(text);
        }

        let mut lines: Vec<Line> = places
            .into_iter()
            .zip(texts)
            .filter_map(|(place, text)| {
                let text = text?.trim().to_owned();
                (!text.is_empty()).then_some(Line { place, text })
            })
            .collect();
        lines.sort_by_key(|l| (l.place.top, l.place.left));
        Ok(lines)
    }
}
