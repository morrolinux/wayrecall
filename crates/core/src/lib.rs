//! The encrypted archive format. See DESIGN.md, sections 4 and 5.
//!
//! No network and no capture code here. Everything read back is verified
//! before use; nothing is trusted because of where it was stored.

pub mod account;
mod bytes;
pub mod control;
mod crypt;
pub mod device;
pub mod epoch;
pub mod event;
pub mod known;
pub mod manifest;
pub mod mcp;
pub mod pack;
pub mod passphrase;
pub mod record;
pub mod remote;
pub mod retention;
pub mod settings;
pub mod signed;
pub mod speech;
pub mod store;
pub mod text;
pub mod time;

pub use bytes::{Hash, Id, VerifyKey};

/// Version of every structure defined in this crate.
pub const VERSION: u32 = 1;

pub(crate) fn check_version(v: u32) -> anyhow::Result<()> {
    anyhow::ensure!(v == VERSION, "unsupported format version {v}");
    Ok(())
}

#[cfg(test)]
mod vectors;
