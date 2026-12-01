//! Parakeet TDT 0.6b v3: sound to features, features to frames of 80 ms, and
//! frames to pieces of words, one after the other.

use std::path::Path;

use anyhow::{ensure, Context, Result};
use wayrecall_onnx::{fail, from_file, ort, Session, Tensor};

use crate::model;

const STATE: [usize; 3] = [2, 1, 640];
const ENCODED: usize = 1024;
/// More than this for one frame means that it got stuck.
const MAX_PER_FRAME: usize = 10;

pub struct Transcriber {
    features: Session,
    encoder: Session,
    decoder: Session,
    /// Pieces of words; the last is the blank.
    vocabulary: Vec<String>,
}

impl Transcriber {
    pub fn new(dir: &Path, threads: usize) -> Result<Self> {
        model::check(dir)?;
        let text = std::fs::read_to_string(dir.join(model::VOCABULARY))?;
        let vocabulary: Vec<String> = text
            .lines()
            .map(|line| {
                let (piece, _) = line.rsplit_once(' ').context("vocabulary")?;
                Ok(piece.replace('\u{2581}', " "))
            })
            .collect::<Result<_>>()?;
        ensure!(
            vocabulary.last().is_some_and(|v| v == "<blk>"),
            "vocabulary"
        );
        Ok(Self {
            features: from_file(&dir.join(model::FEATURES), 1)?,
            encoder: from_file(&dir.join(model::ENCODER), threads)?,
            // Small steps: more threads only wait for each other.
            decoder: from_file(&dir.join(model::DECODER), 1)?,
            vocabulary,
        })
    }

    /// Empty if nothing is said.
    pub fn transcribe(&mut self, samples: &[f32]) -> Result<String> {
        let (frames, count) = self.encode(samples)?;
        let blank = self.vocabulary.len() - 1;
        let (mut state1, mut state2) = (zeros(), zeros());
        let (mut last, mut text) = (blank, String::new());
        let (mut t, mut here) = (0, 0);
        while t < count {
            // The encoder's output goes by feature first.
            let frame: Vec<f32> = (0..ENCODED)
                .map(|i| frames[i * (frames.len() / ENCODED) + t])
                .collect();
            let output = self
                .decoder
                .run(ort::inputs![
                    "encoder_outputs" => Tensor::from_array(([1, ENCODED, 1], frame)).map_err(fail)?,
                    "targets" => Tensor::from_array(([1usize, 1], vec![i32::try_from(last)?])).map_err(fail)?,
                    "target_length" => Tensor::from_array(([1usize], vec![1i32])).map_err(fail)?,
                    "input_states_1" => Tensor::from_array((STATE, state1.clone())).map_err(fail)?,
                    "input_states_2" => Tensor::from_array((STATE, state2.clone())).map_err(fail)?,
                ])
                .map_err(fail)?;
            let (_, scores) = output["outputs"]
                .try_extract_tensor::<f32>()
                .map_err(fail)?;
            ensure!(scores.len() > self.vocabulary.len(), "unexpected output");
            let (tokens, steps) = scores.split_at(self.vocabulary.len());
            let (token, step) = (best(tokens), best(steps));
            if token != blank {
                let state = |name: &str| -> Result<Vec<f32>> {
                    let (_, s) = output[name].try_extract_tensor::<f32>().map_err(fail)?;
                    Ok(s.to_vec())
                };
                (state1, state2) = (state("output_states_1")?, state("output_states_2")?);
                last = token;
                here += 1;
                let piece = &self.vocabulary[token];
                // <unk> and the like.
                if !(piece.starts_with('<') && piece.ends_with('>')) {
                    text.push_str(piece);
                }
            }
            if step > 0 {
                t += step;
                here = 0;
            } else if token == blank || here >= MAX_PER_FRAME {
                t += 1;
                here = 0;
            }
        }
        Ok(text.trim().to_owned())
    }

    /// Frames, as `ENCODED` rows, and how many are valid.
    fn encode(&mut self, samples: &[f32]) -> Result<(Vec<f32>, usize)> {
        let wave = Tensor::from_array(([1, samples.len()], samples.to_vec())).map_err(fail)?;
        let len =
            Tensor::from_array(([1usize], vec![i64::try_from(samples.len())?])).map_err(fail)?;
        let output = self
            .features
            .run(ort::inputs!["waveforms" => wave, "waveforms_lens" => len])
            .map_err(fail)?;
        let (shape, values) = output["features"]
            .try_extract_tensor::<f32>()
            .map_err(fail)?;
        let shape: Vec<usize> = shape.iter().map(|n| *n as usize).collect();
        let features = Tensor::from_array((shape, values.to_vec())).map_err(fail)?;
        let (_, len) = output["features_lens"]
            .try_extract_tensor::<i64>()
            .map_err(fail)?;
        let len = Tensor::from_array(([1usize], len.to_vec())).map_err(fail)?;
        let output = self
            .encoder
            .run(ort::inputs!["audio_signal" => features, "length" => len])
            .map_err(fail)?;
        let (shape, values) = output["outputs"]
            .try_extract_tensor::<f32>()
            .map_err(fail)?;
        ensure!(
            shape.len() == 3 && shape[0] == 1 && shape[1] == ENCODED as i64,
            "unexpected encoder output"
        );
        let (_, count) = output["encoded_lengths"]
            .try_extract_tensor::<i64>()
            .map_err(fail)?;
        let count = usize::try_from(*count.first().context("no length")?)?;
        ensure!(count <= shape[2] as usize, "unexpected encoder length");
        Ok((values.to_vec(), count))
    }
}

fn zeros() -> Vec<f32> {
    vec![0.0; STATE.iter().product()]
}

fn best(scores: &[f32]) -> usize {
    let mut best = 0;
    for (i, score) in scores.iter().enumerate() {
        if *score > scores[best] {
            best = i;
        }
    }
    best
}
