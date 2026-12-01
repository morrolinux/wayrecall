mod archive;
mod capture;
mod dedup;
mod lock;
mod prompt;
mod reading;
mod service;

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use archive::{Location, Period, Unlock};
use capture::pixels::RgbImage;
use capture::wayland::Protocol;
use capture::{BackendChoice, Final};
use clap::{Args, Parser, Subcommand};
use dedup::{Dedup, Fingerprint};
use reading::{Page, Reading};
use rustix::process::{setrlimit, Resource, Rlimit};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use wayrecall_core::pack::Level;
use wayrecall_core::record::Info;
use wayrecall_core::store::Recorder;
use wayrecall_core::text;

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
    /// Find when words were on the screen.
    Search {
        #[command(flatten)]
        unlock: Unlock,
        #[command(flatten)]
        search: archive::Search,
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
    /// Record in the background, from login, as a systemd user service.
    Service {
        #[command(subcommand)]
        action: service::Action,
    },
    /// Show or change how many days each level is kept.
    Retention {
        #[command(flatten)]
        change: archive::RetentionChange,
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
    /// Do not read the text on the screen: what is recorded cannot be searched.
    #[arg(long)]
    no_ocr: bool,
    /// Threads reading text, at the lowest priority.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=16))]
    ocr_threads: u8,
    /// Print a line for every capture. On a visible terminal this changes the
    /// screen, so that every picture is different and gets stored.
    #[arg(long, short)]
    verbose: bool,
    /// Store every picture, even when nothing changed.
    #[arg(long)]
    keep_all: bool,
    /// JPEG quality.
    #[arg(long, default_value_t = 85, value_parser = clap::value_parser!(u8).range(1..=100))]
    quality: u8,
}

/// Identity towards the desktop; also the name of the desktop file.
const APP_ID: &str = "io.github.morrolinux.wayrecall";
/// Exit status after which the service is not restarted.
const EXIT_FINAL: u8 = 3;

fn main() -> ExitCode {
    let Err(e) = command() else {
        return ExitCode::SUCCESS;
    };
    eprintln!("Error: {e:#}");
    service::notify_failure(&e);
    if e.downcast_ref::<Final>().is_some() {
        ExitCode::from(EXIT_FINAL)
    } else {
        ExitCode::FAILURE
    }
}

fn command() -> Result<()> {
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
        Command::Search { unlock, search } => archive::search(location, &unlock, &search),
        Command::Export {
            unlock,
            period,
            out,
        } => archive::export(location, &unlock, &period, &out),
        Command::Verify { unlock, deep } => archive::verify(location, &unlock, deep),
        Command::Service { action } => service::run(&action, location),
        Command::Retention { change } => archive::retention(location, &change),
        Command::ChangePassphrase { unlock } => archive::change_passphrase(location, &unlock),
    }
}

/// Where pictures go.
enum Sink {
    Nowhere,
    Plain(PathBuf),
    Archive(Box<ArchiveSink>),
}

struct ArchiveSink {
    recorder: Recorder,
    /// Absent with --keep-all.
    full: Option<Dedup>,
    thin: Dedup,
    /// Absent with --no-ocr.
    reading: Option<Reading>,
    next_expiry: Instant,
}

/// Longest side of a reduced picture, and its JPEG quality.
const THIN_SIDE: u32 = 1280;
const THIN_QUALITY: u8 = 60;
/// Deleting waits for the clock to be set after boot.
const FIRST_EXPIRY: Duration = Duration::from_secs(5 * 60);
/// How long the text of the last pictures may hold up stopping.
const READING_TIME: Duration = Duration::from_secs(8);
const EXPIRY_EVERY: Duration = Duration::from_secs(60 * 60);

impl ArchiveSink {
    fn save(
        &mut self,
        unix_ms: u64,
        output: &str,
        image: &Arc<RgbImage>,
        quality: u8,
    ) -> Result<String> {
        let info = || Info {
            unix_ms,
            media: "image/jpeg".into(),
            source: output.to_owned(),
        };
        let print = Rc::new(Fingerprint::of(image));
        let mut done = "unchanged".to_owned();
        if self
            .full
            .as_ref()
            .is_none_or(|d| d.wants(output, &print, unix_ms))
        {
            let jpeg = encode(image, quality)?;
            self.recorder.record(Level::Full, info(), &jpeg)?;
            if let Some(dedup) = &mut self.full {
                dedup.saved(output, print.clone(), unix_ms);
            }
            done = format!("{} KiB", jpeg.len() / 1024);
            if let Some(reading) = &self.reading {
                reading.submit(unix_ms, output, image.clone());
            }
        }
        if self.thin.wants(output, &print, unix_ms) {
            let jpeg = encode(&reduce(image)?, THIN_QUALITY)?;
            self.recorder.record(Level::Thin, info(), &jpeg)?;
            self.thin.saved(output, print, unix_ms);
            done += &format!(", reduced {} KiB", jpeg.len() / 1024);
        }
        Ok(done)
    }

