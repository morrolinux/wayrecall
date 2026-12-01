//! xdg-desktop-portal ScreenCast + PipeWire.
//!
//! The stream keeps running between screenshots. The newest buffer is held
//! back without copying and only converted when a screenshot is requested;
//! on a still screen the compositor sends nothing, so the held buffer stays
//! current.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use futures_util::StreamExt;
use pipewire as pw;
use pw::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::param::ParamType;
use spa::pod::{self, ChoiceValue, Pod, Property, PropertyFlags, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Rectangle, SpaTypes};

use super::pixels::{to_upright_rgb, PixelFormat, RawImage, RgbImage, Transform};
use super::{wayland, Backend, Final, Shot};

/// Covers the time the user needs to answer the consent dialog.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(120);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);
/// Time for the compositor to announce the new layout after ending a session.
const LAYOUT_SETTLE: Duration = Duration::from_secs(1);
const CLOSE_GRACE: Duration = Duration::from_millis(300);
const MAX_RESTARTS: usize = 6;
const PIPEWIRE_TIMEOUT: Duration = Duration::from_secs(60);
const PIPEWIRE_SETTLE: Duration = Duration::from_secs(5);
const START_ATTEMPTS: usize = 6;
const START_PAUSE: Duration = Duration::from_secs(3);

struct StreamSpec {
    node: u32,
    output: String,
}

enum Command {
    Sample(mpsc::Sender<Vec<Shot>>),
    Quit,
}

/// One portal session and the thread reading its streams.
struct Cast {
    commands: pw::channel::Sender<Command>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Screens matched by name; the rest cannot be told apart when unplugged.
    screens: Vec<String>,
    /// Screens unplugged since the cast started. Their stream stays open but
    /// only holds an old picture, even once they are back.
    gone: Vec<String>,
    /// Connected screens that are not part of the session, already reported.
    reported: Vec<String>,
    /// Every stream was matched to a screen.
    all_named: bool,
    layout: Layout,
    closed: Arc<Mutex<Closed>>,
    /// The connection to PipeWire broke.
    lost: Arc<AtomicBool>,
    watcher: tokio::task::JoinHandle<()>,
    session: Arc<Session<Screencast>>,
    warmed_up: bool,
    _proxy: Screencast,
}

pub struct PortalBackend {
    cast: Option<Cast>,
    runtime: tokio::runtime::Runtime,
}

/// Every screen's geometry, sorted by name.
type Layout = Vec<wayland::OutputInfo>;

fn current_layout() -> Result<Layout> {
    let mut outputs = wayland::probe()?.outputs;
    outputs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(outputs)
}

/// Whether the portal ended the session, and the layout right after that.
enum Closed {
    No,
    Settling,
    Yes(Option<Layout>),
}

fn token_path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/state")
        }
    };
    Ok(base.join("wayrecall/portal-token"))
}

fn load_token() -> Option<String> {
    let token = fs::read_to_string(token_path().ok()?).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// Tokens are single use: each start returns the next one.
fn save_token(token: Option<&str>) -> Result<()> {
    let path = token_path()?;
    let Some(token) = token else {
        let _ = fs::remove_file(path);
        return Ok(());
    };
    let dir = path.parent().context("token path has no parent")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let tmp = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(token.as_bytes())?;
    fs::rename(tmp, path)?;
    Ok(())
}

/// Tells the portal who we are. Otherwise it goes by the terminal or service
/// that started us, and a restore token given to one is refused to another.
/// Older portals lack this, and it fails without the desktop file.
async fn register() {
    static DONE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if DONE.set(()).is_err() {
        // Only accepted before anything else on the connection.
        return;
    }
    if let Ok(id) = crate::APP_ID.parse() {
        if let Err(e) = ashpd::register_host_app(id).await {
            eprintln!(
                "the portal does not know wayrecall by name (see `wayrecall service install`): {e}"
            );
        }
    }
}

struct Started {
    proxy: Screencast,
    session: Session<Screencast>,
    fd: OwnedFd,
    streams: Vec<(u32, Option<(i32, i32)>)>,
}

async fn start_session() -> Result<Started> {
    register().await;
    let proxy = Screencast::new()
        .await
        .context("ScreenCast portal not available")?;
    let session = proxy.create_session(Default::default()).await?;
    let mut options = SelectSourcesOptions::default()
        .set_multiple(true)
        .set_sources(SourceType::MONITOR);
    // Both properties only exist on newer portals.
    if let Ok(modes) = proxy.available_cursor_modes().await {
        if modes.contains(CursorMode::HIDDEN) {
            options = options.set_cursor_mode(CursorMode::HIDDEN);
        }
    }
    let token = load_token();
    if proxy.version() >= 4 {
        options = options
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref());
    }
    proxy.select_sources(&session, options).await?.response()?;
    let response = proxy
        .start(&session, None, Default::default())
        .await?
        .response()?;
    if let Err(e) = save_token(response.restore_token()) {
        eprintln!("could not store the portal token, consent will be asked again: {e:#}");
    }
    if response.restore_token().is_none() {
        eprintln!("this portal gave no restore token: consent will be asked at every start");
    }
    let streams: Vec<_> = response
        .streams()
        .iter()
        .map(|s| (s.pipe_wire_node_id(), s.position()))
        .collect();
    ensure!(!streams.is_empty(), "the portal returned no streams");
    let fd = proxy
        .open_pipe_wire_remote(&session, Default::default())
        .await?;
    Ok(Started {
        proxy,
        session,
        fd,
        streams,
    })
}

