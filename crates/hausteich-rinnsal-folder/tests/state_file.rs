//! The folder Rinnsal keeps its own stored record: the root and that root's path.
//! The token stays out of debug output, and the file is written through the
//! shared state-file write.

use hausteich_rinnsal_folder::state::{RinnsalState, StoredSource};

#[test]
fn state_roundtrip_protects_permissions_and_redacts_tokens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_file = dir.path().join("state").join("folder.json");
    let state = RinnsalState {
        rinnsal_name: "folder-laptop".into(),
        sources: vec![StoredSource {
            root: "docs".into(),
            root_path: "/home/household/docs".into(),
            id: "src_1".into(),
            name: "laptop docs".into(),
            kind: "file".into(),
            token: "tok_secret_value".into(),
        }],
    };
    state.save(&state_file).expect("state saves");
    let shown = format!("{state:?}");
    assert!(
        !shown.contains("tok_secret_value"),
        "the token does not appear in debug output"
    );
    assert!(
        shown.contains("<redacted>"),
        "the token is redacted in debug output"
    );
    assert!(
        shown.contains("root: \"docs\""),
        "the root stays on the record"
    );
    assert!(
        shown.contains("root_path: \"/home/household/docs\""),
        "the root path stays on the record"
    );

    let loaded = RinnsalState::load(&state_file)
        .expect("state loads")
        .expect("state exists");
    assert_eq!(loaded, state);
    assert_eq!(loaded.source_for_root("docs").unwrap().root, "docs");
    assert_eq!(
        loaded.source_for_root("docs").unwrap().root_path,
        "/home/household/docs"
    );
    assert!(loaded.source_for_root("other").is_none());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = std::fs::metadata(&state_file)
            .expect("state metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600, "state file is only readable by the owner");
        let dir_mode = std::fs::metadata(state_file.parent().unwrap())
            .expect("state dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "state dir is only accessible by the owner");
    }

    assert!(RinnsalState::load(&dir.path().join("missing.json"))
        .expect("missing state is none")
        .is_none());
}
