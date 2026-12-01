mod capture;
mod lock;

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use capture::pixels::RgbImage;
use capture::wayland::Protocol;
use capture::BackendChoice;
use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "Screen capture prototype for any Wayland desktop")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show which capture methods this compositor offers.
    Probe,
    /// Take screenshots at a fixed interval. Files are NOT encrypted yet.
    Run {
        #[command(flatten)]
        options: Options,
        /// Seconds between screenshots.
        #[arg(long, default_value_t = 5.0)]
        interval: f64,
        /// Stop after this many rounds; runs until interrupted by default.
        #[arg(long)]
        count: Option<u64>,
    },
    /// Take one screenshot per screen. Files are NOT encrypted yet.
    Shot {
        #[command(flatten)]
        options: Options,
    },
}

#[derive(Args)]
struct Options {
    #[arg(long, value_enum, default_value = "auto")]
    backend: BackendChoice,
    /// Screen to capture, by name; repeat for several. All by default.
    #[arg(long = "output")]
    outputs: Vec<String>,
    /// Directory for the images; nothing is written when omitted.
    #[arg(long)]
    out: Option<PathBuf>,
    /// JPEG quality.
    #[arg(long, default_value_t = 85, value_parser = clap::value_parser!(u8).range(1..=100))]
    quality: u8,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Probe => probe(),
        Command::Shot { options } => run(options, Duration::ZERO, Some(1)),
        Command::Run {
            options,
            interval,
            count,
        } => {
            ensure!(interval > 0.0, "the interval must be positive");
            run(options, Duration::try_from_secs_f64(interval)?, count)
        }
    }
}

fn probe() -> Result<()> {
    let globals = capture::wayland::probe()?;
    println!("outputs:");
    for o in &globals.outputs {
        println!("  {} at {},{}", o.name, o.position.0, o.position.1);
    }
    let yes_no = |b| if b { "yes" } else { "no" };
    println!(
        "ext-image-copy-capture: {}",
        yes_no(globals.supports(Protocol::Ext))
    );
    println!(
        "wlr-screencopy: {}",
        yes_no(globals.supports(Protocol::Wlr))
    );
    Ok(())
}

fn run(options: Options, interval: Duration, count: Option<u64>) -> Result<()> {
    if let Some(out) = &options.out {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(out)?;
    }
    let mut backend = capture::open(options.backend)?;
    eprintln!("backend: {}", backend.name());
    let mut lock = lock::LockMonitor::new()?;
    let mut paused = false;
    let mut round = 0;
    let mut next = Instant::now();
    loop {
        if lock.is_locked() {
            ensure!(!interval.is_zero(), "the screen is locked");
            if !paused {
                eprintln!("screen locked, capture paused");
                paused = true;
            }
            wait_for_next(&mut next, interval);
            continue;
        }
        if paused {
            eprintln!("screen unlocked, capture resumed");
            paused = false;
        }
        let started = Instant::now();
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        let shots = backend.capture(&options.outputs)?;
        let captured = started.elapsed();
        // Locked in the meantime: these may already show the lock screen. The
        // check above takes over in the next round.
        if lock.is_locked() {
            ensure!(!interval.is_zero(), "the screen is locked");
            wait_for_next(&mut next, interval);
            continue;
        }
        if shots.is_empty() {
            eprintln!("no matching screen");
        }
        let mut saved = 0;
        for shot in shots {
            match shot
                .result
                .and_then(|image| encode(&image, options.quality).map(|j| (image, j)))
            {
                Ok((image, jpeg)) => {
                    println!(
                        "{} {}x{} {} KiB",
                        shot.output,
                        image.width,
                        image.height,
                        jpeg.len() / 1024
                    );
                    if let Some(out) = &options.out {
                        write_private(
                            out,
                            &format!("{stamp}-{}.jpg", file_safe(&shot.output)),
                            &jpeg,
                        )?;
                    }
                    saved += 1;
                }
                Err(e) => eprintln!("{}: {e:#}", shot.output),
            }
        }
        eprintln!(
            "capture {} ms, total {} ms",
            captured.as_millis(),
            started.elapsed().as_millis()
        );
        round += 1;
        if count.is_some_and(|c| round >= c) {
            if saved == 0 {
                bail!("no screen could be captured");
            }
            return Ok(());
        }
        wait_for_next(&mut next, interval);
    }
}

/// Skips missed slots instead of firing a burst after a suspend.
fn wait_for_next(next: &mut Instant, interval: Duration) {
    *next += interval;
    let now = Instant::now();
    if *next < now {
        *next = now;
    }
    std::thread::sleep(*next - now);
}

fn encode(image: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality).encode(
        &image.data,
        image.width,
        image.height,
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(jpeg)
}

fn file_safe(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    file.write_all(bytes)?;
    fs::rename(&tmp, dir.join(name))?;
    Ok(())
}
