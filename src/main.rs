mod archive;
mod audio;
mod bench;
mod capture;
mod control;
mod dedup;
mod listening;
mod lock;
mod mcp;
mod prompt;
mod reading;
mod redaction;
mod security_key;
mod service;
mod speech_model;
mod storage;
mod tray;
mod upload;
mod video;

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
use audio::{Audio, Source};
use capture::pixels::RgbImage;
use capture::wayland::Protocol;
use capture::{BackendChoice, Final};
use clap::{Args, Parser, Subcommand};
use control::until;
use dedup::{Dedup, Fingerprint};
use listening::{Listening, Said};
use reading::{Page, Reading};
use rustix::process::{setrlimit, Resource, Rlimit};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use wayrecall_audio::Piece;
use wayrecall_core::control::{Forgot, Paths, Pause, Status};
use wayrecall_core::event::{self, Event, Reason, Screen};
use wayrecall_core::pack::Level;
use wayrecall_core::record::Info;
use wayrecall_core::settings::Settings;
use wayrecall_core::store::Recorder;
use wayrecall_core::{speech, text};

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
    /// For dev/bench/video.py: time the archive's JPEG encoding of PNG files.
    #[command(hide = true)]
    BenchJpeg {
        #[arg(long, default_value_t = 85)]
        quality: u8,
        files: Vec<PathBuf>,
    },
    /// Show which capture methods this compositor offers.
    Probe,
    /// Create the encrypted archive and show its passphrase.
    Init,
    /// Take screenshots at a fixed interval into the encrypted archive.
    Run {
        #[command(flatten)]
        options: Options,
        /// Seconds between screenshots [default: as in `settings`, 5 unless
        /// changed].
        #[arg(long)]
        interval: Option<f64>,
        /// Stop after this many rounds; runs until interrupted by default.
        #[arg(long)]
        count: Option<u64>,
    },
    /// Take one screenshot per screen.
    Shot {
        #[command(flatten)]
        options: Options,
    },
    /// What the archive holds, without unlocking it, and whether it is
    /// being recorded.
    Status,
    /// Record nothing for some minutes, or until `resume`. Also before the
    /// recorder starts; it lasts until the end, or the next login.
    Pause {
        /// Minutes; until `resume` if not given.
        #[arg(value_parser = clap::value_parser!(u32).range(1..=i64::from(wayrecall_core::control::LONGEST_PAUSE_MINUTES)))]
        minutes: Option<u32>,
    },
    /// Record again after `pause`.
    Resume,
    /// Delete what was recorded in the last minutes, in whole time slots:
    /// also some time before. Packs already sent are deleted from the
    /// bucket, if its key allows.
    Forget {
        #[arg(value_parser = clap::value_parser!(u32).range(1..=i64::from(wayrecall_core::control::LONGEST_FORGET_MINUTES)))]
        minutes: u32,
    },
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
    /// Turn the recording of audio off and on again, without restarting.
    Audio {
        #[arg(value_enum)]
        state: archive::OnOff,
    },
    /// The model that writes down what is said.
    Speech {
        #[command(subcommand)]
        action: speech_model::Action,
    },
    /// Show or change how this PC records. The recorder reads them when it
    /// starts; `run` options change them for that run only.
    Settings {
        #[command(flatten)]
        change: archive::SettingsChange,
    },
    /// Send the archive to an S3 bucket, encrypted before it leaves.
    Storage {
        #[command(subcommand)]
        action: storage::Action,
    },
    /// For MCP clients: passes their messages to the server started with
    /// `mcp serve`. Without a subcommand, this is what a client runs.
    Mcp {
        #[command(subcommand)]
        action: Option<mcp::Action>,
    },
    /// Passwords to hide wherever they are read, and what is hidden from MCP
    /// clients.
    Redact {
        #[command(subcommand)]
        action: redaction::Action,
    },
    /// Security keys (FIDO2), such as a YubiKey, that open the archive with
    /// their PIN.
    Key {
        #[command(subcommand)]
        action: security_key::Action,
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
    /// Screen to capture, by name; repeat for several. Those of `settings` by
    /// default, which are all unless changed.
    #[arg(long = "output")]
    outputs: Vec<String>,
    /// Capture but write nothing.
    #[arg(long)]
    dry_run: bool,
    /// For debugging: write plain, NOT encrypted files here, and nothing to
    /// the archive.
    #[arg(long, value_name = "DIR", conflicts_with = "dry_run")]
    debug_plain: Option<PathBuf>,
    /// For dev/bench/video.py: with --debug-plain, also lossless PNG and what
    /// the archive would keep.
    #[arg(long, hide = true, requires = "debug_plain")]
    debug_bench: bool,
    /// Do not read the text on the screen: what is recorded cannot be searched.
    /// As in `settings` by default, which is to read it.
    #[arg(long)]
    no_ocr: bool,
    /// Threads reading text, at the lowest priority.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=16))]
    ocr_threads: u8,
    /// Also record audio: mic, system or both. Other people are recorded too.
    /// As in `settings` by default, which is none unless changed.
    #[arg(long, value_enum, value_delimiter = ',', conflicts_with_all = ["dry_run", "debug_plain", "no_audio"])]
    audio: Vec<Source>,
    /// Record no audio, whatever `settings` say.
    #[arg(long)]
    no_audio: bool,
    /// Do not write down what is said. As in `settings` by default.
    #[arg(long)]
    no_transcription: bool,
    /// Print a line for every capture. On a visible terminal this changes the
    /// screen, so that every picture is different and gets stored.
    #[arg(long, short)]
    verbose: bool,
    /// Store every picture, even when nothing changed.
    #[arg(long)]
    keep_all: bool,
    /// No icon in the tray.
    #[arg(long)]
    no_tray: bool,
    /// How full pictures are stored: av1 or jpeg [default: as in
    /// `settings`, av1 unless changed].
    #[arg(long, value_parser = ["av1", "jpeg"])]
    codec: Option<String>,
    /// JPEG quality [default: as in `settings`, 85 unless changed].
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
    quality: Option<u8>,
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
        Command::Shot { options } => {
            ensure!(options.audio.is_empty(), "audio is recorded by `run`");
            run(location, options, Some(0.0), Some(1))
        }
        Command::Run {
            options,
            interval,
            count,
        } => {
            if let Some(seconds) = interval {
                ensure!(seconds > 0.0, "the interval must be positive");
            }
            run(location, options, interval, count)
        }
        Command::Status => archive::status(location).and_then(|()| control::status(location)),
        Command::Pause { minutes } => control::pause(location, minutes),
        Command::Resume => control::resume(location),
        Command::Forget { minutes } => control::forget(location, minutes),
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
        Command::BenchJpeg { quality, files } => bench::jpeg_times(quality, &files),
        Command::Settings { change } => archive::settings(location, &change),
        Command::Audio { state } => audio::switch(state == archive::OnOff::On),
        Command::Speech { action } => speech_model::run(&action),
        Command::Storage { action } => storage::run(&action, location),
        Command::Mcp { action } => mcp::run(action.as_ref(), location),
        Command::Redact { action } => redaction::run(&action, location),
        Command::Key { action } => security_key::run(&action, location),
        Command::ChangePassphrase { unlock } => archive::change_passphrase(location, &unlock),
    }
}

