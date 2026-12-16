//! The local archive folder.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use wayrecall_core::account::Account;
use wayrecall_core::pack::Level;
use wayrecall_core::record::Info;
use wayrecall_core::settings::Settings;
use wayrecall_core::store::{NewStore, Reader, Recorder, Store};

/// 2026-12-01 10:00:00 UTC
const T: u64 = 1_796_119_200_000;

struct Case {
    _dir: TempDir,
    base: PathBuf,
    account: Account,
}

impl Case {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("wayrecall");
        let new = NewStore::create(&base).unwrap();
        assert!(!base.exists());
        assert!(new.passphrase_works(&new.credentials.passphrase));
        assert!(!new.passphrase_works("abacus"));
        let passphrase = new.credentials.passphrase.clone();
        let store = new.commit().unwrap();
        let account = store.sealed_account().unwrap().unlock(&passphrase).unwrap();
        Self {
            _dir: dir,
            base,
            account,
        }
    }

    fn store(&self) -> Store {
        Store::open(&self.base).unwrap()
    }

    fn recorder(&self) -> Recorder {
        Recorder::open(self.store()).unwrap().0
    }

    fn texts(&self) -> Vec<String> {
        let store = self.store();
        let reader = Reader::unlock(&store, &self.account).unwrap();
        let (found, problems) = reader.find(0, u64::MAX / 2);
        assert!(problems.is_empty(), "{}", problems[0].what);
        found
            .iter()
            .map(|f| String::from_utf8(reader.read(f).unwrap().data.to_vec()).unwrap())
            .collect()
    }

    fn packs(&self) -> Vec<PathBuf> {
        list(&self.base.join("packs"))
    }
}

fn list(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect()
}

fn add(r: &mut Recorder, unix_ms: u64, text: &str) {
    let info = Info {
        unix_ms,
        media: "text/plain".into(),
        source: "eDP-1".into(),
        key: false,
    };
    r.record(Level::Text, info, text.as_bytes()).unwrap();
}

#[test]
fn records_come_back() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "a");
    add(&mut r, T + 1000, "b");
    // Another slot, then another month.
    add(&mut r, T + 600_000, "c");
    add(&mut r, T + 40 * 86_400_000, "d");
    r.finish().unwrap();
    assert_eq!(case.texts(), ["a", "b", "c", "d"]);
    assert_eq!(case.packs().len(), 3);
    assert_eq!(list(&case.base.join("device/epochs")).len(), 2);

    // A second run uses the same monthly key.
    let mut r = case.recorder();
    add(&mut r, T + 2000, "e");
    r.finish().unwrap();
    assert_eq!(case.texts(), ["a", "b", "e", "c", "d"]);
    assert_eq!(list(&case.base.join("device/epochs")).len(), 2);

    let store = case.store();
    assert!(store.verify().unwrap().is_empty());
    let reader = Reader::unlock(&store, &case.account).unwrap();
    assert_eq!(reader.verify().0, 5);
    let (found, _) = reader.find(T + 1000, T + 2000);
    assert_eq!(found.len(), 1);
}

#[test]
fn a_pack_closes_when_its_time_is_over() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "a");
    r.tick(T + 299_999).unwrap();
    assert!(case.packs().is_empty());
    // Text has another minute.
    r.tick(T + 359_999).unwrap();
    assert!(case.packs().is_empty());
    r.tick(T + 360_000).unwrap();
    assert_eq!(case.packs().len(), 1);
    // Readable while the recorder is still running.
    assert_eq!(case.texts(), ["a"]);
}

#[test]
fn a_crash_is_repaired_at_the_next_start() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "a");
    add(&mut r, T + 700_000, "b");
    drop(r); // no finish: "b" stays open
    assert_eq!(list(&case.base.join("open")).len(), 1);
    let (r, notes) = Recorder::open(case.store()).unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    r.finish().unwrap();
    assert!(list(&case.base.join("open")).is_empty());
    assert_eq!(case.texts(), ["a", "b"]);

    // Closed pack, but not in the manifest yet.
    let log = list(&case.base.join("manifests")).remove(0);
    let text = fs::read_to_string(&log).unwrap();
    let first = text.lines().next().unwrap();
    fs::write(&log, format!("{first}\n")).unwrap();
    assert_eq!(case.texts(), ["a"]);
    case.recorder().finish().unwrap();
    assert_eq!(case.texts(), ["a", "b"]);
}

