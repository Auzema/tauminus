// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether a Windows path on This computer reaches a network share through
//! a link, found without opening anything on that share.
//!
//! A path's text alone does not tell. A local folder such as `C:\repo\link`
//! can be a symbolic link to `\\server\share`, and an open that follows it
//! (`fs::canonicalize`, or `CreateFile` without
//! `FILE_FLAG_OPEN_REPARSE_POINT`) contacts the server and can send the
//! user's Windows credentials. So the path is walked one name at a time,
//! reading each link without following it, and every link target is
//! resolved one hop at a time. The walk stops at the first target that
//! names a share, before anything below it is touched.
//!
//! A link target is resolved as Windows resolves it: a relative target is
//! joined to the folder holding the link, then `.` and `..` are removed by
//! their text before any name is looked up. `nothing\..\evil` is `evil`,
//! even when `nothing` does not exist or is itself a link.
//!
//! Every name is read in the verbatim `\\?\` form, which Windows takes as
//! written: a plain path would lose a trailing dot or space (`foo.` read as
//! `foo`), while the link the kernel follows keeps it.
//!
//! The walk is also the open. The reader on Windows opens every name
//! relative to the handle of the folder it read before, never following a
//! link (`OBJ_DONT_REPARSE` and `FILE_OPEN_REPARSE_POINT`), reads each link
//! from its own open handle, and hands back the handle the walk ended on.
//! Nothing is opened again by name, so a folder swapped for a link to a
//! share after the walk read it changes nothing: the walk holds the folder
//! it checked, not its name.
//!
//! Not covered: a drive letter mapped to a share (`net use Z:`) or a
//! `subst` drive over one reads as a local drive here, as it does to every
//! path check, because a root is opened by its name. So is a caller that
//! later opens the resolved path again by name instead of through handles.
//!
//! Wherever the walk and the kernel could read a name differently, the walk
//! refuses: a name it cannot find is an error, not "no share" (the open that
//! follows would follow links where the walk could not), a target that is
//! not valid Unicode is an error, and so is a name with `:` (an alternate
//! data stream) or an absolute target with `.` or `..`, which no link
//! `mklink` makes stores and the object manager would not remove by text.
//!
//! The walk itself is plain text over [`Links`], so it is tested on every
//! system with a table of links, and so is [`reparse_target`], which reads
//! a link's stored target; only the reader in `local_fs` touches a disk.

use std::collections::VecDeque;
use std::io;

/// More links than this in one path is refused, as Windows refuses a loop.
const MAX_HOPS: usize = 63;

/// What the walk reads from the disk.
pub trait Links {
    /// The target of the entry `names` below `root`, a symbolic link or a
    /// junction, as stored (relative or absolute); `None` for anything else.
    /// [`joined`] spells the two as one verbatim path. Every shorter run of
    /// `names` was read before, and was not a link.
    ///
    /// # Errors
    /// What reading the entry fails with; `NotFound` ends the walk.
    fn target(&self, root: &str, names: &[String]) -> io::Result<Option<String>>;
}

/// Where a path leads once its links are followed.
#[derive(Debug, PartialEq, Eq)]
pub enum Place {
    /// A network share, or a place the walk cannot vouch for: refused.
    Network,
    /// A root such as `C:` or `\\?\Volume{…}` (or the share a project lies
    /// on) and the names below it, none of them a link.
    Local {
        /// The root, as [`joined`] takes it.
        root: String,
        /// The names below the root.
        names: Vec<String>,
    },
}

const SYMLINK_TAG: u32 = 0xA000_000C;
const MOUNT_POINT_TAG: u32 = 0xA000_0003;
const NAME_SURROGATE: u32 = 0x2000_0000;
const SYMLINK_FLAG_RELATIVE: u32 = 1;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