/// Where pictures go.
enum Sink {
    Nowhere,
    Plain(PathBuf, Option<Box<bench::Bench>>),
    Archive(Box<ArchiveSink>),
}

struct ArchiveSink {
    recorder: Recorder,
    /// Absent with --keep-all.
    full: Option<Dedup>,
    /// Absent when full pictures are JPEG.
    video: Option<video::Video>,
    thin: Dedup,
    /// Absent with --no-ocr.
    reading: Option<Reading>,
    /// Absent without --audio.
    audio: Option<Audio>,
    /// Absent without a bucket.
    upload: Option<upload::Upload>,
    listening: Option<Listening>,
    next_expiry: Instant,
    /// What the last event said, and when the screens were looked at.
    paused: bool,
    /// Names of those captured; all if empty.
    only: Vec<String>,
    screens: Vec<Screen>,
    screens_day: u64,
    next_screens: Instant,
    /// Times forgotten lately: what was still in memory from then is not
    /// kept. From and to, with when it was asked.
    forgotten: Vec<(u64, u64, Instant)>,
}

/// How long what is in memory can be late: transcription waits the most.
const LATE: Duration = Duration::from_secs(3 * 60 * 60);

/// Longest side of a reduced picture, and its JPEG quality.
const THIN_SIDE: u32 = 1280;
const THIN_QUALITY: u8 = 60;
/// Deleting waits for the clock to be set after boot.
const FIRST_EXPIRY: Duration = Duration::from_secs(5 * 60);
/// How long what was said last may hold up stopping.
const LISTENING_TIME: Duration = Duration::from_secs(6);
/// How long sending the last packs may hold up stopping.
const UPLOAD_TIME: Duration = Duration::from_secs(5);
/// How long the text of the last pictures may hold up stopping.
const READING_TIME: Duration = Duration::from_secs(8);
const SCREENS_EVERY: Duration = Duration::from_secs(60);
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
            key: false,
        };
        let print = Rc::new(Fingerprint::of(image));
        let mut done = "unchanged".to_owned();
        let changed = self
            .full
            .as_ref()
            .is_none_or(|d| d.wants(output, &print, unix_ms));
        let starts = self
            .video
            .as_ref()
            .is_some_and(|v| v.starts(output, unix_ms, image));
        if changed || starts {
            let packet = self
                .video
                .as_mut()
                .and_then(|v| v.encode(output, unix_ms, image));
            if let Some(packet) = packet {
                let info = Info {
                    media: wayrecall_video::MEDIA.into(),
                    key: packet.key,
                    ..info()
                };
                if let Err(e) = self.recorder.record(Level::Full, info, &packet.data) {
                    if let Some(video) = &mut self.video {
                        video.forget(output);
                    }
                    return Err(e);
                }
                done = format!(
                    "{} KiB{}",
                    packet.data.len() / 1024,
                    if packet.key { " key" } else { "" }
                );
            } else {
                let jpeg = encode(image, quality)?;
                self.recorder.record(Level::Full, info(), &jpeg)?;
                done = format!("{} KiB", jpeg.len() / 1024);
            }
            if let Some(dedup) = &mut self.full {
                dedup.saved(output, print.clone(), unix_ms);
            }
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
        self.forgotten
            .retain(|(_, _, asked)| asked.elapsed() < LATE);
        if let Some(reading) = &self.reading {
            for page in reading.pages() {
                if !self.was_forgotten(page.unix_ms, 0) {
                    store_text(&mut self.recorder, page)?;
                }
            }
        }
        let mut sounds = self.audio.as_mut().map(Audio::sounds).unwrap_or_default();
        sounds.retain(|(_, piece)| !self.was_forgotten(piece.unix_ms, piece.ms));
        self.store_sounds(sounds)?;
        if let Some(listening) = &self.listening {
            for mut said in listening.said() {
                said.said
                    .retain(|u| !self.was_forgotten(u.unix_ms, u64::from(u.ms)));
                if !said.said.is_empty() {
                    store_speech(&mut self.recorder, said)?;
                }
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

    fn store_sounds(&mut self, sounds: Vec<(Source, Piece)>) -> Result<()> {
        for (source, piece) in sounds {
            let info = Info {
                unix_ms: piece.unix_ms,
                media: wayrecall_audio::MEDIA.into(),
                source: source.name().into(),
                key: false,
            };
            self.recorder.record(Level::Audio, info, &piece.file)?;
            if let Some(listening) = &self.listening {
                listening.submit(source, piece);
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.note(&Event::Stopped);
        let mut stored = Ok(());
        if let Some(audio) = self.audio.take() {
            stored = stored.and(self.store_sounds(audio.finish()));
        }
        if let Some(listening) = self.listening.take() {
            let (all, skipped) = listening.finish(LISTENING_TIME);
            for said in all {
                stored = stored.and(store_speech(&mut self.recorder, said));
            }
            if skipped > 0 {
                eprintln!("{skipped} pieces of audio were stored but not written down");
            }
        }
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
        let closed = self.recorder.finish().context("closing the archive");
        if let Some(upload) = self.upload.take() {
            upload.finish(UPLOAD_TIME);
        }
        closed.and(stored)
    }

    fn paused(&mut self, reason: Reason) {
        if let Some(full) = &mut self.full {
            full.reset();
        }
        self.thin.reset();
        if let Some(audio) = &mut self.audio {
            audio.pause(true);
        }
        if !std::mem::replace(&mut self.paused, true) {
            self.note(&Event::Paused(reason));
        }
    }

    /// Whether what lasted from then that long touches a time forgotten.
    fn was_forgotten(&self, unix_ms: u64, ms: u64) -> bool {
        self.forgotten
            .iter()
            .any(|(from, to, _)| unix_ms <= *to && unix_ms + ms >= *from)
    }

    /// Deletes what was recorded since then, also what is still in memory.
    fn forget(&mut self, from_ms: u64, now_ms: u64) -> Result<Forgot> {
        let forgot = self.recorder.forget(from_ms, now_ms)?;
        self.forgotten
            .push((forgot.from_ms, forgot.to_ms, Instant::now()));
        // The next pictures are kept whole: what they would refer to is gone.
        if let Some(full) = &mut self.full {
            full.reset();
        }
        self.thin.reset();
        if let Some(video) = &mut self.video {
            video.keep_only(&std::collections::HashSet::new());
        }
        // Noted again from now on.
        self.screens.clear();
        self.next_screens = Instant::now();
        self.note(&Event::Forgotten {
            from_ms: forgot.from_ms,
            to_ms: forgot.to_ms,
        });
        Ok(forgot)
    }

    /// What waits for the bucket has reached its limit.
    fn full(&self) -> bool {
        self.upload.as_ref().is_some_and(upload::Upload::full)
    }

    fn resumed(&mut self) {
        if let Some(audio) = &mut self.audio {
            audio.pause(false);
        }
        if std::mem::replace(&mut self.paused, false) {
            self.note(&Event::Resumed);
        }
        self.look_at_screens();
    }

    /// Notes where the screens are, when it changes and once a day: what is
    /// kept must not depend on what is deleted.
    fn look_at_screens(&mut self) {
        if Instant::now() < self.next_screens {
            return;
        }
        self.next_screens = Instant::now() + SCREENS_EVERY;
        // Only to show them in their places.
        let (Ok(globals), Ok(now)) = (capture::wayland::probe(), now_ms()) else {
            return;
        };
        let mut screens: Vec<Screen> = globals
            .outputs
            .into_iter()
            .filter(|o| self.only.is_empty() || self.only.contains(&o.name))
            .map(|o| Screen {
                name: o.name.clone(),
                pixels: o.pixels(),
                place: [
                    o.position.0,
                    o.position.1,
                    o.logical_size.0,
                    o.logical_size.1,
                ],
            })
            .collect();
        screens.sort_by(|a, b| a.name.cmp(&b.name));
        let day = now / 86_400_000;
        if screens != self.screens || day != self.screens_day {
            self.note(&Event::Screens(screens.clone()));
            (self.screens, self.screens_day) = (screens, day);
        }
    }

    /// Explains the recording: not a reason to stop it.
    fn note(&mut self, event: &Event) {
        let noted = now_ms().and_then(|unix_ms| {
            let info = Info {
                unix_ms,
                media: event::MEDIA.into(),
                source: event::SOURCE.into(),
                key: false,
            };
            self.recorder
                .record(Level::Text, info, &event::encode(event)?)
        });
        if let Err(e) = noted {
            eprintln!("noting what the recorder does: {e:#}");
        }
    }
}

fn store_speech(recorder: &mut Recorder, said: Said) -> Result<()> {
    let info = Info {
        unix_ms: said.said.first().map_or(0, |u| u.unix_ms),
        media: speech::MEDIA.into(),
        source: said.source.name().into(),
        key: false,
    };
    recorder.record(Level::Text, info, &speech::encode(said.said)?)
}

fn store_text(recorder: &mut Recorder, page: Page) -> Result<()> {
    let info = Info {
        unix_ms: page.unix_ms,
        media: text::MEDIA.into(),
        source: page.output,
        key: false,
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
            let bench = options
                .debug_bench
                .then(|| bench::Bench::new(dir).map(Box::new))
                .transpose()?;
            return Ok(Self::Plain(dir.clone(), bench));
        }
        // Without an archive, or with another recorder at work, trying again
        // would not help.
        let store = location
            .open()
            .map_err(|e| Final::error(format!("{e:#}")))?;
        let storage = store
            .storage()
            .map_err(|e| Final::error(format!("{e:#}")))?;
        let (recorder, notes) =
            Recorder::open(store.clone()).map_err(|e| Final::error(format!("{e:#}")))?;
        let upload = storage
            .map(|config| upload::Upload::start(&store, &config))
            .transpose()?;
        for note in notes {
            eprintln!("{note}");
        }
        if plain_swap() {
            eprintln!("swap does not look encrypted: screenshots in memory may end up on disk");
        }
        let audio =
            (!options.audio.is_empty()).then(|| Audio::new(&options.audio, recorder.slot_ms()));
        let mut listening = None;
        if audio.is_some() && !options.no_transcription {
            match speech_model::dir().and_then(Listening::start) {
                Ok(started) => listening = Some(started),
                Err(e) => eprintln!(
                    "what is said will not be written down: {e:#}; `wayrecall speech download` installs the model"
                ),
            }
        }
        if audio.is_some() {
            service::notify_audio(&options.audio);
        }
        let av1 = options.codec.as_deref() != Some("jpeg");
        let slot_ms = recorder.slot_ms();
        Ok(Self::Archive(Box::new(ArchiveSink {
            recorder,
            audio,
            upload,
            listening,
            full: (!options.keep_all)
                .then(|| Dedup::new(if av1 { dedup::VIDEO } else { dedup::FULL })),
            video: av1.then(|| video::Video::new(slot_ms)),
            thin: Dedup::new(dedup::THIN),
            reading: (!options.no_ocr)
                .then(|| Reading::start(usize::from(options.ocr_threads)))
                .transpose()?,
            next_expiry: Instant::now() + FIRST_EXPIRY,
            paused: false,
            only: options.outputs.clone(),
            screens: Vec::new(),
            screens_day: 0,
            next_screens: Instant::now(),
            forgotten: Vec::new(),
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
        if let Self::Plain(_, Some(bench)) = self {
            return bench.save(unix_ms, output, image, quality);
        }
        let jpeg = encode(image, quality)?;
        if let Self::Plain(dir, _) = self {
            write_private(dir, &format!("{unix_ms}-{}.jpg", file_safe(output)), &jpeg)?;
        }
        Ok(format!("{} KiB", jpeg.len() / 1024))
    }

    /// The screens of this round: encoders of the others are let go.
    fn captured(&mut self, outputs: std::collections::HashSet<&str>) {
        if let Self::Archive(archive) = self {
            if let Some(video) = &mut archive.video {
                video.keep_only(&outputs);
            }
        }
    }

    fn paused(&mut self, reason: Reason) {
        match self {
            Self::Archive(archive) => archive.paused(reason),
            Self::Plain(_, Some(bench)) => bench.reset(),
            _ => {}
        }
    }

    fn started(&mut self) {
        if let Self::Archive(archive) = self {
            archive.note(&Event::Started);
        }
    }

    fn resumed(&mut self) {
        if let Self::Archive(archive) = self {
            archive.resumed();
        }
    }

    fn full(&self) -> bool {
        matches!(self, Self::Archive(archive) if archive.full())
    }

    fn forget(&mut self, minutes: u32) -> Result<Forgot, String> {
        let Self::Archive(archive) = self else {
            return Err("nothing is kept".into());
        };
        let now = now_ms().map_err(|e| format!("{e:#}"))?;
        let from = now.saturating_sub(u64::from(minutes) * 60_000);
        let forgot = archive.forget(from, now).map_err(|e| format!("{e:#}"))?;
        eprintln!("{}", control::forgotten(&forgot));
        Ok(forgot)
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

/// Sleeps that end early when the process is asked to stop, or how it is.
struct Stop {
    wake: mpsc::Receiver<control::Wake>,
    sender: mpsc::Sender<control::Wake>,
    /// Answered once the pause is looked at again.
    asked: Vec<mpsc::Sender<Status>>,
    /// Done before anything else.
    forget: Vec<(u32, mpsc::Sender<Result<Forgot, String>>)>,
}

impl Stop {
    fn new() -> Result<Self> {
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
        let (sender, wake) = mpsc::channel();
        let tx = sender.clone();
        std::thread::spawn(move || {
            for (n, signal) in signals.forever().enumerate() {
                // Asked twice: do not wait for anything.
                if n > 0 || tx.send(control::Wake::Signal).is_err() {
                    std::process::exit(128 + signal);
                }
            }
        });
        Ok(Self {
            wake,
            sender,
            asked: Vec::new(),
            forget: Vec::new(),
        })
    }

    /// Whether to stop. A question ends the wait too.
    fn wait_until(&mut self, until: Instant) -> bool {
        match self
            .wake
            .recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            Ok(control::Wake::Signal) => true,
            Ok(control::Wake::Asked(answer)) => {
                self.asked.push(answer);
                false
            }
            Ok(control::Wake::Forget(minutes, answer)) => {
                self.forget.push((minutes, answer));
                false
            }
            Err(_) => false,
        }
    }

    /// Skips missed slots instead of firing a burst after a suspend.
    fn wait_for_next(&mut self, next: &mut Instant, interval: Duration) -> bool {
        *next += interval;
        let now = Instant::now();
        if *next < now {
            *next = now;
        }
        self.wait_until(*next)
    }

    fn answer(&mut self, status: Status) {
        for asked in self.asked.drain(..) {
            let _ = asked.send(status);
        }
    }
}

fn probe() -> Result<()> {
    let globals = capture::wayland::probe()?;
    println!("outputs:");
    for o in &globals.outputs {
        // Read by the app: the name, then " at ", as before.
        let [w, h] = o.pixels();
        print!(
            "  {} at {},{} size {w}x{h}",
            o.name, o.position.0, o.position.1
        );
        match o.monitor() {
            Some(monitor) => println!(" named {monitor}"),
            None => println!(),
        }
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

/// The interval is that of the settings if none is given; zero for one shot.
fn run(
    location: &Location,
    mut options: Options,
    interval: Option<f64>,
    count: Option<u64>,
) -> Result<()> {
    let plain = options.dry_run || options.debug_plain.is_some();
    // Without an archive it is found out below.
    let settings = match location.open() {
        Ok(store) => store
            .settings()
            .map_err(|e| Final::error(format!("{e:#}")))?,
        Err(_) => Settings::default(),
    };
    if options.outputs.is_empty() && !plain {
        options.outputs = settings.screens.clone();
    }
    options.no_ocr |= !settings.ocr;
    options.no_transcription |= !settings.transcription;
    options.quality.get_or_insert(settings.quality);
    options
        .codec
        .get_or_insert_with(|| settings.codec.name().to_owned());
    let once = interval == Some(0.0);
    if options.audio.is_empty() && !options.no_audio && !plain && !once {
        options.audio = settings.audio.iter().map(|s| Source::from(*s)).collect();
    }
    let interval = Duration::try_from_secs_f64(interval.unwrap_or(settings.interval_seconds))?;
    // Before asking for consent: a missing archive is found out first.
    let mut sink = Sink::open(location, &options)?;
    // Only for the archive: what is not kept is not paused either.
    let control = match &sink {
        Sink::Archive(_) => {
            let store = location.open()?;
            Some((Paths::of(&store)?, store))
        }
        _ => None,
    };
    let result = capture_loop(&mut sink, &options, interval, count, control.as_ref());
    // Also after an error, such as sharing being stopped.
    sink.finish().and(result)
}

fn capture_loop(
    sink: &mut Sink,
    options: &Options,
    interval: Duration,
    count: Option<u64>,
    archive: Option<&(Paths, wayrecall_core::store::Store)>,
) -> Result<()> {
    let control = archive.map(|(paths, _)| paths);
    if let Some(pause) = control.and_then(|c| c.pause_now(now_ms().unwrap_or(0))) {
        ensure!(
            !interval.is_zero(),
            "recording is paused {}",
            until(pause.until_ms)
        );
    }
    let mut backend = capture::open(options.backend)?;
    eprintln!("backend: {}", backend.name());
    if !options.outputs.is_empty() {
        eprintln!("only these screens: {}", options.outputs.join(", "));
    }
    // Only now: while the dialog is open the default signal action is right.
    let mut stop = Stop::new()?;
    // Not a reason to stop recording: only pausing from the desktop waits.
    let _server =
        control.filter(|_| !interval.is_zero()).and_then(|c| {
            match control::Server::start(c, stop.sender.clone()) {
                Ok(server) => Some(server),
                Err(e) => {
                    eprintln!("recording cannot be paused from the desktop: {e:#}");
                    None
                }
            }
        });
    let tray = archive
        .filter(|_| !interval.is_zero() && !options.no_tray)
        .map(|(paths, store)| tray::Tray::start(paths.clone(), store.clone(), stop.sender.clone()));
    let mut lock = lock::LockMonitor::new("it will be captured even then")?;
    sink.started();
    let verbose = options.verbose || interval.is_zero();
    if !verbose {
        eprintln!("recording; Ctrl+C to stop");
    }
    let mut paused = None;
    // The user's pause seen last, to say when it ends by itself.
    let mut manual = None;
    // Said once, not at every capture.
    let mut none = false;
    let mut round = 0;
    let mut next = Instant::now();
    let mut full = false;
    loop {
        for (minutes, answer) in std::mem::take(&mut stop.forget) {
            let _ = answer.send(sink.forget(minutes));
        }
        sink.tick()?;
        if sink.full() != full {
            full = !full;
            if full {
                let said = "what waits to be sent to the bucket reached its limit: recording paused until it is sent";
                eprintln!("{said}");
                service::notify_text(&format!("Recording paused: {said}."));
            } else {
                eprintln!("sent enough to the bucket, recording again");
            }
        }
        let locked = lock.is_locked();
        let now = now_ms()?;
        let pause = control.and_then(|c| c.pause_now(now));
        if let (Some(end), None) = (manual.and_then(|p: Pause| p.until_ms), pause) {
            // Not when resumed before.
            if now >= end {
                service::notify_text("Recording again: the pause is over.");
            }
        }
        manual = pause;
        let status = Status::of(pause, locked, full);
        stop.answer(status);
        if let Some(tray) = &tray {
            tray.show(status);
        }
        let reason = if pause.is_some() {
            Some(Reason::Manual)
        } else if locked {
            Some(Reason::Locked)
        } else if full {
            Some(Reason::Buffer)
        } else {
            None
        };
        if let Some(reason) = reason {
            ensure!(
                !interval.is_zero(),
                "{}",
                match reason {
                    Reason::Locked => "the screen is locked".to_owned(),
                    Reason::Buffer => "the upload buffer is full".to_owned(),
                    Reason::Manual => format!(
                        "recording is paused {}",
                        until(pause.and_then(|p| p.until_ms))
                    ),
                }
            );
            if paused != Some(reason) {
                match reason {
                    Reason::Locked => eprintln!("screen locked, capture paused"),
                    Reason::Manual => {
                        eprintln!("capture paused {}", until(pause.and_then(|p| p.until_ms)))
                    }
                    Reason::Buffer => {}
                }
                paused = Some(reason);
                sink.paused(reason);
            }
            if stop.wait_for_next(&mut next, interval) {
                return Ok(());
            }
            continue;
        }
        if paused.take().is_some() {
            eprintln!("capture resumed");
            next = Instant::now();
        }
        // Woken early by a question: the capture keeps its time.
        if next > Instant::now() + Duration::from_millis(50) {
            if stop.wait_until(next) {
                return Ok(());
            }
            continue;
        }
        sink.resumed();
        let started = Instant::now();
        let stamp = now_ms()?;
        let shots = backend.capture(&options.outputs)?;
        let captured = started.elapsed();
        // Locked in the meantime: these may already show the lock screen. The
        // check above takes over in the next round.
        if lock.is_locked() {
            ensure!(!interval.is_zero(), "the screen is locked");
            sink.paused(Reason::Locked);
            if stop.wait_for_next(&mut next, interval) {
                return Ok(());
            }
            continue;
        }
        if shots.is_empty() != none {
            none = shots.is_empty();
            if none {
                eprintln!("no matching screen among those connected");
            }
        }
        let mut saved = 0;
        sink.captured(shots.iter().map(|s| s.output.as_str()).collect());
        for shot in shots {
            let done = shot.result.and_then(|image| {
                let image = Arc::new(image);
                let done = sink.save(stamp, &shot.output, &image, options.quality.unwrap_or(85))?;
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
