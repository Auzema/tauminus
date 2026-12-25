// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sessions this app keeps on saved hosts (ADR 0053), one file each, so
//! writing one down never touches another.

use std::io;
use std::path::PathBuf;

use tauminus_app::held_host::{HostSession, HostSessionStore};

/// A record is a few hundred bytes.
const MOST: u64 = 64 * 1024;
/// The hosts the helper was seen on. No session has this name.
const HELPED: &str = "helped";

/// The files `<id>.json` in one folder.
#[derive(Debug)]
pub struct HostSessionFiles {
    folder: PathBuf,
}

impl HostSessionFiles {
    /// `folder` is made with the first file.
    #[must_use]
    pub const fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    /// Ids come from this app, and from its own files. One that is no plain
    /// word names no file.
    fn file(&self, id: &str) -> io::Result<PathBuf> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        Ok(self.folder.join(format!("{id}.json")))
    }
}

impl HostSessionStore for HostSessionFiles {
    fn load(&self) -> io::Result<Vec<HostSession>> {
        let entries = match std::fs::read_dir(&self.folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let mut found = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            // One that cannot be read must not hide the others.
            let read = || -> io::Result<HostSession> {
                let bytes = crate::read_with_limit(&path, true, MOST).map_err(io::Error::other)?;
                let bytes = bytes.ok_or(io::ErrorKind::NotFound)?;
                Ok(serde_json::from_slice(&bytes)?)
            };
            match read() {
                Ok(session) if self.file(&session.id).is_ok_and(|file| file == path) => {
                    found.push(session);
                }
                Ok(_) => tracing::warn!(path = %path.display(), "a session's record is misnamed"),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "a session's record is unreadable");
                }
            }
        }
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    fn save(&self, session: &HostSession) -> io::Result<()> {
        let file = self.file(&session.id)?;
        std::fs::create_dir_all(&self.folder)?;
        let bytes = serde_json::to_vec(session)?;
        let temp = format!("{}.new", session.id);
        crate::write_atomic(&file, &bytes, &temp).map_err(io::Error::other)
    }

    fn remove(&self, id: &str) -> io::Result<()> {
        match std::fs::remove_file(self.file(id)?) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        }
    }

    fn helped(&self) -> Vec<String> {
        let read = crate::read_with_limit(&self.folder.join(HELPED), true, MOST).ok();
        read.flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn set_helped(&self, hosts: &[String]) -> io::Result<()> {
        std::fs::create_dir_all(&self.folder)?;
        let bytes = serde_json::to_vec(hosts)?;
        crate::write_atomic(&self.folder.join(HELPED), &bytes, "helped.new")
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new folder, gone with the test.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let name = format!("tauminus-hosts-{name}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session(id: &str) -> HostSession {
        HostSession {
            id: id.into(),
            host: "web".into(),
            identity: None,
            user: "me".into(),
            address: "web.example".into(),
            port: 22,
            socket: None,
            helper: Some("0.0.6".into()),
            note: tauminus_app::ports::HeldNote::default(),
            ending: false,
        }
    }

    #[test]
    fn sessions_are_found_again_and_a_broken_file_hides_none() {
        let dir = Dir::new("found");
        let folder = dir.0.join("hosts");
        let files = HostSessionFiles::new(folder.clone());
        assert_eq!(files.load().unwrap(), []);
        files.remove("a1").unwrap();

        files.save(&session("b2")).unwrap();
        let mut a = session("a1");
        files.save(&a).unwrap();
        a.ending = true;
        a.socket = Some("/home/me/.tauminus/hold/a1.sock".into());
        files.save(&a).unwrap();
        std::fs::write(folder.join("c3.json"), b"{ half").unwrap();
        std::fs::write(folder.join("d4.json"), serde_json::to_vec(&a).unwrap()).unwrap();
        std::fs::write(folder.join("e5.new"), b"").unwrap();
        // What an older app wrote says less.
        let old = r#"{"id":"f6","host":"web","user":"me","address":"web.example","port":22}"#;
        std::fs::write(folder.join("f6.json"), old).unwrap();
        let f6 = HostSession {
            helper: None,
            ..session("f6")
        };

        let files = HostSessionFiles::new(folder);
        assert_eq!(files.load().unwrap(), [a, session("b2"), f6.clone()]);
        files.remove("a1").unwrap();
        assert_eq!(files.helped(), [] as [&str; 0]);
        files.set_helped(&["web".into(), "db".into()]).unwrap();
        assert_eq!(files.helped(), ["web", "db"]);
        assert_eq!(files.load().unwrap(), [session("b2"), f6]);
    }

    #[test]
    fn an_id_names_no_other_file() {
        let dir = Dir::new("names");
        let files = HostSessionFiles::new(dir.0.join("hosts"));
        for id in ["", "../key", "a/b", "a.b"] {
            assert!(files.save(&session(id)).is_err(), "{id}");
            assert!(files.remove(id).is_err(), "{id}");
        }
    }
}
