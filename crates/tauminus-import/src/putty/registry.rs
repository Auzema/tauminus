// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! PuTTY's sessions straight from the current user's registry. Read only:
//! nothing here writes or changes a key.

#![expect(unsafe_code, reason = "the registry API has no safe wrapper here")]

use std::collections::HashMap;

use tauminus_app::ports::ConfigHost;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};

use super::{LOCAL_FIELDS, MAX_SESSIONS, Value, session, unescape};

/// PuTTY's and KiTTY's session keys under the current user.
pub const PUTTY: &str = r"Software\SimonTatham\PuTTY\Sessions";
pub const KITTY: &str = r"Software\9bis.com\KiTTY\Sessions";

/// Name and value buffers: key and value names are at most 255
/// characters, and PuTTY's values far shorter than 8 KiB.
const NAME: usize = 256;
const NAME_LEN: u32 = 256;
const DATA: usize = 8192;
const DATA_LEN: u32 = 8192;

/// An open key, closed when dropped.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle came from RegOpenKeyExW and is closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open(parent: HKEY, path: &str) -> std::io::Result<Option<Key>> {
    let path = wide(path);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: `path` is NUL-terminated and outlives the call; `key` is a
    // valid out pointer.
    let status = unsafe { RegOpenKeyExW(parent, path.as_ptr(), 0, KEY_READ, &raw mut key) };
    match status {
        ERROR_SUCCESS => Ok(Some(Key(key))),
        ERROR_FILE_NOT_FOUND => Ok(None),
        status => Err(std::io::Error::from_raw_os_error(status.cast_signed())),
    }
}

/// The sessions under `HKCU\<path>`; none when the key does not exist.
/// O(s·v) for s sessions of v values.
///
/// # Errors
/// The registry refusing to open or list the key.
pub fn read_registry(path: &str) -> std::io::Result<Vec<ConfigHost>> {
    Ok(read_registries(&[path], MAX_SESSIONS)?.0)
}

/// Reads at most `limit` source entries across the stores, in order.
/// Returns 1 when a further entry exists. Its values and the rest of the
/// store are left unread, so the omission count is a lower bound.
///
/// # Errors
/// The registry refusing to open or enumerate a key.
pub fn read_registries(paths: &[&str], limit: usize) -> std::io::Result<(Vec<ConfigHost>, usize)> {
    let mut remaining = limit.min(MAX_SESSIONS);
    let mut hosts = Vec::new();
    for path in paths {
        let Some(root) = open(HKEY_CURRENT_USER, path)? else {
            continue;
        };
        let last = u32::try_from(remaining).unwrap_or(u32::MAX);
        for index in 0..=last {
            // Key names are at most 255 characters.
            let mut name = [0u16; NAME];
            let mut len = NAME_LEN;
            // SAFETY: `name` holds `len` characters; the other pointers may be
            // null, as the API allows.
            let status = unsafe {
                RegEnumKeyExW(
                    root.0,
                    index,
                    name.as_mut_ptr(),
                    &raw mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status != ERROR_SUCCESS {
                return Err(std::io::Error::from_raw_os_error(status.cast_signed()));
            }
            if index == last {
                return Ok((hosts, 1));
            }
            remaining -= 1;
            let escaped = String::from_utf16_lossy(&name[..len as usize]);
            let name = unescape(&escaped);
            if name == "Default Settings" {
                continue;
            }
            let Some(key) = open(root.0, &escaped)? else {
                continue;
            };
            let values = LOCAL_FIELDS
                .iter()
                .filter_map(|&field| read_value(&key, field).map(|value| (field.to_owned(), value)))
                .collect::<HashMap<_, _>>();
            if let Some(mut host) = session(&name, &values) {
                host.proxy_password_omitted = has_proxy_password(&key);
                hosts.push(host);
            }
        }
    }
    Ok((hosts, 0))
}

/// PuTTY writes a NUL-terminated UTF-16 string, including a single NUL for an empty setting.
/// A null data buffer asks Windows only for the type and stored size.
fn has_proxy_password(key: &Key) -> bool {
    let name = wide("ProxyPassword");
    let mut kind = 0;
    let mut len = 0;
    // SAFETY: key is open, name is NUL-terminated, and both outputs are writable.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            std::ptr::null(),
            &raw mut kind,
            std::ptr::null_mut(),
            &raw mut len,
        )
    };
    status == ERROR_SUCCESS && matches!(kind, REG_SZ | REG_EXPAND_SZ) && len > 2
}

