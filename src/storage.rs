//! The `storage` command: sending the archive to an S3 bucket.

use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use clap::Subcommand;
use wayrecall_core::remote::{self, Bucket, Config, Key};
use wayrecall_core::store::Store;
use wayrecall_storage::{Refused, S3};

use crate::archive::{Location, Unlock};
use crate::prompt;

#[derive(Subcommand)]
pub enum Action {
    /// Send this archive to a bucket. Asks for two keys: one that writes,
    /// kept readable by this user so that recording needs no unlocking, and
    /// one that reads, kept encrypted to the account. What is here is sent,
    /// then deleted here.
    Set {
        /// https://host or https://host:port; buckets are addressed by path.
        #[arg(long)]
        endpoint: String,
        #[arg(long)]
        bucket: String,
        /// As the storage names it.
        #[arg(long)]
        region: String,
        /// Seconds a closed pack stays here before it is sent: until then
        /// it can be deleted without asking the bucket.
        #[arg(long, default_value_t = 0)]
        delay: u64,
        /// GiB waiting to be sent at which recording pauses.
        #[arg(long, default_value_t = remote::DEFAULT_BUFFER >> 30)]
        buffer: u64,
    },
    /// What has been sent, and what waits.
    Status,
    /// Try what the keys allow, and say what that means.
    Check {
        #[command(flatten)]
        unlock: Unlock,
    },
    /// Compare the bucket with this PC's manifest.
    Verify {
        #[command(flatten)]
        unlock: Unlock,
    },
    /// Back to this PC only: bring every pack back from the bucket, check
    /// it, then delete from the bucket what this PC put there and forget
    /// the bucket. The recorder must be stopped (`wayrecall service stop`).
    Leave {
        #[command(flatten)]
        unlock: Unlock,
    },
}

pub fn run(action: &Action, location: &Location) -> Result<()> {
    let store = location.open()?;
    match action {
        Action::Set {
            endpoint,
            bucket,
            region,
            delay,
            buffer,
        } => set(&store, endpoint, bucket, region, *delay, *buffer),
        Action::Status => status(&store),
        Action::Check { unlock } => check(&store, unlock),
        Action::Verify { unlock } => verify(&store, unlock),
        Action::Leave { unlock } => leave(&store, unlock),
    }
}

fn configured(store: &Store) -> Result<Config> {
    store
        .storage()?
        .context("no bucket is set: `wayrecall storage set`")
}

fn ask_key(what: &str) -> Result<Key> {
    let id = prompt::secret(&format!("Access key ID {what}: "))?;
    let secret = prompt::secret(&format!("Secret key {what}: "))?;
    let (id, secret) = (id.trim(), secret.trim());
    ensure!(!id.is_empty() && !secret.is_empty(), "an empty key");
    Ok(Key {
        id: id.to_owned(),
        secret: secret.to_owned(),
    })
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30))
}

fn set(
    store: &Store,
    endpoint: &str,
    bucket: &str,
    region: &str,
    delay: u64,
    buffer: u64,
) -> Result<()> {
    ensure!(buffer > 0, "a buffer of at least 1 GiB");
    if let Some(old) = store.storage()? {
        ensure!(
            old.endpoint == endpoint.trim_end_matches('/') && old.bucket == bucket,
            "this archive is sent to {} {} already: what is there would be left behind",
            old.endpoint,
            old.bucket
        );
    }
    if endpoint.starts_with("http://") {
        eprintln!("http:// is not encrypted: what is sent is, but anyone on the way sees when and how much");
    }
    let write = ask_key("to write")?;
    let read = ask_key("to read")?;
    let config = wayrecall_storage::connect(
        &store.sealed_account()?.public,
        wayrecall_storage::Asked {
            endpoint,
            region,
            bucket,
            write,
            read,
            delay_s: delay,
            buffer_bytes: buffer << 30,
        },
    )?;
    store.set_storage(&config)?;
    let here = store.local_bytes()?;
    println!("set; the recorder sends to the bucket from its next start");
    if here > 0 {
        println!(
            "{} recorded here will be sent, then deleted here",
            gib(here)
        );
    }
    println!(
        "`wayrecall storage check` tries what the keys allow; if the service is installed, `wayrecall service install` again lets it reach the network"
    );
    Ok(())
}

