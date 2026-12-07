//! Records the microphone and what the PC plays, through PipeWire.
//!
//! The streams follow the default devices, as any other program's would.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use clap::ValueEnum;
use pipewire as pw;
use pw::spa;
use spa::param::audio::{AudioFormat, AudioInfoRaw};
use spa::param::ParamType;
use spa::pod::{self, Pod, Value};
use spa::utils::SpaTypes;
use wayrecall_audio::{Piece, Track, RATE};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Source {
    /// The microphone.
    Mic,
    /// What the PC plays.
    System,
}

impl From<wayrecall_core::settings::AudioSource> for Source {
    fn from(source: wayrecall_core::settings::AudioSource) -> Self {
        use wayrecall_core::settings::AudioSource as A;
        match source {
            A::Mic => Self::Mic,
            A::System => Self::System,
        }
    }
}

impl From<Source> for wayrecall_core::settings::AudioSource {
    fn from(source: Source) -> Self {
        match source {
            Source::Mic => Self::Mic,
            Source::System => Self::System,
        }
    }
}

impl Source {
    /// As stored in the archive.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mic => wayrecall_core::speech::MICROPHONE,
            Self::System => wayrecall_core::speech::SYSTEM_AUDIO,
        }
    }

    /// As given on the command line.
    pub fn option(self) -> &'static str {
        match self {
            Self::Mic => "mic",
            Self::System => "system",
        }
    }
}

enum Command {
    Pause(bool),
    Quit,
}

const CHECK_EVERY: Duration = Duration::from_secs(1);
/// No samples for this long: nothing is playing any more.
const STALLED: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(5);
const QUIT_TIME: Duration = Duration::from_secs(2);

type Sound = (Source, Piece);

/// Audio is off as long as this file exists.
fn off_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("wayrecall-audio-off"))
}

fn is_off() -> bool {
    off_path().is_some_and(|p| p.exists())
}

/// Takes effect within a second, also on a recorder already running.
pub fn switch(on: bool) -> Result<()> {
    let path = off_path().context("XDG_RUNTIME_DIR is not set")?;
    if on {
        match fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        println!("audio is recorded, if the recorder was started with --audio");
    } else {
        fs::write(&path, b"")?;
        println!("audio is not recorded until `wayrecall audio on` or the next login");
    }
    Ok(())
}

/// Starts paused.
pub struct Audio {
    sources: Vec<Source>,
    /// Pieces do not cross its multiples.
    slot_ms: u64,
    paused: bool,
    running: Option<Running>,
    retry: Instant,
    reported: bool,
}

struct Running {
    commands: pw::channel::Sender<Command>,
    sounds: mpsc::Receiver<Sound>,
    thread: JoinHandle<Result<()>>,
}

impl Audio {
    pub fn new(sources: &[Source], slot_ms: u64) -> Self {
        Self {
            slot_ms,
            sources: sources.to_vec(),
            paused: true,
            running: None,
            retry: Instant::now(),
            reported: false,
        }
    }

    pub fn pause(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if let Some(running) = &self.running {
            let _ = running.commands.send(Command::Pause(paused));
        }
    }

    /// What has been recorded since the last call. Never a reason to stop: if
    /// PipeWire is not there, it is tried again.
    pub fn sounds(&mut self) -> Vec<Sound> {
        let mut sounds: Vec<Sound> = Vec::new();
        if let Some(running) = &self.running {
            let ended = running.thread.is_finished();
            sounds.extend(running.sounds.try_iter());
            if ended {
                self.collect();
            } else if self.reported && !sounds.is_empty() {
                eprintln!("audio is recorded again");
                self.reported = false;
            }
        }
        if self.running.is_none() && Instant::now() >= self.retry {
            self.retry = Instant::now() + RETRY;
            if let Err(e) = self.start() {
                self.report(&e);
            }
        }
        sounds
    }

    fn collect(&mut self) {
        let Some(running) = self.running.take() else {
            return;
        };
        self.retry = Instant::now() + RETRY;
        let error = match running.thread.join() {
            Ok(Ok(())) => anyhow!("PipeWire ended"),
            Ok(Err(e)) => e,
            Err(_) => anyhow!("the audio thread panicked"),
        };
        self.report(&error);
    }

    fn report(&mut self, error: &anyhow::Error) {
        if !self.reported {
            eprintln!("audio is not recorded: {error:#}");
            self.reported = true;
        }
    }

    fn start(&mut self) -> Result<()> {
        let (commands, receiver) = pw::channel::channel();
        let (tx, sounds) = mpsc::channel();
        let sources = self.sources.clone();
        let (paused, slot_ms) = (self.paused, self.slot_ms);
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || record(&sources, slot_ms, paused, receiver, tx))?;
        self.running = Some(Running {
            commands,
            sounds,
            thread,
        });
        Ok(())
    }

    /// Stops recording. Returns what was left.
    pub fn finish(mut self) -> Vec<Sound> {
        let Some(running) = self.running.take() else {
            return Vec::new();
        };
        let _ = running.commands.send(Command::Quit);
        let deadline = Instant::now() + QUIT_TIME;
        let mut sounds = Vec::new();
        // Ends when the thread drops its side.
        while let Ok(sound) = running
            .sounds
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            sounds.push(sound);
        }
        sounds
    }
}

/// One source, only touched on the PipeWire thread.
struct Input {
    source: Source,
    track: Track,
    heard: Instant,
    /// The stream has to be connected again.
    failed: bool,
    /// Samples that still come in are not wanted.
    paused: bool,
    out: mpsc::Sender<Sound>,
    reported: bool,
}

