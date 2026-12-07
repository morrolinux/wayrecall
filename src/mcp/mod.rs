//! The `mcp` command: what an MCP client may read of the archive.
//!
//! `mcp serve` is started by the user, unlocks the archive and answers on a
//! socket only this user can open. `mcp`, which MCP clients run, holds no
//! key: it passes messages to that socket, and without it says how to start
//! it.

mod rpc;
mod tools;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use clap::Subcommand;
use serde_json::Value;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use wayrecall_core::mcp::{Exposure, Paths, Share, SHARE_MINUTES};
use wayrecall_core::store::Store;

use crate::archive::{Location, Unlock};

#[derive(Subcommand)]
pub enum Action {
    /// Unlock the archive and answer MCP clients until stopped, only for
    /// the time chosen: in the app's settings, or here.
    Serve {
        #[command(flatten)]
        unlock: Unlock,
        /// Only the last hours, for this run.
        #[arg(long, conflicts_with_all = ["from", "to"])]
        hours: Option<u32>,
        /// Only from this day (YYYY-MM-DD) or time, for this run.
        #[arg(long, requires = "to")]
        from: Option<String>,
        /// To the end of this day, or this time.
        #[arg(long, requires = "from")]
        to: Option<String>,
        /// Stop by itself after these minutes.
        #[arg(long, value_name = "MINUTES")]
        stop_after: Option<u32>,
        /// Only the periods of a search shared from the app: a JSON line on
        /// stdin, after the passphrase.
        #[arg(long, hide = true, conflicts_with_all = ["hours", "from", "to"])]
        share: bool,
    },
    /// Stop the server.
    Stop,
    /// Whether the server answers, and for which time.
    Status,
}

pub fn run(action: Option<&Action>, location: &Location) -> Result<()> {
    let store = location.open()?;
    let paths = Paths::of(&store)?;
    match action {
        None => relay(&paths),
        Some(Action::Serve {
            unlock,
            hours,
            from,
            to,
            stop_after,
            share,
        }) => {
            if let Some(minutes) = stop_after {
                ensure!(
                    SHARE_MINUTES.contains(minutes),
                    "stop after {} to {} minutes",
                    SHARE_MINUTES.start(),
                    SHARE_MINUTES.end()
                );
            }
            let until_ms = match stop_after {
                Some(m) => Some(crate::now_ms()? + u64::from(*m) * 60_000),
                None => None,
            };
            if *share {
                ensure!(until_ms.is_some(), "a share needs --stop-after");
                return serve(store, &paths, unlock, Served::Share, until_ms);
            }
            let exposure = match (hours, from, to) {
                (Some(hours), _, _) => Exposure::Recent { hours: *hours },
                (None, Some(from), Some(to)) => {
                    let ms = |t: jiff::Timestamp| u64::try_from(t.as_millisecond());
                    Exposure::Between {
                        from_ms: ms(crate::archive::parse_when(from)?.0)?,
                        to_ms: ms(crate::archive::parse_when(to)?.1)?,
                    }
                }
                _ => store.mcp()?.exposure.context(
                    "choose the time MCP clients may read: --hours N, --from DAY --to DAY, \
                     or in the app's settings",
                )?,
            };
            exposure.check()?;
            serve(store, &paths, unlock, Served::Time(exposure), until_ms)
        }
        Some(Action::Stop) => stop(&paths),
        Some(Action::Status) => {
            if answers(&paths) {
                println!("answering on {}", paths.socket.display());
            } else {
                println!("not running: `wayrecall mcp serve`, or Share via MCP in the app");
            }
            match shared(&paths) {
                Some(share) => {
                    println!("sharing {}", share.what);
                    println!("sources: {}", share.sources.names().join(", "));
                    if let Some(until) = share.until_ms {
                        println!("until {}", stamp(until));
                    }
                }
                None => match store.mcp()?.exposure {
                    Some(e) => println!("time chosen: {}", describe(e)),
                    None => println!("no time chosen"),
                },
            }
            Ok(())
        }
    }
}

/// What is shared from the app, while its server runs.
fn shared(paths: &Paths) -> Option<Share> {
    let text = fs::read_to_string(&paths.share).ok()?;
    serde_json::from_str(&text).ok()
}

fn stamp(unix_ms: u64) -> String {
    crate::archive::local(unix_ms)
        .map(|z| z.strftime("%F %T").to_string())
        .unwrap_or_default()
}

pub fn describe(exposure: Exposure) -> String {
    match exposure {
        Exposure::Recent { hours } if hours % 24 == 0 => format!("the last {} days", hours / 24),
        Exposure::Recent { hours } => format!("the last {hours} hours"),
        Exposure::Between { from_ms, to_ms } => {
            let day = |ms| crate::archive::local(ms).map(|z| z.strftime("%F %T").to_string());
            format!(
                "from {} to {}",
                day(from_ms).unwrap_or_default(),
                // The end is not included.
                day(to_ms.saturating_sub(1000)).unwrap_or_default()
            )
        }
    }
}

/// Whether a server answers a ping.
pub fn answers(paths: &Paths) -> bool {
    let talk = || -> Result<bool> {
        let mut stream = UnixStream::connect(&paths.socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"ping\"}\n")?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        Ok(line.contains("\"result\""))
    };
    talk().unwrap_or(false)
}

/// A request for the archive, and where its answer goes.
type Job = (String, Value, mpsc::Sender<rpc::Answer>);

/// What is answered: a time, or what a search in the app found.
enum Served {
    Time(Exposure),
    /// Read on stdin.
    Share,
}

/// How often the end is looked for: a sleep does not count a suspended PC.
const LOOK_FOR_END: Duration = Duration::from_secs(5);