/// The portal does not give connector names, so match on logical position.
fn name_streams(
    streams: &[(u32, Option<(i32, i32)>)],
    outputs: &[wayland::OutputInfo],
) -> Vec<StreamSpec> {
    streams
        .iter()
        .enumerate()
        .map(|(i, (node, position))| {
            let mut matches = outputs.iter().filter(|o| Some(o.position) == *position);
            let output = match (matches.next(), matches.next()) {
                (Some(o), None) => o.name.clone(),
                _ => format!("stream-{i}"),
            };
            StreamSpec {
                node: *node,
                output,
            }
        })
        .collect()
}

/// Records the end of the session as soon as it happens. The layout is read at
/// that moment, because by the next capture it may have changed back.
async fn watch_closed(
    session: Arc<Session<Screencast>>,
    closed: Arc<Mutex<Closed>>,
    ready: tokio::sync::oneshot::Sender<()>,
) {
    let set = |value| *closed.lock().unwrap_or_else(|e| e.into_inner()) = value;
    let Ok(signals) = session.receive_closed().await else {
        return;
    };
    let mut signals = std::pin::pin!(signals);
    let _ = ready.send(());
    if signals.next().await.is_none() {
        return;
    }
    set(Closed::Settling);
    tokio::time::sleep(LAYOUT_SETTLE).await;
    let layout = tokio::task::spawn_blocking(current_layout).await;
    set(Closed::Yes(layout.ok().and_then(Result::ok)));
}

fn declined(e: anyhow::Error) -> anyhow::Error {
    use ashpd::desktop::ResponseError::Cancelled;
    match e.downcast_ref::<ashpd::Error>() {
        Some(ashpd::Error::Response(Cancelled)) => Final::error("screen sharing was declined"),
        _ => e,
    }
}

impl Cast {
    fn start(runtime: &tokio::runtime::Runtime) -> Result<Self> {
        let started = runtime
            .block_on(async { tokio::time::timeout(CONSENT_TIMEOUT, start_session()).await })
            .map_err(|_| Final::error("no answer to the screen sharing dialog"))?
            .map_err(declined)?;
        let session = Arc::new(started.session);
        let closed = Arc::new(Mutex::new(Closed::No));
        let (ready, is_ready) = tokio::sync::oneshot::channel();
        let watcher = runtime.spawn(watch_closed(session.clone(), closed.clone(), ready));
        // An error means no signal will come; the streams still work.
        let _ = runtime.block_on(is_ready);

        let layout = current_layout()?;
        let specs = name_streams(&started.streams, &layout);
        let screens: Vec<String> = specs
            .iter()
            .map(|s| s.output.clone())
            .filter(|name| layout.iter().any(|o| o.name == *name))
            .collect();
        let all_named = screens.len() == specs.len();
        let (commands, receiver) = pw::channel::channel();
        let fd = started.fd;
        let (tx, start_result) = mpsc::channel();
        let lost = Arc::new(AtomicBool::new(false));
        let lost_flag = lost.clone();
        let thread = std::thread::Builder::new()
            .name("pipewire".into())
            .spawn(move || {
                if let Err(e) = pipewire_thread(fd, specs, receiver, &tx, lost_flag) {
                    let _ = tx.send(Err(e));
                }
            })?;
        start_result.recv().context("PipeWire thread died")??;
        Ok(Self {
            commands,
            thread: Some(thread),
            screens,
            gone: Vec::new(),
            reported: Vec::new(),
            all_named,
            layout,
            closed,
            lost,
            watcher,
            session,
            warmed_up: false,
            _proxy: started.proxy,
        })
    }

