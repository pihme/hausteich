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

// TC-41: no module of the crate holds one of the example names or the size cap
// as a value. The check reads the source's identifiers — names, string
// literals, extensions, numbers — not its prose, so a doc comment may still say
// what the config holds.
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
        .map(|entry| match entry.strip_prefix('.') {
            // A suffix is held as the suffix, dot and all.
            Some(_) => entry.to_lowercase(),
            None => entry.to_lowercase(),
        })
        .chain(["25000000".to_string(), "25_000_000".to_string()])
        .collect();
    for (module, text) in sources {
        let values = value_tokens(text);
        let literals = literal_contents(text);
        for needle in &needles {
            assert!(
                !values.contains(needle),
                "module {module} holds the example value {needle:?} as code; it is config"
            );
            assert!(
                !literals.iter().any(|literal| literal == needle),
                "module {module} holds the example value {needle:?} in a literal; it is config"
            );
        }
    }
}

/// The contents of every string literal, with comments removed.
fn literal_contents(text: &str) -> Vec<String> {
    let code = strip_comments(text);
    let mut literals = Vec::new();
    let mut current = String::new();
    let mut in_literal = false;
    let mut chars = code.chars();
    while let Some(ch) = chars.next() {
        if in_literal {
            match ch {
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                '"' => {
                    literals.push(current.to_lowercase());
                    current = String::new();
                    in_literal = false;
                }
                other => current.push(other),
            }
        } else if ch == '"' {
            in_literal = true;
        }
    }
    literals
}

/// The lowercase values a Rust source holds: whole identifiers, names inside
/// string literals, extensions after a `.` inside a literal, and numbers. A
/// hashed name (`sha256_hex`) and a file with an extension (`report.pdf`) is
/// values; a sentence is not.
fn value_tokens(text: &str) -> std::collections::BTreeSet<String> {
    let mut values = std::collections::BTreeSet::new();
    let code: String = strip_comments(text);
    for word in code.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')) {
        if !word.is_empty() {
            let word = word.trim_matches('_').to_lowercase();
            if !word.is_empty() {
                values.insert(word);
            }
        }
    }
    // Inside a string literal, the name after a `.` is an extension value.
    let mut in_literal = false;
    let mut current = String::new();
    for ch in code.chars() {
        match ch {
            '"' => {
                if in_literal {
                    values.extend(extensions_in(&current));
                    current.clear();
                }
                in_literal = !in_literal;
            }
            _ if in_literal => current.push(ch),
            _ => {}
        }
    }
    values
}

fn extensions_in(literal: &str) -> Vec<String> {
    literal
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '.'))
        .filter_map(|segment| segment.rsplit_once('.').map(|(_, extension)| extension))
        .filter(|extension| !extension.is_empty())
        .map(str::to_lowercase)
        .collect()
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
