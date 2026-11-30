pub mod pixels;
pub mod portal;
pub mod wayland;

use anyhow::{bail, Context, Result};
use pixels::RgbImage;

/// One screen's result. A failing screen must not stop the others.
pub struct Shot {
    pub output: String,
    pub result: Result<RgbImage>,
}

pub trait Backend {
    fn name(&self) -> &'static str;
    /// Capture every screen, or only those in `only` when it is not empty.
    fn capture(&mut self, only: &[String]) -> Result<Vec<Shot>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum BackendChoice {
    /// Native protocol when the compositor exposes one, otherwise the portal.
    Auto,
    /// ext-image-copy-capture-v1
    Ext,
    /// wlr-screencopy-unstable-v1
    Wlr,
    /// xdg-desktop-portal ScreenCast + PipeWire
    Portal,
}

pub fn open(choice: BackendChoice) -> Result<Box<dyn Backend>> {
    use wayland::Protocol;
    match choice {
        BackendChoice::Ext => Ok(Box::new(wayland::WaylandBackend::open(Protocol::Ext)?)),
        BackendChoice::Wlr => Ok(Box::new(wayland::WaylandBackend::open(Protocol::Wlr)?)),
        BackendChoice::Portal => Ok(Box::new(portal::PortalBackend::open()?)),
        BackendChoice::Auto => {
            let globals = wayland::probe().context("connecting to the Wayland compositor")?;
            for protocol in [Protocol::Ext, Protocol::Wlr] {
                if !globals.supports(protocol) {
                    continue;
                }
                match wayland::WaylandBackend::open(protocol) {
                    Ok(backend) => return Ok(Box::new(backend)),
                    Err(e) => eprintln!("{protocol:?} backend unavailable: {e:#}"),
                }
            }
            match portal::PortalBackend::open() {
                Ok(backend) => Ok(Box::new(backend)),
                Err(e) => bail!("no native capture protocol, and the portal failed: {e:#}"),
            }
        }
    }
}
