//! A picture saved where the user chooses, asked through the portal.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use ashpd::desktop::ResponseError;
use zeroize::Zeroizing;

use crate::worker::{Answer, Out};

/// What the file is.
#[derive(Clone, Copy)]
pub enum Kind {
    Jpeg,
    Png,
}

/// Asks where, away from the archive: the dialog waits for the user.
pub fn ask(data: Zeroizing<Vec<u8>>, name: String, kind: Kind, out: Out) {
    let spawned = std::thread::Builder::new()
        .name("save".into())
        .spawn(move || {
            let said = match save(&data, &name, kind) {
                Ok(Some(path)) => format!("Saved to {}", path.display()),
                Ok(None) => return,
                Err(e) => format!("Not saved: {e:#}"),
            };
            out.send(Answer::Saved(said));
        });
    if let Err(e) = spawned {
        eprintln!("saving: {e}");
    }
}

/// Where it went; nothing if the user changed their mind.
fn save(data: &[u8], name: &str, kind: Kind) -> Result<Option<PathBuf>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let name = match kind {
        Kind::Jpeg => name.to_owned(),
        Kind::Png => format!("{}.png", name.strip_suffix(".jpg").unwrap_or(name)),
    };
    let Some(path) = runtime.block_on(choose(&name, kind))? else {
        return Ok(None);
    };
    // Only the user can read it, as the archive.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| path.display().to_string())?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(Some(path))
}

async fn choose(name: &str, kind: Kind) -> Result<Option<PathBuf>> {
    let filter = match kind {
        Kind::Jpeg => FileFilter::new("JPEG").mimetype("image/jpeg"),
        Kind::Png => FileFilter::new("PNG").mimetype("image/png"),
    };
    let request = SelectedFiles::save_file()
        .title("Save the picture")
        .modal(true)
        .current_name(name)
        .filter(filter)
        .send()
        .await
        .context("no file chooser: is xdg-desktop-portal running?")?;
    let files = match request.response() {
        Ok(files) => files,
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match files.uris().first() {
        Some(uri) => path(uri.as_str()).map(Some),
        None => Ok(None),
    }
}

/// A local path from a file URI.
fn path(uri: &str) -> Result<PathBuf> {
    let Some(rest) = uri.strip_prefix("file://") else {
        bail!("not a local file: {uri}");
    };
    // No host, or this one.
    let rest = match rest.find('/') {
        Some(at) => &rest[at..],
        None => bail!("not a path: {uri}"),
    };
    let mut bytes = Vec::with_capacity(rest.len());
    let mut it = rest.bytes();
    while let Some(b) = it.next() {
        if b == b'%' {
            let hex = [it.next(), it.next()];
            let digits = hex
                .iter()
                .flatten()
                .map(|d| (*d as char).to_digit(16))
                .collect::<Option<Vec<u32>>>()
                .filter(|d| d.len() == 2);
            match digits {
                Some(d) => bytes.push((d[0] * 16 + d[1]) as u8),
                None => bail!("not a path: {uri}"),
            }
        } else {
            bytes.push(b);
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_from_uris() {
        let p = |u| path(u).unwrap();
        assert_eq!(
            p("file:///home/a/b%20c.jpg"),
            PathBuf::from("/home/a/b c.jpg")
        );
        assert_eq!(p("file://localhost/tmp/x.jpg"), PathBuf::from("/tmp/x.jpg"));
        assert_eq!(p("file:///tmp/%C3%A8.jpg"), PathBuf::from("/tmp/è.jpg"));
        assert!(path("https://example.org/x").is_err());
        assert!(path("file:///tmp/%2").is_err());
    }
}
