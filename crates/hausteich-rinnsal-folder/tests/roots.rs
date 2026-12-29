//! TC-41: the root check. A root may be home, must not be `/` or a parent of
//! home, and a symlink root is followed unless its target is `/` or a parent
//! of home. REQ-41.

mod common;

use common::Fixture;
use hausteich_rinnsal_folder::files::{resolve_root, RootError};

fn names(error: &RootError) -> String {
    error.to_string()
}

// TC-41: a root may be the home directory, and a child of home is a root.
#[test]
fn tc_41_home_and_a_directory_below_it_are_roots() {
    let fixture = Fixture::new();
    let home = fixture.home();

    let resolved = resolve_root(&home, &home).expect("home may be a root");
    assert_eq!(
        resolved,
        std::fs::canonicalize(&home).expect("canonical home")
    );

    let docs = home.join("docs");
    std::fs::create_dir_all(&docs).expect("docs");
    let resolved = resolve_root(&docs, &home).expect("a directory below home is a root");
    assert_eq!(
        resolved,
        std::fs::canonicalize(&docs).expect("canonical docs")
    );
}

// TC-41: `/` is refused, and so is every parent of home.
#[test]
fn tc_41_a_root_of_slash_or_a_parent_of_home_is_refused() {
    let fixture = Fixture::new();
    let home = fixture.home();
    let error = resolve_root(std::path::Path::new("/"), &home).expect_err("/ is refused");
    assert!(
        names(&error).contains("refused"),
        "names the refusal: {error}"
    );

    let mut parent = home.as_path();
    let mut checked = 0usize;
    while let Some(next) = parent.parent() {
        if next.as_os_str().is_empty() {
            break;
        }
        let error =
            resolve_root(next, &home).expect_err("a parent of home must be refused as a root");
        // `/` names itself; every other parent names the rule.
        assert!(
            names(&error).contains("parent of the home directory")
                || (next == std::path::Path::new("/") && names(&error).contains("a root of /")),
            "names the reason for {next:?}: {error}"
        );
        checked += 1;
        parent = next;
    }
    assert!(checked > 0, "home has at least one checked parent");
}

// TC-41: a symlink root is followed; the root is its target.
#[test]
fn tc_41_a_symlink_root_is_followed() {
    let fixture = Fixture::new();
    let home = fixture.home();
    let docs = home.join("docs");
    std::fs::create_dir_all(&docs).expect("docs");
    let link = fixture.root().join("docs-link");
    std::os::unix::fs::symlink(&docs, &link).expect("symlink root");

    let resolved = resolve_root(&link, &home).expect("a symlink root is followed");
    assert_eq!(
        resolved,
        std::fs::canonicalize(&docs).expect("canonical target")
    );
}

// TC-41: a symlink root whose target is `/` or a parent of home is refused.
#[test]
fn tc_41_a_symlink_root_to_slash_or_a_parent_of_home_is_refused() {
    let fixture = Fixture::new();
    let home = fixture.home();
    let to_root = fixture.root().join("root-link");
    std::os::unix::fs::symlink("/", &to_root).expect("symlink to /");
    let error = resolve_root(&to_root, &home).expect_err("a link to / is refused");
    assert!(
        names(&error).contains("refused"),
        "names the refusal: {error}"
    );

    let parent = home.parent().expect("home has a parent");
    let to_parent = fixture.root().join("parent-link");
    std::os::unix::fs::symlink(parent, &to_parent).expect("symlink to parent");
    let error = resolve_root(&to_parent, &home).expect_err("a link to a parent of home is refused");
    assert!(
        names(&error).contains("parent of the home directory"),
        "names the reason: {error}"
    );
}

// TC-41: a root that does not exist, or that is a file, is refused before any
// walk.
#[test]
fn tc_41_a_missing_root_or_a_file_root_is_refused() {
    let fixture = Fixture::new();
    let home = fixture.home();
    let missing = home.join("absent");
    let error = resolve_root(&missing, &home).expect_err("a missing root is refused");
    assert!(names(&error).contains("does not exist"), "{error}");

    let file = home.join("report.txt");
    std::fs::write(&file, "synthetic").expect("file");
    let error = resolve_root(&file, &home).expect_err("a file root is refused");
    assert!(names(&error).contains("not a directory"), "{error}");
}