/// The target a reparse buffer (`FSCTL_GET_REPARSE_POINT`) stores, as the
/// kernel follows it: the substitute name of a symbolic link or a junction.
/// `None` for a reparse point that does not redirect a path, such as a
/// cloud-file placeholder.
///
/// # Errors
/// A buffer too short for what it claims, a name that is not valid
/// Unicode, another kind of link (a name surrogate the walk cannot read),
/// and an absolute symbolic link whose target is not an NT path: each may
/// lead the kernel somewhere the walk does not go.
pub fn reparse_target(buffer: &[u8]) -> io::Result<Option<String>> {
    let u16_at = |at: usize| {
        buffer
            .get(at..at + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
            .ok_or_else(|| invalid("a link's reparse data is cut short"))
    };
    let tag = buffer
        .get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| invalid("a link's reparse data is cut short"))?;
    // The header is 8 bytes; a symbolic link's names follow 12 more bytes
    // (four lengths and offsets, then its flags), a junction's 8.
    let (names_at, relative) = match tag {
        SYMLINK_TAG => {
            let flags = buffer
                .get(16..20)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .ok_or_else(|| invalid("a link's reparse data is cut short"))?;
            (20, flags & SYMLINK_FLAG_RELATIVE != 0)
        }
        MOUNT_POINT_TAG => (16, false),
        tag if tag & NAME_SURROGATE != 0 => {
            return Err(invalid("a link of a kind that cannot be checked"));
        }
        _ => return Ok(None),
    };
    let offset = u16_at(8)?;
    let length = u16_at(10)?;
    let start = names_at + offset;
    let (units, odd) = buffer
        .get(start..start + length)
        .ok_or_else(|| invalid("a link's reparse data is cut short"))?
        .as_chunks::<2>();
    if !odd.is_empty() {
        return Err(invalid("a link's reparse data is cut short"));
    }
    let wide: Vec<u16> = units.iter().copied().map(u16::from_le_bytes).collect();
    // Never read lossily: the walk would check a name other than the one
    // the kernel follows.
    let target =
        String::from_utf16(&wide).map_err(|_| invalid("a link target is not valid Unicode"))?;
    // An absolute target is an NT path, which starts at `\`; text such as
    // `foo` stored without the relative flag is not a name the walk reads
    // as the kernel does.
    if !relative && !target.starts_with('\\') {
        return Err(invalid("a link's absolute target is not an NT path"));
    }
    Ok(Some(target))
}

/// Where a Windows path starts.
#[derive(Debug, PartialEq)]
enum Start {
    /// A local root such as `C:` or `\\?\Volume{…}`, then its names.
    Local(String, Vec<String>),
    /// Names relative to the folder holding the link.
    Relative(Vec<String>),
    /// A share (`\\server\share`, `\\?\UNC\…`) or a device path that may
    /// reach one: refused.
    Network,
}

fn names(text: &str) -> Vec<String> {
    text.split('\\')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `.` and `..` removed by their text, as Windows reads a link target: `..`
/// drops the name before it and never climbs above the root.
fn collapse(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        match name.as_str() {
            "." => {}
            ".." => {
                out.pop();
            }
            _ => out.push(name),
        }
    }
    out
}

fn drive(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &text[2..];
        if rest.is_empty() || rest.starts_with('\\') {
            return Some((text[..2].to_owned(), rest));
        }
    }
    None
}

fn start(text: &str) -> Start {
    match place(text) {
        // `:` past the root names a stream, and `.` or `..` in an absolute
        // path is not removed by text in an NT path: either may lead the
        // kernel somewhere the walk does not go.
        Start::Local(_, names)
            if names
                .iter()
                .any(|n| n == "." || n == ".." || n.contains(':')) =>
        {
            Start::Network
        }
        Start::Relative(names) if names.iter().any(|n| n.contains(':')) => Start::Network,
        start => start,
    }
}