fn status(store: &Store) -> Result<()> {
    let Some(config) = store.storage()? else {
        println!("no bucket: everything stays here");
        return Ok(());
    };
    println!("bucket {} at {}", config.bucket, config.endpoint);
    println!("key to write {}", config.write.id);
    let state = store.upload_state()?;
    let mut total = 0;
    for device in store.devices()? {
        total += store.entries(&device)?.len() as u64;
    }
    println!(
        "{} of {total} packs sent or deleted, {} listed in the bucket",
        state.sent,
        state.listed()
    );
    println!(
        "waiting here: {} (recording pauses at {})",
        gib(store.local_bytes()?),
        gib(config.buffer_bytes)
    );
    match state.last_ms {
        Some(ms) => println!(
            "last sent {}",
            jiff::Timestamp::from_millisecond(i64::try_from(ms)?)?
                .to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
        ),
        None => println!("nothing sent yet"),
    }
    if config.delay_s > 0 {
        println!("packs wait {} s before they are sent", config.delay_s);
    }
    Ok(())
}

/// What a request did: allowed, refused, or something else went wrong.
fn outcome(result: &Result<()>) -> Option<bool> {
    match result {
        Ok(()) => Some(true),
        Err(e) if e.downcast_ref::<Refused>().is_some_and(|r| r.status == 403) => Some(false),
        Err(_) => None,
    }
}

fn check(store: &Store, unlock: &Unlock) -> Result<()> {
    let config = configured(store)?;
    let writer = S3::writer(&config)?;
    let account = unlock.account(store)?;
    let reader = S3::reader(&config, &account)?;
    drop(account);
    let probe = format!("check/{}", wayrecall_core::Id::random()?);
    let mut warnings = 0;
    let mut say = |good: bool, text: &str| {
        println!("{} {text}", if good { "ok  " } else { "WARN" });
        if !good {
            warnings += 1;
        }
    };
    let failed =
        |what: &str, e: &anyhow::Error| -> anyhow::Error { anyhow::anyhow!("{what}: {e:#}") };

    writer
        .put(&probe, b"first")
        .map_err(|e| failed("the key to write cannot write", &e))?;
    say(true, "the key to write writes");
    let wrong = writer.put_claiming(&format!("{probe}-wrong"), b"body", &[0; 32]);
    match &wrong {
        Err(e) if e.downcast_ref::<Refused>().is_some_and(|r| r.status == 400) => {
            say(true, "the storage checks what it receives");
        }
        Ok(()) => {
            say(false, "the storage accepted a body with the wrong checksum");
            let _ = writer.delete(&format!("{probe}-wrong"));
        }
        Err(e) => bail!("sending with a wrong checksum: {e:#}"),
    }
    let read = writer.get(&probe, None).map(|_| ());
    match outcome(&read) {
        Some(false) => say(true, "the key to write cannot read"),
        Some(true) => say(
            false,
            "the key to write can also read: a stolen one downloads everything (encrypted)",
        ),
        None => bail!("reading with the key to write: {:#}", read.unwrap_err()),
    }
    let listed = writer.list("check/").map(|_| ());
    match outcome(&listed) {
        Some(false) => say(true, "the key to write cannot list"),
        Some(true) => say(false, "the key to write can list: it sees names and sizes"),
        None => bail!("listing with the key to write: {:#}", listed.unwrap_err()),
    }
    match outcome(&writer.put(&probe, b"second")) {
        Some(false) => say(true, "the key to write cannot replace"),
        Some(true) => say(
            false,
            "the key to write can replace what is there: a stolen one can destroy this PC's history; keep a backup made with other keys",
        ),
        None => bail!("replacing with the key to write failed"),
    }

    let got = reader
        .get(&probe, None)
        .map_err(|e| failed("the key to read cannot read", &e))?;
    ensure!(
        got.is_some(),
        "the key to read does not see what was written"
    );
    say(true, "the key to read reads");
    reader
        .list("check/")
        .map_err(|e| failed("the key to read cannot list", &e))?;
    say(true, "the key to read lists");
    match outcome(&reader.put(&format!("{probe}-read"), b"x")) {
        Some(false) => say(true, "the key to read cannot write"),
        Some(true) => {
            say(false, "the key to read can also write");
            let _ = writer.delete(&format!("{probe}-read"));
        }
        None => bail!("writing with the key to read failed"),
    }
    match outcome(&reader.delete(&probe)) {
        Some(false) => say(true, "the key to read cannot delete"),
        Some(true) => say(false, "the key to read can also delete"),
        None => bail!("deleting with the key to read failed"),
    }

    match outcome(&writer.delete(&probe)) {
        Some(true) => say(
            false,
            "the key to write can delete: needed for the retention, but a stolen one can delete this PC's history",
        ),
        Some(false) => {
            say(true, "the key to write cannot delete: the retention will not reach the bucket; set an expiry rule on it");
            println!("     {probe} is left in the bucket");
        }
        None => bail!("deleting with the key to write failed"),
    }
    println!(
        "{warnings} warnings. Whatever the keys allow, the bucket can read nothing: it is all encrypted before it leaves."
    );
    Ok(())
}

