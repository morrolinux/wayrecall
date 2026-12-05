//! Sends closed packs to the bucket while recording, from a thread of its
//! own: a slow network never holds up capture.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use wayrecall_core::remote::{Config, Uploader};
use wayrecall_core::store::Store;
use wayrecall_storage::S3;

/// How long one step may send before looking at the stop signal again.
const STEP: Duration = Duration::from_secs(20);
/// Between looks when there is nothing to send.
const IDLE: Duration = Duration::from_secs(10);
/// Waits after a failure, doubling up to the last.
const RETRY_FIRST: Duration = Duration::from_secs(10);
const RETRY_MOST: Duration = Duration::from_secs(5 * 60);
/// What waits here is measured this often.
const MEASURE_EVERY: Duration = Duration::from_secs(60);

pub struct Upload {
    stop: mpsc::Sender<Duration>,
    thread: Option<JoinHandle<()>>,
    full: Arc<AtomicBool>,
}

impl Upload {
    pub fn start(store: &Store, config: &Config) -> Result<Self> {
        let bucket = Arc::new(S3::writer(config)?);
        let mut uploader = Uploader::open(store, config, bucket)?;
        let (stop, signal) = mpsc::channel::<Duration>();
        let full = Arc::new(AtomicBool::new(false));
        let (store, limit) = (store.clone(), config.buffer_bytes);
        let thread_full = full.clone();
        let thread = std::thread::Builder::new()
            .name("upload".into())
            .spawn(move || {
                let mut failing: Option<String> = None;
                let mut retry = RETRY_FIRST;
                let mut measured: Option<Instant> = None;
                let mut until: Option<Instant> = None;
                loop {
                    if measured.is_none_or(|m| m.elapsed() >= MEASURE_EVERY) {
                        measured = Some(Instant::now());
                        if let Ok(bytes) = store.local_bytes() {
                            thread_full.store(bytes >= limit, Ordering::Relaxed);
                        }
                    }
                    let budget =
                        until.map_or(STEP, |u| u.saturating_duration_since(Instant::now()));
                    let wait = match uploader.step(budget) {
                        Ok(progress) => {
                            if failing.take().is_some() {
                                eprintln!("sending to the bucket again");
                            }
                            retry = RETRY_FIRST;
                            if progress.deleted > 0 {
                                eprintln!(
                                    "{} packs past their retention deleted from the bucket",
                                    progress.deleted
                                );
                            }
                            if progress.done || progress.packs == 0 {
                                if until.is_some() {
                                    return;
                                }
                                IDLE
                            } else {
                                Duration::ZERO
                            }
                        }
                        Err(e) => {
                            let said = format!("{e:#}");
                            // Once, not at every try.
                            if failing.as_ref() != Some(&said) {
                                eprintln!("sending to the bucket: {said}; trying again later");
                                failing = Some(said);
                            }
                            if until.is_some() {
                                return;
                            }
                            let wait = retry;
                            retry = (retry * 2).min(RETRY_MOST);
                            wait
                        }
                    };
                    if until.is_some_and(|u| Instant::now() >= u) {
                        return;
                    }
                    match signal.recv_timeout(wait) {
                        Ok(within) => until = Some(Instant::now() + within),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
            full,
        })
    }

    /// What waits to be sent has reached the limit: recording pauses.
    pub fn full(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }

    /// Sends what it can within `within`, then stops; the rest goes at the
    /// next start.
    pub fn finish(mut self, within: Duration) {
        let _ = self.stop.send(within);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