fn place(text: &str) -> Start {
    let text = text.replace('/', "\\");
    // `\\?\` and `\??\` are verbatim forms, `\\.\` the device namespace.
    let verbatim = ["\\\\?\\", "\\??\\", "\\\\.\\"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix));
    if let Some(rest) = verbatim {
        if let Some((root, names_text)) = drive(rest) {
            return Start::Local(root, names(names_text));
        }
        // A volume name is always a local disk.
        // `get` and not `[..7]`: byte 7 can fall inside a server name's
        // letter, as in `UNC\nhà-pc\share`.
        if rest
            .get(..7)
            .is_some_and(|v| v.eq_ignore_ascii_case("Volume{"))
        {
            let end = rest.find('\\').unwrap_or(rest.len());
            let root = format!("\\\\?\\{}", &rest[..end]);
            return Start::Local(root, names(&rest[end..]));
        }
        // `UNC\server\share`, `GLOBALROOT\Device\Mup\…` and other devices.
        return Start::Network;
    }
    if text.starts_with("\\\\") {
        return Start::Network;
    }
    if let Some((root, names_text)) = drive(&text) {
        return Start::Local(root, names(names_text));
    }
    // `\name` is rooted on the current drive in a link `mklink` made, but
    // the same text in a link written without its relative flag is an NT
    // path such as `\Device\Mup\server\share`. `read_link` cannot tell
    // them apart, so both are refused. So is `C:name`, relative to a drive's
    // current folder, which Windows does not resolve against the link.
    if text.starts_with('\\') || text.as_bytes().get(1) == Some(&b':') {
        return Start::Network;
    }
    Start::Relative(names(&text))
}

/// `\\server\share` or `\\?\UNC\server\share` as a root and the names below
/// it; `None` for any other device path.
fn share_root(text: &str) -> Option<(String, Vec<String>)> {
    let text = text.replace('/', "\\");
    let rest = match text.strip_prefix("\\\\?\\") {
        Some(verbatim) => verbatim
            .get(..4)
            .filter(|unc| unc.eq_ignore_ascii_case("UNC\\"))
            .map(|_| &verbatim[4..])?,
        None => text.strip_prefix("\\\\").filter(|rest| {
            !rest.starts_with('.') && !rest.starts_with('?') && !rest.starts_with('\\')
        })?,
    };
    let mut parts = names(rest).into_iter();
    let server = parts.next()?;
    let share = parts.next()?;
    Some((format!("\\\\?\\UNC\\{server}\\{share}"), parts.collect()))
}

/// `root` and `done` in the verbatim form, which Windows reads as written.
#[must_use]
pub fn joined(root: &str, done: &[String]) -> String {
    let root = if root.starts_with("\\\\?\\") {
        root.to_owned()
    } else {
        format!("\\\\?\\{root}")
    };
    if done.is_empty() {
        format!("{root}\\")
    } else {
        format!("{root}\\{}", done.join("\\"))
    }
}

/// Where `path`, an absolute Windows path, leads once its links are
/// followed: [`Place::Network`] when it is or lies below a network share.
///
/// # Errors
/// A relative `path`, a loop of links, or what reading an entry fails with,
/// `NotFound` for a name that does not exist included.
pub fn resolve(path: &str, links: &dyn Links) -> io::Result<Place> {
    match start(path) {
        Start::Local(root, names) => walk(root, Vec::new(), collapse(names), links),
        Start::Network => Ok(Place::Network),
        Start::Relative(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the folder is not an absolute path",
        )),
    }
}

/// Whether `path`, an absolute path on This computer, is or lies below a
/// network share once its links are followed, read through handles with
/// nothing followed, as a root's open reads it. For a check before
/// something that opens the path by name; that open can still meet a link
/// swapped in after the check, which only an open through the walk's own
/// handles rules out.
///
/// # Errors
/// As [`resolve`]. On systems other than Windows, `Unsupported`: there is
/// no Windows path on This computer to check.
pub fn reaches_network(path: &str) -> io::Result<bool> {
    #[cfg(windows)]
    {
        crate::local_fs::reaches_network(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a Windows path is only read on Windows",
        ))
    }
}

