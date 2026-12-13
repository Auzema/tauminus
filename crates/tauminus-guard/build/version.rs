// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The version strings build.rs stamps into the Windows helper; shared with
// tests/version_info.rs.

/// The `version` of `[workspace.package]`, read as the release workflow
/// reads it.
pub(crate) fn workspace_version(text: &str) -> Option<String> {
    let mut section = "";
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
        } else if section == "[workspace.package]"
            && let Some(value) = line.strip_prefix("version = \"")
        {
            return value.strip_suffix('"').map(str::to_owned);
        }
    }
    None
}

/// A version as it goes in a resource string: semver characters only.
pub(crate) fn checked(version: &str) -> &str {
    assert!(
        version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')),
        "unexpected characters in version {version}"
    );
    version
}

/// `1.2.3-rc.1` as the four numbers of a fixed version field: `1,2,3,0`.
pub(crate) fn numbers(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts: Vec<u16> = core
        .split('.')
        .map(|part| part.parse().expect("a numeric version part"))
        .collect();
    parts.resize(4, 0);
    parts
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
