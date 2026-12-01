//! ONNX Runtime, set up the same way for text and speech.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{anyhow, Result};
use ort::environment::Environment;
use ort::session::builder::{GraphOptimizationLevel, SessionBuilder};

pub use ort;
pub use ort::session::Session;
pub use ort::value::Tensor;

// ort's errors carry the builder back and are not plain errors.
pub fn fail(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("ONNX Runtime: {e}")
}

/// ONNX Runtime allows one per process.
fn environment() -> Result<&'static Environment> {
    static ONLY: Mutex<Option<&'static Environment>> = Mutex::new(None);
    let mut only = ONLY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(environment) = *only {
        return Ok(environment);
    }
    let environment = &*Box::leak(Box::new(ort::init().build().map_err(fail)?));
    *only = Some(environment);
    Ok(environment)
}

fn builder(threads: usize) -> Result<SessionBuilder> {
    Session::builder(environment()?)
        .map_err(fail)?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(fail)?
        .with_intra_threads(threads)
        .map_err(fail)?
        // Waiting threads must not burn CPU.
        .with_intra_op_spinning(false)
        .map_err(fail)?
        // Both keep memory from growing with the largest input ever seen.
        .with_memory_pattern(false)
        .map_err(fail)?
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
        .map_err(fail)
}

pub fn from_memory(model: &[u8], threads: usize) -> Result<Session> {
    builder(threads)?.commit_from_memory(model).map_err(fail)
}

pub fn from_file(model: &Path, threads: usize) -> Result<Session> {
    // The large model: a quarter less memory, a tenth slower.
    builder(threads)?
        .with_prepacking(false)
        .map_err(fail)?
        .commit_from_file(model)
        .map_err(fail)
}