    fn stop(mut self, runtime: &tokio::runtime::Runtime) {
        self.watcher.abort();
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Fails when the portal already closed it.
        let _ = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), self.session.close()).await
        });
    }

    fn sample(&self) -> Result<Vec<Shot>> {
        let (tx, rx) = mpsc::channel();
        self.commands
            .send(Command::Sample(tx))
            .map_err(|_| anyhow!("PipeWire thread is gone"))?;
        rx.recv_timeout(SAMPLE_TIMEOUT)
            .context("PipeWire thread did not answer")
    }

    fn is_open(&self) -> bool {
        matches!(
            *self.closed.lock().unwrap_or_else(|e| e.into_inner()),
            Closed::No
        )
    }

    /// Whether the cast must be started again. Fails if it was stopped on
    /// purpose: GNOME also ends it whenever a screen changes geometry, and an
    /// unchanged layout is the only way to tell the two apart.
    fn needs_restart(&mut self) -> Result<bool> {
        while !self.is_open() {
            if let Closed::Yes(layout) = &*self.closed.lock().unwrap_or_else(|e| e.into_inner()) {
                let layout = layout.as_ref().context("the compositor is gone")?;
                // PipeWire itself going away ends the session too.
                if self.lost.load(Ordering::Relaxed) || *layout != self.layout {
                    return Ok(true);
                }
                return Err(Final::error(
                    "screen sharing was stopped; start wayrecall again to resume",
                ));
            }
            std::thread::sleep(POLL);
        }
        if self.lost.load(Ordering::Relaxed) {
            return Ok(true);
        }
        let layout = current_layout()?;
        self.report_uncaptured(&layout);
        let present = |name: &String| layout.iter().any(|o| o.name == *name);
        for name in &self.screens {
            if !present(name) && !self.gone.contains(name) {
                self.gone.push(name.clone());
            }
        }
        // With a screen still missing the token is refused and the dialog
        // would show up, so wait until all of them are back.
        Ok(!self.gone.is_empty() && self.screens.iter().all(present))
    }

    /// A screen the user did not pick, or connected later, is not captured:
    /// say so once each time it appears.
    fn report_uncaptured(&mut self, layout: &Layout) {
        self.reported
            .retain(|name| layout.iter().any(|o| o.name == *name));
        // With unnamed streams there is no telling which screens are missing.
        if !self.all_named {
            return;
        }
        for output in layout {
            if self.screens.contains(&output.name) || self.reported.contains(&output.name) {
                continue;
            }
            let how = token_path()
                .map(|p| {
                    format!(
                        "; to choose again, stop, delete {} and restart",
                        p.display()
                    )
                })
                .unwrap_or_default();
            eprintln!(
                "{} is connected but NOT captured: it was not chosen in the dialog{how}",
                output.name
            );
            self.reported.push(output.name.clone());
        }
    }

    fn capture(&mut self) -> Result<Vec<Shot>> {
        let mut shots = self.sample()?;
        if !self.warmed_up {
            let mut waited = Duration::ZERO;
            while shots.iter().any(is_pending) && waited < FIRST_FRAME_TIMEOUT && self.is_open() {
                std::thread::sleep(POLL);
                waited += POLL;
                shots = self.sample()?;
            }
            self.warmed_up = true;
        }
        shots.retain(|s| !self.gone.contains(&s.output));
        Ok(shots)
    }
}

impl PortalBackend {
    pub fn open() -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let cast = Some(Cast::start(&runtime)?);
        Ok(Self { cast, runtime })
    }
}

fn wait_for_pipewire() {
    let dir = ["PIPEWIRE_RUNTIME_DIR", "XDG_RUNTIME_DIR"]
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|v| !v.is_empty()));
    let Some(dir) = dir else { return };
    let socket = PathBuf::from(dir).join("pipewire-0");
    let deadline = std::time::Instant::now() + PIPEWIRE_TIMEOUT;
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        if std::time::Instant::now() > deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    // The portal and the compositor reconnect on their own time.
    std::thread::sleep(PIPEWIRE_SETTLE);
}