/// Where the names in `relative`, below `base`, lead, checked before
/// anything follows them: [`Place::Network`] when they reach a network
/// share that `base` is not on. `base` is a folder whose own links are
/// already resolved, such as a project root as its open resolved it, so
/// its names are not followed again. A `base` that is itself on a share,
/// which the user chose, may hold relative links; a link in it that names
/// a share is refused all the same.
///
/// # Errors
/// A relative `base`, a name in `relative` that is empty, `.`, `..` or holds
/// a separator or `:`, a loop of links, or what reading an entry fails with,
/// `NotFound` included.
pub fn resolve_below(base: &str, relative: &[String], links: &dyn Links) -> io::Result<Place> {
    if relative.iter().any(|name| {
        name.is_empty() || name == "." || name == ".." || name.contains(['\\', '/', ':'])
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a name below the folder is not one name",
        ));
    }
    let (root, done) = match start(base) {
        Start::Local(root, names) => (root, collapse(names)),
        Start::Network => match share_root(base) {
            Some((root, names)) => (root, collapse(names)),
            None => return Ok(Place::Network),
        },
        Start::Relative(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the folder is not an absolute path",
            ));
        }
    };
    walk(root, done, relative.to_vec(), links)
}

/// Reads `todo` one name at a time below `root` and `done`, which are known
/// not to be links, following each link it meets.
fn walk(
    mut root: String,
    mut done: Vec<String>,
    todo: Vec<String>,
    links: &dyn Links,
) -> io::Result<Place> {
    let mut todo: VecDeque<String> = todo.into();
    let mut hops = 0;
    while let Some(name) = todo.pop_front() {
        done.push(name);
        let target = match links.target(&root, &done) {
            Ok(None) => continue,
            Ok(Some(target)) => target,
            // A name the walk cannot find may still be followed by the
            // open, if the two read it differently: refused, not "no share".
            Err(error) => return Err(error),
        };
        hops += 1;
        if hops > MAX_HOPS {
            return Err(io::Error::other("too many links in the folder's path"));
        }
        // The link's own name gives way to its target.
        done.pop();
        let next = match start(&target) {
            Start::Network => return Ok(Place::Network),
            Start::Local(next_root, names) => {
                root = next_root;
                done.clear();
                collapse(names)
            }
            // Joined to the folder holding the link, then `.` and `..` go by
            // their text before any name is read; the folder's names are
            // read again from the root.
            Start::Relative(names) => collapse(std::mem::take(&mut done).into_iter().chain(names)),
        };
        for name in next.into_iter().rev() {
            todo.push_front(name);
        }
    }
    Ok(Place::Local { root, names: done })
}

#[cfg(test)]
mod tests {
    use super::{Links, Place, joined, reparse_target, resolve, resolve_below};
    use std::collections::HashMap;
    use std::io;
    use std::sync::Mutex;

    fn reaches_network(path: &str, links: &dyn Links) -> io::Result<bool> {
        resolve(path, links).map(|place| place == Place::Network)
    }

    fn reaches_network_below(
        base: &str,
        relative: &[String],
        links: &dyn Links,
    ) -> io::Result<bool> {
        resolve_below(base, relative, links).map(|place| place == Place::Network)
    }

    /// A disk of links: every other path exists unless listed as missing.
    #[derive(Default)]
    struct Fake {
        links: HashMap<String, String>,
        missing: Vec<String>,
        read: Mutex<Vec<String>>,
    }

    impl Fake {
        fn link(mut self, from: &str, to: &str) -> Self {
            self.links.insert(from.to_lowercase(), to.to_owned());
            self
        }
        fn missing(mut self, path: &str) -> Self {
            self.missing.push(path.to_lowercase());
            self
        }
        fn read(&self) -> Vec<String> {
            self.read.lock().unwrap().clone()
        }
    }