#[test]
fn an_empty_open_file_is_dropped_and_rubbish_is_reported() {
    let case = Case::new();
    let id = "00".repeat(16);
    fs::write(case.base.join(format!("open/{id}.pack")), b"WR").unwrap();
    fs::write(case.base.join(format!("packs/{id}.pack")), b"rubbish").unwrap();
    let (r, notes) = Recorder::open(case.store()).unwrap();
    assert!(list(&case.base.join("open")).is_empty());
    assert_eq!(notes.len(), 1, "{notes:?}");
    // It is not a reason to stop recording.
    let mut r = r;
    add(&mut r, T, "a");
    r.finish().unwrap();
    assert_eq!(case.texts(), ["a"]);
}

#[test]
fn one_writer_at_a_time() {
    let case = Case::new();
    let r = case.recorder();
    assert!(Recorder::open(case.store()).is_err());
    drop(r);
    assert!(Recorder::open(case.store()).is_ok());
}

#[test]
fn either_copy_of_the_monthly_key_is_enough() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "a");
    r.finish().unwrap();
    for (broken, other) in [("epochs", "epochs-copy"), ("epochs-copy", "epochs")] {
        let file = list(&case.base.join("device").join(broken)).remove(0);
        let saved = fs::read(&file).unwrap();
        fs::write(&file, b"damaged").unwrap();
        assert_eq!(case.texts(), ["a"], "with {broken} damaged");
        fs::write(&file, saved).unwrap();
        assert_eq!(list(&case.base.join("device").join(other)).len(), 1);
    }
}

#[test]
fn damage_is_reported_and_the_rest_stays_readable() {
    let case = Case::new();
    let mut r = case.recorder();
    for (i, text) in ["a", "b", "c"].iter().enumerate() {
        add(&mut r, T + i as u64 * 600_000, text);
    }
    r.finish().unwrap();
    let packs = case.packs();
    fs::remove_file(&packs[0]).unwrap();
    let mut bytes = fs::read(&packs[1]).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&packs[1], bytes).unwrap();
    let store = case.store();
    assert_eq!(store.verify().unwrap().len(), 2);
    let reader = Reader::unlock(&store, &case.account).unwrap();
    let (found, problems) = reader.find(0, u64::MAX / 2);
    assert_eq!((found.len(), problems.len()), (1, 2));
    let (good, problems) = reader.verify();
    assert_eq!((good, problems.len()), (1, 2));
}

#[test]
fn everything_is_private_and_unreadable_without_the_account() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "SECRET CONTENT");
    r.finish().unwrap();
    let mut seen = 0;
    let mut dirs = vec![case.base.clone()];
    while let Some(dir) = dirs.pop() {
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700,
            "{dir:?}"
        );
        for path in list(&dir) {
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            seen += 1;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "{path:?}"
            );
            let bytes = fs::read(&path).unwrap();
            let has = |n: &[u8]| bytes.windows(n.len()).any(|w| w == n);
            assert!(
                !has(b"AGE-SECRET-KEY-") && !has(b"SECRET CONTENT"),
                "{path:?}"
            );
        }
    }
    assert!(seen >= 8, "{seen}");
    let (other, _, _) = Account::create().unwrap();
    assert!(Reader::unlock(&case.store(), &other).is_err());
}

#[test]
fn an_abandoned_creation_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("wayrecall");
    drop(NewStore::create(&base).unwrap());
    assert!(list(dir.path()).is_empty());
    assert!(Store::open(&base).is_err());
    NewStore::create(&base).unwrap().commit().unwrap();
    assert_eq!(list(dir.path()).len(), 1);
    assert!(NewStore::create(&base).is_err());
}

#[test]
fn changing_the_passphrase_takes_effect_on_commit() {
    let case = Case::new();
    let store = case.store();
    let new = store.change_passphrase(&case.account).unwrap();
    let passphrase = new.passphrase.clone();
    assert!(new.works(&passphrase));
    drop(new);
    assert!(store.sealed_account().unwrap().unlock(&passphrase).is_err());
    let new = store.change_passphrase(&case.account).unwrap();
    let passphrase = new.passphrase.clone();
    new.commit().unwrap();
    assert!(store.sealed_account().unwrap().unlock(&passphrase).is_ok());
}

