//! Silero VAD: how likely it is that somebody speaks, every 32 ms.

use anyhow::{Context, Result};
use wayrecall_onnx::{fail, from_memory, ort, Session, Tensor};

const MODEL: &[u8] = include_bytes!("../models/silero_vad.onnx");
pub const WINDOW: usize = 512;
/// Samples of the previous window that go in again.
const CONTEXT: usize = 64;
const STATE: [usize; 3] = [2, 1, 128];

pub struct Vad {
    session: Session,
    state: Vec<f32>,
    context: Vec<f32>,
}

impl Vad {
    pub fn new() -> Result<Self> {
        Ok(Self {
            session: from_memory(MODEL, 1)?,
            state: vec![0.0; STATE.iter().product()],
            context: vec![0.0; CONTEXT],
        })
    }

    /// What follows has nothing to do with what came before.
    pub fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
    }

    pub fn speech(&mut self, window: &[f32]) -> Result<f32> {
        let mut input = std::mem::take(&mut self.context);
        input.extend_from_slice(window);
        self.context = window[window.len() - CONTEXT..].to_vec();
        let input = Tensor::from_array(([1, input.len()], input)).map_err(fail)?;
        let state = Tensor::from_array((STATE, self.state.clone())).map_err(fail)?;
        let rate = Tensor::from_array(([0usize; 0], vec![i64::from(crate::RATE)])).map_err(fail)?;
        let output = self
            .session
            .run(ort::inputs!["input" => input, "state" => state, "sr" => rate])
            .map_err(fail)?;
        let (_, next) = output["stateN"].try_extract_tensor::<f32>().map_err(fail)?;
        self.state.copy_from_slice(next);
        let (_, p) = output["output"].try_extract_tensor::<f32>().map_err(fail)?;
        p.first().copied().context("no output")
    }
}