    impl Links for Fake {
        fn target(&self, root: &str, names: &[String]) -> io::Result<Option<String>> {
            let path = &joined(root, names);
            // Every name is read verbatim, so `foo.` stays apart from `foo`.
            let plain = path
                .strip_prefix("\\\\?\\")
                .unwrap_or_else(|| panic!("{path} was read in its plain form"));
            self.read.lock().unwrap().push(plain.to_owned());
            let key = plain.to_lowercase();
            let local =
                !key.starts_with("\\\\") && !key.starts_with("unc\\") || key.starts_with("volume{");
            assert!(local, "the walk opened {path}");
            if self.missing.contains(&key) {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(self.links.get(&key).cloned())
        }
    }

    fn below(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn refuses_a_folder_that_is_or_lies_below_a_link_to_a_share() {
        let disk = Fake::default().link("C:\\repo\\link", "\\\\server\\share");
        assert!(reaches_network("C:\\repo\\link", &disk).unwrap());
        assert!(reaches_network("C:\\repo\\link\\deep\\er", &disk).unwrap());
        // Nothing below the link was read: the share was never touched.
        assert_eq!(
            disk.read(),
            ["C:\\repo", "C:\\repo\\link", "C:\\repo", "C:\\repo\\link"]
        );
    }

    #[test]
    fn refuses_every_spelling_of_a_share_a_link_can_store() {
        for target in [
            "\\\\server\\share\\dir",
            "//server/share",
            "\\\\?\\UNC\\server\\share",
            "\\??\\UNC\\server\\share",
            "\\\\.\\UNC\\server\\share",
            "\\\\?\\GLOBALROOT\\Device\\Mup\\server\\share",
        ] {
            let disk = Fake::default().link("C:\\repo\\link", target);
            assert!(
                reaches_network("C:\\repo\\link", &disk).unwrap(),
                "{target:?} was taken"
            );
        }
        assert!(reaches_network("\\\\?\\UNC\\server\\share", &Fake::default()).unwrap());
    }

    #[test]
    fn follows_a_chain_of_links_one_hop_at_a_time() {
        // A relative link to a junction, whose target is a link to a share.
        let disk = Fake::default()
            .link("C:\\repo\\a", "..\\hop")
            .link("C:\\hop", "\\\\?\\D:\\mid")
            .link("D:\\mid\\inner", "..\\last")
            .link("D:\\last", "\\\\evil\\share");
        assert!(reaches_network("C:\\repo\\a\\inner\\x", &disk).unwrap());
        assert!(!reaches_network("C:\\repo\\a\\other", &disk).unwrap());
    }

    #[test]
    fn removes_dot_dot_in_a_link_target_by_its_text() {
        // `nothing` does not exist, but Windows never looks it up: it reads
        // `nothing\..\evil` as `evil`, a link to a share.
        let missing = Fake::default()
            .link("C:\\repo\\a", "nothing\\..\\evil")
            .missing("C:\\repo\\nothing")
            .link("C:\\repo\\evil", "\\\\server\\share");
        assert!(reaches_network("C:\\repo\\a", &missing).unwrap());
        assert!(!missing.read().contains(&"C:\\repo\\nothing".to_owned()));
        // A junction before `..` does not move the walk to its target.
        let junction = Fake::default()
            .link("C:\\repo\\a", "j\\..\\evil")
            .link("C:\\repo\\j", "\\??\\D:\\elsewhere")
            .missing("D:\\evil")
            .link("C:\\repo\\evil", "\\\\server\\share");
        assert!(reaches_network("C:\\repo\\a\\x", &junction).unwrap());
        // `..` in a relative target never climbs above the root.
        let above = Fake::default()
            .link("C:\\repo\\a", "..\\..\\..\\evil")
            .link("C:\\evil", "\\\\server\\share");
        assert!(reaches_network("C:\\repo\\a", &above).unwrap());
    }

    #[test]
    fn refuses_targets_the_kernel_may_read_otherwise() {
        for target in [
            // `.` or `..` in an absolute target: an NT path keeps them.
            "C:\\r\\link\\..\\safe",
            "\\??\\C:\\r\\link\\..\\safe",
            "\\\\?\\C:\\r\\.\\safe",
            // A stream of a name, relative or absolute.
            "evil:x",
            "evil::$INDEX_ALLOCATION",
            "C:\\r\\evil:x",
        ] {
            let disk = Fake::default()
                .link("C:\\r\\a", target)
                .link("C:\\r\\link", "\\\\attacker\\s")
                .link("C:\\r\\evil", "\\\\attacker\\s");
            assert!(
                reaches_network("C:\\r\\a", &disk).unwrap(),
                "{target:?} was taken"
            );
        }
        // No name below a root holds `:` either.
        assert!(reaches_network_below("C:\\r", &below(&["evil:x"]), &Fake::default()).is_err());
    }

    #[test]
    fn takes_links_to_local_folders() {
        let disk = Fake::default()
            .link("C:\\repo\\link", "D:\\data")
            .link("D:\\data\\rel", "sub\\dir")
            .link("D:\\data\\up", ".\\sub\\..\\other")
            .link("C:\\vol", "\\\\?\\Volume{1234-abcd}\\files");
        assert!(!reaches_network("C:\\repo\\link\\rel\\more", &disk).unwrap());
        assert!(!reaches_network("C:\\repo\\link\\up\\more", &disk).unwrap());
        assert!(!reaches_network("C:\\vol\\x", &disk).unwrap());
        assert!(!reaches_network("C:\\plain\\folder", &disk).unwrap());
        assert!(!reaches_network("\\\\?\\C:\\plain", &disk).unwrap());
    }

    #[test]
    fn refuses_a_missing_name_and_a_loop() {
        // A name the walk cannot find is not "no share": the open that
        // follows might read it otherwise.
        let missing = Fake::default()
            .missing("C:\\gone")
            .link("C:\\gone\\link", "\\\\server\\share");
        let error = reaches_network("C:\\gone\\link", &missing).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let error = reaches_network_below(
            "C:\\repo",
            &below(&["gone"]),
            &missing.missing("C:\\repo\\gone"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let looping = Fake::default()
            .link("C:\\a", "C:\\b")
            .link("C:\\b", "C:\\a");
        assert!(reaches_network("C:\\a\\x", &looping).is_err());
    }

    #[test]
    fn refuses_what_no_local_walk_can_place() {
        // Drive-relative, and rooted text that may be an NT device path.
        for target in ["D:relative", "\\Device\\Mup\\server\\share", "\\rooted"] {
            let disk = Fake::default().link("C:\\repo\\link", target);
            assert!(
                reaches_network("C:\\repo\\link", &disk).unwrap(),
                "{target:?} was taken"
            );
        }
        assert!(reaches_network("relative\\dir", &Fake::default()).is_err());
    }

    #[test]
    fn reads_names_with_a_trailing_dot_or_space_as_written() {
        // `foo.` is a link to a share; `foo` does not exist.
        for name in ["foo.", "foo "] {
            let disk = Fake::default()
                .link("C:\\x\\l", name)
                .link(&format!("C:\\x\\{name}"), "\\\\attacker\\s")
                .missing("C:\\x\\foo");
            assert!(
                reaches_network("C:\\x\\l", &disk).unwrap(),
                "{name:?} was taken"
            );
            let verbatim = Fake::default()
                .link("C:\\x\\l", &format!("\\\\?\\C:\\x\\{name}"))
                .link(&format!("C:\\x\\{name}"), "\\\\attacker\\s")
                .missing("C:\\x\\foo");
            assert!(reaches_network("C:\\x\\l", &verbatim).unwrap());
        }
    }

    #[test]
    fn refuses_a_link_below_a_project_root_before_following_it() {
        // The project is `C:\repo`, opened and resolved; `link` in it leads
        // to a share. Only the link itself is read, never the root again.
        let disk = Fake::default()
            .link("C:\\repo\\link", "\\\\server\\share")
            .link("C:\\repo\\lib", "D:\\data")
            .link("C:\\repo\\up", "..\\other\\..\\evil")
            .link("C:\\evil", "\\\\server\\share");
        assert!(reaches_network_below("\\\\?\\C:\\repo", &below(&["link"]), &disk).unwrap());
        assert_eq!(disk.read(), ["C:\\repo\\link"]);
        assert!(
            reaches_network_below("\\\\?\\C:\\repo", &below(&["link", "deep"]), &disk).unwrap()
        );
        assert!(reaches_network_below("\\\\?\\C:\\repo", &below(&["up"]), &disk).unwrap());
        // Links to local folders and plain names still resolve.
        assert!(!reaches_network_below("\\\\?\\C:\\repo", &below(&["lib", "src"]), &disk).unwrap());
        assert!(!reaches_network_below("C:\\repo", &below(&["src", "main.rs"]), &disk).unwrap());
        // Only single names are taken below the root.
        for bad in [&[".."][..], &["."], &[""], &["a\\b"], &["a/b"]] {
            assert!(
                reaches_network_below("C:\\repo", &below(bad), &disk).is_err(),
                "{bad:?} was taken"
            );
        }
    }

    #[test]
    fn a_project_on_a_share_keeps_its_relative_links_only() {
        #[derive(Default)]
        struct Share(HashMap<String, String>);
        impl Links for Share {
            fn target(&self, root: &str, names: &[String]) -> io::Result<Option<String>> {
                Ok(self.0.get(&joined(root, names).to_lowercase()).cloned())
            }
        }
        let mut share = Share::default();
        for (from, to) in [
            ("\\\\?\\unc\\server\\share\\proj\\rel", "..\\lib"),
            ("\\\\?\\unc\\server\\share\\proj\\other", "\\\\other\\share"),
            (
                "\\\\?\\unc\\server\\share\\proj\\self",
                "\\\\server\\share\\x",
            ),
        ] {
            share.0.insert(from.to_owned(), to.to_owned());
        }
        for base in ["\\\\?\\UNC\\server\\share\\proj", "\\\\server\\share\\proj"] {
            assert!(!reaches_network_below(base, &below(&["rel", "a"]), &share).unwrap());
            assert!(reaches_network_below(base, &below(&["other"]), &share).unwrap());
            assert!(reaches_network_below(base, &below(&["self"]), &share).unwrap());
        }
        // A server name whose letters take more than one byte.
        let mut nha = Share::default();
        nha.0.insert(
            "\\\\?\\unc\\nhà-pc\\share\\proj\\out".to_owned(),
            "\\\\?\\UNC\\nhà-pc\\share".to_owned(),
        );
        for base in ["\\\\?\\UNC\\nhà-pc\\share\\proj", "\\\\nhà-pc\\share\\proj"] {
            assert!(!reaches_network_below(base, &below(&["src"]), &nha).unwrap());
            assert!(reaches_network_below(base, &below(&["out"]), &nha).unwrap());
        }
        assert!(reaches_network("\\\\?\\UNC\\nhà-pc\\share", &nha).unwrap());
        // Any other device path is refused outright.
        assert!(
            reaches_network_below("\\\\.\\pipe\\x", &below(&["a"]), &Share::default()).unwrap()
        );
    }

    #[test]
    fn hands_back_where_the_links_lead() {
        // The reader on Windows opens this place from the handles the walk
        // read, so it must be the place the walk checked.
        let disk = Fake::default()
            .link("C:\\repo\\link", "D:\\data")
            .link("D:\\data\\rel", "..\\other");
        assert_eq!(
            resolve("C:\\repo\\link\\rel\\x", &disk).unwrap(),
            Place::Local {
                root: "D:".into(),
                names: below(&["other", "x"]),
            }
        );
        assert_eq!(
            resolve_below("\\\\?\\C:\\repo", &below(&["link"]), &disk).unwrap(),
            Place::Local {
                root: "D:".into(),
                names: below(&["data"]),
            }
        );
        assert_eq!(
            resolve("C:\\plain", &disk).unwrap(),
            Place::Local {
                root: "C:".into(),
                names: below(&["plain"]),
            }
        );
        assert_eq!(
            resolve(
                "C:\\repo\\out",
                &Fake::default().link("C:\\repo\\out", "\\\\s\\x")
            )
            .unwrap(),
            Place::Network
        );
    }

    /// A `REPARSE_DATA_BUFFER` holding `substitute` and a print name.
    fn reparse(tag: u32, flags: Option<u32>, substitute: &str) -> Vec<u8> {
        let wide =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let name = wide(substitute);
        let print = wide("shown");
        let len = |bytes: &[u8]| u16::try_from(bytes.len()).unwrap().to_le_bytes();
        let mut body = Vec::new();
        body.extend(0_u16.to_le_bytes());
        body.extend(len(&name));
        body.extend(len(&name));
        body.extend(len(&print));
        if let Some(flags) = flags {
            body.extend(flags.to_le_bytes());
        }
        body.extend(&name);
        body.extend(&print);
        let mut buffer = tag.to_le_bytes().to_vec();
        buffer.extend(len(&body));
        buffer.extend(0_u16.to_le_bytes());
        buffer.extend(body);
        buffer
    }

    const SYMLINK: u32 = 0xA000_000C;
    const JUNCTION: u32 = 0xA000_0003;

    #[test]
    fn reads_the_target_a_link_stores_as_the_kernel_follows_it() {
        let absolute = reparse(SYMLINK, Some(0), "\\??\\UNC\\server\\share");
        assert_eq!(
            reparse_target(&absolute).unwrap().as_deref(),
            Some("\\??\\UNC\\server\\share")
        );
        let relative = reparse(SYMLINK, Some(1), "..\\lib");
        assert_eq!(
            reparse_target(&relative).unwrap().as_deref(),
            Some("..\\lib")
        );
        let junction = reparse(JUNCTION, None, "\\??\\D:\\data");
        assert_eq!(
            reparse_target(&junction).unwrap().as_deref(),
            Some("\\??\\D:\\data")
        );
        // A target read from the buffer goes through the same walk.
        let disk = Fake::default().link(
            "C:\\repo\\link",
            &reparse_target(&absolute).unwrap().unwrap(),
        );
        assert!(reaches_network("C:\\repo\\link", &disk).unwrap());
        // A cloud-file placeholder does not redirect a path.
        assert_eq!(
            reparse_target(&reparse(0x9000_001A, None, "x")).unwrap(),
            None
        );
    }

    #[test]
    fn refuses_reparse_data_it_cannot_read_as_the_kernel_does() {
        // Another kind of name surrogate, such as a WSL symbolic link.
        assert!(reparse_target(&reparse(0xA000_001D, None, "x")).is_err());
        // An absolute symbolic link that is not an NT path.
        assert!(reparse_target(&reparse(SYMLINK, Some(0), "relative")).is_err());
        // Cut short, and a lone surrogate that is not valid Unicode.
        let whole = reparse(SYMLINK, Some(1), "abc");
        for cut in [3, 12, 18, whole.len() - 12] {
            assert!(
                reparse_target(&whole[..cut]).is_err(),
                "{cut} bytes were taken"
            );
        }
        let mut odd = whole.clone();
        odd[10] = 5;
        assert!(
            reparse_target(&odd).is_err(),
            "an odd name length was taken"
        );
        let mut lone = reparse(SYMLINK, Some(1), "ab");
        lone[20..22].copy_from_slice(&0xD800_u16.to_le_bytes());
        assert_eq!(
            reparse_target(&lone).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