fn verify(store: &Store, unlock: &Unlock) -> Result<()> {
    let config = configured(store)?;
    let account = unlock.account(store)?;
    let bucket = S3::reader(&config, &account)?;
    drop(account);
    let state = store.upload_state()?;
    let expired = store.expired()?;
    let mut problems = 0;
    for device in store.devices()? {
        let local = store.entries(&device)?;
        let remote = remote::manifest(&bucket, &device, None).context("the bucket's manifest")?;
        ensure!(
            local.starts_with(&remote),
            "the bucket's manifest differs from this PC's"
        );
        println!(
            "manifest: {} entries in the bucket, {} here",
            remote.len(),
            local.len()
        );
        let mut sizes: BTreeMap<String, u64> = bucket
            .list(&format!("packs/{}/", device.id))?
            .into_iter()
            .collect();
        let mut present = 0;
        for entry in local.iter().take(usize::try_from(state.sent)?) {
            let key = remote::pack_key(entry);
            match sizes.remove(&key) {
                Some(size) if size == entry.len => present += 1,
                Some(size) => {
                    problems += 1;
                    eprintln!("{key}: {size} bytes instead of {}", entry.len);
                }
                // Deleted on purpose, maybe before it could be sent.
                None if expired.covers(entry) => {}
                None => {
                    problems += 1;
                    eprintln!("{key}: missing");
                }
            }
        }
        for key in sizes.keys() {
            eprintln!("{key}: in the bucket but in no manifest");
        }
        println!("{present} packs in the bucket as listed");
    }
    ensure!(problems == 0, "{problems} problems");
    println!("no damage found; `wayrecall verify --deep` also decrypts everything");
    Ok(())
}

fn leave(store: &Store, unlock: &Unlock) -> Result<()> {
    let config = configured(store)?;
    let (packs, bytes) = remote::in_bucket(store)?;
    println!(
        "{packs} packs ({}) to bring back from {}",
        gib(bytes),
        config.bucket
    );
    let account = unlock.account(store)?;
    let read = S3::reader(&config, &account)?;
    drop(account);
    let write = S3::writer(&config)?;
    // A line every tenth of the way.
    let said = std::sync::atomic::AtomicU64::new(0);
    let report = |b: remote::Back| {
        let tenth = match (b.to_bytes, b.to_delete) {
            (n, _) if b.deleted == 0 && n > 0 => b.bytes * 10 / n,
            (_, n) if n > 0 => 10 + b.deleted as u64 * 10 / n as u64,
            _ => return,
        };
        if said.fetch_max(tenth + 1, std::sync::atomic::Ordering::Relaxed) <= tenth {
            if tenth <= 10 {
                println!("brought back {} of {} packs", b.fetched, b.to_fetch);
            } else {
                println!(
                    "deleted {} of {} objects in the bucket",
                    b.deleted, b.to_delete
                );
            }
        }
    };
    let left = remote::leave(store, &read, &write, &report)?;
    println!(
        "{} packs ({}) brought back; the bucket is forgotten",
        left.fetched,
        gib(left.bytes)
    );
    if left.missing > 0 {
        eprintln!(
            "{} packs were in neither place: deleted here before they were sent",
            left.missing
        );
    }
    if left.left_behind > 0 {
        eprintln!(
            "{} objects in the bucket matched nothing here, and were left there",
            left.left_behind
        );
    }
    println!("if the service is installed, `wayrecall service install` takes its network away");
    Ok(())
}
