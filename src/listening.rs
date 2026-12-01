//! Writes down what was recorded, in the background.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use wayrecall_audio::Piece;
use wayrecall_core::speech::Utterance;
use wayrecall_speech::{Listener, Transcriber, RATE};

use crate::audio::Source;

/// Encoded sound that may wait, about 20 MB per track. Older one is stored but
/// not written down.
const MAX_WAITING_MS: u64 = 2 * 60 * 60 * 1000;
/// Without sound for this long, what was said last is complete.
const SILENCE: Duration = Duration::from_secs(40);
/// The model takes almost 1 GB: it is dropped when nobody speaks.
const IDLE: Duration = Duration::from_secs(5 * 60);
const THREADS: usize = 2;

pub struct Said {
    pub source: Source,
    pub said: Vec<Utterance>,
}

#[derive(Default)]
struct Queue {
    pieces: VecDeque<(Source, Piece)>,
    waiting_ms: u64,
    skipped: u64,
    stopping: bool,
}

impl Queue {
    fn push(&mut self, source: Source, piece: Piece) {
        self.waiting_ms += piece.ms;
        self.pieces.push_back((source, piece));
        while self.waiting_ms > MAX_WAITING_MS {
            let Some((_, old)) = self.pieces.pop_front() else {
                break;
            };
            self.waiting_ms -= old.ms;
            self.skipped += 1;
        }
    }

    fn pop(&mut self) -> Option<(Source, Piece)> {
        let (source, piece) = self.pieces.pop_front()?;
        self.waiting_ms -= piece.ms;
        Some((source, piece))
    }
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

pub struct Listening {
    shared: Arc<Shared>,
    said: mpsc::Receiver<Said>,
    thread: Option<JoinHandle<()>>,
}

impl Listening {
    pub fn start(model: PathBuf) -> Result<Self> {
        wayrecall_speech::model::check(&model)?;
        let shared = Arc::new(Shared::default());
        let (tx, said) = mpsc::channel();
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("listening".into())
            .spawn(move || {
                // Threads started from here inherit it.
                let _ = rustix::process::nice(19);
                work(&worker, &model, &tx);
            })?;
        Ok(Self {
            shared,
            said,
            thread: Some(thread),
        })
    }

    pub fn submit(&self, source: Source, piece: Piece) {
        if self.thread.as_ref().is_none_or(JoinHandle::is_finished) {
            return;
        }
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.push(source, piece);
        self.shared.wake.notify_one();
    }

    /// What has been written down since the last call.
    pub fn said(&self) -> Vec<Said> {
        self.said.try_iter().collect()
    }

    /// Writes down what is waiting, as long as there is time. Also says how
    /// many pieces were not.
    pub fn finish(mut self, time: Duration) -> (Vec<Said>, u64) {
        {
            let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.stopping = true;
            self.shared.wake.notify_one();
        }
        let deadline = Instant::now() + time;
        let mut all = Vec::new();
        while let Ok(said) = self
            .said
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            all.push(said);
        }
        if let Some(thread) = self.thread.take().filter(JoinHandle::is_finished) {
            let _ = thread.join();
        }
        let queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        (all, queue.skipped + queue.pieces.len() as u64)
    }
}

/// The model, in memory only while needed.
struct Writer<'a> {
    model: &'a Path,
    loaded: Option<Transcriber>,
    used: Instant,
}

impl Writer<'_> {
    /// Nothing to write now.
    fn rest(&mut self) {
        if self.loaded.is_some() && self.used.elapsed() >= IDLE {
            self.loaded = None;
            // glibc would keep hundreds of megabytes of it.
            // SAFETY: no preconditions.
            #[cfg(target_env = "gnu")]
            unsafe {
                libc::malloc_trim(0);
            }
        }
    }

    fn write(&mut self, samples: &[f32]) -> Result<String> {
        self.used = Instant::now();
        let transcriber = match &mut self.loaded {
            Some(transcriber) => transcriber,
            None => self.loaded.insert(Transcriber::new(self.model, THREADS)?),
        };
        let text = transcriber.transcribe(samples);
        self.used = Instant::now();
        text
    }
}

fn work(shared: &Shared, model: &Path, done: &mpsc::Sender<Said>) {
    let mut listeners: HashMap<&'static str, (Source, Listener)> = HashMap::new();
    let mut writer = Writer {
        model,
        loaded: None,
        used: Instant::now(),
    };
    let mut reported = false;
    let mut report = |e: anyhow::Error| {
        if !reported {
            reported = true;
            eprintln!("writing down what is said: {e:#}");
        }
    };
    loop {
        let (next, stopping) = {
            let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            if queue.pieces.is_empty() && !queue.stopping {
                (queue, _) = shared
                    .wake
                    .wait_timeout(queue, SILENCE)
                    .unwrap_or_else(|e| e.into_inner());
            }
            (queue.pop(), queue.stopping)
        };
        let mut found = Vec::new();
        match &next {
            Some((source, piece)) => match hear(&mut listeners, *source, piece) {
                Ok(speech) => found.extend(speech.into_iter().map(|s| (*source, s))),
                Err(e) => report(e),
            },
            // Silence, or the end.
            None => {
                for (source, listener) in listeners.values_mut() {
                    found.extend(listener.flush().map(|s| (*source, s)));
                }
            }
        }
        if found.is_empty() {
            writer.rest();
        }
        for (source, speech) in found {
            match writer.write(&speech.samples) {
                Ok(text) if text.is_empty() => {}
                Ok(text) => {
                    let said = vec![Utterance {
                        unix_ms: speech.unix_ms,
                        ms: speech.ms(),
                        text,
                    }];
                    if done.send(Said { source, said }).is_err() {
                        return;
                    }
                }
                Err(e) => report(e),
            }
        }
        if next.is_none() && stopping {
            return;
        }
    }
}

fn hear(
    listeners: &mut HashMap<&'static str, (Source, Listener)>,
    source: Source,
    piece: &Piece,
) -> Result<Vec<wayrecall_speech::Speech>> {
    let samples = wayrecall_audio::decode(&piece.file, RATE)?;
    let (_, listener) = match listeners.entry(source.name()) {
        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
        std::collections::hash_map::Entry::Vacant(e) => e.insert((source, Listener::new()?)),
    };
    listener.push(piece.unix_ms, &samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_much_waiting_drops_the_oldest() {
        let mut queue = Queue::default();
        let n = MAX_WAITING_MS / 30_000;
        for i in 0..n + 3 {
            queue.push(
                Source::Mic,
                Piece {
                    unix_ms: i,
                    ms: 30_000,
                    file: Vec::new(),
                },
            );
        }
        assert_eq!(queue.skipped, 3);
        assert_eq!(queue.pop().unwrap().1.unix_ms, 3);
        while queue.pop().is_some() {}
        assert_eq!(queue.waiting_ms, 0);
    }
}