const DAY: u64 = 86_400_000;

fn add_level(r: &mut Recorder, level: Level, unix_ms: u64, text: &str) {
    let info = Info {
        unix_ms,
        media: "text/plain".into(),
        source: "eDP-1".into(),
        key: false,
    };
    r.record(level, info, text.as_bytes()).unwrap();
}

#[test]
fn retention_deletes_only_what_is_old_enough() {
    let case = Case::new();
    let mut r = case.recorder();
    for day in 0..8 {
        add_level(&mut r, Level::Full, T + day * DAY, &format!("f{day}"));
        add_level(&mut r, Level::Text, T + day * DAY, &format!("t{day}"));
    }
    r.finish().unwrap();
    // On day 7 (10:00), 5 days back is day 2, which is still kept.
    let mut r = case.recorder();
    assert_eq!(r.expire(T + 7 * DAY).unwrap().len(), 2);
    assert_eq!(r.expire(T + 7 * DAY).unwrap().len(), 0);
    r.finish().unwrap();
    let left = case.texts();
    assert_eq!(left.len(), 14, "{left:?}");
    assert!(
        !left.contains(&"f1".into()) && left.contains(&"f2".into()) && left.contains(&"t0".into())
    );
    // Expired is not damaged, and stays so if the retention grows again.
    let store = case.store();
    assert!(store.verify().unwrap().is_empty());
    let mut longer = store.retention().unwrap();
    longer.set(Level::Full, None).unwrap();
    assert!(store.set_retention(&longer).is_err(), "longer than text");
    longer.set(Level::Full, Some(200)).unwrap();
    longer.set(Level::Text, None).unwrap();
    store.set_retention(&longer).unwrap();
    assert!(store.verify().unwrap().is_empty());
    assert_eq!(
        case.recorder().expire(T + 300 * DAY).unwrap().len(),
        6,
        "only pictures are due"
    );
    assert_eq!(case.texts().len(), 8);
    // A pack lost by accident is still noticed.
    fs::remove_file(&case.packs()[0]).unwrap();
    assert_eq!(store.verify().unwrap().len(), 1);
}

#[test]
fn retention_never_deletes_by_mistake() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "a");
    r.finish().unwrap();
    let mut r = case.recorder();
    // A clock at the epoch, or behind the recordings.
    assert!(r.expire(0).unwrap().is_empty());
    assert!(r.expire(T - 400 * DAY).unwrap().is_empty());
    // Damaged settings are not the defaults.
    fs::write(case.base.join("retention.json"), b"damaged").unwrap();
    assert!(r.expire(T + 400 * DAY).is_err());
    fs::write(
        case.base.join("retention.json"),
        br#"{"v":1,"days":{"text":0}}"#,
    )
    .unwrap();
    assert!(r.expire(T + 400 * DAY).is_err());
    fs::remove_file(case.base.join("retention.json")).unwrap();
    // Files that are not in the manifest are left alone.
    let stranger = case.base.join("packs/notes.pack");
    fs::write(&stranger, b"mine").unwrap();
    assert_eq!(r.expire(T + 400 * DAY).unwrap().len(), 1);
    assert!(stranger.exists());
}

#[test]
fn late_text_does_not_scatter() {
    const MIN: u64 = 60_000;
    const SLOT: u64 = 5 * MIN;
    let case = Case::new();
    let mut r = case.recorder();
    let text = |r: &mut Recorder, at: u64| add(r, at, "x");
    let slot = T / SLOT * SLOT + SLOT;
    // What was read arrives late, between newer text.
    for i in 0..10 {
        text(&mut r, slot + i * 1000);
        text(&mut r, slot - 10_000 + i * 1000);
        r.tick(slot + i * 1000).unwrap();
    }
    assert_eq!(case.packs().len(), 0);
    // The grace is over: the older pack closes, the newer one stays.
    r.tick(slot + MIN).unwrap();
    assert_eq!(case.packs().len(), 1);
    // Later than that gets a pack of its own, and nothing is lost.
    text(&mut r, slot - 5000);
    r.tick(slot + MIN).unwrap();
    assert_eq!(case.packs().len(), 2);
    // Other levels do not wait.
    let info = Info {
        unix_ms: slot + 2 * MIN,
        media: "text/plain".into(),
        source: "s".into(),
        key: false,
    };
    r.record(Level::Full, info, b"x").unwrap();
    r.tick(slot + SLOT).unwrap();
    assert_eq!(case.packs().len(), 3);
    // Nor does anything stay open when the clock is set back.
    r.tick(slot - DAY).unwrap();
    assert_eq!(case.packs().len(), 4);
    r.finish().unwrap();
    assert_eq!(case.packs().len(), 4);
    assert!(case.store().verify().unwrap().is_empty());
}

