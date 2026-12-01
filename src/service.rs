//! Running in the background as a systemd user service.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use clap::Subcommand;

use crate::archive::Location;
use crate::audio::Source;
use crate::{APP_ID, EXIT_FINAL};

const UNIT: &str = "wayrecall.service";
/// Set in the unit.
const MARK: &str = "WAYRECALL_SERVICE";

#[derive(Subcommand)]
pub enum Action {
    /// Install and start it; it will also start at every login.
    Install {
        /// Seconds between screenshots.
        #[arg(long, default_value_t = 5.0)]
        interval: f64,
        /// Do not read the text on the screen.
        #[arg(long)]
        no_ocr: bool,
        /// Also record audio: mic, system or both. Other people are recorded
        /// too.
        #[arg(long, value_enum, value_delimiter = ',')]
        audio: Vec<Source>,
        /// Do not write down what is said.
        #[arg(long)]
        no_transcription: bool,
    },
    /// Stop it and remove it. The archive is not touched.
    Remove,
    /// Start recording.
    Start,
    /// Stop recording until `start` or the next login.
    Stop,
    /// Whether it is recording, and its latest messages.
    Status,
}

pub fn dir(variable: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os(variable).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(fallback))
}

fn unit_path() -> Result<PathBuf> {
    Ok(dir("XDG_CONFIG_HOME", ".config")?
        .join("systemd/user")
        .join(UNIT))
}

fn desktop_path() -> Result<PathBuf> {
    Ok(dir("XDG_DATA_HOME", ".local/share")?
        .join("applications")
        .join(format!("{APP_ID}.desktop")))
}

/// One quoted word of an ExecStart line.
fn quote(path: &Path) -> Result<String> {
    let text = path.to_str().context("the path is not valid UTF-8")?;
    ensure!(!text.contains(['\n', '\r']), "line break in a path");
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            _ => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

fn unit(exe: &Path, archive: &Path, interval: f64, options: &str) -> Result<String> {
    Ok(format!(
        "[Unit]\n\
         Description=Wayrecall screen recorder\n\
         PartOf=graphical-session.target\n\
         After=graphical-session.target\n\
         ConditionEnvironment=WAYLAND_DISPLAY\n\
         StartLimitIntervalSec=10min\n\
         StartLimitBurst=10\n\
         \n\
         [Service]\n\
         Type=exec\n\
         ExecStart={} --archive {} run --interval {interval}{}\n\
         Environment={MARK}=1\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         # The user stopped sharing, or trying again would not help.\n\
         RestartPreventExitStatus={EXIT_FINAL}\n\
         TimeoutStopSec=20\n\
         UMask=0077\n\
         LimitCORE=0\n\
         # Screenshots in memory must not reach the swap.\n\
         MemorySwapMax=0\n\
         NoNewPrivileges=yes\n\
         # No network.\n\
         RestrictAddressFamilies=AF_UNIX\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n",
        quote(exe)?,
        quote(archive)?,
        options,
    ))
}

fn systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("running systemctl")?;
    ensure!(status.success(), "systemctl {} failed", args.join(" "));
    Ok(())
}

fn write(path: &Path, text: &str) -> Result<()> {
    fs::create_dir_all(path.parent().context("no parent directory")?)?;
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

pub fn run(action: &Action, location: &Location) -> Result<()> {
    match action {
        Action::Install {
            interval,
            no_ocr,
            audio,
            no_transcription,
        } => {
            let mut options = String::new();
            if *no_ocr {
                options += " --no-ocr";
            }
            if !audio.is_empty() {
                let names: Vec<_> = audio.iter().map(|s| s.option()).collect();
                options += &format!(" --audio {}", names.join(","));
            }
            if *no_transcription {
                options += " --no-transcription";
            }
            install(location, *interval, &options)
        }
        Action::Remove => {
            ensure!(unit_path()?.exists(), "the service is not installed");
            systemctl(&["disable", "--now", UNIT])?;
            fs::remove_file(unit_path()?)?;
            let desktop = desktop_path()?;
            if desktop.exists() {
                fs::remove_file(desktop)?;
            }
            systemctl(&["daemon-reload"])?;
            println!("service removed; the archive was not touched");
            Ok(())
        }
        Action::Start => systemctl(&["start", UNIT]),
        Action::Stop => systemctl(&["stop", UNIT]),
        Action::Status => {
            // Not running is an answer, not a failure.
            let shown = Command::new("systemctl")
                .args(["--user", "status", "--no-pager", "--lines=15", UNIT])
                .status()
                .context("running systemctl")?;
            if shown.code() == Some(4) {
                bail!("the service is not installed");
            }
            Ok(())
        }
    }
}

fn install(location: &Location, interval: f64, options: &str) -> Result<()> {
    ensure!(
        interval.is_finite() && interval > 0.0,
        "the interval must be positive"
    );
    // Not in the middle of the night at some login.
    location.open()?;
    let exe = std::env::current_exe()?.canonicalize()?;
    if exe.components().any(|c| c.as_os_str() == "target") {
        eprintln!(
            "{} looks like a build folder: the service will run whatever is built there",
            exe.display()
        );
    }
    write(
        &unit_path()?,
        &unit(&exe, &location.path()?, interval, options)?,
    )?;
    write(
        &desktop_path()?,
        &format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Wayrecall\n\
             Comment=Private screen memory\n\
             Exec={} service start\n\
             NoDisplay=true\n",
            quote(&exe)?
        ),
    )?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    systemctl(&["restart", UNIT])?;
    println!("installed and started; the desktop may ask for consent now");
    Ok(())
}

/// Nobody reads the journal: when the service ends on an error, say so on the
/// desktop.
pub fn notify_failure(error: &anyhow::Error) {
    notify(&format!("Recording stopped: {error}"));
}

/// What the PC plays can be recorded without any sign of it on the desktop.
pub fn notify_audio(sources: &[Source]) {
    let names: Vec<_> = sources.iter().map(|s| s.name()).collect();
    notify(&format!(
        "Audio is being recorded: {}. \u{201c}wayrecall audio off\u{201d} stops it.",
        names.join(" and ")
    ));
}

/// Only for the service. Failing to is not an error.
fn notify(body: &str) {
    if std::env::var_os(MARK).is_none() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    else {
        return;
    };
    let _ = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), async {
            let bus = ashpd::zbus::Connection::session().await?;
            let hints = std::collections::HashMap::<&str, ashpd::zbus::Variant>::new();
            bus.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    "Wayrecall",
                    0u32,
                    "media-record-symbolic",
                    "Wayrecall",
                    body,
                    Vec::<&str>::new(),
                    hints,
                    -1i32,
                ),
            )
            .await
        })
        .await
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_paths_are_quoted() {
        let text = unit(
            Path::new("/a b/50%/$x/\"q\"/w"),
            Path::new("/data"),
            5.0,
            "",
        )
        .unwrap();
        assert!(text.contains(
            "ExecStart=\"/a b/50%%/$$x/\\\"q\\\"/w\" --archive \"/data\" run --interval 5\n"
        ));
        assert!(text.contains("RestartPreventExitStatus=3\n"));
        assert!(unit(Path::new("/a\nExecStart=/evil"), Path::new("/d"), 5.0, "").is_err());
    }
}
