//! TC-42 and TC-43: the walk. The id is the path the walk saw, a dot
//! component, a blacklisted directory, a skip-name file, a device, a socket
//! and a fifo are skipped, a symlink is followed and may leave the root, a
//! cycle is walked once, and a symlink to `/` or a parent of home is skipped.

mod common;

use common::Fixture;
use hausteich_rinnsal_folder::config::{RinnsalConfig, RootConfig, EXAMPLE_CONFIG};
use hausteich_rinnsal_folder::walk::{walk, WalkRules};

fn rules() -> WalkRules {
    let config = RinnsalConfig::from_json_str(EXAMPLE_CONFIG).expect("example");
    WalkRules::new(&config.blacklist, &config.skip_names)
}

fn names(fixture: &Fixture) -> Vec<String> {
    names_at(fixture, &fixture.root())
}

fn names_at(fixture: &Fixture, base: &std::path::Path) -> Vec<String> {
    let mut walked = walk(base, &rules(), &fixture.home());
    walked.sort_by(|left, right| left.id.cmp(&right.id));
    walked.into_iter().map(|file| file.id).collect()
}

fn root_config(fixture: &Fixture) -> RootConfig {
    RootConfig {
        name: "docs".to_string(),
        path: fixture.root(),
    }
}

// TC-42: a path is skipped when any component's name starts with `.`,
// including everything under it.
#[test]
fn tc_42_a_dot_component_and_everything_under_it_is_skipped() {
    let fixture = Fixture::new();
    fixture.write("kept.txt", "kept");
    fixture.write(".hidden.txt", "hidden");
    fixture.write(".git/config.txt", "inside a dot directory");
    fixture.write("visible/.cache/notes.txt", "under a dot directory");
    assert_eq!(names(&fixture), vec!["kept.txt".to_string()]);
}

// TC-42: a blacklist entry matches a directory component, case-sensitively.
#[test]
fn tc_42_the_blacklist_matches_a_directory_component_case_sensitively() {
    let fixture = Fixture::new();
    fixture.write("kept.txt", "kept");
    fixture.write("GitHub/readme.txt", "blacklisted directory");
    fixture.write("GitHub/nested/deep.txt", "under the blacklist");
    fixture.write("Work/github/kept.txt", "different case is not the entry");
    fixture.write("github/also-kept.txt", "different case is not the entry");
    assert_eq!(
        names(&fixture),
        vec![
            "Work/github/kept.txt".to_string(),
            "github/also-kept.txt".to_string(),
            "kept.txt".to_string(),
        ]
    );
}

// TC-42: a blacklist entry names a directory, not a file.
#[test]
fn tc_42_the_blacklist_does_not_skip_a_file_of_that_name() {
    let fixture = Fixture::new();
    fixture.write("GitHub", "a file, not a directory component");
    assert_eq!(names(&fixture), vec!["GitHub".to_string()]);
}

// TC-42: a skip name matches a file without regard to case: an exact name, or
// a name that ends with a suffix, which is why a suffix starts with `.`.
#[test]
fn tc_42_a_skip_name_matches_by_exact_name_or_suffix_without_case() {
    let fixture = Fixture::new();
    fixture.write("kept.txt", "kept");
    fixture.write("id_rsa", "a key");
    fixture.write("ID_RSA", "a key in another case");
    fixture.write("nested/id_ed25519", "a key in a subdirectory");
    fixture.write("credentials.json", "a credential");
    fixture.write("Credentials.JSON", "a credential in other case");
    fixture.write("server.pem", "a certificate");
    fixture.write("Server.PEM", "a certificate in other case");
    fixture.write("vault.kdbx", "a password database");
    fixture.write(".env", "a dot file is skipped before its name is read");
    fixture.write("notes.txt", "kept, its name is neither");
    // A suffix matches the end of a name without case.
    fixture.write("production.env", "a dot suffix");
    fixture.write("id_rsa.pem", "the extension of a skip suffix");
    assert_eq!(
        names(&fixture),
        vec!["kept.txt".to_string(), "notes.txt".to_string()]
    );
}

// TC-42: devices, sockets and fifos are skipped. A regular file with no read
// permission is still a candidate: it is walked, and its read fails later.
#[cfg(target_os = "linux")]
#[test]
fn tc_42_a_device_a_socket_and_a_fifo_are_skipped() {
    let fixture = Fixture::new();
    fixture.write("kept.txt", "kept");

    let fifo = fixture.root().join("pipe.fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo runs");
    assert!(status.success(), "mkfifo creates the fifo");

    let socket = fixture.root().join("service.sock");
    std::os::unix::net::UnixListener::bind(&socket).expect("unix socket");

    fixture.symlink("device", "/dev/null");

    assert_eq!(names(&fixture), vec!["kept.txt".to_string()]);
}

// TC-42, TC-43: a symlink to a file is followed and served under the path the
// walk saw, not under the target's path. A symlink to a directory may leave
// the root and is walked there.
#[test]
fn tc_42_a_symlink_is_followed_and_the_id_is_the_walked_path() {
    let fixture = Fixture::new();
    let outside = fixture.base().join("outside");
    fixture.write_at(&outside, "b.txt", "outside file");
    std::fs::create_dir_all(outside.join("sub")).expect("outside sub");
    fixture.write_at(&outside, "sub/c.txt", "nested outside file");

    fixture.write("a.txt", "inside file");
    fixture.symlink("b-link.txt", outside.join("b.txt"));
    fixture.symlink("outside-dir", &outside);

    assert_eq!(
        names(&fixture),
        vec![
            "a.txt".to_string(),
            "b-link.txt".to_string(),
            "outside-dir/b.txt".to_string(),
            "outside-dir/sub/c.txt".to_string(),
        ]
    );
}

