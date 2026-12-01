pub mod pixels;
pub mod portal;
pub mod wayland;

use anyhow::{Context, Result};
use pixels::RgbImage;

/// An error that trying again would not fix, or that the user caused on
/// purpose. A service must not restart after it.
#[derive(Debug)]
pub struct Final(String);

impl Final {
    pub fn error(reason: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self(reason.into()))
    }
}

impl std::fmt::Display for Final {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Final {}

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
            let backend = portal::PortalBackend::open()
                .context("no native capture protocol, and the portal failed")?;
            Ok(Box::new(backend))
        }
    }
}
