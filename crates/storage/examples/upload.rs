//! Sends an archive to its bucket, as the recorder would, without recording:
//! for tests and measures.
//!   cargo run --release -p wayrecall-storage --example upload -- ARCHIVE

use std::sync::Arc;
use std::time::Duration;

use wayrecall_core::remote::Uploader;
use wayrecall_core::store::Store;
use wayrecall_storage::S3;

fn main() -> anyhow::Result<()> {
    let dir = std::env::args().nth(1).expect("ARCHIVE");
    let store = Store::open(std::path::Path::new(&dir))?;
    let config = store.storage()?.expect("no bucket set");
    let mut uploader = Uploader::open(&store, &config, Arc::new(S3::writer(&config)?))?;
    loop {
        let progress = uploader.step(Duration::from_secs(60))?;
        println!("{} packs, {} bytes", progress.packs, progress.bytes);
        if progress.done {
            return Ok(());
        }
    }
}
