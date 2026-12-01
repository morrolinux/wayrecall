//! Reading the text in the background, without delaying the captures.

use std::collections::VecDeque;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use wayrecall_core::text::Line;
use wayrecall_ocr::{Ocr, Picture};

use crate::capture::pixels::RgbImage;

/// Share of one core that reading may take, on average. A screen that changes
/// all the time is read less often; newer pictures take the place of older.
const SHARE: f64 = 0.4;
const LONGEST_PAUSE: Duration = Duration::from_secs(20);

struct Job {
    unix_ms: u64,
    output: String,
    image: Arc<RgbImage>,
}

pub struct Page {
    pub unix_ms: u64,
    pub output: String,
    pub lines: Vec<Line>,
}

#[derive(Default)]
struct Queue {
    /// At most one per screen: a newer picture takes the place of one that
    /// was not read in time.
    jobs: VecDeque<Job>,
    skipped: u64,
    stopping: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

pub struct Reading {
    shared: Arc<Shared>,
    pages: mpsc::Receiver<Page>,
    thread: Option<JoinHandle<()>>,
}

impl Reading {
    pub fn start(threads: usize) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        let (tx, pages) = mpsc::channel();
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("reading".into())
            .spawn(move || {
                // Never in the way of what the user is doing. Threads started
                // from here inherit it.
                let _ = rustix::process::nice(19);
                let ocr = match Ocr::new(threads) {
                    Ok(ocr) => ocr,
                    Err(e) => {
                        eprintln!("text will not be read: {e:#}");
                        return;
                    }
                };
                work(&worker, ocr, threads, &tx);
            })?;
        Ok(Self {
            shared,
            pages,
            thread: Some(thread),
        })
    }

    pub fn submit(&self, unix_ms: u64, output: &str, image: Arc<RgbImage>) {
        // Nobody would ever take it.
        if self.thread.as_ref().is_none_or(JoinHandle::is_finished) {
            return;
        }
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = queue.jobs.iter().position(|j| j.output == output) {
            queue.jobs.remove(i);
            queue.skipped += 1;
        }
        queue.jobs.push_back(Job {
            unix_ms,
            output: output.to_owned(),
            image,
        });
        self.shared.wake.notify_one();
    }

    /// What has been read since the last call.
    pub fn pages(&self) -> Vec<Page> {
        self.pages.try_iter().collect()
    }

    /// Pictures that were never read, as newer ones came first.
    pub fn skipped(&self) -> u64 {
        let queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.skipped
    }

    /// Reads what is waiting, as long as there is time.
    pub fn finish(mut self, time: Duration) -> Vec<Page> {
        {
            let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.stopping = true;
            self.shared.wake.notify_one();
        }
        let deadline = Instant::now() + time;
        let mut pages = Vec::new();
        // Ends when the thread drops its side.
        while let Ok(page) = self
            .pages
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            pages.push(page);
        }
        if let Some(thread) = self.thread.take().filter(JoinHandle::is_finished) {
            let _ = thread.join();
        }
        pages
    }
}

/// After that much work, until when to leave the CPU alone.
fn pause(worked: Duration, threads: usize) -> Duration {
    let cpu = worked.as_secs_f64() * threads as f64;
    let pause = (cpu / SHARE - worked.as_secs_f64()).max(0.0);
    Duration::from_secs_f64(pause).min(LONGEST_PAUSE)
}

fn work(shared: &Shared, mut ocr: Ocr, threads: usize, done: &mpsc::Sender<Page>) {
    let mut reported = false;
    let mut not_before = Instant::now();
    loop {
        let job = {
            let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let rest = not_before.saturating_duration_since(Instant::now());
                if rest.is_zero() || queue.stopping {
                    if let Some(job) = queue.jobs.pop_front() {
                        break job;
                    }
                    if queue.stopping {
                        return;
                    }
                    queue = shared.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
                } else {
                    (queue, _) = shared
                        .wake
                        .wait_timeout(queue, rest)
                        .unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        let picture = Picture {
            data: &job.image.data,
            width: job.image.width as usize,
            height: job.image.height as usize,
        };
        let started = Instant::now();
        let read = ocr.read(&picture);
        not_before = Instant::now() + pause(started.elapsed(), threads);
        match read {
            Ok(lines) => {
                let lines = lines
                    .into_iter()
                    .map(|l| Line {
                        place: [
                            l.place.left as u32,
                            l.place.top as u32,
                            (l.place.right - l.place.left) as u32,
                            (l.place.bottom - l.place.top) as u32,
                        ],
                        text: l.text,
                    })
                    .collect();
                let page = Page {
                    unix_ms: job.unix_ms,
                    output: job.output,
                    lines,
                };
                if done.send(page).is_err() {
                    return;
                }
            }
            Err(e) if !reported => {
                reported = true;
                eprintln!("reading {}: {e:#}", job.output);
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_keep_the_share() {
        // 2 s on two threads are 4 s of CPU: 10 s at 40%, 8 of them resting.
        let rest = pause(Duration::from_secs(2), 2);
        assert!((rest.as_secs_f64() - 8.0).abs() < 1e-6);
        assert!(pause(Duration::from_millis(80), 2) < Duration::from_millis(400));
        assert_eq!(pause(Duration::from_secs(60), 8), LONGEST_PAUSE);
    }
}
