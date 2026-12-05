//! S3 client for the archive's bucket: put, get, delete and list, signed
//! with AWS Signature Version 4, buckets by path. It holds no key that can
//! read the archive: everything it moves is already encrypted.

mod sign;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use ureq::Agent;
use wayrecall_core::account::{Account, AccountPublic};
use wayrecall_core::remote::{Bucket, Config, Key};
use wayrecall_core::store::{Reader, Store};

/// Longest a pack may be: what the recorder writes stays far below.
const MOST: u64 = 1 << 30;
/// Characters of an error from the storage worth showing.
const SHOWN: usize = 300;

pub struct S3 {
    agent: Agent,
    /// "https://host:port"
    base: String,
    /// As in the Host header.
    host: String,
    region: String,
    bucket: String,
    key: Key,
}

/// An answer that is not a success: the status and what the storage said.
#[derive(Debug)]
pub struct Refused {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let why = match self.status {
            403 => " (the key does not allow it, or is wrong)",
            _ => "",
        };
        write!(f, "the storage answered {}{why}", self.status)?;
        if !self.code.is_empty() {
            write!(f, ": {}", self.code)?;
        }
        if !self.message.is_empty() {
            write!(f, ", {}", self.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for Refused {}

fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{name}>"))? + start;
    Some(&xml[start..end])
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Printable, short, without control characters: it comes from outside.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(SHOWN)
        .collect()
}

impl S3 {
    pub fn new(endpoint: &str, region: &str, bucket: &str, key: Key) -> Result<Self> {
        let (scheme, rest) = endpoint
            .split_once("://")
            .context("the endpoint must start with https://")?;
        let host = match (scheme, rest.rsplit_once(':')) {
            ("https", Some((host, "443"))) | ("http", Some((host, "80"))) => host,
            ("https" | "http", _) => rest,
            _ => bail!("the endpoint must start with https://"),
        };
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(600)))
            .user_agent("wayrecall")
            .build()
            .new_agent();
        Ok(Self {
            agent,
            base: endpoint.trim_end_matches('/').to_owned(),
            host: host.to_owned(),
            region: region.to_owned(),
            bucket: bucket.to_owned(),
            key,
        })
    }

    /// To write: what the recorder uses.
    pub fn writer(config: &Config) -> Result<Self> {
        Self::new(
            &config.endpoint,
            &config.region,
            &config.bucket,
            config.write.clone(),
        )
    }

    /// To read: needs the account unlocked.
    pub fn reader(config: &Config, account: &Account) -> Result<Self> {
        Self::new(
            &config.endpoint,
            &config.region,
            &config.bucket,
            config.read_key(account)?,
        )
    }

    fn send(
        &self,
        method: &str,
        key: &str,
        query: &[(&str, &str)],
        extra: &[(&str, &str)],
        body: &[u8],
    ) -> Result<(u16, ureq::http::HeaderMap, Vec<u8>)> {
        let path = format!("/{}/{key}", self.bucket);
        let payload = sign::sha256_hex(body);
        let unix_s = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs();
        let amz_date = sign::amz_date(unix_s);
        let authorization = sign::authorization(
            &sign::Request {
                method,
                host: &self.host,
                path: &path,
                query,
                headers: extra,
                payload_sha256: &payload,
                amz_date: &amz_date,
            },
            &self.region,
            &self.key.id,
            &self.key.secret,
        );
        let mut url = format!("{}{}", self.base, sign::encode(&path, true));
        if !query.is_empty() {
            let pairs: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{}={}", sign::encode(k, false), sign::encode(v, false)))
                .collect();
            url = format!("{url}?{}", pairs.join("&"));
        }
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(&url)
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &payload)
            .header("authorization", authorization);
        let request = extra
            .iter()
            .fold(request, |r, (name, value)| r.header(*name, *value));
        let response = self
            .agent
            .run(request.body(body.to_vec())?)
            .with_context(|| format!("{method} {key}"))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(MOST)
            .read_to_vec()
            .with_context(|| format!("{method} {key}"))?;
        Ok((status, headers, bytes))
    }

    fn refused(status: u16, body: &[u8]) -> anyhow::Error {
        let text = String::from_utf8_lossy(body);
        Refused {
            status,
            code: clean(&unescape(tag(&text, "Code").unwrap_or(""))),
            message: clean(&unescape(tag(&text, "Message").unwrap_or(""))),
        }
        .into()
    }

    /// Like `put`, with the checksum the storage must check given apart:
    /// to see whether it does.
    pub fn put_claiming(&self, key: &str, body: &[u8], sha256: &[u8]) -> Result<()> {
        let checksum = sign::base64(sha256);
        let (status, headers, answer) = self.send(
            "PUT",
            key,
            &[],
            &[("x-amz-checksum-sha256", &checksum)],
            body,
        )?;
        if !(200..300).contains(&status) {
            return Err(Self::refused(status, &answer)).with_context(|| format!("PUT {key}"));
        }
        // An echo, where given, must be of what was sent.
        if let Some(echo) = headers.get("x-amz-checksum-sha256") {
            ensure!(
                echo.as_bytes() == checksum.as_bytes(),
                "PUT {key}: the storage received something else"
            );
        }
        Ok(())
    }
}

impl Bucket for S3 {
    fn put(&self, key: &str, body: &[u8]) -> Result<()> {
        self.put_claiming(key, body, &Sha256::digest(body))
    }

