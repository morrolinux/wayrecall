//! Installing the speech model. The only code here that uses the network, and
//! only when asked to.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use clap::Subcommand;
use wayrecall_speech::model::{self, ModelFile};

#[derive(Subcommand)]
pub enum Action {
    /// Download it (670 MB, from Hugging Face) and verify it.
    Download {
        /// Copy the files from this folder instead.
        #[arg(long, value_name = "DIR")]
        from: Option<PathBuf>,
    },
    /// Whether it is installed and undamaged.
    Status,
    /// Delete it.
    Remove,
}

/// Not in the archive: it is not personal, and needs no backup.
pub fn dir() -> Result<PathBuf> {
    Ok(crate::service::dir("XDG_DATA_HOME", ".local/share")?
        .join("wayrecall-models")
        .join(model::NAME))
}

pub fn run(action: &Action) -> Result<()> {
    let dir = dir()?;
    match action {
        Action::Download { from } => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)?;
            for file in &model::FILES {
                install(&dir, file, from.as_deref())
                    .with_context(|| format!("installing {}", file.name))?;
            }
            println!("speech model installed in {}", dir.display());
            println!("a running recorder uses it from its next start");
        }
        Action::Status => {
            model::check(&dir)?;
            for file in &model::FILES {
                file.verify(&dir.join(file.name))?;
            }
            println!("installed and undamaged: {}", dir.display());
        }
        Action::Remove => {
            ensure!(dir.exists(), "the speech model is not installed");
            fs::remove_dir_all(&dir)?;
            println!("removed");
        }
    }
    Ok(())
}

/// Verified before it gets its name.
fn install(dir: &Path, file: &ModelFile, from: Option<&Path>) -> Result<()> {
    let to = dir.join(file.name);
    if to.exists() && file.verify(&to).is_ok() {
        println!("{}: already there", file.name);
        return Ok(());
    }
    println!("{}: {} MB", file.name, file.len.div_ceil(1_000_000));
    let part = dir.join(format!("{}.part", file.name));
    let result = (|| {
        let mut out = fs::File::create(&part)?;
        match from {
            Some(from) => copy(fs::File::open(from.join(file.name))?, &mut out, file.len)?,
            None => copy(fetch(file)?, &mut out, file.len)?,
        }
        out.sync_all()?;
        file.verify(&part)?;
        Ok(fs::rename(&part, &to)?)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

fn copy(from: impl Read, to: &mut fs::File, len: u64) -> Result<()> {
    // Never more than expected, whatever is sent.
    let copied = std::io::copy(&mut from.take(len + 1), to)?;
    to.flush()?;
    ensure!(copied == len, "{copied} bytes instead of {len}");
    Ok(())
}

fn fetch(file: &ModelFile) -> Result<impl Read> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .user_agent("wayrecall")
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .build()
        .into();
    let response = agent
        .get(format!("{}/{}", model::SOURCE, file.name))
        .call()?;
    Ok(response.into_body().into_reader())
}