fn serve(
    store: Store,
    paths: &Paths,
    unlock: &Unlock,
    served: Served,
    until_ms: Option<u64>,
) -> Result<()> {
    ensure!(
        !answers(paths),
        "already running: `wayrecall mcp stop` first"
    );
    let account = unlock.account(&store)?;
    let share = match served {
        Served::Time(_) => None,
        Served::Share => {
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            let mut share: Share =
                serde_json::from_str(&line).context("what to share, after the passphrase")?;
            share.check()?;
            share.until_ms = until_ms;
            Some(share)
        }
    };
    let exposure = match (&served, &share) {
        (Served::Time(e), _) => *e,
        (Served::Share, Some(s)) => s.exposure(),
        (Served::Share, None) => bail!("nothing to share"),
    };
    let only = share.as_ref().map(|s| s.spans.clone());
    let sources = share.as_ref().map(|s| s.sources);
    let mut archive = tools::Archive::open(store, account, exposure, only, until_ms, sources)?;
    let dir = paths.socket.parent().context("no parent directory")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    // Left by one that did not stop cleanly: it no longer answers.
    let _ = fs::remove_file(&paths.socket);
    let listener = UnixListener::bind(&paths.socket)
        .with_context(|| format!("listening on {}", paths.socket.display()))?;
    fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;
    fs::write(&paths.pid, std::process::id().to_string())?;
    // Left by another run: this one shares nothing unless it says so.
    let _ = fs::remove_file(&paths.share);
    if let Some(share) = &share {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&paths.share)?
            .write_all(serde_json::to_string(share)?.as_bytes())?;
    }
    let files = [paths.socket.clone(), paths.pid.clone(), paths.share.clone()];
    let leave = move |why: &str| {
        for file in &files {
            let _ = fs::remove_file(file);
        }
        eprintln!("{why}");
        std::process::exit(0);
    };
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    let on_signal = leave.clone();
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            on_signal("stopped");
        }
    });
    if let Some(until) = until_ms {
        std::thread::spawn(move || loop {
            if crate::now_ms().is_ok_and(|now| now >= until) {
                leave("stopped: its time is over");
            }
            std::thread::sleep(LOOK_FOR_END);
        });
    }
    let what = match &share {
        Some(s) => format!(
            "{} ({} periods; {})",
            s.what,
            s.spans.len(),
            s.sources.names().join(", ")
        ),
        None => describe(archive.exposure()),
    };
    eprintln!(
        "answering MCP clients for {what}{}, on {}. Clients run: wayrecall mcp",
        until_ms.map_or(String::new(), |u| format!(", until {}", stamp(u))),
        paths.socket.display()
    );

    let (jobs, queue) = mpsc::channel::<Job>();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let jobs = jobs.clone();
                    std::thread::spawn(move || connection(stream, &jobs));
                }
                Err(e) => eprintln!("a client could not connect: {e}"),
            }
        }
    });
    // The archive is used here only, one tool at a time.
    for (name, args, answer) in queue {
        let _ = answer.send(archive.call(&name, &args));
    }
    Ok(())
}

/// The messages of one client, one a line.
fn connection(stream: UnixStream, jobs: &mpsc::Sender<Job>) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let mut session = rpc::Session::default();
    let mut call = |name: &str, args: &Value| -> rpc::Answer {
        let (tx, rx) = mpsc::channel();
        jobs.send((name.to_owned(), args.clone(), tx))
            .map_err(|_| "the server is stopping".to_owned())?;
        rx.recv().map_err(|_| "the server is stopping".to_owned())?
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = rpc::handle(&line, &mut session, &mut call) {
            if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
                return;
            }
        }
    }
}

/// What MCP clients run: messages from stdin to the server and back.
fn relay(paths: &Paths) -> Result<()> {
    let Ok(stream) = UnixStream::connect(&paths.socket) else {
        return stopped();
    };
    let back = stream.try_clone()?;
    let copying = std::thread::spawn(move || {
        let mut stdout = std::io::stdout().lock();
        for line in BufReader::new(back).lines() {
            let Ok(line) = line else { break };
            if writeln!(stdout, "{line}")
                .and_then(|()| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    });
    let mut to_server = stream;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if writeln!(to_server, "{line}").is_err() {
            break;
        }
    }
    let _ = to_server.shutdown(std::net::Shutdown::Write);
    let _ = copying.join();
    Ok(())
}

/// Without a server: the client still connects, and every tool says why
/// nothing is shown.
fn stopped() -> Result<()> {
    let mut session = rpc::Session::default();
    let mut call = |_: &str, _: &Value| -> rpc::Answer {
        Err(
            "Wayrecall's MCP server is not running, so nothing can be read. The user can \
             share a search from the app (Share via MCP, under the search) or run \
             `wayrecall mcp serve`."
                .into(),
        )
    };
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if let Some(reply) = rpc::handle(&line, &mut session, &mut call) {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn stop(paths: &Paths) -> Result<()> {
    if !answers(paths) {
        let _ = fs::remove_file(&paths.pid);
        let _ = fs::remove_file(&paths.share);
        bail!("not running");
    }
    let text = fs::read_to_string(&paths.pid)
        .context("the server answers, but its pid file is missing")?;
    let pid: i32 = text.trim().parse().context("pid file")?;
    // Only a wayrecall: the number may have been given to another program.
    let command = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    ensure!(
        String::from_utf8_lossy(&command).contains("wayrecall"),
        "process {pid} is not wayrecall: remove {} by hand",
        paths.pid.display()
    );
    let pid = rustix::process::Pid::from_raw(pid).context("pid")?;
    rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
    for _ in 0..50 {
        if !answers(paths) {
            println!("stopped");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("still answering after 5 seconds")
}