    fn get(&self, key: &str, range: Option<(u64, u64)>) -> Result<Option<Vec<u8>>> {
        let header;
        let mut extra = Vec::new();
        if let Some((at, len)) = range {
            ensure!(len > 0, "an empty range");
            header = format!("bytes={at}-{}", at + len - 1);
            extra.push(("range", header.as_str()));
        }
        let (status, _, body) = self.send("GET", key, &[], &extra, &[])?;
        match status {
            200 | 206 => Ok(Some(body)),
            404 => Ok(None),
            _ => Err(Self::refused(status, &body)).with_context(|| format!("GET {key}")),
        }
    }

    fn delete(&self, key: &str) -> Result<()> {
        let (status, _, body) = self.send("DELETE", key, &[], &[], &[])?;
        match status {
            200..300 | 404 => Ok(()),
            _ => Err(Self::refused(status, &body)).with_context(|| format!("DELETE {key}")),
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>> {
        let mut found = Vec::new();
        let mut token = String::new();
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix)];
            if !token.is_empty() {
                query.push(("continuation-token", &token));
            }
            let (status, _, body) = self.send("GET", "", &query, &[], &[])?;
            if status != 200 {
                return Err(Self::refused(status, &body)).context("listing the bucket");
            }
            let text = String::from_utf8(body).context("listing the bucket")?;
            let mut rest = text.as_str();
            while let Some(at) = rest.find("<Contents>") {
                rest = &rest[at..];
                let end = rest.find("</Contents>").context("listing the bucket")?;
                let item = &rest[..end];
                let key = unescape(tag(item, "Key").context("listing the bucket")?);
                let size = tag(item, "Size")
                    .and_then(|s| s.parse().ok())
                    .context("listing the bucket")?;
                found.push((key, size));
                rest = &rest[end..];
            }
            if tag(&text, "IsTruncated") != Some("true") {
                return Ok(found);
            }
            let next = tag(&text, "NextContinuationToken").context("listing the bucket")?;
            ensure!(
                !next.is_empty() && unescape(next) != token,
                "the listing does not move on"
            );
            token = unescape(next);
        }
    }
}

/// The reader of an archive, with its bucket if it has one.
pub fn reader(store: &Store, account: &Account) -> Result<Reader> {
    let mut reader = Reader::unlock(store, account)?;
    if let Some(config) = store.storage()? {
        reader.set_remote(Arc::new(S3::reader(&config, account)?));
    }
    Ok(reader)
}

/// The bucket set now, read with the key to read: one set after unlocking
/// is read too, and none means what is not here is missing.
pub struct Current {
    store: Store,
    account: Arc<Account>,
    /// Built for this endpoint and bucket.
    s3: Mutex<Option<(String, String, Arc<S3>)>>,
}

impl Current {
    pub fn new(store: &Store, account: Arc<Account>) -> Self {
        Self {
            store: store.clone(),
            account,
            s3: Mutex::new(None),
        }
    }

    fn s3(&self) -> Result<Arc<S3>> {
        let config = self.store.storage()?.context("missing")?;
        let mut built = self.s3.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((endpoint, bucket, s3)) = &*built {
            if *endpoint == config.endpoint && *bucket == config.bucket {
                return Ok(s3.clone());
            }
        }
        let s3 = Arc::new(S3::reader(&config, &self.account)?);
        *built = Some((config.endpoint.clone(), config.bucket.clone(), s3.clone()));
        Ok(s3)
    }
}

impl Bucket for Current {
    fn put(&self, _: &str, _: &[u8]) -> Result<()> {
        bail!("the key to read does not write")
    }

    fn get(&self, key: &str, range: Option<(u64, u64)>) -> Result<Option<Vec<u8>>> {
        self.s3()?.get(key, range)
    }

    fn delete(&self, _: &str) -> Result<()> {
        bail!("the key to read does not delete")
    }

    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>> {
        self.s3()?.list(prefix)
    }
}

/// The reader of an archive that stays open: it reads from whatever bucket
/// is set, also one set after it was made.
pub fn following(store: &Store, account: Arc<Account>) -> Result<Reader> {
    let mut reader = Reader::unlock(store, &account)?;
    reader.set_remote(Arc::new(Current::new(store, account)));
    Ok(reader)
}

/// What `connect` is given.
pub struct Asked<'a> {
    pub endpoint: &'a str,
    pub region: &'a str,
    pub bucket: &'a str,
    pub write: Key,
    pub read: Key,
    pub delay_s: u64,
    pub buffer_bytes: u64,
}

/// The bucket's settings, once both keys were seen to work: the key to
/// write writes and deletes, the key to read reads what it wrote. Nothing
/// is kept: the caller stores the result.
pub fn connect(account: &AccountPublic, asked: Asked) -> Result<Config> {
    let read = asked.read.clone();
    let mut config = Config::new(
        account,
        asked.endpoint,
        asked.region,
        asked.bucket,
        asked.write,
        asked.read,
    )?;
    config.delay_s = asked.delay_s;
    config.buffer_bytes = asked.buffer_bytes;
    config.check()?;
    let probe = format!("check/{}", wayrecall_core::Id::random()?);
    let writer = S3::writer(&config)?;
    writer
        .put(&probe, b"wayrecall")
        .context("the key to write does not work")?;
    let reader = S3::new(&config.endpoint, &config.region, &config.bucket, read)?;
    let got = reader.get(&probe, None);
    let deleted = writer.delete(&probe);
    match got.context("the key to read does not work")? {
        Some(body) if body == b"wayrecall" => {}
        _ => bail!("the key to read does not see what the key to write wrote: another bucket?"),
    }
    deleted.context("the key to write cannot delete")?;
    Ok(config)
}
