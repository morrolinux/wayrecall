mod archive;
mod capture;
mod lock;
mod prompt;

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use archive::{Location, Period, Unlock};
use capture::pixels::RgbImage;
use capture::wayland::Protocol;
use capture::BackendChoice;
use clap::{Args, Parser, Subcommand};
use rustix::process::{setrlimit, Resource, Rlimit};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use wayrecall_core::pack::Level;
use wayrecall_core::record::Info;
use wayrecall_core::store::Recorder;

#[derive(Parser)]
#[command(
    version,
    about = "Private, local screen memory for any Wayland desktop"
)]
struct Cli {
    #[command(flatten)]
    location: Location,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show which capture methods this compositor offers.
    Probe,
    /// Create the encrypted archive and show its passphrase.
    Init,
    /// Take screenshots at a fixed interval into the encrypted archive.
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
    /// Take one screenshot per screen.
    Shot {
        #[command(flatten)]
        options: Options,
    },
    /// What the archive holds, without unlocking it.
    Status,
    /// List what was recorded.
    List {
        #[command(flatten)]
        unlock: Unlock,
        #[command(flatten)]
        period: Period,
    },
    /// Decrypt what was recorded into plain files.
    Export {
        #[command(flatten)]
        unlock: Unlock,
        #[command(flatten)]
        period: Period,
        /// Folder for the plain files.
        #[arg(long)]
        out: PathBuf,
    },
    /// Look for damaged or missing data.
    Verify {
        #[command(flatten)]
        unlock: Unlock,
        /// Unlock and decrypt everything as well.
        #[arg(long)]
        deep: bool,
    },
    /// Replace the passphrase.
    ChangePassphrase {
        #[command(flatten)]
        unlock: Unlock,
    },
}

#[derive(Args)]
struct Options {
    #[arg(long, value_enum, default_value = "auto")]
    backend: BackendChoice,
    /// Screen to capture, by name; repeat for several. All by default.
    #[arg(long = "output")]
    outputs: Vec<String>,
    /// Capture but write nothing.
    #[arg(long)]
    dry_run: bool,
    /// For debugging: write plain, NOT encrypted files here, and nothing to
    /// the archive.
    #[arg(long, value_name = "DIR", conflicts_with = "dry_run")]
    debug_plain: Option<PathBuf>,
    /// JPEG quality.
    #[arg(long, default_value_t = 85, value_parser = clap::value_parser!(u8).range(1..=100))]
    quality: u8,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let location = &cli.location;
    // Memory holds screenshots and keys: never let it reach a core file.
    let _ = setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    );
    match cli.command {
        Command::Probe => probe(),
        Command::Init => archive::init(location),
        Command::Shot { options } => run(location, options, Duration::ZERO, Some(1)),
        Command::Run {
            options,
            interval,
            count,
        } => {
            ensure!(interval > 0.0, "the interval must be positive");
            run(
                location,
                options,
                Duration::try_from_secs_f64(interval)?,
                count,
            )
        }
        Command::Status => archive::status(location),
        Command::List { unlock, period } => archive::list(location, &unlock, &period),
        Command::Export {
            unlock,
            period,
            out,
        } => archive::export(location, &unlock, &period, &out),
        Command::Verify { unlock, deep } => archive::verify(location, &unlock, deep),
        Command::ChangePassphrase { unlock } => archive::change_passphrase(location, &unlock),
    }
}

/// Where pictures go.
enum Sink {
    Nowhere,
    Plain(PathBuf),
    Archive(Box<Recorder>),
}

impl Sink {
    fn open(location: &Location, options: &Options) -> Result<Self> {
        if options.dry_run {
            return Ok(Self::Nowhere);
        }
        if let Some(dir) = &options.debug_plain {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            eprintln!("writing NOT encrypted files to {}", dir.display());
            return Ok(Self::Plain(dir.clone()));
        }
        let (recorder, notes) = Recorder::open(location.open()?)?;
        for note in notes {
            eprintln!("{note}");
        }
        if plain_swap() {
            eprintln!("swap does not look encrypted: screenshots in memory may end up on disk");
        }
        Ok(Self::Archive(Box::new(recorder)))
    }