impl PortalBackend {
    /// PipeWire and the compositor may need a while to come back. Trying too
    /// soon is worse than waiting: a failed start uses up the restore token.
    fn start_again(&self, lost: bool) -> Result<Cast> {
        if lost {
            wait_for_pipewire();
        }
        for _ in 1..START_ATTEMPTS {
            match Cast::start(&self.runtime) {
                Err(e) if e.downcast_ref::<Final>().is_none() => {
                    eprintln!("not yet: {e:#}");
                    std::thread::sleep(START_PAUSE);
                }
                done => return done,
            }
        }
        Cast::start(&self.runtime)
    }
}

impl Drop for PortalBackend {
    fn drop(&mut self) {
        if let Some(cast) = self.cast.take() {
            cast.stop(&self.runtime);
        }
    }
}

fn is_pending(shot: &Shot) -> bool {
    matches!(&shot.result, Err(e) if !e.is::<StreamStopped>())
}

impl Backend for PortalBackend {
    fn name(&self) -> &'static str {
        "portal"
    }

    fn capture(&mut self, only: &[String]) -> Result<Vec<Shot>> {
        // The layout can change again while a cast is starting.
        for _ in 0..MAX_RESTARTS {
            let cast = self.cast.as_mut().context("screen sharing is not active")?;
            if !cast.needs_restart()? {
                let mut shots = cast.capture()?;
                if shots.iter().any(|s| s.result.is_err()) {
                    // The stream may stop just before the session is closed.
                    std::thread::sleep(CLOSE_GRACE);
                }
                if cast.is_open() {
                    shots.retain(|s| only.is_empty() || only.contains(&s.output));
                    return Ok(shots);
                }
                continue;
            }
            eprintln!("screens or PipeWire changed, starting the capture again");
            let lost = cast.lost.load(Ordering::Relaxed);
            if let Some(cast) = self.cast.take() {
                cast.stop(&self.runtime);
            }
            self.cast = Some(self.start_again(lost)?);
        }
        Err(anyhow!("the screens keep changing, giving up"))
    }
}

/// The stream will not deliver anything more, so waiting is pointless.
#[derive(Debug)]
struct StreamStopped(String);

impl std::fmt::Display for StreamStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stream stopped: {}", self.0)?;
        if self.0.contains("no more input formats") {
            write!(f, " (no common format: this compositor may only offer DMA-BUF, which is not supported yet)")?;
        }
        Ok(())
    }
}

impl std::error::Error for StreamStopped {}

/// State of one stream, only touched on the PipeWire thread.
struct Slot {
    output: String,
    format: Cell<Option<VideoInfoRaw>>,
    /// Newest buffer, dequeued and not yet given back. Null when none.
    held: Cell<*mut pw::sys::pw_buffer>,
    problem: RefCell<Option<String>>,
}

impl Slot {
    fn image(&self) -> Result<RgbImage> {
        if let Some(problem) = &*self.problem.borrow() {
            return Err(StreamStopped(problem.clone()).into());
        }
        let info = self
            .format
            .get()
            .context("stream format not negotiated yet")?;
        let held = self.held.get();
        ensure!(!held.is_null(), "no frame received yet");
        let format = pixel_format(info.format())
            .with_context(|| format!("unsupported format {:?}", info.format()))?;
        // SAFETY: the buffer is dequeued, so the producer does not write to
        // it, and remove_buffer clears `held` before it is freed. MAP_BUFFERS
        // keeps `data` mapped for maxsize bytes.
        let (data, stride) = unsafe {
            let d = &*(*(*held).buffer).datas;
            let chunk = &*d.chunk;
            ensure!(!d.data.is_null(), "buffer is not mapped (type {})", d.type_);
            let offset = chunk.offset as usize;
            let size = chunk.size as usize;
            ensure!(
                offset
                    .checked_add(size)
                    .is_some_and(|end| end <= d.maxsize as usize),
                "chunk exceeds its buffer"
            );
            let data = std::slice::from_raw_parts(d.data.cast::<u8>().add(offset), size);
            (data, chunk.stride)
        };
        let (width, height) = (info.size().width as usize, info.size().height as usize);
        let stride = match stride {
            0 => width * format.bytes_per_pixel(),
            s => usize::try_from(s).context("negative stride")?,
        };
        // SAFETY: `held` is a dequeued buffer, see above.
        let transform = unsafe { buffer_transform(held) };
        to_upright_rgb(
            &RawImage {
                data,
                width,
                height,
                stride,
                format,
            },
            transform,
        )
    }
}

