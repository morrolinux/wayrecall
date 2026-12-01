//! Prints the text of pictures: cargo run --release -p wayrecall-ocr --example dump FILE.png...

use std::time::Instant;

use wayrecall_ocr::{Ocr, Picture};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ocr = Ocr::new(2)?;
    for path in std::env::args().skip(1) {
        let image = image::open(&path)?.to_rgb8();
        let started = Instant::now();
        let lines = ocr.read(&Picture {
            data: image.as_raw(),
            width: image.width() as usize,
            height: image.height() as usize,
        })?;
        eprintln!(
            "{path}: {:?}, {} lines, {} read",
            started.elapsed(),
            lines.len(),
            ocr.lines_read()
        );
        for line in lines {
            println!("{}", line.text);
        }
    }
    Ok(())
}