impl Input {
    fn push(&mut self, samples: &[f32]) {
        if self.paused {
            return;
        }
        self.heard = Instant::now();
        let pieces = crate::now_ms().and_then(|now| self.track.push(samples, now));
        self.send(pieces);
    }

    fn flush(&mut self) {
        let piece = self.track.flush().map(Vec::from_iter);
        self.send(piece);
    }

    fn send(&mut self, pieces: Result<Vec<Piece>>) {
        match pieces {
            Ok(pieces) => {
                for piece in pieces {
                    let _ = self.out.send((self.source, piece));
                }
            }
            Err(e) if !self.reported => {
                self.reported = true;
                eprintln!("{}: {e:#}", self.source.name());
            }
            Err(_) => {}
        }
    }
}

fn format_param() -> Result<Vec<u8>> {
    // PipeWire converts and mixes whatever the device has.
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let object = pod::Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let cursor = std::io::Cursor::new(Vec::new());
    let (cursor, _) = pod::serialize::PodSerializer::serialize(cursor, &Value::Object(object))
        .map_err(|e| anyhow!("building PipeWire parameters: {e:?}"))?;
    Ok(cursor.into_inner())
}

fn connect(stream: &pw::stream::Stream, format: &[u8]) -> Result<()> {
    let format = Pod::from_bytes(format).context("audio format")?;
    stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut [format],
    )?;
    Ok(())
}

fn samples(buffer: &mut pw::buffer::Buffer) -> Option<Vec<f32>> {
    let data = buffer.datas_mut().first_mut()?;
    let (from, len) = (data.chunk().offset() as usize, data.chunk().size() as usize);
    let bytes = data.data()?.get(from..from.checked_add(len)?)?;
    Some(
        bytes
            .as_chunks()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect(),
    )
}

fn record(
    sources: &[Source],
    slot_ms: u64,
    paused: bool,
    receiver: pw::channel::Receiver<Command>,
    out: mpsc::Sender<Sound>,
) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None).context("connecting to PipeWire")?;
    let lost = mainloop.clone();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, _, code, _| {
            if id == pw::core::PW_ID_CORE && code == -rustix::io::Errno::PIPE.raw_os_error() {
                lost.quit();
            }
        })
        .register();

    let format = format_param()?;
    let mut streams = Vec::new();
    let mut listeners = Vec::new();
    for source in sources {
        let mut properties = pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Production",
            *pw::keys::APP_NAME => "Wayrecall",
            *pw::keys::APP_ID => crate::APP_ID,
            // Nobody is waiting for it: wake up as rarely as possible.
            *pw::keys::NODE_LATENCY => "4800/48000",
        };
        if *source == Source::System {
            properties.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
            // Does not keep the speakers awake while nothing plays.
            properties.insert(*pw::keys::NODE_PASSIVE, "true");
        }
        let input = Rc::new(RefCell::new(Input {
            source: *source,
            track: Track::new(slot_ms),
            heard: Instant::now(),
            failed: false,
            paused: true,
            out: out.clone(),
            reported: false,
        }));
        let stream = pw::stream::StreamRc::new(core.clone(), "wayrecall", properties)?;
        let listener = stream
            .add_local_listener_with_user_data(input.clone())
            .state_changed(|_, input, _, new| {
                // It may come while the input is in use.
                let Ok(mut input) = input.try_borrow_mut() else {
                    return;
                };
                input.failed = false;
                if let pw::stream::StreamState::Error(e) = new {
                    input.failed = true;
                    input.send(Err(anyhow!("{e}, trying again")));
                }
            })
            .process(|stream, input| {
                while let Some(mut buffer) = stream.dequeue_buffer() {
                    if let Some(samples) = samples(&mut buffer) {
                        input.borrow_mut().push(&samples);
                    }
                }
            })
            .register()?;
        streams.push((stream, input));
        listeners.push(listener);
    }
    // Only the streams send.
    drop(out);
    let streams = Rc::new(streams);

    // Streams are connected only while recording: a paused one would still
    // show as a program using the microphone.
    let wanted = Rc::new(RefCell::new(!paused));
    let update = {
        let (streams, wanted) = (streams.clone(), wanted.clone());
        move || {
            let on = *wanted.borrow() && !is_off();
            for (stream, input) in streams.iter() {
                let (was_on, failed) = {
                    let input = input.borrow();
                    (!input.paused, input.failed)
                };
                if was_on && (!on || failed) {
                    {
                        let mut input = input.borrow_mut();
                        input.paused = true;
                        input.failed = false;
                        input.flush();
                    }
                    let _ = stream.disconnect();
                } else if on && !was_on {
                    input.borrow_mut().paused = false;
                    let connected = connect(stream, &format);
                    let mut input = input.borrow_mut();
                    if let Err(e) = connected {
                        input.failed = true;
                        input.send(Err(e));
                    }
                } else if was_on {
                    let mut input = input.borrow_mut();
                    if input.heard.elapsed() > STALLED {
                        input.flush();
                    }
                }
            }
        }
    };
    let update = Rc::new(update);
    update();
    let timer = {
        let update = update.clone();
        mainloop.loop_().add_timer(move |_| update())
    };
    timer
        .update_timer(Some(CHECK_EVERY), Some(CHECK_EVERY))
        .into_result()
        .context("timer")?;
    let quit = mainloop.clone();
    let _receiver = receiver.attach(mainloop.loop_(), move |command| match command {
        Command::Pause(paused) => {
            *wanted.borrow_mut() = !paused;
            update();
        }
        Command::Quit => quit.quit(),
    });
    mainloop.run();
    for (stream, input) in streams.iter() {
        {
            let mut input = input.borrow_mut();
            input.paused = true;
            input.flush();
        }
        let _ = stream.disconnect();
    }
    Ok(())
}