/// Rotation of the buffer. Some compositors (wlroots) send the panel's native
/// orientation plus this metadata, others send upright pictures without it.
///
/// SAFETY: `buffer` must be a non-null buffer dequeued from a live stream.
unsafe fn buffer_transform(buffer: *mut pw::sys::pw_buffer) -> Transform {
    let b = &*(*buffer).buffer;
    if b.metas.is_null() {
        return Transform::Normal;
    }
    let metas = std::slice::from_raw_parts(b.metas, b.n_metas as usize);
    let size = size_of::<spa::sys::spa_meta_videotransform>();
    let Some(meta) = metas.iter().find(|m| {
        m.type_ == spa::sys::SPA_META_VideoTransform && m.size as usize >= size && !m.data.is_null()
    }) else {
        return Transform::Normal;
    };
    let value = (*meta.data.cast::<spa::sys::spa_meta_videotransform>()).transform;
    // Same numbering as wl_output.transform.
    match value {
        1 => Transform::R90,
        2 => Transform::R180,
        3 => Transform::R270,
        4 => Transform::Flipped,
        5 => Transform::Flipped90,
        6 => Transform::Flipped180,
        7 => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

/// True when the buffer carries a picture (cursor-only updates do not).
///
/// SAFETY: `buffer` must be a non-null buffer dequeued from a live stream.
unsafe fn has_picture(buffer: *mut pw::sys::pw_buffer) -> bool {
    let b = &*(*buffer).buffer;
    if b.n_datas == 0 {
        return false;
    }
    let chunk = (*b.datas).chunk;
    !chunk.is_null()
        && (*chunk).size > 0
        && (*chunk).flags & spa::sys::SPA_CHUNK_FLAG_CORRUPTED as i32 == 0
}

fn pixel_format(format: VideoFormat) -> Option<PixelFormat> {
    Some(match format {
        VideoFormat::BGRx | VideoFormat::BGRA => PixelFormat::Bgrx,
        VideoFormat::RGBx | VideoFormat::RGBA => PixelFormat::Rgbx,
        VideoFormat::RGB => PixelFormat::Rgb,
        VideoFormat::BGR => PixelFormat::Bgr,
        VideoFormat::xRGB_210LE => PixelFormat::Xrgb2101010,
        VideoFormat::xBGR_210LE => PixelFormat::Xbgr2101010,
        _ => return None,
    })
}

fn serialize(object: pod::Object) -> Result<Vec<u8>> {
    let cursor = std::io::Cursor::new(Vec::new());
    let (cursor, _) = pod::serialize::PodSerializer::serialize(cursor, &Value::Object(object))
        .map_err(|e| anyhow!("building PipeWire parameters: {e:?}"))?;
    Ok(cursor.into_inner())
}

fn format_param() -> Result<Vec<u8>> {
    // No modifier property: that keeps DMA-BUF out of the negotiation.
    serialize(pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
            VideoFormat::RGB,
            VideoFormat::BGR,
            VideoFormat::xRGB_210LE,
            VideoFormat::xBGR_210LE,
        ),
        pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 16384,
                height: 16384
            }
        ),
        pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 0, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction {
                num: 1000,
                denom: 1
            }
        ),
        // A screenshot every few seconds does not need the full refresh rate.
        pod::property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 2, denom: 1 },
            Fraction { num: 1, denom: 1 },
            Fraction {
                num: 1000,
                denom: 1
            }
        ),
    ))
}

fn buffers_param() -> Result<Vec<u8>> {
    let int_choice = |key, choice| Property {
        key,
        flags: PropertyFlags::empty(),
        value: Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), choice))),
    };
    let types = (1 << spa::sys::SPA_DATA_MemPtr) | (1 << spa::sys::SPA_DATA_MemFd);
    serialize(pod::Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            // One buffer is held back here, so the producer needs spares.
            int_choice(
                spa::sys::SPA_PARAM_BUFFERS_buffers,
                ChoiceEnum::Range {
                    default: 4,
                    min: 2,
                    max: 8,
                },
            ),
            int_choice(
                spa::sys::SPA_PARAM_BUFFERS_dataType,
                ChoiceEnum::Flags {
                    default: types,
                    flags: vec![],
                },
            ),
        ],
    })
}

