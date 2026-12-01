//! Needs the model: WAYRECALL_MODEL=DIR cargo test -p wayrecall-speech --release

use std::path::Path;

use wayrecall_speech::{Listener, Speech, Transcriber, RATE};

const T: u64 = 1_796_119_200_000;

fn clip() -> Vec<f32> {
    wayrecall_audio::decode(include_bytes!("parigini.ogg"), RATE).unwrap()
}

/// Pieces with silence before, between and after two copies of the clip.
fn listen() -> Vec<Speech> {
    let (clip, silence) = (clip(), vec![0.0; RATE as usize * 3]);
    let sound = [&silence[..], &clip, &silence, &clip, &silence].concat();
    let mut listener = Listener::new().unwrap();
    let mut out = Vec::new();
    for (i, piece) in sound.chunks(RATE as usize).enumerate() {
        out.extend(listener.push(T + i as u64 * 1000, piece).unwrap());
    }
    out.extend(listener.flush());
    out
}

#[test]
fn finds_the_speech() {
    let found = listen();
    assert_eq!(
        found.len(),
        2,
        "{:?}",
        found.iter().map(Speech::ms).collect::<Vec<_>>()
    );
    let clip_ms = clip().len() as u64 * 1000 / u64::from(RATE);
    for (speech, at) in found.iter().zip([T + 3000, T + 6000 + clip_ms]) {
        // Within the clip, which has some silence at its ends.
        assert!(speech.unix_ms + 300 >= at, "{} {at}", speech.unix_ms);
        assert!(speech.unix_ms < at + 2000);
        assert!(u64::from(speech.ms()) <= clip_ms + 600 && speech.ms() > 2000);
    }
}

#[test]
fn noise_is_not_speech() {
    let mut x = 1u32;
    let noise: Vec<f32> = (0..RATE * 20)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((x >> 16) as f32 / 65_536.0 - 0.5) * 0.1
        })
        .collect();
    let mut listener = Listener::new().unwrap();
    assert!(listener.push(T, &noise).unwrap().is_empty());
    assert!(listener.flush().is_none());
}

#[test]
fn writes_it_down() {
    let Some(dir) = std::env::var_os("WAYRECALL_MODEL") else {
        eprintln!("WAYRECALL_MODEL is not set, not tested");
        return;
    };
    let mut transcriber = Transcriber::new(Path::new(&dir), 2).unwrap();
    for speech in listen() {
        let text = transcriber
            .transcribe(&speech.samples)
            .unwrap()
            .to_lowercase();
        for word in ["parigini", "egocentrici", "presuntuosi"] {
            assert!(text.contains(word), "{text}");
        }
    }
    assert_eq!(transcriber.transcribe(&vec![0.0; 16_000 * 5]).unwrap(), "");
}