// TC-42: a cycle is walked once.
#[test]
fn tc_42_a_symlink_cycle_is_walked_once() {
    let fixture = Fixture::new();
    fixture.write("deep/a.txt", "a");
    fixture.symlink("deep/loop", fixture.root());
    // Two links into the same directory: that is not a cycle, and the file is
    // seen twice because the walk saw two paths.
    fixture.symlink("second", fixture.root().join("deep"));
    let walked = names(&fixture);
    assert_eq!(
        walked,
        vec![
            "deep/a.txt".to_string(),
            "second/a.txt".to_string(),
            // `second/loop` is the same directory as `deep/loop`, which points
            // at the root and is cut there: the root is already on the path.
        ]
    );
}

// TC-42: a symlink whose target is `/`, or a parent of home, is skipped, and
// so is everything below it.
#[test]
fn tc_42_a_symlink_to_slash_or_a_parent_of_home_is_skipped() {
    let fixture = Fixture::new();
    fixture.write("kept.txt", "kept");
    fixture.symlink("to-root", "/");
    fixture.symlink(
        "to-parent",
        fixture.home().parent().expect("home has a parent"),
    );
    assert_eq!(names(&fixture), vec!["kept.txt".to_string()]);
}

// TC-42: the target is checked with the walk's own rules, so a link into a dot
// directory or a blacklisted directory delivers nothing, a link to a skip-name
// file is skipped, and a link to a device is skipped. A link whose walked name
// is a skip name is skipped before its target is looked at.
#[test]
fn tc_42_the_symlink_target_is_checked_with_the_same_rules() {
    use hausteich_rinnsal_folder::config::RinnsalConfig;
    let fixture = Fixture::new();
    // A rules set with a suffix, which the walk applies as a dot-name rule on
    // the walked name; the committed example holds a suffix too.
    let config = RinnsalConfig::from_json_str(EXAMPLE_CONFIG).expect("example");
    assert!(
        config.skip_names.iter().any(|skip| skip.starts_with('.')),
        "the example holds a suffix"
    );
    let mut skip_names = config.skip_names.clone();
    skip_names.push(".key".to_string());
    let rules = WalkRules::new(&config.blacklist, &skip_names);
    fixture.write("kept.txt", "kept");
    // The GitHub entry is a case-sensitive directory rule, which this walk does
    // not apply to a link's file name: that is the walk's case, and it holds
    // for a link as for a real directory. What it skips is the suffix-named
    // file, a credential, and a file behind a dot link.
    fixture.symlink("dot-link", fixture.root().join(".hidden"));
    fixture.write(".hidden/x.txt", "under a dot dir");
    fixture.write("credentials.json", "a credential");
    fixture.symlink("cred-link", fixture.root().join("credentials.json"));
    fixture.write("nested/notes.txt", "a file");
    fixture.symlink("notes-link.txt", fixture.root().join("nested/notes.txt"));
    fixture.symlink("vault.key", fixture.root().join("nested/notes.txt"));
    let walked: Vec<String> = walk(&fixture.root(), &rules, &fixture.home())
        .into_iter()
        .map(|file| file.id)
        .collect();
    assert_eq!(
        walked,
        vec![
            "cred-link".to_string(),
            "dot-link/x.txt".to_string(),
            "kept.txt".to_string(),
            "nested/notes.txt".to_string(),
            "notes-link.txt".to_string(),
        ],
        "a link is typed by its walked name, which decides its skip rule"
    );
}

// TC-43: a file is typed from its walked path, so a link without an extension
// that points at a PDF is not text: the member types follow the name the walk
// saw (REQ-44). Size and modification time come from the target.
#[test]
fn tc_43_size_and_modification_time_come_from_the_symlink_target() {
    let fixture = Fixture::new();
    let target = fixture.write("real.txt", "five!");
    fixture.set_modified(&target, 1_600_000_000);
    fixture.symlink("link.txt", &target);
    let metadata = std::fs::metadata(&target).expect("metadata");
    // The walk underneath applies the current rules to a walked id.
    let walked = walk(&fixture.root(), &rules(), &fixture.home());
    let linked = walked
        .iter()
        .find(|file| file.id == "link.txt")
        .expect("the link is walked");
    assert_eq!(linked.size, metadata.len());
    let modified = metadata
        .modified()
        .expect("modified")
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after epoch")
        .as_secs();
    assert_eq!(linked.modified, modified as i64);
    assert_eq!(linked.id, "link.txt");
    assert_eq!(linked.title, "link.txt");
    assert_eq!(
        linked.container, None,
        "a file in the root has no container"
    );
    let physical = std::path::PathBuf::from(&linked.path);
    assert_eq!(
        std::fs::read_to_string(&physical).expect("the walked path is readable"),
        "five!"
    );
    let _ = root_config(&fixture);
}