fn transform_meta_param() -> Result<Vec<u8>> {
    let property = |key, value| Property {
        key,
        flags: PropertyFlags::empty(),
        value,
    };
    let size = size_of::<spa::sys::spa_meta_videotransform>() as i32;
    serialize(pod::Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            property(
                spa::sys::SPA_PARAM_META_type,
                Value::Id(spa::utils::Id(spa::sys::SPA_META_VideoTransform)),
            ),
            property(spa::sys::SPA_PARAM_META_size, Value::Int(size)),
        ],
    })
}

fn pod(bytes: &[u8]) -> Result<&Pod> {
    Pod::from_bytes(bytes).context("malformed PipeWire parameter")
}

fn pipewire_thread(
    fd: OwnedFd,
    specs: Vec<StreamSpec>,
    receiver: pw::channel::Receiver<Command>,
    started: &mpsc::Sender<Result<()>>,
    lost: Arc<AtomicBool>,
) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context
        .connect_fd_rc(fd, None)
        .context("connecting to PipeWire")?;
    let _core_listener = core
        .add_listener_local()
        .error(move |id, _, code, _| {
            // On the core itself; streams report their own errors.
            if id == pw::core::PW_ID_CORE && code == -rustix::io::Errno::PIPE.raw_os_error() {
                lost.store(true, Ordering::Relaxed);
            }
        })
        .register();

    let format = format_param()?;
    let mut slots = Vec::new();
    let mut streams = Vec::new();
    for spec in specs {
        let slot = Rc::new(Slot {
            output: spec.output,
            format: Cell::new(None),
            held: Cell::new(std::ptr::null_mut()),
            problem: RefCell::new(None),
        });
        let stream = pw::stream::StreamRc::new(
            core.clone(),
            "wayrecall",
            pw::properties::properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Screen",
            },
        )?;
        let listener = stream
            .add_local_listener_with_user_data(slot.clone())
            .state_changed(|_, slot, _, new| {
                use pw::stream::StreamState as S;
                *slot.problem.borrow_mut() = match new {
                    S::Error(e) => Some(e),
                    S::Unconnected => Some("sharing ended".into()),
                    _ => None,
                };
            })
            .param_changed(|stream, slot, id, param| {
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let mut info = VideoInfoRaw::new();
                match param {
                    Some(param) if info.parse(param).is_ok() => slot.format.set(Some(info)),
                    _ => return slot.format.set(None),
                }
                let updated = (|| -> Result<()> {
                    let (buffers, meta) = (buffers_param()?, transform_meta_param()?);
                    stream.update_params(&mut [pod(&buffers)?, pod(&meta)?])?;
                    Ok(())
                })();
                if let Err(e) = updated {
                    *slot.problem.borrow_mut() = Some(format!("{e:#}"));
                }
            })
            .remove_buffer(|_, slot, buffer| {
                if slot.held.get() == buffer {
                    slot.held.set(std::ptr::null_mut());
                }
            })
            .process(|stream, slot| loop {
                // SAFETY: every dequeued buffer is either held (exactly one)
                // or queued back right away.
                unsafe {
                    let buffer = stream.dequeue_raw_buffer();
                    if buffer.is_null() {
                        break;
                    }
                    if !has_picture(buffer) {
                        stream.queue_raw_buffer(buffer);
                        continue;
                    }
                    let previous = slot.held.replace(buffer);
                    if !previous.is_null() {
                        stream.queue_raw_buffer(previous);
                    }
                }
            })
            .register()?;
        stream.connect(
            spa::utils::Direction::Input,
            Some(spec.node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut [pod(&format)?],
        )?;
        slots.push(slot);
        streams.push((stream, listener));
    }

    let quit = mainloop.clone();
    let _receiver = receiver.attach(mainloop.loop_(), move |command| match command {
        Command::Sample(reply) => {
            let shots = slots
                .iter()
                .map(|s| Shot {
                    output: s.output.clone(),
                    result: s.image(),
                })
                .collect();
            let _ = reply.send(shots);
        }
        Command::Quit => quit.quit(),
    });
    let _ = started.send(Ok(()));
    mainloop.run();
    Ok(())
}
