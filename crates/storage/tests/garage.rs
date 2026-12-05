//! Against a real bucket, given by WAYRECALL_S3_ENDPOINT, _REGION, _BUCKET,
//! _WRITE_ID, _WRITE_SECRET, _READ_ID, _READ_SECRET: a key that can only
//! write and one that can only read. Skipped without them.

use sha2::{Digest, Sha256};
use wayrecall_core::remote::{Bucket, Key};
use wayrecall_storage::{Refused, S3};

struct Pair {
    write: S3,
    read: S3,
    prefix: String,
}

fn var(name: &str) -> Option<String> {
    std::env::var(format!("WAYRECALL_S3_{name}")).ok()
}

fn pair() -> Option<Pair> {
    let endpoint = var("ENDPOINT")?;
    let (region, bucket) = (var("REGION")?, var("BUCKET")?);
    let key = |role: &str| Key {
        id: var(&format!("{role}_ID")).unwrap(),
        secret: var(&format!("{role}_SECRET")).unwrap(),
    };
    let make = |role| S3::new(&endpoint, &region, &bucket, key(role)).unwrap();
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    Some(Pair {
        write: make("WRITE"),
        read: make("READ"),
        prefix: format!("test/{unique}/"),
    })
}

fn status(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<Refused>().map(|r| r.status)
}

#[test]
fn keys_do_what_they_allow() {
    let Some(p) = pair() else {
        eprintln!("no bucket given: skipped");
        return;
    };
    let key = format!("{}a b+é~.pack", p.prefix);
    let body: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();

    p.write.put(&key, &body).unwrap();
    assert_eq!(p.read.get(&key, None).unwrap().unwrap(), body);
    assert_eq!(
        p.read.get(&key, Some((1000, 10))).unwrap().unwrap(),
        &body[1000..1010]
    );
    assert_eq!(p.read.get(&format!("{key}.no"), None).unwrap(), None);
    let listed = p.read.list(&p.prefix).unwrap();
    assert_eq!(listed, vec![(key.clone(), body.len() as u64)]);

    // What each key must not do.
    let e = p.write.get(&key, None).unwrap_err();
    assert_eq!(status(&e), Some(403), "{e:#}");
    let e = p.write.list(&p.prefix).unwrap_err();
    assert_eq!(status(&e), Some(403), "{e:#}");
    let e = p.read.put(&format!("{key}.read"), b"x").unwrap_err();
    assert_eq!(status(&e), Some(403), "{e:#}");
    let e = p.read.delete(&key).unwrap_err();
    assert_eq!(status(&e), Some(403), "{e:#}");

    // A checksum that is not of the body is refused, and nothing is stored.
    let wrong = format!("{key}.wrong");
    let e = p
        .write
        .put_claiming(&wrong, &body, &Sha256::digest(b"other"))
        .unwrap_err();
    assert_eq!(status(&e), Some(400), "{e:#}");
    assert_eq!(p.read.get(&wrong, None).unwrap(), None);

    // Overwriting works with Garage: the write key could replace data.
    p.write.put(&key, b"replaced").unwrap();
    assert_eq!(p.read.get(&key, None).unwrap().unwrap(), b"replaced");

    p.write.delete(&key).unwrap();
    p.write.delete(&key).unwrap();
    assert_eq!(p.read.get(&key, None).unwrap(), None);
}

#[test]
fn listing_goes_past_one_page() {
    let Some(p) = pair() else {
        eprintln!("no bucket given: skipped");
        return;
    };
    let keys: Vec<String> = (0..1005).map(|i| format!("{}{i:05}", p.prefix)).collect();
    std::thread::scope(|s| {
        for chunk in keys.chunks(100) {
            let w = &p.write;
            s.spawn(move || chunk.iter().for_each(|k| w.put(k, b"").unwrap()));
        }
    });
    let listed: Vec<String> = p
        .read
        .list(&p.prefix)
        .unwrap()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(listed, keys);
    std::thread::scope(|s| {
        for chunk in keys.chunks(100) {
            let w = &p.write;
            s.spawn(move || chunk.iter().for_each(|k| w.delete(k).unwrap()));
        }
    });
    assert!(p.read.list(&p.prefix).unwrap().is_empty());
}
