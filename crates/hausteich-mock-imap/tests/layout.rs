//! Where the shared mailbox mock is used, and where the other stand-ins stay.

#[test]
fn the_imap_tests_and_the_acceptance_suite_use_this_mock() {
    let imap = include_str!("../../hausteich-rinnsal-imap/tests/imap_fetch.rs");
    let acceptance = include_str!("../../hausteich-acceptance/tests/first_cut.rs");
    let imap_common = include_str!("../../hausteich-rinnsal-imap/tests/common/mod.rs");
    let acceptance_lib = include_str!("../../hausteich-acceptance/src/lib.rs");
    assert!(
        imap.contains("use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};"),
        "the IMAP tests must construct this crate's mock"
    );
    assert!(
        acceptance.contains("use hausteich_mock_imap::{MockImapServer, MockMailbox, MockMessage};"),
        "the acceptance suite must construct this crate's mock"
    );
    assert!(
        !acceptance.contains("hausteich_acceptance::mock_imap"),
        "the acceptance suite must not keep a second mailbox mock"
    );
    assert!(
        !imap_common.contains("struct MockImapServer"),
        "the IMAP tests must not keep their own mailbox mock"
    );
    assert!(
        !acceptance_lib.contains("pub mod mock_imap"),
        "the acceptance library must not keep its own mailbox mock"
    );
}

#[test]
fn this_crate_does_not_depend_on_the_pond_or_a_rinnsal() {
    let manifest = include_str!("../Cargo.toml");
    for name in [
        "hausteich-server",
        "hausteich-client",
        "hausteich-rinnsal",
        "hausteich-acceptance",
        "ragite",
    ] {
        assert!(
            !manifest.contains(name),
            "{name} must not be a dependency of the mailbox mock"
        );
    }
}

#[test]
fn the_imap_crate_does_not_depend_on_the_acceptance_crate() {
    let manifest = include_str!("../../hausteich-rinnsal-imap/Cargo.toml");
    assert!(
        !manifest.contains("hausteich-acceptance"),
        "the IMAP crate must not depend on the acceptance crate"
    );
}

#[test]
fn the_acceptance_library_does_not_depend_on_the_server() {
    let manifest = include_str!("../../hausteich-acceptance/Cargo.toml");
    let dependencies = manifest
        .split_once("[dependencies]")
        .expect("dependencies section")
        .1;
    let dependencies = dependencies
        .split_once("[dev-dependencies]")
        .map(|(section, _)| section)
        .unwrap_or(dependencies);
    assert!(
        !dependencies.contains("hausteich-server"),
        "the acceptance library dependencies must not include the server"
    );
}

#[test]
fn the_paperless_stand_in_the_docling_stand_in_and_the_folder_fixture_stay() {
    let acceptance_lib = include_str!("../../hausteich-acceptance/src/lib.rs");
    let paperless = include_str!("../../hausteich-acceptance/src/mock_paperless.rs");
    let docling = include_str!("../../hausteich-rinnsal-imap/tests/common/mod.rs");
    let folder = include_str!("../../hausteich-rinnsal-folder/tests/common/mod.rs");
    assert!(acceptance_lib.contains("pub mod mock_paperless"));
    assert!(paperless.contains("struct MockPaperless"));
    assert!(docling.contains("struct MockDocling"));
    assert!(folder.contains("struct Fixture"));
}