#[test]
fn the_slot_can_be_changed() {
    const MIN: u64 = 60_000;
    let case = Case::new();
    assert_eq!(case.recorder().slot_ms(), 5 * MIN);
    let mut settings = case.store().settings().unwrap();
    // A pack must not cross a day.
    for minutes in [0, 3, 7, 60] {
        settings.slot_minutes = minutes;
        assert!(case.store().set_settings(&settings).is_err());
    }
    settings.slot_minutes = 1;
    case.store().set_settings(&settings).unwrap();
    let mut r = case.recorder();
    add(&mut r, T, "a");
    add(&mut r, T + 2 * MIN, "b");
    assert_eq!(case.packs().len(), 1);
    r.finish().unwrap();
    // Packs of different lengths live together.
    settings.slot_minutes = 10;
    case.store().set_settings(&settings).unwrap();
    let mut r = case.recorder();
    add(&mut r, T + 10 * MIN, "c");
    add(&mut r, T + 19 * MIN, "d");
    r.finish().unwrap();
    assert_eq!(case.packs().len(), 3);
    assert_eq!(case.texts(), ["a", "b", "c", "d"]);
    // Written before screens could be chosen.
    let old = br#"{"v":1,"slot_minutes":2}"#;
    fs::write(case.base.join("settings.json"), old).unwrap();
    let mut settings = case.store().settings().unwrap();
    assert!(settings.slot_minutes == 2 && settings.screens.is_empty());
    settings.screens = vec!["DP-1".into()];
    case.store().set_settings(&settings).unwrap();
    assert_eq!(case.store().settings().unwrap(), settings);
    settings.screens.push(" ".into());
    assert!(case.store().set_settings(&settings).is_err());
    // Damaged settings are not the defaults.
    fs::write(case.base.join("settings.json"), b"{}").unwrap();
    assert!(Recorder::open(case.store()).is_err());
}

#[test]
fn how_to_record_is_in_the_settings() {
    use wayrecall_core::settings::AudioSource;
    let case = Case::new();
    // Written before these could be set: as before.
    fs::write(
        case.base.join("settings.json"),
        br#"{"v":1,"slot_minutes":5}"#,
    )
    .unwrap();
    let mut settings = case.store().settings().unwrap();
    assert_eq!(settings, Default::default());
    assert!(settings.ocr && settings.transcription && settings.audio.is_empty());
    assert!(settings.interval_seconds == 5.0 && settings.quality == 85);
    settings.interval_seconds = 2.5;
    settings.ocr = false;
    settings.quality = 70;
    settings.audio = vec![AudioSource::Mic, AudioSource::System];
    settings.transcription = false;
    case.store().set_settings(&settings).unwrap();
    assert_eq!(case.store().settings().unwrap(), settings);
    let written = fs::read_to_string(case.base.join("settings.json")).unwrap();
    assert!(
        written.contains(r#""mic""#) && written.contains(r#""system""#),
        "{written}"
    );
    let changes: [fn(&mut Settings); 6] = [
        |s| s.interval_seconds = 0.0,
        |s| s.interval_seconds = f64::NAN,
        |s| s.interval_seconds = 601.0,
        |s| s.quality = 0,
        |s| s.quality = 101,
        |s| s.audio = vec![AudioSource::Mic, AudioSource::Mic],
    ];
    for change in changes {
        let mut wrong = settings.clone();
        change(&mut wrong);
        assert!(case.store().set_settings(&wrong).is_err(), "{wrong:?}");
    }
    // Unknown sources are not left out.
    let other = br#"{"v":1,"slot_minutes":5,"audio":["radio"]}"#;
    fs::write(case.base.join("settings.json"), other).unwrap();
    assert!(case.store().settings().is_err());
}

#[test]
fn a_reader_takes_in_what_is_new() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "a");
    r.finish().unwrap();
    let mut reader = Reader::unlock(&case.store(), &case.account).unwrap();
    let all = |reader: &Reader| reader.find(0, u64::MAX / 2).0;
    assert_eq!(all(&reader).len(), 1);
    let mut r = case.recorder();
    add(&mut r, T + 1000, "b");
    // Another month, with a key of its own.
    add(&mut r, T + 40 * DAY, "c");
    r.finish().unwrap();
    assert_eq!(all(&reader).len(), 1);
    reader.refresh().unwrap();
    let found = all(&reader);
    assert_eq!(found.len(), 3);
    assert_eq!(*reader.read(&found[2]).unwrap().data, b"c");
    assert_eq!(reader.days(&[Level::Text]).len(), 2);
    assert!(reader.days(&[Level::Full]).is_empty());
    // Only what the manifest lists is read.
    let mut other = found[0].clone();
    other.entry.len += 1;
    assert!(reader.read(&other).is_err());
    // It can be used by another thread.
    std::thread::spawn(move || reader.read(&found[0]).unwrap())
        .join()
        .unwrap();
}