/// Reads only a setting the SSH importer uses, with the same 8 KiB bound as a saved value.
fn read_value(key: &Key, field: &str) -> Option<Value> {
    let name = wide(field);
    let mut data = vec![0u8; DATA];
    let mut len = DATA_LEN;
    let mut kind = 0;
    // SAFETY: key is open, name is NUL-terminated, and data is writable for len bytes.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            std::ptr::null(),
            &raw mut kind,
            data.as_mut_ptr(),
            &raw mut len,
        )
    };
    match status {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND => return None,
        // ERROR_MORE_DATA leaves the buffer undefined. An unreadable setting still
        // counts as a supplied port and must reach the session's validation.
        _ => return Some(Value::Unreadable),
    }
    let data = &data[..len as usize];
    Some(match kind {
        REG_DWORD => data.try_into().map_or(Value::Unreadable, |bytes| {
            Value::Number(u32::from_le_bytes(bytes))
        }),
        REG_SZ | REG_EXPAND_SZ => {
            let units: Vec<_> = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| u16::from_le_bytes(*bytes))
                .take_while(|&unit| unit != 0)
                .collect();
            Value::Text(String::from_utf16_lossy(&units))
        }
        _ => Value::Unreadable,
    })
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Registry::{
        KEY_WRITE, REG_OPTION_NON_VOLATILE, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
    };

    use super::*;

    /// Writes a session under a key of this test's own, never PuTTY's.
    fn write(path: &str, name: &str, strings: &[(&str, &str)], numbers: &[(&str, u32)]) {
        let full = wide(&format!(r"{path}\{name}"));
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated path and out pointer.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                full.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &raw mut key,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        let key = Key(key);
        for (name, value) in strings {
            let name = wide(name);
            let value = wide(value);
            // SAFETY: the data pointer and length describe `value`.
            unsafe {
                RegSetValueExW(
                    key.0,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    value.as_ptr().cast(),
                    u32::try_from(value.len() * 2).unwrap(),
                )
            };
        }
        for (name, value) in numbers {
            let name = wide(name);
            let bytes = value.to_le_bytes();
            // SAFETY: four bytes of a DWORD.
            unsafe { RegSetValueExW(key.0, name.as_ptr(), 0, REG_DWORD, bytes.as_ptr(), 4) };
        }
    }

    #[test]
    fn local_registry_proxy_password_uses_only_the_configured_string_size() {
        const MARKER: &str = "synthetic-registry-field-canary";
        let root = format!(r"Software\Tauminus-proxy-field-test-{}", std::process::id());
        let primary = format!(r"{root}\PuTTY\Sessions");
        let kitty = format!(r"{root}\KiTTY\Sessions");
        let long = MARKER.repeat(DATA);
        for path in [&primary, &kitty] {
            write(
                path,
                "used",
                &[("HostName", "db.example"), ("ProxyPassword", &long)],
                &[],
            );
            write(
                path,
                "empty",
                &[("HostName", "empty.example"), ("ProxyPassword", "")],
                &[],
            );
            write(path, "absent", &[("HostName", "plain.example")], &[]);
        }
        let (rows, omitted) = read_registries(&[&primary, &kitty], MAX_SESSIONS).unwrap();
        // SAFETY: deletes only the synthetic test subtree created above.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&root).as_ptr()) };
        assert_eq!(omitted, 0);
        assert_eq!(rows.len(), 6);
        assert_eq!(
            rows.iter().filter(|row| row.proxy_password_omitted).count(),
            2
        );
        for row in &rows {
            assert_eq!(row.proxy_password_omitted, row.alias == "used");
            assert!(!row.key_omitted);
        }
        assert!(!format!("{rows:?}").contains(MARKER));
    }

    #[test]
    fn sessions_in_the_registry_read_as_putty_wrote_them() {
        let path = format!(r"Software\Tauminus-test-{}\Sessions", std::process::id());
        write(
            &path,
            "prod%20db",
            &[
                ("HostName", "10.0.0.5"),
                ("UserName", "deploy"),
                ("Protocol", "ssh"),
                ("ProxyHost", "bastion"),
            ],
            &[("PortNumber", 2222), ("ProxyMethod", 6), ("ProxyPort", 22)],
        );
        write(&path, "Default%20Settings", &[("HostName", "x")], &[]);
        let oversized = "x".repeat(4096);
        for field in ["PortNumber", "ProxyPort"] {
            write(
                &path,
                field,
                &[
                    ("HostName", "db.example"),
                    ("ProxyHost", "bastion"),
                    (field, &oversized),
                ],
                &[("ProxyMethod", 6)],
            );
        }
        write(
            &path,
            "defaults",
            &[("HostName", "db.example"), ("ProxyHost", "bastion")],
            &[("ProxyMethod", 6)],
        );
        write(
            &path,
            "direct",
            &[("HostName", "db.example"), ("ProxyPort", &oversized)],
            &[],
        );
        let hosts = read_registry(&path).unwrap();
        let limited = read_registries(&[&path], 0).unwrap();
        let parent = wide(&path[..path.rfind('\\').unwrap()]);
        // SAFETY: deletes this test's own key tree.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, parent.as_ptr()) };
        assert_eq!(hosts.len(), 5, "{hosts:?}");
        assert_eq!(limited.0, Vec::<ConfigHost>::new());
        assert_eq!(limited.1, 1, "at least one source entry was left unread");
        let row = |alias: &str| hosts.iter().find(|host| host.alias == alias).unwrap();
        let prod = row("prod db");
        assert_eq!(prod.problem, None);
        assert_eq!(prod.hostname, "10.0.0.5");
        assert_eq!(prod.port, Some(2222));
        assert_eq!(prod.user.as_deref(), Some("deploy"));
        assert_eq!(prod.proxy_jump.as_deref(), Some("bastion"));
        let defaults = row("defaults");
        assert_eq!(defaults.problem, None);
        assert_eq!(defaults.port, None);
        assert_eq!(defaults.proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(row("direct").problem, None);
        assert_eq!(row("direct").proxy_jump, None);
        for field in ["PortNumber", "ProxyPort"] {
            assert_eq!(
                row(field).problem,
                Some(format!("{field} is not a valid port"))
            );
        }
        assert_eq!(
            read_registry(r"Software\Tauminus-test-none\Sessions").unwrap(),
            Vec::<ConfigHost>::new()
        );
    }
}
