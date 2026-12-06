//! Whether the session is locked, from logind's LockedHint.
//!
//! Not specific to one desktop. GNOME's own ScreenSaver signal was also seen
//! missing for one lock, for reasons not understood.

use std::time::Duration;

use anyhow::{Context, Result};
use ashpd::zbus::{self, Connection, OwnedObjectPath, Proxy};

const TIMEOUT: Duration = Duration::from_secs(2);
const SERVICE: &str = "org.freedesktop.login1";

pub struct LockMonitor {
    runtime: tokio::runtime::Runtime,
    connection: Option<Connection>,
    warned: bool,
    /// What happens when the lock cannot be told, said once.
    unknown: &'static str,
}

impl LockMonitor {
    pub fn new(unknown: &'static str) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        Ok(Self {
            runtime,
            connection: None,
            warned: false,
            unknown,
        })
    }

    /// Without logind the lock state is unknown: warn once and go on.
    pub fn is_locked(&mut self) -> bool {
        match self.query() {
            Ok(locked) => locked,
            Err(e) => {
                self.connection = None;
                if !self.warned {
                    eprintln!(
                        "cannot tell whether the screen is locked, {}: {e:#}",
                        self.unknown
                    );
                    self.warned = true;
                }
                false
            }
        }
    }

    fn query(&mut self) -> Result<bool> {
        let connection = &mut self.connection;
        self.runtime.block_on(async {
            tokio::time::timeout(TIMEOUT, async {
                if connection.is_none() {
                    *connection = Some(Connection::system().await?);
                }
                let bus = connection.as_ref().context("no connection")?;
                locked_hint(bus).await.context("asking logind")
            })
            .await
            .context("logind did not answer")?
        })
    }
}

async fn locked_hint(bus: &Connection) -> zbus::Result<bool> {
    // The user's graphical session. A systemd user service belongs to no
    // session, so "self" would not do.
    let user = Proxy::new(
        bus,
        SERVICE,
        "/org/freedesktop/login1/user/self",
        "org.freedesktop.login1.User",
    )
    .await?;
    let (_, path): (String, OwnedObjectPath) = user.get_property("Display").await?;
    let session = Proxy::new(bus, SERVICE, path, "org.freedesktop.login1.Session").await?;
    session.get_property("LockedHint").await
}
