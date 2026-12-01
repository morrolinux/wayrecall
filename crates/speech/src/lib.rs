//! Finds speech in recorded sound and writes it down.
//!
//! Silero VAD, embedded, finds where somebody speaks; Parakeet TDT v3, 670 MB
//! and installed apart, writes down only that. It knows 25 European languages
//! and tells them apart by itself.

mod listener;
pub mod model;
mod parakeet;
mod vad;

pub use listener::{Listener, Speech};
pub use parakeet::Transcriber;

/// Samples per second of everything here.
pub const RATE: u32 = 16_000;
