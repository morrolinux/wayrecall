//! Looks through what was recorded. Captures nothing, and has no network.

#[cfg(test)]
mod bench;
mod calendar;
mod chrome;
mod composite;
mod estimate;
mod frames;
mod home;
mod keys;
mod mcp;
mod player;
mod prefs;
mod save;
mod scene;
mod settings;
mod share;
mod storage;
mod times;
mod transfer;
mod ui;
mod worker;

use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use clap::Parser;
use rustix::process::{setrlimit, Resource, Rlimit};
use wayrecall_core::store::Store;

pub const APP_ID: &str = "io.github.morrolinux.wayrecall.app";

#[derive(Parser)]
#[command(version, about = "Looks through what wayrecall recorded")]
struct Cli {
    /// Archive folder [default: $XDG_DATA_HOME/wayrecall]
    #[arg(long)]
    archive: Option<PathBuf>,
    /// Minutes without use after which it locks.
    #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(1..=1440))]
    lock_after: u64,
}

fn archive(given: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = given {
        return Ok(std::path::absolute(path)?);
    }
    let base = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/share")
        }
    };
    Ok(base.join("wayrecall"))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // Memory holds pictures and keys: never let it reach a core file.
    let _ = setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    );
    let archive = archive(cli.archive)?;
    let store = Store::open(&archive).context("create one with `wayrecall init`")?;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id(APP_ID)
            .with_title("Wayrecall")
            .with_inner_size([1280.0, 820.0])
            // Its own frame, in the bar: the one drawn for it is plain.
            .with_decorations(false),
        ..Default::default()
    };
    let lock_after = std::time::Duration::from_secs(cli.lock_after * 60);
    eframe::run_native(
        APP_ID,
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, store, archive, lock_after)))),
    )
    .map_err(|e| anyhow!("{e}"))
}
