//! Passwords given to be recognised, and what an MCP client may see.

use std::fs;

use wayrecall_core::known::fold;
use wayrecall_core::mcp::{Exposure, Mcp};
use wayrecall_core::store::{NewStore, Store};

fn chars(text: &str) -> Vec<char> {
    fold(text)
}

#[test]
fn given_without_passphrase_read_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("wayrecall");
    let new = NewStore::create(&base).unwrap();
    let passphrase = new.credentials.passphrase.clone();
    let store: Store = new.commit().unwrap();
    let public = store.sealed_account().unwrap().public;
    let account = store.sealed_account().unwrap().unlock(&passphrase).unwrap();

    assert_eq!(store.known_count().unwrap(), 0);
    assert!(store.known(&account).unwrap().is_empty());
    assert!(store.add_known(&public, "12345").is_err(), "too short");
    store.add_known(&public, "364wh0d5").unwrap();
    store.add_known(&public, "Juventus2019!").unwrap();
    assert_eq!(store.known_count().unwrap(), 2);

    // Nothing readable on disk.
    for entry in fs::read_dir(base.join("known")).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("364wh0d5") && !text.contains("Juventus"));
    }

    let known = store.known(&account).unwrap();
    assert_eq!(known.len(), 2);
    assert_eq!(known.lengths().collect::<Vec<_>>(), [8, 13]);
    assert!(known.contains(&chars("364wh0d5")));
    // As OCR may read it.
    assert!(known.contains(&chars("364whOd5")));
    assert!(known.contains(&chars("JuVentus2O19!")));
    assert!(known.contains(&chars("jUVENTUS 2019!")));
    // One character read wrong, from 8: 364wh0d5 has 8.
    assert!(known.contains(&chars("364wh0d6")));
    assert!(known.contains(&chars("Juventus2019?")));
    assert!(!known.contains(&chars("Juventus2018?")));
    assert!(!known.contains(&chars("364wh1d6")));

    assert_eq!(store.remove_known(&account, "364wh0d5").unwrap(), 1);
    assert_eq!(store.known_count().unwrap(), 1);
    assert!(!store.known(&account).unwrap().contains(&chars("364wh0d5")));
    store.forget_known().unwrap();
    assert_eq!(store.known_count().unwrap(), 0);
    assert!(!base.join("known").exists());
}

#[test]
fn mcp_settings_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("wayrecall");
    let store = NewStore::create(&base).unwrap().commit().unwrap();
    assert_eq!(store.mcp().unwrap(), Mcp::default());
    let mut mcp = Mcp::default();
    mcp.autostart = true;
    assert!(store.set_mcp(&mcp).is_err(), "no time chosen");
    mcp.exposure = Some(Exposure::Recent { hours: 48 });
    mcp.redaction.unusual = false;
    store.set_mcp(&mcp).unwrap();
    assert_eq!(store.mcp().unwrap(), mcp);
}