const MIN: u64 = 60_000;

#[test]
fn forgetting_takes_whole_slots() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T + MIN, "kept");
    add(&mut r, T + 7 * MIN, "closed, forgotten");
    // Text waits a minute after its slot.
    r.tick(T + 11 * MIN).unwrap();
    add(&mut r, T + 11 * MIN, "open, forgotten");
    let forgot = r.forget(T + 6 * MIN, T + 12 * MIN).unwrap();
    // From the start of the slot of 10:05.
    assert_eq!(
        (forgot.from_ms, forgot.to_ms, forgot.packs),
        (T + 5 * MIN, T + 12 * MIN, 2)
    );
    // Asked again, nothing more goes.
    assert_eq!(r.forget(T + 6 * MIN, T + 12 * MIN).unwrap().packs, 0);
    add(&mut r, T + 13 * MIN, "after");
    r.finish().unwrap();
    assert_eq!(case.texts(), vec!["kept", "after"]);
    // Deleted on purpose: not damage.
    let store = case.store();
    assert!(store.verify().unwrap().is_empty());
    let expired = store.expired().unwrap();
    assert_eq!(
        expired.forgotten().len(),
        1,
        "the open one was never listed"
    );
    assert_eq!(expired.spans(), [[T + 5 * MIN, T + 12 * MIN]]);
    assert!(list(&case.base.join("open")).is_empty());
    // The retention keeps what was forgotten.
    case.recorder().expire(T + 12 * MIN).unwrap();
    let after = case.store().expired().unwrap();
    assert_eq!(
        (after.forgotten(), after.spans()),
        (expired.forgotten(), expired.spans())
    );
}

#[test]
fn forgetting_works_after_a_restart_and_a_crash() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T + MIN, "closed");
    r.finish().unwrap();
    let mut r = case.recorder();
    add(&mut r, T + 2 * MIN, "left open by a crash");
    drop(r);
    // Repaired when opened, its time unknown: up to the end of its slot.
    let mut r = case.recorder();
    assert_eq!(r.forget(T + 4 * MIN, T + 5 * MIN).unwrap().packs, 1);
    assert_eq!(r.forget(T + MIN, T + 5 * MIN).unwrap().packs, 1);
    r.finish().unwrap();
    assert!(case.texts().is_empty());
    assert!(case.packs().is_empty());
    assert!(case.store().verify().unwrap().is_empty());
}

#[test]
fn only_the_last_day_can_be_forgotten() {
    let case = Case::new();
    let mut r = case.recorder();
    add(&mut r, T, "old");
    r.finish().unwrap();
    let mut r = case.recorder();
    add(&mut r, T + 2 * DAY, "new");
    r.finish().unwrap();
    let mut r = case.recorder();
    // Asked for everything: only what is known as recent goes.
    assert_eq!(r.forget(0, T + 2 * DAY + MIN).unwrap().packs, 1);
    r.finish().unwrap();
    assert_eq!(case.texts(), vec!["old"]);
}
