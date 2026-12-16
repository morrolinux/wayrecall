use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;
use wayrecall_core::account::Account;
use wayrecall_core::pack::Level;
use wayrecall_core::record::Info;
use wayrecall_core::speech::{self, Utterance};
use wayrecall_core::store::{NewStore, Reader, Recorder, Store};
use wayrecall_core::text::{self, Line};
use wayrecall_index::{Hit, Index, Update};

/// 2026-12-01 10:00:00 UTC
const T: u64 = 1_796_119_200_000;
const MIN: u64 = 60_000;
const DAY: u64 = 86_400_000;

struct Case {
    _dir: TempDir,
    base: PathBuf,
    account: Account,
    recorder: Option<Recorder>,
}

impl Case {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("w");
        let new = NewStore::create(&base).unwrap();
        let passphrase = new.credentials.passphrase.clone();
        let store = new.commit().unwrap();
        let account = store.sealed_account().unwrap().unlock(&passphrase).unwrap();
        Self {
            _dir: dir,
            base,
            account,
            recorder: None,
        }
    }

    fn store(&self) -> Store {
        Store::open(&self.base).unwrap()
    }

    fn page(&mut self, source: &str, unix_ms: u64, lines: &[&str]) {
        if self.recorder.is_none() {
            self.recorder = Some(Recorder::open(self.store()).unwrap().0);
        }
        let lines = lines
            .iter()
            .map(|t| Line {
                place: [0, 0, 1, 1],
                text: t.to_string(),
            })
            .collect();
        let info = Info {
            unix_ms,
            media: text::MEDIA.into(),
            source: source.into(),
            key: false,
        };
        let data = text::encode(lines).unwrap();
        let recorder = self.recorder.as_mut().unwrap();
        recorder.record(Level::Text, info, &data).unwrap();
    }

    fn said(&mut self, source: &str, unix_ms: u64, ms: u32, text: &str) {
        if self.recorder.is_none() {
            self.recorder = Some(Recorder::open(self.store()).unwrap().0);
        }
        let info = Info {
            unix_ms,
            media: speech::MEDIA.into(),
            source: source.into(),
            key: false,
        };
        let data = speech::encode(vec![Utterance {
            unix_ms,
            ms,
            text: text.into(),
        }])
        .unwrap();
        let recorder = self.recorder.as_mut().unwrap();
        recorder.record(Level::Text, info, &data).unwrap();
    }

    /// Closes the packs and brings the index up to date.
    fn index(&mut self) -> (Index, Update) {
        if let Some(recorder) = self.recorder.take() {
            recorder.finish().unwrap();
        }
        let store = self.store();
        let key = self.account.index_key().unwrap();
        let mut index = Index::open(&store.index_path(), &key).unwrap();
        let reader = Reader::unlock(&store, &self.account).unwrap();
        let (update, problems) = index.update(&reader, 0).unwrap();
        assert!(problems.is_empty());
        (index, update)
    }
}

fn find(index: &Index, words: &str) -> Vec<Hit> {
    index.search(words, 0, u64::MAX, 50).unwrap()
}

fn times(hits: &[Hit]) -> Vec<(u64, u64)> {
    hits.iter().map(|h| (h.first - T, h.last - T)).collect()
}

#[test]
fn finds_words_whatever_accents_case_and_ending() {
    let mut case = Case::new();
    case.page(
        "A",
        T,
        &[
            "Fattura n. 2026/0412 del fornitore",
            "Perché la CITTÀ è bella",
        ],
    );
    let (index, update) = case.index();
    assert_eq!(update, Update { packs: 1, pages: 1 });
    for words in [
        "fattura",
        "FATT",
        "2026/0412",
        "0412",
        "perche",
        "perché",
        "citta",
        "fattura citta",
        "\"del fornitore\"",
        "è",
    ] {
        assert_eq!(find(&index, words).len(), 1, "{words}");
    }
    for words in [
        "attura",
        "fattura mancante",
        "\"fornitore del\"",
        "\"forni\"",
        "OR",
        "fattura NOT bella",
    ] {
        assert_eq!(find(&index, words).len(), 0, "{words}");
    }
    let hit = &find(&index, "fattura citta")[0];
    assert_eq!(hit.source, "A");
    assert_eq!(hit.lines.len(), 2);
    assert!(index.search(" - ", 0, u64::MAX, 5).is_err());
    for nasty in [
        "\"",
        "a\"b",
        "x:y",
        "(",
        "a AND",
        "^a",
        "{a b}:c",
        "a + b",
        "'; DROP TABLE lines;--",
    ] {
        let _ = index.search(nasty, 0, u64::MAX, 5);
    }
    assert_eq!(find(&index, "fattura").len(), 1);
}

