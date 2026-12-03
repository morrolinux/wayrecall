//! For measuring other ways of storing pictures (dev/bench/video.py): every
//! picture as lossless PNG, the JPEG the archive would make of it, and what the
//! archive would keep, in a CSV.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use anyhow::Result;

use crate::capture::pixels::RgbImage;
use crate::dedup::{self, Dedup, Fingerprint};

pub struct Bench {
    dir: PathBuf,
    full: Dedup,
    thin: Dedup,
    csv: fs::File,
}

impl Bench {
    pub fn new(dir: &Path) -> Result<Self> {
        let path = dir.join("bench.csv");
        let new = !path.exists();
        let mut csv = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)?;
        if new {
            writeln!(
                csv,
                "unix_ms,output,width,height,png,jpeg,jpeg_bytes,jpeg_ms,full_kept,thin_bytes,thin_ms"
            )?;
        }
        Ok(Self {
            dir: dir.to_owned(),
            full: Dedup::new(dedup::FULL),
            thin: Dedup::new(dedup::THIN),
            csv,
        })
    }

    pub fn save(
        &mut self,
        unix_ms: u64,
        output: &str,
        image: &RgbImage,
        quality: u8,
    ) -> Result<String> {
        let name = format!("{unix_ms}-{}", super::file_safe(output));
        let png = format!("{name}.png");
        write_png(&self.dir.join(&png), image)?;

        let started = Instant::now();
        let jpeg = super::encode(image, quality)?;
        let jpeg_ms = started.elapsed().as_secs_f64() * 1000.0;
        let jpg = format!("{name}.jpg");
        super::write_private(&self.dir, &jpg, &jpeg)?;

        let print = Rc::new(Fingerprint::of(image));
        let kept = self.full.wants(output, &print, unix_ms);
        if kept {
            self.full.saved(output, print.clone(), unix_ms);
        }
        let (mut thin_bytes, mut thin_ms) = (0, 0.0);
        if self.thin.wants(output, &print, unix_ms) {
            let started = Instant::now();
            thin_bytes = super::encode(&super::reduce(image)?, super::THIN_QUALITY)?.len();
            thin_ms = started.elapsed().as_secs_f64() * 1000.0;
            self.thin.saved(output, print, unix_ms);
        }
        writeln!(
            self.csv,
            "{unix_ms},{output},{},{},{png},{jpg},{},{jpeg_ms:.2},{},{thin_bytes},{thin_ms:.2}",
            image.width,
            image.height,
            jpeg.len(),
            u8::from(kept),
        )?;
        Ok(format!(
            "{} KiB{}",
            jpeg.len() / 1024,
            if kept { "" } else { ", left out" }
        ))
    }

    /// After a pause the archive saves the next picture in any case.
    pub fn reset(&mut self) {
        self.full.reset();
        self.thin.reset();
    }
}

fn write_png(path: &Path, image: &RgbImage) -> Result<()> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            &image.data,
            image.width,
            image.height,
            image::ExtendedColorType::Rgb8,
        )?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    super::write_private(path.parent().unwrap_or(Path::new(".")), name, &bytes)
}

/// Prints, for each PNG file, the milliseconds the archive spends on its full
/// and its reduced JPEG.
pub fn jpeg_times(quality: u8, files: &[PathBuf]) -> Result<()> {
    for file in files {
        let picture = image::open(file)?.to_rgb8();
        let image = RgbImage {
            width: picture.width(),
            height: picture.height(),
            data: picture.into_raw(),
        };
        let started = Instant::now();
        let full = super::encode(&image, quality)?.len();
        let full_ms = started.elapsed().as_secs_f64() * 1000.0;
        let started = Instant::now();
        let thin = super::encode(&super::reduce(&image)?, super::THIN_QUALITY)?.len();
        let thin_ms = started.elapsed().as_secs_f64() * 1000.0;
        println!("{} {full} {full_ms:.2} {thin} {thin_ms:.2}", file.display());
    }
    Ok(())
}
