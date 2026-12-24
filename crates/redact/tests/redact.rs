use wayrecall_redact::{find, redact, Kind};

fn kinds(text: &str) -> Vec<(Kind, &str)> {
    find(text)
        .into_iter()
        .map(|f| (f.kind, &text[f.range]))
        .collect()
}

#[test]
fn known_tokens() {
    for token in [
        "ghp_aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0dF3gH6j",
        "github_pat_11ABCDEFG0aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789_aBcDeFgHiJkLmNoPqRsTuVw",
        "glpat-xY9zA8bC7dE6fG5hI4jK",
        "sk-ant-api03-aBcDeFgHiJkLmNoPqRsTuVwXyZ012345",
        "sk-proj-aBcDeFgHiJkLmNoPqRsTuVwXyZ",
        "AKIAIOSFODNN7EXAMPLE",
        "AIzaSyA1b2C3d4E5f6G7h8I9j0KlMnOpQrStUvW",
        "xoxb-123456789012-abcdefghij",
        "sk_live_aBcDeFgHiJkLmNoP1234",
        "hf_aBcDeFgHiJkLmNoPqRsTuVwXyZ012345",
        "hvs.CAESIJlU9JMYEhOPYv4igdhm9PnK",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.dGhpc2lzYXNpZ25hdHVyZQ",
    ] {
        let text = format!("export X={token}\nsee {token} here");
        assert_eq!(
            redact(&text).matches(token).count(),
            0,
            "{token} left in: {}",
            redact(&text)
        );
    }
}

