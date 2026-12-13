// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The version strings `build.rs` stamps into the Windows helper, which
//! the signing service checks against the release's version.

#[path = "../build/version.rs"]
mod version;

use version::{checked, numbers, workspace_version};

#[test]
fn reads_the_workspace_package_version_and_no_other() {
    let text = "[workspace]\nmembers = [\"crates/*\"]\n\n\
                [workspace.package]\nedition = \"2024\"\nversion = \"0.4.2\"\n\n\
                [workspace.dependencies]\nversion = \"9.9.9\"\n";
    assert_eq!(workspace_version(text).as_deref(), Some("0.4.2"));
    assert_eq!(
        workspace_version("[package]\nversion = \"1.0.0\"\n"),
        None,
        "a crate's own version is not the release's"
    );
}

#[test]
fn reads_this_workspace() {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml")).unwrap();
    let version = workspace_version(&text).unwrap();
    assert_eq!(checked(&version), version);
    assert_eq!(numbers(&version).split(',').count(), 4);
}

#[test]
fn fixed_fields_take_the_numeric_core() {
    assert_eq!(numbers("0.1.0"), "0,1,0,0");
    assert_eq!(numbers("1.20.3-rc.1"), "1,20,3,0");
    assert_eq!(numbers("2.0.0+build.7"), "2,0,0,0");
}

#[test]
#[should_panic(expected = "unexpected characters")]
fn refuses_a_version_that_could_break_the_resource() {
    checked("1.0.0\" VALUE \"X");
}