    fn save(&mut self, unix_ms: u64, output: &str, jpeg: &[u8]) -> Result<()> {
        match self {
            Self::Nowhere => Ok(()),
            Self::Plain(dir) => {
                write_private(dir, &format!("{unix_ms}-{}.jpg", file_safe(output)), jpeg)
            }
            Self::Archive(recorder) => {
                let info = Info {
                    unix_ms,
                    media: "image/jpeg".into(),
                    source: output.to_owned(),
                };
                recorder.record(Level::Full, info, jpeg)
            }
        }
    }

    fn tick(&mut self) -> Result<()> {
        match self {
            Self::Archive(recorder) => recorder.tick(now_ms()?),
            _ => Ok(()),
        }
    }

    fn finish(self) -> Result<()> {
        match self {
            Self::Archive(recorder) => recorder.finish().context("closing the archive"),
            _ => Ok(()),
        }
    }
}

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

/// Swap that is neither compressed memory nor on an encrypted device.
fn plain_swap() -> bool {
    let swaps = fs::read_to_string("/proc/swaps").unwrap_or_default();
    swaps
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next())
        .any(|device| {
            let name = device.rsplit('/').next().unwrap_or(device);
            let uuid = fs::read_to_string(format!("/sys/block/{name}/dm/uuid")).unwrap_or_default();
            !name.starts_with("zram") && !uuid.starts_with("CRYPT-")
        })
}

/// Sleeps that end early when the process is asked to stop.
struct Stop(mpsc::Receiver<i32>);

impl Stop {
    fn new() -> Result<Self> {
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (n, signal) in signals.forever().enumerate() {
                // Asked twice: do not wait for anything.
                if n > 0 || tx.send(signal).is_err() {
                    std::process::exit(128 + signal);
                }
            }
        });
        Ok(Self(rx))
    }

    /// Whether to stop.
    fn sleep(&self, time: Duration) -> bool {
        self.0.recv_timeout(time).is_ok()
    }

    /// Skips missed slots instead of firing a burst after a suspend.
    fn wait_for_next(&self, next: &mut Instant, interval: Duration) -> bool {
        *next += interval;
        let now = Instant::now();
        if *next < now {
            *next = now;
        }
        self.sleep(*next - now)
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

fn run(
    location: &Location,
    options: Options,
    interval: Duration,
    count: Option<u64>,
) -> Result<()> {
    // Before asking for consent: a missing archive is found out first.
    let mut sink = Sink::open(location, &options)?;
    let result = capture_loop(&mut sink, &options, interval, count);
    // Also after an error, such as sharing being stopped.
    sink.finish().and(result)
}

fn capture_loop(
    sink: &mut Sink,
    options: &Options,
    interval: Duration,
    count: Option<u64>,
) -> Result<()> {
    let mut backend = capture::open(options.backend)?;
    eprintln!("backend: {}", backend.name());
    // Only now: while the dialog is open the default signal action is right.
    let stop = Stop::new()?;
    let mut lock = lock::LockMonitor::new()?;
    let mut paused = false;
    let mut round = 0;
    let mut next = Instant::now();
    loop {
        sink.tick()?;
        if lock.is_locked() {
            ensure!(!interval.is_zero(), "the screen is locked");
            if !paused {
                eprintln!("screen locked, capture paused");
                paused = true;
            }
            if stop.wait_for_next(&mut next, interval) {
                return Ok(());
            }
            continue;
        }
        if paused {
            eprintln!("screen unlocked, capture resumed");
            paused = false;
        }
        let started = Instant::now();
        let stamp = now_ms()?;
        let shots = backend.capture(&options.outputs)?;
        let captured = started.elapsed();
        // Locked in the meantime: these may already show the lock screen. The
        // check above takes over in the next round.
        if lock.is_locked() {
            ensure!(!interval.is_zero(), "the screen is locked");
            if stop.wait_for_next(&mut next, interval) {
                return Ok(());
            }
            continue;
        }
        if shots.is_empty() {
            eprintln!("no matching screen");
        }
        let mut saved = 0;
        for shot in shots {
            let done = shot.result.and_then(|image| {
                let jpeg = encode(&image, options.quality)?;
                sink.save(stamp, &shot.output, &jpeg)?;
                Ok((image.width, image.height, jpeg.len() / 1024))
            });
            match done {
                Ok((width, height, kib)) => {
                    println!("{} {width}x{height} {kib} KiB", shot.output);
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
        if stop.wait_for_next(&mut next, interval) {
            return Ok(());
        }
    }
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