#[test]
fn named_values() {
    let cases = [
        ("Password: hunter2", "hunter2"),
        ("DB_PASSWORD=s3cr3t!", "s3cr3t!"),
        (r#"{"apiKey": "abc def"}"#, r#""abc def""#),
        ("client_secret = 'xyz'", "'xyz'"),
        ("mysql --password hunter2 db", "hunter2"),
        ("vault login -method=token token=abc123", "abc123"),
        ("postgres://app:pa55word@db:5432/x", "pa55word"),
        (
            "Authorization: Bearer abc.def-ghi_jkl123",
            "abc.def-ghi_jkl123",
        ),
    ];
    for (text, secret) in cases {
        let found = kinds(text);
        assert!(
            found.iter().any(|(_, s)| s.contains(secret)),
            "{text}: {found:?}"
        );
        assert!(!redact(text).contains(secret), "{text}");
    }
    // One word after a colon may be the password itself.
    assert_eq!(
        redact("Password: hunter2 (shown)"),
        "Password: [password] (shown)"
    );
    assert_eq!(
        redact("Authorization: Basic dXNlcjpwYXNz"),
        "Authorization: Basic [token]"
    );
    // The name is kept: one can still search for it.
    assert_eq!(redact("Password: hunter2"), "Password: [password]");
}

#[test]
fn private_key_even_cut() {
    let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nQyNTUxOQAAACD\n-----END OPENSSH PRIVATE KEY-----";
    assert_eq!(redact(&format!("a\n{key}\nb")), "a\n[private key]\nb");
    let cut = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA";
    assert_eq!(redact(&format!("x {cut}")), "x [private key]");
    // Public keys are not secret.
    assert!(find("-----BEGIN PUBLIC KEY-----\nabc\n-----END PUBLIC KEY-----").is_empty());
}

#[test]
fn cards_and_ibans_by_checksum() {
    assert_eq!(
        redact("carta 4111 1111 1111 1111 scade"),
        "carta [card] scade"
    );
    assert_eq!(redact("4111-1111-1111-1111"), "[card]");
    assert_eq!(redact("2223 0031 2200 3222"), "[card]");
    assert_eq!(redact("3782 822463 10005"), "[card]");
    // One digit off.
    assert!(find("4111 1111 1111 1112").is_empty());
    // A time in milliseconds, which passes Luhn.
    assert!(find("1765012345674").is_empty());
    assert_eq!(redact("IBAN IT60X0542811101000000123456."), "IBAN [iban].");
    assert_eq!(
        redact("IBAN IT60 X054 2811 1010 0000 0123 456 BANCA"),
        "IBAN [iban] BANCA"
    );
    assert!(find("IT60X0542811101000000123457").is_empty());
    // Found in documentation: sizes, a fraction, a key fingerprint.
    for harmless in [
        "4096 131072 7864320",
        "57142857142857",
        "EA41 EC34 47BF DD86",
    ] {
        assert!(find(harmless).is_empty(), "{harmless}");
    }
}

#[test]
fn archive_keys() {
    let words = "abacus durable abdomen duration abdominal durably duplicity";
    assert_eq!(
        redact(&format!("Passphrase is {words}.")),
        "Passphrase is [passphrase]."
    );
    // OCR lost a word.
    assert_eq!(
        kinds("abacus durable abdomen duration abdominal durably").len(),
        1
    );
    let recovery = "WAYRECALL-RECOVERY-1QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7LQPZRY9X8GF2TVDW0S3JN";
    assert_eq!(redact(recovery), "[recovery key]");
    let grouped =
        "wayrecall-recovery-1qpzr y9x8g f2tvd w0s3j n54kh ce6mu a7lqp zry9x 8gf2t vdw0s 3jn";
    assert_eq!(redact(grouped), "[recovery key]");
    assert_eq!(
        redact("AGE-SECRET-KEY-1QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7LQPZRY9X8GF2TVDW0S3JN54KHCE"),
        "[recovery key]"
    );
}

#[test]
fn random_strings() {
    assert_eq!(
        redact("key x7Kp2QmZ9vR4tL8wN3bY6cJ1 here"),
        "key [secret] here"
    );
    // Capitals and small letters alone, as a password generator makes them.
    assert_eq!(redact("pass yQfRbTkWmZcXdHvGpLsNjAqE"), "pass [secret]");
    // Base64 with a slash in the middle.
    assert_eq!(redact("k9Xq2Lm7/Rv4Tz8Wn3Bc6Yj1Pd5Hs0Fa="), "[secret]");
    for harmless in [
        "e38aeb8f1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f",
        "550e8400-e29b-41d4-a716-446655440000",
        "getElementByIdForTheUserInterface2",
        "/var/home/morro/git/wayrecall/crates/redact/src/lib.rs",
        "https://github.com/Rizzo-AI-Academy/rizzo-pii",
        "wayland-protocols-wlr",
        "x86_64-unknown-linux-gnu",
        "github.com/ful1e5/Bibata_Cursor/commit/4460d9118dce220d606c38308b93181861b8a85a",
        "keys.openpgp.org/search?q=34FF9526CFEF0E97A340E2E40FDE7BE0E88F5E48",
        "Dav1dPixelLayout_DAV1D_PIXEL_LAYOUT_I420",
        "EbAv1PictureType_EB_AV1_KEY_PICTURE",
        "RestartPreventExitStatus",
        "LLVMAtomicRMWBinOpUSubCond",
        "XkbControlsChangesPtr",
    ] {
        assert!(
            find(harmless).is_empty(),
            "{harmless}: {:?}",
            kinds(harmless)
        );
    }
}

#[test]
fn prose_is_left_alone() {
    for text in [
        "The password must be at least 12 characters.",
        "Forgot your password?",
        "Tokens are counted per request",
        "Passwords and messages on the screen are read too",
        "Inserisci la password per continuare",
        "* Make nmcli not print certificate blobs if --show-secrets is not used.",
        "gnutls_psk_set_client_credentials2: Added",
        "Supports basic authentication and Bearer tokens",
        "* **systemd-ask-password:**  do not half-install",
        "ConditionCredential=\nnext line",
        "* passwd: Try _parse_help before _parse_usage",
        "  728256 gcredentials: add NetBSD support",
        "return parser::token::PAIR;",
        "curl -H \"x-api-key: $FZF_API_KEY\"",
        "Bearer Input/Output, Basic authentication.",
        "* gpg: Implement --dry-run for --passwd to make checking a key's",
    ] {
        assert_eq!(redact(text), text);
    }
}

mod trained {
    use wayrecall_core::mcp::Redaction;
    use wayrecall_redact::{Kind, Line, Model, Redactor};

    /// Text as on a screen: prose, docs and code, in two languages.
    fn model() -> Model {
        let corpus = model_text();
        let model = Model::train(corpus.iter().flat_map(|t| t.lines()));
        assert!(model.ready(), "{} words", model.words());
        model
    }

    fn model_text() -> [&'static str; 10] {
        [
            include_str!("../../../DESIGN.md"),
            include_str!("../../core/src/manifest.rs"),
            include_str!("../../../README.md"),
            include_str!("../../../docs/MANUAL.md"),
            include_str!("../../core/src/store.rs"),
            include_str!("../../app/src/settings.rs"),
            include_str!("../../app/src/scene.rs"),
            include_str!("../../index/src/lib.rs"),
            include_str!("../../../src/main.rs"),
            include_str!("../../../src/archive.rs"),
        ]
    }

    fn kinds(r: &Redactor, text: &str) -> Vec<(Kind, String)> {
        r.find(text)
            .into_iter()
            .map(|f| (f.kind, text[f.range].to_owned()))
            .collect()
    }

    #[test]
    fn unusual_words() {
        let r = Redactor::new(Redaction::default()).with_model(model());
        for password in ["364wh0d5", "q8vZt2mK", "kx7wqpz3n", "G5w!puL46p"] {
            let text = format!("ssh admin@host then {password} and enter");
            assert_eq!(
                kinds(&r, &text),
                [(Kind::Unusual, password.to_owned())],
                "{password}"
            );
        }
        // Words, names and numbers of the kind read before.
        let ordinary = "The recorder reads settings.json at startup: Store::open, \
                        retention_days=90, wayrecall-example, 2026-12-06 10:42:07";
        assert_eq!(kinds(&r, ordinary), []);
        // Turned off, or without enough to judge by.
        let off = Redactor::new(Redaction {
            unusual: false,
            ..Redaction::default()
        })
        .with_model(model());
        assert_eq!(kinds(&off, "then 364wh0d5 and"), []);
        // Read before, even several times and a little differently: still
        // unlike the rest.
        let password = "yQfRbTkWmZcX";
        let corpus = model_text();
        let seen = [
            password,
            "yQfRBTkWmZcX",
            "YQfRbTkWmZcx",
            "yQfRbT kWmZcX",
            "yQfRbTkW",
            // Each time with a different mistake.
            "yQfRbTkWrnZcX",
            "yQhRbTkWmZcX",
            "yQfRbTkWmZeX",
        ];
        let r = Redactor::new(Redaction::default()).with_model(Model::train(
            corpus.iter().flat_map(|t| t.lines()).chain(seen),
        ));
        assert_eq!(
            kinds(&r, &format!("then {password} and")),
            [(Kind::Unusual, password.to_owned())]
        );
        let small = Redactor::default().with_model(Model::train(["just a few words here"]));
        assert_eq!(kinds(&small, "then 364wh0d5 and"), []);
    }

    #[test]
    fn near_labels() {
        let r = Redactor::new(Redaction {
            unusual: false,
            ..Redaction::default()
        })
        .with_model(model());
        // On the same line, after a label without a colon.
        assert_eq!(
            kinds(&r, "Password hunter2"),
            [(Kind::Password, "hunter2".into())]
        );
        // Under a label on its own.
        assert_eq!(
            kinds(&r, "Username\nmorro\nPassword\nJuventus2019!\nShow"),
            [(Kind::Password, "Juventus2019!".into())]
        );
        assert_eq!(
            kinds(&r, "PIN\n481920"),
            [(Kind::Password, "481920".into())]
        );
        // An ordinary word, or dots.
        assert_eq!(kinds(&r, "Password\nReset"), []);
        assert_eq!(kinds(&r, "Password\n••••••••"), []);
        let off = Redactor::new(Redaction {
            labels: false,
            unusual: false,
            ..Redaction::default()
        });
        assert_eq!(kinds(&off, "Password\nhunter2"), []);
    }

    #[test]
    fn labels_on_a_screen() {
        let r = Redactor::new(Redaction {
            unusual: false,
            ..Redaction::default()
        })
        .with_model(model());
        // As OCR gives them: the field after the label in the list, but
        // the label's value to its right, and another line in between.
        let lines = [
            Line {
                text: "Password",
                place: Some([100, 200, 90, 20]),
            },
            Line {
                text: "Remember me",
                place: Some([100, 300, 120, 20]),
            },
            Line {
                text: "s3cr3t-Pa55",
                place: Some([220, 202, 150, 20]),
            },
            Line {
                text: "Cancel",
                place: Some([400, 400, 60, 20]),
            },
        ];
        let shown = r.redact_page(&lines);
        assert_eq!(shown, ["Password", "Remember me", "[password]", "Cancel"]);
        // Without places, the next line.
        let plain: Vec<Line> = lines.iter().map(|l| Line { place: None, ..*l }).collect();
        assert_eq!(r.redact_page(&plain)[1], "Remember me");
    }

    #[test]
    fn private_key_over_lines_of_a_screen() {
        let r = Redactor::default();
        let lines = [
            Line {
                text: "$ cat id_ed25519",
                place: None,
            },
            Line {
                text: "-----BEGIN OPENSSH PRIVATE KEY-----",
                place: None,
            },
            Line {
                text: "b3BlbnNzaC1rZXktdjEAAAAA",
                place: None,
            },
            Line {
                text: "-----END OPENSSH PRIVATE KEY-----",
                place: None,
            },
            Line {
                text: "$ ls",
                place: None,
            },
        ];
        assert_eq!(
            r.redact_page(&lines),
            [
                "$ cat id_ed25519",
                "[private key]",
                "[private key]",
                "[private key]",
                "$ ls"
            ]
        );
    }

    #[test]
    fn rules_turned_off() {
        let none = Redaction {
            private_keys: false,
            tokens: false,
            named: false,
            cards: false,
            ibans: false,
            archive_keys: false,
            random: false,
            unusual: false,
            labels: false,
            known: false,
            ..Redaction::default()
        };
        let text = "password: hunter2 ghp_aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0dF3gH6j \
                    4111 1111 1111 1111 IT60X0542811101000000123456 x7Kp2QmZ9vR4tL8wN3bY6cJ1";
        assert_eq!(Redactor::new(none.clone()).redact(text), text);
        let only_cards = Redaction {
            cards: true,
            ..none
        };
        assert_eq!(kinds(&Redactor::new(only_cards), text).len(), 1);
        // Shorter random strings when asked.
        let short = Redaction {
            random_chars: 12,
            ..Redaction::default()
        };
        assert_eq!(
            kinds(&Redactor::new(short), "id x7Kp2QmZ9vR4 ok"),
            [(Kind::Random, "x7Kp2QmZ9vR4".into())]
        );
    }
}

mod given {
    use wayrecall_core::store::NewStore;
    use wayrecall_redact::{Kind, Redactor};

    #[test]
    fn known_passwords_anywhere_in_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let new = NewStore::create(&dir.path().join("w")).unwrap();
        let passphrase = new.credentials.passphrase.clone();
        let store = new.commit().unwrap();
        let sealed = store.sealed_account().unwrap();
        store.add_known(&sealed.public, "Juventus2019!").unwrap();
        let known = store.known(&sealed.unlock(&passphrase).unwrap()).unwrap();
        let r = Redactor::default().with_known(known);
        let text = "echo Juventus2019! | sudo -S\nmysql -pJuVentus2O19!\nJuventus2019\n\
                    jUVENTUS 2019! and Juventus2Ol9?";
        let found: Vec<_> = r
            .find(text)
            .into_iter()
            .map(|f| (f.kind, &text[f.range]))
            .collect();
        assert_eq!(
            found,
            [
                (Kind::Known, "Juventus2019!"),
                (Kind::Known, "JuVentus2O19!"),
                // Capitals changed and a space put in by OCR, and a
                // character read wrong.
                (Kind::Known, "jUVENTUS 2019!"),
                (Kind::Known, "Juventus2Ol9?"),
            ]
        );
    }
}