    fn tick(&mut self) -> Result<()> {
        let now = now_ms()?;
        if let Some(reading) = &self.reading {
            for page in reading.pages() {
                store_text(&mut self.recorder, page)?;
            }
        }
        self.recorder.tick(now)?;
        if Instant::now() >= self.next_expiry {
            self.next_expiry = Instant::now() + EXPIRY_EVERY;
            // Not a reason to stop recording.
            match self.recorder.expire(now) {
                Ok(old) if old.is_empty() => {}
                Ok(old) => eprintln!("{} packs past their retention deleted", old.len()),
                Err(e) => eprintln!("applying the retention: {e:#}"),
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        let mut stored = Ok(());
        if let Some(reading) = self.reading.take() {
            let skipped = reading.skipped();
            if skipped > 0 {
                eprintln!(
                    "{skipped} pictures were replaced by newer ones before their text was read"
                );
            }
            for page in reading.finish(READING_TIME) {
                stored = stored.and(store_text(&mut self.recorder, page));
            }
        }
        // The packs are closed in any case.
        self.recorder
            .finish()
            .context("closing the archive")
            .and(stored)
    }

    fn paused(&mut self) {
        if let Some(full) = &mut self.full {
            full.reset();
        }
        self.thin.reset();
    }
}

fn store_text(recorder: &mut Recorder, page: Page) -> Result<()> {
    let info = Info {
        unix_ms: page.unix_ms,
        media: text::MEDIA.into(),
        source: page.output,
    };
    recorder.record(Level::Text, info, &text::encode(page.lines)?)
}

fn reduce(image: &RgbImage) -> Result<RgbImage> {
    let side = image.width.max(image.height);
    let view = image::ImageBuffer::<image::Rgb<u8>, _>::from_raw(
        image.width,
        image.height,
        image.data.as_slice(),
    )
    .context("picture size")?;
    let target = side.min(THIN_SIDE);
    let scaled = |n: u32| (u64::from(n) * u64::from(target) / u64::from(side.max(1))).max(1) as u32;
    let (width, height) = (scaled(image.width), scaled(image.height));
    let small = image::imageops::thumbnail(&view, width, height);
    Ok(RgbImage {
        data: small.into_raw(),
        width,
        height,
    })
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
        // Without an archive, or with another recorder at work, trying again
        // would not help.
        let (recorder, notes) = location
            .open()
            .and_then(Recorder::open)
            .map_err(|e| Final::error(format!("{e:#}")))?;
        for note in notes {
            eprintln!("{note}");
        }
        if plain_swap() {
            eprintln!("swap does not look encrypted: screenshots in memory may end up on disk");
        }
        Ok(Self::Archive(Box::new(ArchiveSink {
            recorder,
            full: (!options.keep_all).then(|| Dedup::new(dedup::FULL)),
            thin: Dedup::new(dedup::THIN),
            reading: (!options.no_ocr)
                .then(|| Reading::start(usize::from(options.ocr_threads)))
                .transpose()?,
            next_expiry: Instant::now() + FIRST_EXPIRY,
        })))
    }

    /// Says what was done, for the log.
    fn save(
        &mut self,
        unix_ms: u64,
        output: &str,
        image: &Arc<RgbImage>,
        quality: u8,
    ) -> Result<String> {
        if let Self::Archive(archive) = self {
            return archive.save(unix_ms, output, image, quality);
        }
        let jpeg = encode(image, quality)?;
        if let Self::Plain(dir) = self {
            write_private(dir, &format!("{unix_ms}-{}.jpg", file_safe(output)), &jpeg)?;
        }
        Ok(format!("{} KiB", jpeg.len() / 1024))
    }

    fn paused(&mut self) {
        if let Self::Archive(archive) = self {
            archive.paused();
        }
    }

    fn tick(&mut self) -> Result<()> {
        match self {
            Self::Archive(archive) => archive.tick(),
            _ => Ok(()),
        }
    }

    fn finish(self) -> Result<()> {
        match self {
            Self::Archive(archive) => archive.finish(),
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
    let verbose = options.verbose || interval.is_zero();
    if !verbose {
        eprintln!("recording; Ctrl+C to stop");
    }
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
                sink.paused();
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
                let image = Arc::new(image);
                let done = sink.save(stamp, &shot.output, &image, options.quality)?;
                Ok(format!("{}x{} {done}", image.width, image.height))
            });
            match done {
                Ok(done) => {
                    if verbose {
                        println!("{} {done}", shot.output);
                    }
                    saved += 1;
                }
                Err(e) => eprintln!("{}: {e:#}", shot.output),
            }
        }
        if verbose {
            eprintln!(
                "capture {} ms, total {} ms",
                captured.as_millis(),
                started.elapsed().as_millis()
            );
        }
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