#[test]
fn a_line_that_stays_is_one_moment() {
    let mut case = Case::new();
    for i in 0..5 {
        let other = format!("riga {i}");
        case.page("A", T + i * MIN, &["documento aperto", &other]);
    }
    // Gone, and back later.
    case.page("A", T + 5 * MIN, &["altro"]);
    case.page("A", T + 8 * MIN, &["documento aperto"]);
    // Another screen.
    case.page("B", T + 2 * MIN, &["documento aperto"]);
    let (index, _) = case.index();
    let hits = find(&index, "documento");
    assert_eq!(
        times(&hits),
        [(8 * MIN, 8 * MIN), (0, 4 * MIN), (2 * MIN, 2 * MIN)]
    );
    assert_eq!(hits[2].source, "B");
    // Both words, only while both were there.
    assert_eq!(
        times(&find(&index, "documento \"riga 3\"")),
        [(3 * MIN, 3 * MIN)]
    );
    assert!(find(&index, "\"riga 1\" \"riga 2\"").is_empty());
    // A period.
    let some = index
        .search("documento", T + 3 * MIN, T + 5 * MIN, 50)
        .unwrap();
    assert_eq!(times(&some), [(3 * MIN, 4 * MIN)]);
    assert_eq!(index.search("documento", 0, u64::MAX, 1).unwrap().len(), 1);
}

#[test]
fn moments_continue_across_packs_but_not_across_pauses() {
    let mut case = Case::new();
    case.page("A", T + 8 * MIN, &["continuo"]);
    case.page("A", T + 12 * MIN, &["continuo"]);
    let (index, _) = case.index();
    assert_eq!(times(&find(&index, "continuo")), [(8 * MIN, 12 * MIN)]);
    // Also across two updates of the index, and not over a pause.
    case.page("A", T + 16 * MIN, &["continuo"]);
    case.page("A", T + 60 * MIN, &["continuo"]);
    let (index, update) = case.index();
    assert_eq!(update.pages, 2);
    assert_eq!(
        times(&find(&index, "continuo")),
        [(60 * MIN, 60 * MIN), (8 * MIN, 16 * MIN)]
    );
    assert_eq!(case.index().1, Update::default());
}

#[test]
fn a_clock_going_back_does_not_confuse_it() {
    let mut case = Case::new();
    case.page("A", T + 30 * MIN, &["dopo"]);
    case.page("A", T, &["prima"]);
    case.page("A", T + 31 * MIN, &["dopo"]);
    let (index, _) = case.index();
    assert_eq!(times(&find(&index, "prima")), [(0, 0)]);
    assert_eq!(times(&find(&index, "dopo")), [(30 * MIN, 31 * MIN)]);
}

#[test]
fn expired_text_is_really_gone() {
    let mut case = Case::new();
    case.page("A", T, &["vecchissimo segreto"]);
    case.page("A", T + 10 * DAY, &["recente"]);
    let (mut index, _) = case.index();
    index.expire(T + 5 * DAY).unwrap();
    assert!(find(&index, "vecchissimo").is_empty());
    assert_eq!(find(&index, "recente").len(), 1);
    drop(index);
    // Not even in the decrypted file.
    let dump = decrypted(&case);
    assert!(!contains(&dump, b"vecchissimo") && contains(&dump, b"recente"));
    // And it does not come back, though its pack is still there.
    let store = case.store();
    let reader = Reader::unlock(&store, &case.account).unwrap();
    let key = case.account.index_key().unwrap();
    let mut index = Index::open(&store.index_path(), &key).unwrap();
    assert_eq!(index.update(&reader, T + 5 * DAY).unwrap().0.packs, 0);
    assert!(find(&index, "vecchissimo").is_empty());
}

