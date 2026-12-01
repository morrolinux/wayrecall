//! Finds and transcribes the speech of raw files (16 kHz, f32, mono), one line
//! each: MODEL FILE... Prints the time taken on the standard error.

use std::path::Path;
use std::time::Instant;

use wayrecall_speech::{Listener, Transcriber, RATE};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let model = args.next().unwrap_or_default();
    let mut transcriber = Transcriber::new(Path::new(&model), 2)?;
    let (mut sound, mut listening, mut writing) = (0.0, 0.0, 0.0);
    for path in args {
        let samples: Vec<f32> = std::fs::read(&path)?
            .as_chunks()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        sound += samples.len() as f64 / f64::from(RATE);
        let started = Instant::now();
        let mut listener = Listener::new()?;
        let mut found = listener.push(1_000_000, &samples)?;
        found.extend(listener.flush());
        listening += started.elapsed().as_secs_f64();
        let started = Instant::now();
        let mut text = Vec::new();
        for speech in found {
            text.push(transcriber.transcribe(&speech.samples)?);
        }
        writing += started.elapsed().as_secs_f64();
        println!("{path}\t{}", text.join(" "));
    }
    eprintln!("{sound:.0} s of sound, finding speech {listening:.1} s, writing {writing:.1} s");
    Ok(())
}
