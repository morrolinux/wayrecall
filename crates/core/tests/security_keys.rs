//! Security keys, with what a key would give in place of the key.

use wayrecall_core::account::{Account, NewKey, SealedAccount};
use zeroize::Zeroizing;

fn key(name: &str, credential: &[u8], secret: u8) -> NewKey {
    NewKey {
        name: name.into(),
        credential: credential.to_vec(),
        secret: Zeroizing::new([secret; 32]),
    }
}

#[test]
fn a_key_opens_the_account_and_nothing_else_does() {
    let (account, mut sealed, credentials) = Account::create().unwrap();
    assert!(sealed.keys().is_empty());
    let (ids, salt) = sealed.key_request().unwrap();
    assert!(ids.is_empty());
    account
        .add_key(&mut sealed, key("blue", b"cred-1", 1))
        .unwrap();
    account
        .add_key(&mut sealed, key(" spare ", b"cred-2", 2))
        .unwrap();
    assert_eq!(sealed.keys(), ["blue", "spare"]);

    // Written and read back, as on disk or in the bucket.
    let mut sealed: SealedAccount =
        serde_json::from_str(&serde_json::to_string(&sealed).unwrap()).unwrap();
    let (ids, again) = sealed.key_request().unwrap();
    assert_eq!(ids, [b"cred-1".to_vec(), b"cred-2".to_vec()]);
    assert_eq!(salt, again, "one salt for every key, kept");

    let opened = sealed.unlock_with_key(1, &[2; 32]).unwrap();
    assert_eq!(opened.public(), account.public());
    assert!(sealed.unlock_with_key(0, &[2; 32]).is_err());
    assert!(sealed.unlock_with_key(2, &[2; 32]).is_err());
    // The passphrase still opens it.
    sealed.unlock(&credentials.passphrase).unwrap();

    sealed.remove_key("blue").unwrap();
    assert!(sealed.remove_key("blue").is_err());
    assert_eq!(sealed.keys(), ["spare"]);
    sealed.unlock_with_key(0, &[2; 32]).unwrap();
    sealed.remove_key("spare").unwrap();
    assert!(!serde_json::to_string(&sealed).unwrap().contains("by_keys"));
}

#[test]
fn refuses_doubles_bad_names_and_other_accounts() {
    let (account, mut sealed, _) = Account::create().unwrap();
    account
        .add_key(&mut sealed, key("blue", b"cred-1", 1))
        .unwrap();
    for bad in [
        key("blue", b"cred-9", 9),
        key("red", b"cred-1", 9),
        key("  ", b"cred-9", 9),
        key("two\nlines", b"cred-9", 9),
        key("red", b"", 9),
    ] {
        assert!(account.add_key(&mut sealed, bad).is_err());
    }
    let (other, _, _) = Account::create().unwrap();
    assert!(other
        .add_key(&mut sealed, key("red", b"cred-9", 9))
        .is_err());
}

#[test]
fn files_without_keys_are_written_as_before() {
    let (_, sealed, _) = Account::create().unwrap();
    let text = serde_json::to_string(&sealed).unwrap();
    assert!(!text.contains("by_keys"));
    let _: SealedAccount = serde_json::from_str(&text).unwrap();
}
