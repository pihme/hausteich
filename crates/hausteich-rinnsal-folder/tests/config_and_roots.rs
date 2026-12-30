//! TC-41: the config names the computer, each root is one source of kind
//! `file`, the example names and the size cap are config and not code, and a
//! missing config file or a missing required key keeps the process from
//! starting.

use std::path::Path;

use hausteich_rinnsal_folder::config::{ConfigError, RinnsalConfig, RootConfig, EXAMPLE_CONFIG};

fn example() -> RinnsalConfig {
    RinnsalConfig::from_json_str(EXAMPLE_CONFIG).expect("the committed example parses")
}

// TC-41: the example holds the roots, the blacklist with `GitHub`, the seven
// skip names and the six suffixes, `25000000` and `300`.
#[test]
fn tc_41_the_example_config_holds_the_named_values() {
    let config = example();
    assert!(!config.roots.is_empty(), "the example lists a root");
    assert_eq!(
        config.blacklist,
        vec!["GitHub".to_string()],
        "the example blacklist is GitHub"
    );
    assert_eq!(
        config.skip_names,
        vec![
            "id_rsa",
            "id_dsa",
            "id_ecdsa",
            "id_ed25519",
            "credentials.json",
            "secrets.json",
            ".pem",
            ".key",
            ".p12",
            ".pfx",
            ".kdbx",
            ".env",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>()
    );
    assert_eq!(config.max_file_bytes, 25_000_000);
    assert_eq!(config.sync_interval_secs, 300);
    assert!(!config.computer_name.trim().is_empty());
    assert!(config.docling.is_some(), "the example names docling");
    config.validate().expect("the example is valid");
}

// TC-41: no module of the crate holds one of the example names or the size cap.
// Comments may still name them; the check reads the code with comments removed.
#[test]
fn tc_41_the_code_contains_none_of_the_example_values() {
    let sources: [(&str, &str); 7] = [
        ("config", include_str!("../src/config.rs")),
        ("files", include_str!("../src/files.rs")),
        ("walk", include_str!("../src/walk.rs")),
        ("classify", include_str!("../src/classify.rs")),
        ("rinnsal", include_str!("../src/rinnsal.rs")),
        ("fetch", include_str!("../src/fetch.rs")),
        ("cli", include_str!("../src/cli.rs")),
    ];
    let needles: Vec<String> = example()
        .skip_names
        .iter()
        .chain(example().blacklist.iter())
        .map(|entry| entry.to_lowercase())
        .chain(["25000000".to_string(), "25_000_000".to_string()])
        .collect();
    for (module, text) in sources {
        let code = strip_comments(text).to_lowercase();
        for needle in &needles {
            assert!(
                !holds_value(&code, needle),
                "module {module} holds the example value {needle:?}; it is config"
            );
        }
    }
}

/// Whether `needle` occurs in `code` as its own value. A following identifier
/// character does not count, so `.keys()` is not the skip-name `.key`.
fn holds_value(code: &str, needle: &str) -> bool {
    let bytes = code.as_bytes();
    let mut start = 0;
    while let Some(rel) = code[start..].find(needle) {
        let at = start + rel;
        let after = at + needle.len();
        let preceded = at > 0 && is_ident_byte(bytes[at - 1]);
        let followed = after < code.len() && is_ident_byte(bytes[after]);
        let boundary_before = needle.starts_with('.') || !preceded;
        if boundary_before && !followed {
            return true;
        }
        start = at + 1;
    }
    false
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Removes `//` and `/* */` comments, leaving the literal text alone.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_literal = false;
    while let Some(ch) = chars.next() {
        if in_literal {
            out.push(ch);
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if ch == '"' {
                in_literal = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_literal = true;
                out.push(ch);
            }
            '/' if chars.peek() == Some(&'/') => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = '\0';
                for next in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

// TC-41: the source name is the computer name, a space and the root name.
#[test]
fn tc_41_the_source_name_is_the_computer_name_a_space_and_the_root_name() {
    let config = example();
    let root = RootConfig {
        name: "docs".to_string(),
        path: "/tmp/opencode/docs".into(),
    };
    assert_eq!(config.source_name(&root), "laptop docs");
}

// TC-41: a missing config file keeps the process from starting.
#[test]
fn tc_41_a_missing_config_file_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("absent.json");
    match RinnsalConfig::load(&missing) {
        Err(ConfigError::Read { path, .. }) => assert_eq!(path, missing),
        other => panic!("a missing config file must fail to load, got {other:?}"),
    }
    assert!(RinnsalConfig::load(Path::new("/nonexistent/rinnsal-folder.json")).is_err());
}

// TC-41: a missing required key keeps the process from starting. Each of
// them, dropped from the example on its own.
#[test]
fn tc_41_each_missing_required_key_fails_to_start() {
    for key in [
        "computer_name",
        "server_url",
        "fingerprint",
        "roots",
        "blacklist",
        "skip_names",
        "max_file_bytes",
    ] {
        let value: serde_json::Value = serde_json::from_str(EXAMPLE_CONFIG).expect("example JSON");
        let mut object = value.as_object().expect("example is an object").clone();
        object.remove(key);
        let text = serde_json::to_string(&object).expect("serialize");
        let parsed = RinnsalConfig::from_json_str(&text);
        assert!(
            matches!(parsed, Err(ConfigError::Json(_))),
            "a config without {key:?} must not parse, got {parsed:?}"
        );
    }
}
