//! Native Wayland capture: ext-image-copy-capture-v1 and wlr-screencopy-v1.
//!
//! Both are used one-shot: a fresh capture per screenshot, through shared
//! memory, so no GPU API is needed.

use std::os::fd::{AsFd, OwnedFd};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{ftruncate, memfd_create, MemfdFlags};
use rustix::mm::{mmap, munmap, MapFlags, ProtFlags};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::pixels::{to_upright_rgb, PixelFormat, RawImage, RgbImage, Transform};
use super::{Backend, Shot};

/// A powered-off screen may never deliver a frame.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Ext,
    Wlr,
}

pub struct Globals {
    pub interfaces: Vec<(String, u32)>,
    pub outputs: Vec<OutputInfo>,
}

impl Globals {
    fn has(&self, name: &str) -> bool {
        self.interfaces.iter().any(|(i, _)| i == name)
    }

    pub fn supports(&self, protocol: Protocol) -> bool {
        match protocol {
            Protocol::Ext => {
                self.has("ext_image_copy_capture_manager_v1")
                    && self.has("ext_output_image_capture_source_manager_v1")
            }
            Protocol::Wlr => self.has("zwlr_screencopy_manager_v1"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputInfo {
    pub name: String,
    pub position: (i32, i32),
    pub logical_size: (i32, i32),
    /// Width, height and refresh rate.
    mode: (i32, i32, i32),
    transform: Transform,
    /// The monitor, as the compositor tells it.
    make: String,
    model: String,
    description: String,
}

impl OutputInfo {
    /// What the monitor is called, if the compositor says: its maker and
    /// model, or the compositor's own name for it ("Built-in display").
    pub fn monitor(&self) -> Option<String> {
        monitor(&self.make, &self.model, &self.description, &self.name)
    }

    /// Width and height of its upright pictures.
    pub fn pixels(&self) -> [u32; 2] {
        let (w, h, _) = self.mode;
        let (w, h) = (w.unsigned_abs(), h.unsigned_abs());
        if self.transform.swaps_axes() {
            [h, w]
        } else {
            [w, h]
        }
    }
}

struct Output {
    global: u32,
    proxy: wl_output::WlOutput,
    xdg: Option<ZxdgOutputV1>,
    name: Option<String>,
    position: (i32, i32),
    logical_size: (i32, i32),
    mode: (i32, i32, i32),
    transform: Transform,
    make: String,
    model: String,
    description: String,
}

impl Output {
    fn label(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("output-{}", self.global))
    }
}

#[derive(Default)]
struct Pending {
    formats: Vec<wl_shm::Format>,
    size: Option<(u32, u32)>,
    stride: Option<u32>,
    constraints_done: bool,
    ready: bool,
    failed: Option<String>,
    y_invert: bool,
    transform: Option<Transform>,
}

#[derive(Default)]
struct State {
    interfaces: Vec<(u32, String, u32)>,
    outputs: Vec<Output>,
    shm: Option<wl_shm::WlShm>,
    xdg_manager: Option<ZxdgOutputManagerV1>,
    wlr: Option<ZwlrScreencopyManagerV1>,
    ext_source: Option<ExtOutputImageCaptureSourceManagerV1>,
    ext_copy: Option<ExtImageCopyCaptureManagerV1>,
    /// Identifies the capture in flight; late events from an abandoned one
    /// are ignored.
    serial: u64,
    pending: Pending,
}

impl State {
    fn attach_xdg_outputs(&mut self, qh: &QueueHandle<Self>) {
        let Some(manager) = &self.xdg_manager else {
            return;
        };
        for output in &mut self.outputs {
            if output.xdg.is_none() {
                output.xdg = Some(manager.get_xdg_output(&output.proxy, qh, output.global));
            }
        }
    }

    fn output_mut(&mut self, global: u32) -> Option<&mut Output> {
        self.outputs.iter_mut().find(|o| o.global == global)
    }
}

struct Client {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
}

impl Client {
    fn connect() -> Result<Self> {
        let connection = Connection::connect_to_env()?;
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            connection,
            queue,
            state: State::default(),
        };
        client.refresh()?;
        client.refresh()?;
        Ok(client)
    }

    /// Process hotplug and output changes.
    fn refresh(&mut self) -> Result<()> {
        self.queue.roundtrip(&mut self.state)?;
        self.state.attach_xdg_outputs(&self.queue.handle());
        self.queue.roundtrip(&mut self.state)?;
        Ok(())
    }

    fn wait(&mut self, what: &str, mut done: impl FnMut(&Pending) -> bool) -> Result<()> {
        let deadline = Instant::now() + CAPTURE_TIMEOUT;
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            if let Some(reason) = &self.state.pending.failed {
                bail!("compositor refused the capture: {reason}");
            }
            if done(&self.state.pending) {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("timed out waiting for {what}");
            }
            self.queue.flush()?;
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let timeout = Timespec::try_from(left)?;
            let fd = self.connection.as_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Ok(0) => {}
                Ok(_) => {
                    guard.read()?;
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn begin(&mut self) -> u64 {
        self.state.serial += 1;
        self.state.pending = Pending::default();
        self.state.serial
    }
}

pub fn probe() -> Result<Globals> {
    let client = Client::connect()?;
    Ok(Globals {
        interfaces: client
            .state
            .interfaces
            .iter()
            .map(|(_, i, v)| (i.clone(), *v))
            .collect(),
        outputs: output_infos(&client.state),
    })
}

fn output_infos(state: &State) -> Vec<OutputInfo> {
    state
        .outputs
        .iter()
        .map(|o| OutputInfo {
            name: o.label(),
            position: o.position,
            logical_size: o.logical_size,
            mode: o.mode,
            transform: o.transform,
            make: o.make.clone(),
            model: o.model.clone(),
            description: o.description.clone(),
        })
        .collect()
}

/// Shared memory mapped in this process and shared with the compositor.
struct Shm {
    ptr: *mut std::ffi::c_void,
    len: usize,
    fd: OwnedFd,
}

impl Shm {
    fn new(len: usize) -> Result<Self> {
        let fd = memfd_create("wayrecall-frame", MemfdFlags::CLOEXEC)?;
        ftruncate(&fd, len as u64)?;
        // SAFETY: fresh private fd, mapped once and unmapped in Drop.
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )?
        };
        Ok(Self { ptr, len, fd })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping is `len` bytes and lives as long as self. Only
        // read after the compositor reported that it finished writing.
        unsafe { std::slice::from_raw_parts(self.ptr.cast(), self.len) }
    }
}

impl Drop for Shm {
    fn drop(&mut self) {
        // SAFETY: mapped in new() with the same length.
        let _ = unsafe { munmap(self.ptr, self.len) };
    }
}

struct ShmBuffer {
    shm: Shm,
    pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
}

impl ShmBuffer {
    fn new(
        wl_shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        (width, height): (u32, u32),
        stride: Option<u32>,
        offered: &[wl_shm::Format],
    ) -> Result<Self> {
        let (wl_format, format) = offered
            .iter()
            .find_map(|f| pixel_format(*f).map(|p| (*f, p)))
            .ok_or_else(|| anyhow!("no supported pixel format among {offered:?}"))?;
        let minimum = width
            .checked_mul(format.bytes_per_pixel() as u32)
            .context("image too wide")?;
        // Without a mandated stride, align rows to 4 bytes.
        let stride = stride.unwrap_or(minimum.next_multiple_of(4));
        ensure!(
            width > 0 && height > 0 && stride >= minimum,
            "invalid buffer geometry"
        );
        let len = stride.checked_mul(height).context("image too large")?;
        let len_i32 = i32::try_from(len)?;
        let shm = Shm::new(len as usize)?;
        let pool = wl_shm.create_pool(shm.fd.as_fd(), len_i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            wl_format,
            qh,
            (),
        );
        Ok(Self {
            shm,
            pool,
            buffer,
            width,
            height,
            stride,
            format,
        })
    }

    fn to_image(&self, transform: Transform) -> Result<RgbImage> {
        let raw = RawImage {
            data: self.shm.bytes(),
            width: self.width as usize,
            height: self.height as usize,
            stride: self.stride as usize,
            format: self.format,
        };
        to_upright_rgb(&raw, transform)
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

fn pixel_format(format: wl_shm::Format) -> Option<PixelFormat> {
    use wl_shm::Format as F;
    Some(match format {
        F::Argb8888 | F::Xrgb8888 => PixelFormat::Bgrx,
        F::Abgr8888 | F::Xbgr8888 => PixelFormat::Rgbx,
        // DRM names give the little-endian word, so memory order is reversed.
        F::Bgr888 => PixelFormat::Rgb,
        F::Rgb888 => PixelFormat::Bgr,
        F::Argb2101010 | F::Xrgb2101010 => PixelFormat::Xrgb2101010,
        F::Abgr2101010 | F::Xbgr2101010 => PixelFormat::Xbgr2101010,
        _ => return None,
    })
}

fn transform(value: WEnum<wl_output::Transform>) -> Transform {
    use wl_output::Transform as T;
    match value {
        WEnum::Value(T::_90) => Transform::R90,
        WEnum::Value(T::_180) => Transform::R180,
        WEnum::Value(T::_270) => Transform::R270,
        WEnum::Value(T::Flipped) => Transform::Flipped,
        WEnum::Value(T::Flipped90) => Transform::Flipped90,
        WEnum::Value(T::Flipped180) => Transform::Flipped180,
        WEnum::Value(T::Flipped270) => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

pub struct WaylandBackend {
    client: Client,
    protocol: Protocol,
}

impl WaylandBackend {
    pub fn open(protocol: Protocol) -> Result<Self> {
        let client = Client::connect()?;
        ensure!(client.state.shm.is_some(), "compositor has no wl_shm");
        let available = match protocol {
            Protocol::Ext => client.state.ext_source.is_some() && client.state.ext_copy.is_some(),
            Protocol::Wlr => client.state.wlr.is_some(),
        };
        ensure!(
            available,
            "compositor does not expose the {protocol:?} capture protocol"
        );
        Ok(Self { client, protocol })
    }

    fn capture_wlr(
        &mut self,
        output: &wl_output::WlOutput,
        transform: Transform,
    ) -> Result<RgbImage> {
        let serial = self.client.begin();
        let qh = self.client.queue.handle();
        let manager = self
            .client
            .state
            .wlr
            .clone()
            .context("screencopy manager went away")?;
        let frame = manager.capture_output(0, output, &qh, serial);
        let version = frame.version();
        let result = (|| {
            self.client.wait("buffer description", |p| {
                // buffer_done only exists since version 3.
                p.constraints_done || (version < 3 && p.size.is_some())
            })?;
            let p = &self.client.state.pending;
            let wl_shm = self.client.state.shm.as_ref().context("no wl_shm")?;
            let size = p.size.context("no shared-memory buffer offered")?;
            let buffer = ShmBuffer::new(wl_shm, &qh, size, p.stride, &p.formats)?;
            frame.copy(&buffer.buffer);
            self.client.wait("frame", |p| p.ready)?;
            // y_invert means the rows arrive bottom-up.
            let mut image = buffer.to_image(Transform::Normal)?;
            if self.client.state.pending.y_invert {
                image = reorient(image, Transform::Flipped180)?;
            }
            reorient(image, transform)
        })();
        frame.destroy();
        result
    }

    fn capture_ext(&mut self, output: &wl_output::WlOutput) -> Result<RgbImage> {
        let serial = self.client.begin();
        let qh = self.client.queue.handle();
        let sources = self
            .client
            .state
            .ext_source
            .clone()
            .context("source manager went away")?;
        let copy = self
            .client
            .state
            .ext_copy
            .clone()
            .context("copy manager went away")?;
        let source = sources.create_source(output, &qh, ());
        let session = copy.create_session(&source, Options::empty(), &qh, serial);
        let mut frame = None;
        let result = (|| {
            self.client
                .wait("buffer constraints", |p| p.constraints_done)?;
            let p = &self.client.state.pending;
            let wl_shm = self.client.state.shm.as_ref().context("no wl_shm")?;
            let size = p.size.context("no buffer size offered")?;
            let buffer = ShmBuffer::new(wl_shm, &qh, size, None, &p.formats)?;
            let f = frame.insert(session.create_frame(&qh, serial));
            f.attach_buffer(&buffer.buffer);
            f.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
            f.capture();
            self.client.wait("frame", |p| p.ready)?;
            buffer.to_image(
                self.client
                    .state
                    .pending
                    .transform
                    .unwrap_or(Transform::Normal),
            )
        })();
        if let Some(frame) = frame {
            frame.destroy();
        }
        session.destroy();
        source.destroy();
        result
    }
}

fn reorient(image: RgbImage, transform: Transform) -> Result<RgbImage> {
    if transform == Transform::Normal {
        return Ok(image);
    }
    let raw = RawImage {
        data: &image.data,
        width: image.width as usize,
        height: image.height as usize,
        stride: image.width as usize * 3,
        format: PixelFormat::Rgb,
    };
    to_upright_rgb(&raw, transform)
}

impl Backend for WaylandBackend {
    fn name(&self) -> &'static str {
        match self.protocol {
            Protocol::Ext => "ext-image-copy-capture",
            Protocol::Wlr => "wlr-screencopy",
        }
    }

    fn capture(&mut self, only: &[String]) -> Result<Vec<Shot>> {
        self.client.refresh()?;
        let targets: Vec<_> = self
            .client
            .state
            .outputs
            .iter()
            .map(|o| (o.label(), o.proxy.clone(), o.transform))
            .filter(|(name, ..)| only.is_empty() || only.contains(name))
            .collect();
        let mut shots = Vec::new();
        for (output, proxy, transform) in targets {
            let result = match self.protocol {
                Protocol::Ext => self.capture_ext(&proxy),
                Protocol::Wlr => self.capture_wlr(&proxy, transform),
            };
            // A broken connection will not recover; a refused frame may.
            if result.is_err() {
                self.client
                    .connection
                    .flush()
                    .context("lost the Wayland connection")?;
            }
            shots.push(Shot { output, result });
        }
        Ok(shots)
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                match interface.as_str() {
                    "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                    "wl_output" => state.outputs.push(Output {
                        global: name,
                        proxy: registry.bind(name, version.min(4), qh, name),
                        xdg: None,
                        name: None,
                        position: (0, 0),
                        logical_size: (0, 0),
                        mode: (0, 0, 0),
                        transform: Transform::Normal,
                        make: String::new(),
                        model: String::new(),
                        description: String::new(),
                    }),
                    "zxdg_output_manager_v1" => {
                        state.xdg_manager = Some(registry.bind(name, version.min(3), qh, ()))
                    }
                    "zwlr_screencopy_manager_v1" => {
                        state.wlr = Some(registry.bind(name, version.min(3), qh, ()))
                    }
                    "ext_output_image_capture_source_manager_v1" => {
                        state.ext_source = Some(registry.bind(name, 1, qh, ()))
                    }
                    "ext_image_copy_capture_manager_v1" => {
                        state.ext_copy = Some(registry.bind(name, 1, qh, ()))
                    }
                    _ => {}
                }
                state.interfaces.push((name, interface, version));
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.interfaces.retain(|(n, ..)| *n != name);
                state.outputs.retain(|o| {
                    if o.global != name {
                        return true;
                    }
                    if let Some(xdg) = &o.xdg {
                        xdg.destroy();
                    }
                    if o.proxy.version() >= 3 {
                        o.proxy.release();
                    }
                    false
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.output_mut(*global) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name = Some(name),
            wl_output::Event::Geometry {
                transform: t,
                make,
                model,
                ..
            } => {
                output.transform = transform(t);
                output.make = make;
                output.model = model;
            }
            wl_output::Event::Description { description } => output.description = description,
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } if flags.contains(wl_output::Mode::Current) => output.mode = (width, height, refresh),
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.output_mut(*global) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => output.position = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                output.logical_size = (width, height)
            }
            zxdg_output_v1::Event::Name { name } => output.name = Some(name),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, u64> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        serial: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_screencopy_frame_v1::{Event, Flags};
        if *serial != state.serial {
            return;
        }
        let p = &mut state.pending;
        match event {
            Event::Buffer {
                format: WEnum::Value(f),
                width,
                height,
                stride,
            } => {
                p.formats = vec![f];
                p.size = Some((width, height));
                p.stride = Some(stride);
            }
            Event::BufferDone => p.constraints_done = true,
            Event::Flags {
                flags: WEnum::Value(f),
            } => p.y_invert = f.contains(Flags::YInvert),
            Event::Ready { .. } => p.ready = true,
            Event::Failed => p.failed = Some("frame failed".into()),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, u64> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        serial: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        if *serial != state.serial {
            return;
        }
        let p = &mut state.pending;
        match event {
            Event::BufferSize { width, height } => p.size = Some((width, height)),
            Event::ShmFormat {
                format: WEnum::Value(f),
            } => p.formats.push(f),
            Event::Done => p.constraints_done = true,
            Event::Stopped => p.failed = Some("session stopped".into()),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, u64> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        serial: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        if *serial != state.serial {
            return;
        }
        let p = &mut state.pending;
        match event {
            Event::Transform { transform: t } => p.transform = Some(transform(t)),
            Event::Ready => p.ready = true,
            Event::Failed { reason } => p.failed = Some(format!("{reason:?}")),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore ZxdgOutputManagerV1);
delegate_noop!(State: ignore ZwlrScreencopyManagerV1);
delegate_noop!(State: ignore ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ExtImageCaptureSourceV1);
delegate_noop!(State: ignore ExtImageCopyCaptureManagerV1);

/// A monitor's name for people: the compositor's own, when it has one, or
/// else its maker and model. Most compositors describe a monitor by its
/// maker, model and serial number, which says too much: then the model
/// alone, after the maker's first word if that is a name.
fn monitor(make: &str, model: &str, description: &str, connector: &str) -> Option<String> {
    let known = |s: &str| !s.is_empty() && !s.eq_ignore_ascii_case("unknown");
    let (make, model) = (make.trim(), model.trim());
    let description = description.trim();
    let description = description
        .strip_suffix(&format!("({connector})"))
        .unwrap_or(description)
        .trim();
    let named = known(description) && description != connector;
    let name = if named && (!known(model) || !description.contains(model)) {
        description.to_owned()
    } else if known(model) {
        let maker = make.split_whitespace().next().unwrap_or("");
        let model_first = model.split_whitespace().next().unwrap_or("");
        let plain =
            known(maker) && !maker.starts_with("PNP(") && !maker.eq_ignore_ascii_case(model_first);
        match plain {
            true => format!("{maker} {model}"),
            false => model.to_owned(),
        }
    } else {
        return None;
    };
    let name: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(48)
        .collect();
    Some(name.trim().to_owned()).filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::monitor;

    #[test]
    fn monitors_are_named_by_model() {
        let niri = "Samsung Electric Company LS24AG32x H9JX300140   (DP-1)";
        assert_eq!(
            monitor("Samsung Electric Company", "LS24AG32x", niri, "DP-1").as_deref(),
            Some("Samsung LS24AG32x")
        );
        assert_eq!(
            monitor(
                "PNP(GEE)",
                "GEEKOM",
                "PNP(GEE) GEEKOM J257M96B00FL (DP-4)",
                "DP-4"
            )
            .as_deref(),
            Some("GEEKOM")
        );
        // The compositor's own name wins.
        assert_eq!(
            monitor("BOE", "0x0a1b", "Built-in display", "eDP-1").as_deref(),
            Some("Built-in display")
        );
        assert_eq!(monitor("Unknown", "Unknown", "", "HEADLESS-1"), None);
        assert_eq!(monitor("", "", "DP-2", "DP-2"), None);
    }
}