#[test]
fn forgotten_text_is_really_gone() {
    let mut case = Case::new();
    for i in 0..=20 {
        case.page("A", T + i * MIN, &["sempre"]);
    }
    case.page("A", T + 8 * MIN, &["sempre", "segreto dimenticato"]);
    case.said("mic", T + 9 * MIN, 2000, "parola dimenticata");
    let (mut index, _) = case.index();
    let span = [T + 5 * MIN, T + 10 * MIN - 1];
    index.forget(&[span]).unwrap();
    index.forget(&[span]).unwrap();
    // What was there before and after stays, up to the time forgotten: it
    // was still there then.
    assert_eq!(
        times(&find(&index, "sempre")),
        [(10 * MIN, 20 * MIN), (0, 5 * MIN - 1)]
    );
    assert!(find(&index, "segreto").is_empty() && find(&index, "parola").is_empty());
    drop(index);
    let dump = decrypted(&case);
    assert!(!contains(&dump, b"segreto dimenticato") && !contains(&dump, b"parola dimenticata"));

    // Forgotten by the recorder: the index learns it when brought up to date.
    let mut recorder = Recorder::open(case.store()).unwrap().0;
    let forgot = recorder.forget(T + 16 * MIN, T + 21 * MIN).unwrap();
    assert_eq!(forgot.from_ms, T + 15 * MIN);
    recorder.finish().unwrap();
    let (index, _) = case.index();
    assert_eq!(
        times(&find(&index, "sempre")),
        [(10 * MIN, 15 * MIN - 1), (0, 5 * MIN - 1)]
    );
}

fn contains(bytes: &[u8], what: &[u8]) -> bool {
    bytes.windows(what.len()).any(|w| w == what)
}

/// The database in clear, to look inside.
fn decrypted(case: &Case) -> Vec<u8> {
    let key: String = case
        .account
        .index_key()
        .unwrap()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let db = rusqlite::Connection::open(case.store().index_path()).unwrap();
    let plain = case.base.join("plain.db");
    db.execute_batch(&format!(
        "PRAGMA key = \"x'{key}'\"; ATTACH '{}' AS plain KEY ''; SELECT sqlcipher_export('plain'); DETACH plain;",
        plain.display()
    ))
    .unwrap();
    let bytes = fs::read(&plain).unwrap();
    fs::remove_file(plain).unwrap();
    bytes
}

#[test]
fn nothing_is_in_clear_and_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let mut case = Case::new();
    for i in 0..200 {
        let line = format!("CONTENUTO SEGRETO {i}");
        case.page("A", T + i * 1000, &[&line]);
    }
    let (index, _) = case.index();
    assert_eq!(find(&index, "contenuto").len(), 1);
    let dir = case.base.join("index");
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let mut seen = 0;
    for file in fs::read_dir(&dir).unwrap() {
        let path = file.unwrap().path();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let bytes = fs::read(&path).unwrap();
        assert!(!contains(&bytes, b"SEGRETO") && !contains(&bytes, b"SQLite format"));
        seen += 1;
    }
    assert!(seen >= 1);
    drop(index);
    assert!(contains(&decrypted(&case), b"SEGRETO"), "control");
}

#[test]
fn damage_or_another_key_only_means_building_it_again() {
    let mut case = Case::new();
    case.page("A", T, &["qualcosa"]);
    drop(case.index());
    let path = case.store().index_path();
    let len = fs::metadata(&path).unwrap().len() as usize;
    fs::write(&path, vec![7u8; len]).unwrap();
    let (index, update) = case.index();
    assert_eq!(update.packs, 1);
    assert_eq!(find(&index, "qualcosa").len(), 1);
    drop(index);
    let other = Index::open(&path, &[9; 32]).unwrap();
    assert!(find(&other, "qualcosa").is_empty());
}

#[test]
fn speech_is_found_where_it_was_said() {
    let mut case = Case::new();
    case.said(
        "microphone",
        T,
        4000,
        "Parliamo della fattura, perché è urgente.",
    );
    case.said("system audio", T + 2000, 3000, "La fattura arriva domani.");
    case.page("eDP-1", T + 1000, &["fattura urgente"]);
    // The same words again, much later: another moment.
    case.said(
        "microphone",
        T + 5 * MIN,
        4000,
        "Parliamo della fattura, perché è urgente.",
    );
    let (index, update) = case.index();
    assert_eq!(update.pages, 4);

    let hits = find(&index, "perche fattura");
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|h| h.source == "microphone"));
    // It does not go on until the next time.
    assert_eq!(
        (hits[0].first, hits[0].last),
        (T + 5 * MIN, T + 5 * MIN + 4000)
    );
    assert_eq!((hits[1].first, hits[1].last), (T, T + 4000));
    // Words on the screen and words heard are not mixed up.
    assert!(find(&index, "urgente domani").is_empty());
    assert_eq!(find(&index, "fattura urgente").len(), 3);
}

#[test]
fn recent_lines_each_once() {
    let mut case = Case::new();
    case.page("A", T, &["first line", "shared"]);
    case.page("A", T + 60_000, &["shared", "last line"]);
    let (index, _) = case.index();
    assert_eq!(
        index.recent_lines(10).unwrap(),
        ["last line", "shared", "first line"]
    );
    assert_eq!(index.recent_lines(1).unwrap(), ["last line"]);
}
