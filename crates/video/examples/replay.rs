//! Encodes the pictures of `run --debug-bench` as the recorder would: one
//! encoder per screen, all at once, a key picture at each pack (5 minutes),
//! unchanged pictures left out. Prints size, time and memory.
//!   cargo run --release -p wayrecall-video --example replay DIR [PRESET CRF]
//! DUMP=NAME.png also writes that picture, decoded, to dump-av1.png.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use wayrecall_video::{Decoder, Encoder, Rgb, Settings};

const SLOT_MS: u64 = 5 * 60 * 1000;

#[derive(Default)]
struct Totals {
    pictures: usize,
    encoded: usize,
    keys: usize,
    bytes: usize,
    encode_s: f64,
    decode_s: f64,
    psnr: f64,
    jpeg_psnr: f64,
    luma: f64,
    jpeg_luma: f64,
}

fn memory(field: &str) -> String {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with(field))
        .map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::Path::new(&args[1]);
    let mut settings = Settings::default();
    if args.len() > 3 {
        settings.preset = args[2].parse().unwrap();
        settings.crf = args[3].parse().unwrap();
    }
    let csv = std::fs::read_to_string(dir.join("bench.csv")).unwrap();
    let mut rows: Vec<(u64, String, String, String)> = csv
        .lines()
        .skip(1)
        .map(|l| {
            let f: Vec<&str> = l.split(',').collect();
            (
                f[0].parse().unwrap(),
                f[1].to_owned(),
                f[4].to_owned(),
                f[5].to_owned(),
            )
        })
        .collect();
    rows.sort();
    println!("{settings:?}; before encoders: RSS {}", memory("VmRSS"));
    let mut encoders: HashMap<String, (Encoder, Decoder, u64, u64)> = HashMap::new();
    let mut totals: HashMap<String, Totals> = HashMap::new();
    for (unix_ms, screen, png, jpg) in &rows {
        let picture = image::open(dir.join(png)).unwrap().to_rgb8();
        let picture = Rgb {
            width: picture.width(),
            height: picture.height(),
            data: picture.into_raw(),
        };
        let t = totals.entry(screen.clone()).or_default();
        t.pictures += 1;
        let mut hasher = DefaultHasher::new();
        picture.data.hash(&mut hasher);
        let hash = hasher.finish();
        let slot = unix_ms / SLOT_MS;
        let (encoder, decoder, last_hash, last_slot) =
            encoders.entry(screen.clone()).or_insert_with(|| {
                (
                    Encoder::new(picture.width, picture.height, settings).unwrap(),
                    Decoder::new().unwrap(),
                    0,
                    u64::MAX,
                )
            });
        let new_slot = slot != *last_slot;
        if !new_slot && hash == *last_hash {
            continue;
        }
        let started = Instant::now();
        let packet = encoder.encode(&picture, new_slot).unwrap();
        t.encode_s += started.elapsed().as_secs_f64();
        let started = Instant::now();
        let back = decoder.decode(&packet.data).unwrap();
        t.decode_s += started.elapsed().as_secs_f64();
        t.psnr += psnr(&picture, &back);
        t.luma += luma_psnr(&picture, &back);
        if std::env::var("DUMP").ok().as_deref() == Some(png.as_str()) {
            image::save_buffer(
                "dump-av1.png",
                &back.data,
                back.width,
                back.height,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        }
        let jpeg = image::open(dir.join(jpg)).unwrap().to_rgb8();
        let jpeg = Rgb {
            width: jpeg.width(),
            height: jpeg.height(),
            data: jpeg.into_raw(),
        };
        t.jpeg_psnr += psnr(&picture, &jpeg);
        t.jpeg_luma += luma_psnr(&picture, &jpeg);
        t.encoded += 1;
        t.keys += usize::from(packet.key);
        t.bytes += packet.data.len();
        (*last_hash, *last_slot) = (hash, slot);
    }
    let mut names: Vec<_> = totals.keys().cloned().collect();
    names.sort();
    for name in names {
        let t = &totals[&name];
        let hours = t.pictures as f64 * 5.0 / 3600.0;
        println!(
            "{name}: {}/{} encoded, {} keys, {:.1} MiB/h, encode {:.0} ms, decode {:.1} ms a picture, PSNR {:.2} (JPEG {:.2}), luma {:.2} (JPEG {:.2})",
            t.encoded,
            t.pictures,
            t.keys,
            t.bytes as f64 / 1048576.0 / hours,
            t.encode_s * 1000.0 / t.encoded as f64,
            t.decode_s * 1000.0 / t.encoded as f64,
            t.psnr / t.encoded as f64,
            t.jpeg_psnr / t.encoded as f64,
            t.luma / t.encoded as f64,
            t.jpeg_luma / t.encoded as f64,
        );
    }
    println!(
        "{} encoders and decoders: RSS {}, peak {}",
        encoders.len(),
        memory("VmRSS"),
        memory("VmHWM")
    );
}

/// Over the part both have: video may have lost an odd line.
fn psnr(a: &Rgb, b: &Rgb) -> f64 {
    let (w, h) = (
        b.width.min(a.width) as usize,
        b.height.min(a.height) as usize,
    );
    let (sa, sb) = (a.width as usize * 3, b.width as usize * 3);
    let mut sum = 0u64;
    for y in 0..h {
        for x in 0..w * 3 {
            let d = i64::from(a.data[y * sa + x]) - i64::from(b.data[y * sb + x]);
            sum += (d * d) as u64;
        }
    }
    let mse = sum as f64 / (w * h * 3) as f64;
    10.0 * (255.0f64 * 255.0 / mse.max(1e-6)).log10()
}

fn luma_psnr(a: &Rgb, b: &Rgb) -> f64 {
    let y =
        |p: &[u8]| 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
    let (w, h) = (
        b.width.min(a.width) as usize,
        b.height.min(a.height) as usize,
    );
    let (sa, sb) = (a.width as usize * 3, b.width as usize * 3);
    let mut sum = 0f64;
    for row in 0..h {
        for x in 0..w {
            let d = y(&a.data[row * sa + x * 3..]) - y(&b.data[row * sb + x * 3..]);
            sum += d * d;
        }
    }
    10.0 * (255.0f64 * 255.0 / (sum / (w * h) as f64).max(1e-6)).log10()
}
