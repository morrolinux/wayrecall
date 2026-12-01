//! The networks, run by ONNX Runtime. Nothing outside this file knows.

use std::sync::Mutex;

use anyhow::{anyhow, ensure, Context, Result};
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;

use crate::{detect, resize, Picture, Rect};

const DETECTION: &[u8] = include_bytes!("../models/det.onnx");
const RECOGNITION: &[u8] = include_bytes!("../models/rec.onnx");
const CHARACTERS: &str = include_str!("../models/dict.txt");

/// Lines are found at half size: four times faster, hardly any loss.
const DETECT_SCALE: usize = 2;
const DETECT_MAX: usize = 2560;
const LINE_HEIGHT: usize = 48;
const LINE_MAX: usize = 6400;

// ort's errors carry the builder back and are not plain errors.
fn fail(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("ONNX Runtime: {e}")
}

/// ONNX Runtime allows one per process.
pub fn environment() -> Result<&'static Environment> {
    static ONLY: Mutex<Option<&'static Environment>> = Mutex::new(None);
    let mut only = ONLY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(environment) = *only {
        return Ok(environment);
    }
    let environment = &*Box::leak(Box::new(ort::init().build().map_err(fail)?));
    *only = Some(environment);
    Ok(environment)
}

fn session(environment: &Environment, model: &[u8], threads: usize) -> Result<Session> {
    Session::builder(environment)
        .map_err(fail)?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(fail)?
        .with_intra_threads(threads)
        .map_err(fail)?
        // Waiting threads must not burn CPU.
        .with_intra_op_spinning(false)
        .map_err(fail)?
        // Both keep memory from growing with the widest line ever seen.
        .with_memory_pattern(false)
        .map_err(fail)?
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
        .map_err(fail)?
        .commit_from_memory(model)
        .map_err(fail)
}

pub struct Detector(Session);

impl Detector {
    pub fn new(environment: &Environment, threads: usize) -> Result<Self> {
        Ok(Self(session(environment, DETECTION, threads)?))
    }

    pub fn find(&mut self, picture: &Picture) -> Result<Vec<Rect>> {
        let side = |n: usize| (n / DETECT_SCALE).clamp(1, DETECT_MAX).div_ceil(32) * 32;
        let (width, height) = (side(picture.width), side(picture.height));
        let whole = Rect {
            left: 0,
            top: 0,
            right: picture.width,
            bottom: picture.height,
        };
        let mut input = vec![0.0; 3 * width * height];
        resize::planes(
            picture,
            &whole,
            width,
            height,
            width,
            [0.485, 0.456, 0.406],
            [0.229, 0.224, 0.225],
            &mut input,
        );
        let tensor = Tensor::from_array(([1, 3, height, width], input)).map_err(fail)?;
        let output = self.0.run(ort::inputs![tensor]).map_err(fail)?;
        let (_, scores) = output[0].try_extract_tensor::<f32>().map_err(fail)?;
        ensure!(scores.len() == width * height, "unexpected detector output");
        Ok(detect::boxes(
            scores,
            (width, height),
            (picture.width, picture.height),
        ))
    }
}

pub struct Recognizer {
    session: Session,
    /// Index 0 is the blank.
    characters: Vec<&'static str>,
}

impl Recognizer {
    pub fn new(environment: &Environment) -> Result<Self> {
        let mut characters = vec![""];
        characters.extend(CHARACTERS.lines());
        characters.push(" ");
        Ok(Self {
            session: session(environment, RECOGNITION, 1)?,
            characters,
        })
    }

    /// Text and average confidence.
    pub fn read(&mut self, picture: &Picture, place: &Rect) -> Result<(String, f32)> {
        let width = (place.width() * LINE_HEIGHT)
            .div_ceil(place.height())
            .clamp(8, LINE_MAX)
            .div_ceil(8)
            * 8;
        let mut input = vec![0.0; 3 * LINE_HEIGHT * width];
        resize::planes(
            picture,
            place,
            width,
            LINE_HEIGHT,
            width,
            [0.5; 3],
            [0.5; 3],
            &mut input,
        );
        let tensor = Tensor::from_array(([1, 3, LINE_HEIGHT, width], input)).map_err(fail)?;
        let output = self.session.run(ort::inputs![tensor]).map_err(fail)?;
        let (shape, scores) = output[0].try_extract_tensor::<f32>().map_err(fail)?;
        let classes = usize::try_from(*shape.last().context("no output")?)?;
        ensure!(
            classes == self.characters.len(),
            "{classes} classes for {} characters",
            self.characters.len()
        );
        let (mut text, mut last, mut sum, mut count) = (String::new(), 0, 0.0, 0);
        for step in scores.chunks_exact(classes) {
            let (best, score) = step
                .iter()
                .copied()
                .enumerate()
                .fold((0, f32::MIN), |a, b| if b.1 > a.1 { b } else { a });
            if best != 0 && best != last {
                text.push_str(self.characters[best]);
                sum += score;
                count += 1;
            }
            last = best;
        }
        Ok((text, if count > 0 { sum / count as f32 } else { 0.0 }))
    }
}
