// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A host the install runs against: an in-memory filesystem with faults the
//! test turns on, a command runner, the connection that reaches them, the
//! records and the other ports of `HelperInstaller`. Fakes of our own ports
//! only.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tauminus_domain::agent_journal::{HELPER_FILE, HELPER_FOLDER};
use tauminus_domain::{HostId, HostRef, OsFamily};
use tokio::sync::Notify;

use crate::guard_broker::Unavailable;
use crate::guard_broker::install::{HelperInstaller, InstallerDeps, expected_version_line};
use crate::guard_broker::ports::{
    Bundled, ConsentRecord, GuardRecords, HelperSource, InstallLink, InstallLinks, RecordError,
    RunOutcome, Target, Unsupported,
};
use crate::host_install::{GuardRead, InstallGuard};
use crate::ports::{
    BoxFuture, Clock, EntryKind, ExecError, ExecOutput, ExecRequest, FsError, FsStat,
    HelperLocator, HostAction, HostExec, Located, ProjectFs, ProjectReadHandle, ProjectStage,
    PublishTarget, QueueFence, RemoteEntry, Transport, Withheld,
};

pub(super) const HOME: &str = "/home/a";
/// The helper version these tests install: above the ones they call older.
pub(super) const VERSION: &str = "1.2.3";
pub(super) const UID: u32 = 1000;
/// The clock of the tests, in seconds.
pub(super) const NOW: u64 = 1_700_000_000;

pub(super) fn host() -> HostId {
    HostId::parse("web").unwrap()
}

pub(super) fn dir(path: &str) -> String {
    format!("{HOME}/{path}")
}

pub(super) fn helper_dir() -> String {
    format!("{HOME}/{HELPER_FOLDER}/{VERSION}")
}

pub(super) fn helper_path() -> String {
    format!("{}/{HELPER_FILE}", helper_dir())
}

#[derive(Clone)]
pub(super) enum Node {
    Dir { mode: u32, uid: u32 },
    File { bytes: Vec<u8>, mode: u32, uid: u32 },
    Link,
}

#[derive(Default)]
pub(super) struct FsState {
    pub(super) nodes: BTreeMap<String, Node>,
    /// Every write: `mkdir`, `write`, `link`, `unlink`, `sweep`, `discard`.
    pub(super) writes: Vec<String>,
    /// The faults the files show: each makes one kind of request fail.
    pub(super) faults: BTreeSet<Fault>,
    /// The read-back has this many bytes more than were written.
    pub(super) extra_read: usize,
    /// The staged files whose write handle is open: such a file cannot be run.
    pub(super) open_writers: BTreeSet<String>,
    /// The seconds since the epoch each path was last changed; `NOW` when absent.
    pub(super) mtimes: BTreeMap<String, u64>,
    /// The attributes a look at a path leaves out, as a server may: `mtime`,
    /// `size`, `mode` or `uid`; `perms` leaves out the permissions, so the
    /// type is unknown and the mode absent, as the SFTP adapter maps it.
    pub(super) unreported: BTreeSet<(String, &'static str)>,
    /// The commands that ran: the path of each `<path> version`.
    pub(super) log: Option<Arc<Mutex<Vec<String>>>>,
    /// Runs once, the first time this path is looked at with `lstat`.
    pub(super) on_lstat: Option<(String, Box<dyn FnOnce() + Send>)>,
    /// Runs once, right after a staged file is published.
    pub(super) on_publish: Option<Box<dyn FnOnce() + Send>>,
    /// The inode of each path, given on the first ask: a link shares it, and
    /// a new file at a path gets a new one.
    pub(super) inodes: BTreeMap<String, u64>,
    pub(super) last_inode: u64,
    /// The looks (`lstat`, `list`) at a path that fail with a dropped link
    /// before it answers again: the count left for each path.
    pub(super) drop_looks: BTreeMap<String, usize>,
}

impl FsState {
    /// The inode of the file at `path`, if one is there.
    pub(super) fn inode(&mut self, path: &str) -> Option<u64> {
        if !self.nodes.contains_key(path) {
            return None;
        }
        let last = &mut self.last_inode;
        Some(*self.inodes.entry(path.to_owned()).or_insert_with(|| {
            *last += 1;
            *last
        }))
    }

    /// Puts a new file at `path`, with a new inode.
    pub(super) fn insert(&mut self, path: &str, node: Node) {
        self.inodes.remove(path);
        self.nodes.insert(path.to_owned(), node);
    }

    /// Removes the name `path`.
    pub(super) fn remove(&mut self, path: &str) -> Option<Node> {
        self.inodes.remove(path);
        self.nodes.remove(path)
    }

    /// The modification time of `from` given to `to`, or the default.
    fn carry_mtime(&mut self, from: &str, to: &str) {
        match self.mtimes.get(from).copied() {
            Some(seconds) => self.mtimes.insert(to.to_owned(), seconds),
            None => self.mtimes.remove(to),
        };
    }

    /// `link(2)`: `to` becomes a second name of `from`'s file, or nothing
    /// changes. The file's bytes and mode are copied, as nothing here
    /// changes a published file through one name.
    fn link_entry(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        if self.nodes.contains_key(to) {
            return Err(FsError::AlreadyExists(to.to_owned()));
        }
        let inode = self
            .inode(from)
            .ok_or_else(|| FsError::NotFound(from.to_owned()))?;
        let node = self.nodes[from].clone();
        self.carry_mtime(from, to);
        self.nodes.insert(to.to_owned(), node);
        self.inodes.insert(to.to_owned(), inode);
        Ok(())
    }
}

/// A fault of the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fault {
    /// The read-back of a written file differs.
    CorruptRead,
    /// The link that publishes a staged file fails.
    Publish,
    /// The server does not advertise `hardlink@openssh.com`: the files say
    /// they cannot publish by a link, and a link is refused with nothing sent.
    NoHardlink,
    /// Removing a staged file fails.
    Discard,
    /// The upload's write fails after the file is created, as a link that
    /// drops mid-upload does: the write removes what it staged, unless
    /// removing fails too.
    Write,
}

/// The files of a host, and the fence the changes of this view go out under,
/// as an install's file session has one: a change the fence withholds does
/// not happen.
#[derive(Clone)]
pub(super) struct FakeFs(pub(super) Arc<Mutex<FsState>>, Option<Arc<dyn QueueFence>>);

impl FakeFs {
    pub(super) fn with_home() -> Self {
        let fs = Self(Arc::default(), None);
        fs.set(
            HOME,
            Node::Dir {
                mode: 0o755,
                uid: UID,
            },
        );
        fs
    }

    /// The next `times` looks at `path` fail as if the link dropped.
    pub(super) fn drop_looks(&self, path: &str, times: usize) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drop_looks
            .insert(path.to_owned(), times);
    }

    fn dropped(&self, path: &str) -> Result<(), FsError> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match state.drop_looks.get_mut(path) {
            Some(left) if *left > 0 => {
                *left -= 1;
                Err(FsError::Disconnected(path.to_owned()))
            }
            _ => Ok(()),
        }
    }

    pub(super) fn set(&self, path: &str, node: Node) {
        self.state().insert(path, node);
    }

    /// The inode of the file at `path`.
    pub(super) fn inode(&self, path: &str) -> Option<u64> {
        self.state().inode(path)
    }

    pub(super) fn node(&self, path: &str) -> Option<Node> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .nodes
            .get(path)
            .cloned()
    }

    pub(super) fn set_mtime(&self, path: &str, seconds: u64) {
        self.state().mtimes.insert(path.to_owned(), seconds);
    }

    pub(super) fn writes(&self) -> Vec<String> {
        self.state().writes.clone()
    }

    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, FsState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The same files, with every change of this view made under `fence`.
    fn fenced(&self, fence: Arc<dyn QueueFence>) -> Self {
        Self(Arc::clone(&self.0), Some(fence))
    }

    /// Makes `change` under the view's fence, as the adapter queues a request
    /// under it: withheld, nothing changes.
    fn sent<T>(&self, change: impl FnOnce() -> T) -> Result<T, FsError> {
        let Some(fence) = &self.1 else {
            return Ok(change());
        };
        let mut change = Some(change);
        let mut done = None;
        fence
            .hold(&mut || done = change.take().map(|change| change()))
            .map_err(|_| FsError::NotAdmitted("withheld".into()))?;
        done.ok_or_else(|| FsError::NotAdmitted("withheld".into()))
    }

    /// The paths of the partial files left.
    pub(super) fn partials(&self) -> Vec<String> {
        self.state()
            .nodes
            .keys()
            .filter(|path| path.contains(".partial-"))
            .cloned()
            .collect()
    }

    /// Removes the staged file at `path` after `failed`, as the adapter's
    /// cleanup does: when the removal fails, the file stays and the error says
    /// it may remain.
    fn take_back(&self, path: &str, failed: FsError) -> Result<(), FsError> {
        {
            let mut state = self.state();
            state.open_writers.remove(path);
            if state.faults.contains(&Fault::Discard) {
                // As the adapter does: the detail joins the error's own text.
                let detail = format!(
                    "; {} {path}: the link dropped",
                    crate::ports::STAGE_MAY_REMAIN
                );
                return Err(match failed {
                    FsError::AlreadyExists(text) => FsError::AlreadyExists(text + &detail),
                    FsError::Unsupported(text) => FsError::Unsupported(text + &detail),
                    other => FsError::Io(format!("{other}{detail}")),
                });
            }
            state.remove(path);
        }
        self.note(format!("discard {path}"));
        Err(failed)
    }

    /// Runs the `on_lstat` hook if it is for `path`: a look at it is held while
    /// the hook runs.
    fn look_hook(&self, path: &str) {
        let hook = {
            let mut state = self.state();
            match state.on_lstat.take() {
                Some((at, hook)) if at == path => Some(hook),
                other => {
                    state.on_lstat = other;
                    None
                }
            }
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Runs `then` at the `nth` look at `path` with `lstat`, counted from 1.
    /// An install looks at the helper's path when it starts, then in the
    /// publish.
    pub(super) fn on_nth_lstat(&self, path: &str, nth: usize, then: Box<dyn FnOnce() + Send>) {
        if nth <= 1 {
            self.state().on_lstat = Some((path.to_owned(), then));
            return;
        }
        let fs = self.clone();
        let at = path.to_owned();
        self.state().on_lstat = Some((
            path.to_owned(),
            Box::new(move || fs.on_nth_lstat(&at, nth - 1, then)),
        ));
    }

    /// Records an event in the shared log and not among the writes.
    pub(super) fn log_only(&self, what: &str) {
        if let Some(log) = &self.state().log {
            log.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!("fs:{what}"));
        }
    }

    fn note(&self, what: String) {
        let mut state = self.state();
        if let Some(log) = &state.log {
            log.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!("fs:{what}"));
        }
        state.writes.push(what);
    }

    fn stat_of(&self, path: &str, node: &Node) -> FsStat {
        let state = self.state();
        let modified = state.mtimes.get(path).copied().unwrap_or(NOW);
        let left_out = |field| state.unreported.contains(&(path.to_owned(), field));
        let mut stat = Self::stat_with(path, node);
        stat.entry.modified = Some(modified);
        if left_out("mtime") {
            stat.entry.modified = None;
        }
        if left_out("size") {
            stat.known_size = None;
        }
        if left_out("mode") {
            stat.entry.mode = None;
        }
        if left_out("uid") {
            stat.entry.uid = None;
        }
        if left_out("perms") {
            stat.entry.kind = EntryKind::Unknown;
            stat.entry.mode = None;
        }
        stat
    }

    fn stat_with(path: &str, node: &Node) -> FsStat {
        let (kind, mode, uid, size) = match node {
            Node::Dir { mode, uid } => (EntryKind::Dir, *mode, *uid, 0),
            Node::File { bytes, mode, uid } => (EntryKind::File, *mode, *uid, bytes.len() as u64),
            Node::Link => (EntryKind::Link, 0o777, UID, 0),
        };
        FsStat {
            entry: RemoteEntry {
                name: path.rsplit('/').next().unwrap_or_default().to_owned(),
                kind,
                size,
                modified: Some(1),
                mode: Some(mode),
                uid: Some(uid),
                gid: Some(uid),
                owner: None,
                group: None,
            },
            known_size: Some(size),
            hard_links: Some(1),
        }
    }
}

struct Handle {
    bytes: Vec<u8>,
}

impl ProjectReadHandle for Handle {
    fn stat(&self) -> BoxFuture<'_, Result<FsStat, FsError>> {
        Box::pin(async { Err(FsError::Unsupported("stat".into())) })
    }

    fn read_at(&self, offset: u64, len: u64) -> BoxFuture<'_, Result<Vec<u8>, FsError>> {
        Box::pin(async move {
            let start = usize::try_from(offset).unwrap().min(self.bytes.len());
            let end = (start + usize::try_from(len).unwrap()).min(self.bytes.len());
            Ok(self.bytes[start..end].to_vec())
        })
    }
}

struct Stage {
    fs: FakeFs,
    path: String,
    stat: FsStat,
    /// The mode asked for, applied by `apply_permissions` and not before: a
    /// staged file is private until then, as on a real host.
    desired: Option<u32>,
}

impl Stage {
    /// Looks at the target, as the adapter does before the link, then links
    /// under the fence, which the host refuses while anything is at `to`.
    /// After the link, the staged name is removed past the fence, as the
    /// adapter does. A link that fails or that the fence withholds leaves the
    /// target as it was, and the staged file is taken back, unfenced.
    fn linked(self, to: &str) -> Result<bool, FsError> {
        self.fs.look_hook(to);
        let fs = self.fs.clone();
        let path = self.path.clone();
        if fs.state().faults.contains(&Fault::NoHardlink) {
            let unsupported =
                FsError::Unsupported("server does not support hardlink@openssh.com".into());
            return fs.take_back(&path, unsupported).map(|()| false);
        }
        let link = || {
            let mut state = fs.state();
            state.open_writers.remove(&path);
            if state.faults.contains(&Fault::Publish) {
                return Err(FsError::Io("link refused".into()));
            }
            state.link_entry(&path, to)?;
            drop(state);
            fs.note(format!("link {path} {to}"));
            Ok(())
        };
        match fs.sent(link) {
            Ok(Ok(())) => {
                // After the link's reply, past the fence: a save here is one
                // that came after the publish.
                let hook = fs.state().on_publish.take();
                if let Some(hook) = hook {
                    hook();
                }
                fs.state().remove(&path);
                fs.note(format!("unlink {path}"));
                Ok(true)
            }
            // The adapter takes the staged file back past the fence; when that
            // fails too, its error names the file.
            Ok(Err(failed)) | Err(failed) => fs.take_back(&path, failed).map(|()| false),
        }
    }
}

impl ProjectStage for Stage {
    fn stat(&self) -> &FsStat {
        &self.stat
    }

    /// The install publishes only by a link: a rename here is a regression.
    fn publish_replace_if(
        self: Box<Self>,
        _to: &str,
        _expected: PublishTarget,
        _admit: Option<crate::ports::Admission>,
    ) -> BoxFuture<'static, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Unsupported("rename over a file".into())) })
    }

    fn publish_no_replace(self: Box<Self>, _to: &str) -> BoxFuture<'static, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Unsupported("rename".into())) })
    }

    fn publish_linked(self: Box<Self>, to: &str) -> BoxFuture<'static, Result<bool, FsError>> {
        let to = to.to_owned();
        Box::pin(async move { (*self).linked(&to) })
    }

    fn finish_writing(&mut self) -> BoxFuture<'_, Result<(), FsError>> {
        Box::pin(async move {
            self.fs.state().open_writers.remove(&self.path);
            self.fs.log_only(&format!("close {}", self.path));
            Ok(())
        })
    }

    fn apply_permissions(&mut self) -> BoxFuture<'_, Result<(), FsError>> {
        Box::pin(async move {
            self.fs.sent(|| {
                if let Some(mode) = self.desired
                    && let Some(Node::File { mode: current, .. }) =
                        self.fs.state().nodes.get_mut(&self.path)
                {
                    *current = mode;
                }
                self.fs.log_only(&format!("chmod {}", self.path));
            })
        })
    }

    fn discard(self: Box<Self>) -> BoxFuture<'static, Result<(), FsError>> {
        Box::pin(async move {
            if self.fs.state().faults.contains(&Fault::Discard) {
                return Err(FsError::Unsupported("link dropped".into()));
            }
            self.fs.state().remove(&self.path);
            self.fs.state().open_writers.remove(&self.path);
            self.fs.note(format!("discard {}", self.path));
            Ok(())
        })
    }
}

impl ProjectFs for FakeFs {
    fn bind_root(
        self: Arc<Self>,
        _root: &str,
    ) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, FsError>> {
        Box::pin(async move { Ok(self as Arc<dyn ProjectFs>) })
    }

    fn family(&self) -> OsFamily {
        OsFamily::Posix
    }

    fn canonicalize<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async move { Ok(path.to_owned()) })
    }

    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<FsStat, FsError>> {
        self.lstat(path)
    }

    fn lstat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<FsStat, FsError>> {
        Box::pin(async move {
            self.look_hook(path);
            self.dropped(path)?;
            self.node(path)
                .map(|node| self.stat_of(path, &node))
                .ok_or_else(|| FsError::NotFound(path.to_owned()))
        })
    }

    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteEntry>, FsError>> {
        Box::pin(async move {
            self.dropped(dir)?;
            let state = self.state();
            if !state.nodes.contains_key(dir) {
                return Err(FsError::NotFound(dir.to_owned()));
            }
            Ok(state
                .nodes
                .iter()
                .filter(|(path, _)| {
                    path.strip_prefix(dir)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|rest| !rest.contains('/'))
                })
                .map(|(path, node)| {
                    let mut entry = Self::stat_with(path, node).entry;
                    entry.modified = Some(state.mtimes.get(path).copied().unwrap_or(NOW));
                    entry
                })
                .collect())
        })
    }

    fn open_read<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn ProjectReadHandle>, FsError>> {
        Box::pin(async move {
            self.log_only(&format!("read {path}"));
            let state = self.state();
            let Some(Node::File { bytes, .. }) = state.nodes.get(path) else {
                return Err(FsError::NotFound(path.to_owned()));
            };
            let mut bytes = bytes.clone();
            if state.faults.contains(&Fault::CorruptRead)
                && let Some(first) = bytes.first_mut()
            {
                *first ^= 0xff;
            }
            bytes.extend(std::iter::repeat_n(7_u8, state.extra_read));
            Ok(Box::new(Handle { bytes }) as Box<dyn ProjectReadHandle>)
        })
    }

    fn probe_writable<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Unsupported("probe".into())) })
    }

    /// A check of the folder over exec, as the SFTP adapter's privacy check
    /// is, then the create and the write.
    fn staged_write_actions(
        &self,
        staged_path: &str,
        size: u64,
        _mode: Option<u32>,
    ) -> Vec<HostAction> {
        let folder = staged_path
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder);
        vec![
            HostAction::new(Transport::Exec, format!("check {folder}")),
            HostAction::new(
                Transport::Sftp,
                format!("create {staged_path}, exclusive, mode 0600"),
            ),
            HostAction::new(
                Transport::Sftp,
                format!("write {size} bytes to {staged_path}"),
            ),
        ]
    }

    fn write_staged<'a>(
        &'a self,
        staged_path: &'a str,
        data: &'a [u8],
        mode: Option<u32>,
    ) -> BoxFuture<'a, Result<Box<dyn ProjectStage>, FsError>> {
        Box::pin(async move {
            let folder = staged_path
                .rsplit_once('/')
                .map_or("", |(folder, _)| folder);
            self.log_only(&format!("exec check {folder}"));
            if self.node(staged_path).is_some() {
                return Err(FsError::AlreadyExists(staged_path.to_owned()));
            }
            self.sent(|| {
                self.set(
                    staged_path,
                    Node::File {
                        bytes: data.to_vec(),
                        mode: 0o600,
                        uid: UID,
                    },
                );
                self.state().open_writers.insert(staged_path.to_owned());
                self.note(format!("write {staged_path} {}", data.len()));
            })?;
            if self.state().faults.contains(&Fault::Write) {
                self.take_back(
                    staged_path,
                    FsError::Disconnected("the link dropped".into()),
                )?;
            }
            let node = self.node(staged_path).unwrap();
            Ok(Box::new(Stage {
                fs: self.clone(),
                path: staged_path.to_owned(),
                stat: self.stat_of(staged_path, &node),
                desired: mode,
            }) as Box<dyn ProjectStage>)
        })
    }

    fn copy_to_staged<'a>(
        &'a self,
        _from: &'a str,
        _staged_to: &'a str,
        _mode: Option<u32>,
    ) -> BoxFuture<'a, Result<Box<dyn ProjectStage>, FsError>> {
        Box::pin(async { Err(FsError::Unsupported("copy".into())) })
    }

    fn rename_no_replace<'a>(
        &'a self,
        _from: &'a str,
        _to: &'a str,
    ) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Unsupported("rename".into())) })
    }

    fn rename_replace<'a>(
        &'a self,
        _from: &'a str,
        _to: &'a str,
    ) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Unsupported("rename".into())) })
    }

    fn publishes_linked(&self) -> bool {
        !self.state().faults.contains(&Fault::NoHardlink)
    }

    fn mkdir<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async move {
            if self.node(path).is_some() {
                return Err(FsError::AlreadyExists(path.to_owned()));
            }
            // The host's default: group-writable, as under a umask of 002.
            self.sent(|| {
                self.set(
                    path,
                    Node::Dir {
                        mode: 0o775,
                        uid: UID,
                    },
                );
                self.note(format!("mkdir {path}"));
            })
        })
    }

    fn mkdir_with_mode<'a>(
        &'a self,
        path: &'a str,
        mode: u32,
    ) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async move {
            if self.node(path).is_some() {
                return Err(FsError::AlreadyExists(path.to_owned()));
            }
            self.sent(|| {
                self.set(path, Node::Dir { mode, uid: UID });
                self.note(format!("mkdir {path}"));
            })
        })
    }

    fn create_empty_file<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Unsupported("create".into())) })
    }
}

/// What the file side of a server is: its files, its system and the home
/// its SFTP server resolves.
pub(super) struct Hosts {
    pub(super) fs: FakeFs,
    pub(super) family: Mutex<OsFamily>,
    pub(super) home: Mutex<String>,
    /// The SSH connection ended: `is_open` says false.
    pub(super) closed: AtomicBool,
    /// The home read, or the file session open, ends with this error once.
    pub(super) home_fails: Mutex<Option<FsError>>,
    pub(super) files_fail: Mutex<Option<FsError>>,
}

/// One server a connection reaches: its files, its commands and the login it
/// was authorized for.
pub(super) struct Server {
    pub(super) hosts: Arc<Hosts>,
    pub(super) commands: Arc<Commands>,
    pub(super) binding: String,
    pub(super) endpoint: String,
    pub(super) via: Vec<String>,
}

/// The host's open connection: the server it reaches now. A host whose saved
/// address changes reaches another one; a link already given keeps its own.
pub(super) struct Links {
    pub(super) server: Mutex<Arc<Server>>,
    /// How many links were given.
    pub(super) given: Mutex<usize>,
    /// The next link is refused with this, once.
    pub(super) refuse: Mutex<Option<Unavailable>>,
}

impl Links {
    pub(super) fn reach(&self, server: Server) {
        *self.server.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(server);
    }
}

impl InstallLinks for Links {
    fn link<'a>(
        &'a self,
        _host: &'a HostId,
    ) -> BoxFuture<'a, Result<Arc<dyn InstallLink>, Unavailable>> {
        let refused = self
            .refuse
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let server = Arc::clone(&self.server.lock().unwrap_or_else(PoisonError::into_inner));
        *self.given.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Box::pin(async move {
            match refused {
                Some(why) => Err(why),
                None => Ok(Arc::new(Link(server)) as Arc<dyn InstallLink>),
            }
        })
    }

    fn login<'a>(
        &'a self,
        _host: &'a HostId,
    ) -> BoxFuture<'a, Option<crate::guard_broker::CheckedLogin>> {
        let server = Arc::clone(&self.server.lock().unwrap_or_else(PoisonError::into_inner));
        Box::pin(async move {
            Some(crate::guard_broker::CheckedLogin {
                binding: server.binding.clone(),
                endpoint: server.endpoint.clone(),
                via: server.via.clone(),
            })
        })
    }
}

struct Link(Arc<Server>);

impl InstallLink for Link {
    fn binding(&self) -> &str {
        &self.0.binding
    }

    fn endpoint(&self) -> &str {
        &self.0.endpoint
    }

    fn via(&self) -> &[String] {
        &self.0.via
    }

    fn family(&self) -> OsFamily {
        *self
            .0
            .hosts
            .family
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn is_open(&self) -> bool {
        !self.0.hosts.closed.load(Ordering::SeqCst)
    }

    fn run(&self, request: ExecRequest) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move { self.0.commands.run(&HostRef::Saved(host()), request).await })
    }

    fn run_fenced(
        &self,
        request: ExecRequest,
        fence: Arc<dyn QueueFence>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            let at = HostRef::Saved(host());
            crate::ports::enqueue(fence.as_ref(), self.0.commands.run(&at, request))
                .map_err(|_| ExecError::ScopeChanged("withheld".into()))?
        })
    }

    fn files(
        &self,
        fence: Arc<dyn QueueFence>,
    ) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, FsError>> {
        let failed = self
            .0
            .hosts
            .files_fail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let fs = Arc::new(self.0.hosts.fs.fenced(fence)) as Arc<dyn ProjectFs>;
        Box::pin(async move { failed.map_or(Ok(fs), Err) })
    }

    fn home(&self) -> BoxFuture<'_, Result<String, FsError>> {
        let home = self
            .0
            .hosts
            .home
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let failed = self
            .0
            .hosts
            .home_fails
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        Box::pin(async move { failed.map_or(Ok(home), Err) })
    }
}

/// A server: the files, system, home and commands of a fresh one.
pub(super) fn server(fs: &FakeFs, binding: &str) -> Server {
    Server {
        hosts: Arc::new(Hosts {
            fs: fs.clone(),
            family: Mutex::new(OsFamily::Posix),
            home: Mutex::new(HOME.to_owned()),
            closed: AtomicBool::new(false),
            home_fails: Mutex::default(),
            files_fail: Mutex::default(),
        }),
        commands: Arc::new(Commands {
            fs: fs.clone(),
            uname: Mutex::new("Linux x86_64\n".to_owned()),
            uid: Mutex::new(UID),
            refuse: Mutex::default(),
            says: Mutex::default(),
            working: Mutex::default(),
            unreachable: Mutex::default(),
            probe_fails: Mutex::default(),
            id_says: Mutex::default(),
            on_partial_run: Mutex::default(),
            ran: Mutex::default(),
        }),
        binding: binding.to_owned(),
        endpoint: format!("dev@{binding}.example:22"),
        via: vec![format!("jump@{binding}.bastion:22")],
    }
}

/// What commands print and how they end.
pub(super) struct Commands {
    pub(super) fs: FakeFs,
    pub(super) uname: Mutex<String>,
    /// What `id -u` says.
    pub(super) uid: Mutex<u32>,
    /// `<path> version` ends with this status and message when set.
    pub(super) refuse: Mutex<Option<(i32, String)>>,
    /// What `<path> version` prints in place of the right line.
    pub(super) says: Mutex<Option<String>>,
    /// The bytes of a working helper: a file with other bytes prints
    /// something else when it is run, as a damaged helper does. `None`: every
    /// file runs as a working helper.
    pub(super) working: Mutex<Option<Vec<u8>>>,
    /// `<path> version` of this path does not reach the host: it times out.
    pub(super) unreachable: Mutex<Option<String>>,
    /// `uname -sm` or `id -u` (the program named) ends with this error once.
    pub(super) probe_fails: Mutex<Option<(&'static str, ExecError)>>,
    /// What `id -u` prints in place of the account number.
    pub(super) id_says: Mutex<Option<String>>,
    /// Runs once, when a partial file is run: after the upload, before the
    /// publish.
    pub(super) on_partial_run: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub(super) ran: Mutex<Vec<Vec<String>>>,
}

impl Commands {
    /// The error `probe_fails` sets for the program `argv` runs, taken once.
    fn probe_failure(&self, argv: &[String]) -> Option<ExecError> {
        let mut fails = self
            .probe_fails
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let program = argv.first().map(String::as_str);
        if fails.as_ref().map(|(name, _)| *name) == program {
            return fails.take().map(|(_, error)| error);
        }
        None
    }

    /// What `id -u` prints: `id_says`, or the account number.
    fn id_line(&self) -> String {
        let says = self.id_says.lock().unwrap_or_else(PoisonError::into_inner);
        let uid = *self.uid.lock().unwrap_or_else(PoisonError::into_inner);
        says.clone().unwrap_or_else(|| format!("{uid}\n"))
    }
}

impl HostExec for Commands {
    fn run<'a>(
        &'a self,
        _host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            self.ran
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(request.argv.clone());
            let out = |code: i32, stdout: &str, stderr: &str| ExecOutput {
                code: Some(code),
                post_pin_error: None,
                stdout: stdout.as_bytes().to_vec(),
                stderr: stderr.as_bytes().to_vec(),
                truncated: false,
                stopped_at_cap: false,
            };
            if let Some(error) = self.probe_failure(&request.argv) {
                return Err(error);
            }
            match request.argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["uname", "-sm"] => {
                    let uname = self
                        .uname
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    Ok(out(0, &uname, ""))
                }
                ["id", "-u"] => Ok(out(0, &self.id_line(), "")),
                ["rm", "-f", "--", path] => {
                    self.fs.log_only(&format!("exec rm -f -- {path}"));
                    if self.fs.state().remove(path).is_some() {
                        self.fs.note(format!("sweep {path}"));
                    }
                    Ok(out(0, "", ""))
                }
                [path, "version"] => {
                    if self
                        .unreachable
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_deref()
                        == Some(path)
                    {
                        return Err(ExecError::TimedOut);
                    }
                    self.fs.log_only(&format!("exec {path}"));
                    if path.contains(".partial-") {
                        let hook = self
                            .on_partial_run
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take();
                        if let Some(hook) = hook {
                            hook();
                        }
                    }
                    // A file open for writing is busy, as `ETXTBSY` is on Linux.
                    if self.fs.state().open_writers.contains(path) {
                        return Ok(out(126, "", "sh: Text file busy"));
                    }
                    // A real host refuses to run a file without its execute bit.
                    match self.fs.node(path) {
                        None => return Ok(out(127, "", "not found")),
                        Some(Node::File { mode, .. }) if mode & 0o100 == 0 => {
                            return Ok(out(126, "", "sh: Permission denied"));
                        }
                        Some(Node::File { bytes, .. })
                            if self
                                .working
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .as_ref()
                                .is_some_and(|working| *working != bytes) =>
                        {
                            return Ok(out(0, "damaged\n", ""));
                        }
                        Some(_) => {}
                    }
                    if let Some((code, text)) = self
                        .refuse
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                    {
                        return Ok(out(code, "", &text));
                    }
                    let said = self
                        .says
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    Ok(out(
                        0,
                        &said.unwrap_or_else(|| expected_version_line(VERSION)),
                        "",
                    ))
                }
                _ => Err(ExecError::Spawn("unexpected command".into())),
            }
        })
    }
}

#[derive(Default)]
pub(super) struct Records {
    pub(super) begun: Mutex<Vec<ConsentRecord>>,
    pub(super) finished: Mutex<Vec<(String, RunOutcome)>>,
    pub(super) fail: Mutex<bool>,
    /// What an install observed about a host that cannot run the helper.
    pub(super) unsupported: Mutex<BTreeMap<HostId, Unsupported>>,
    /// Runs when the consent is stored: a test changes the world there.
    pub(super) on_begin: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Closing a record fails.
    pub(super) fail_finish: Mutex<bool>,
    /// Holds `begin` until released, to keep an install in flight.
    pub(super) gate: Mutex<Option<Arc<Notify>>>,
    pub(super) reached: Notify,
    pub(super) log: Mutex<Option<Arc<Mutex<Vec<String>>>>>,
}

impl GuardRecords for Records {
    fn begin(&self, record: ConsentRecord) -> BoxFuture<'_, Result<(), RecordError>> {
        Box::pin(async move {
            self.reached.notify_one();
            let gate = self
                .gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if *self.fail.lock().unwrap_or_else(PoisonError::into_inner) {
                return Err(RecordError);
            }
            if let Some(hook) = self
                .on_begin
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                hook();
            }
            if let Some(log) = self
                .log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push("record:begin".to_owned());
            }
            self.begun
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(record);
            Ok(())
        })
    }

    fn mark_unsupported<'a>(
        &'a self,
        host: &'a HostId,
        mark: Unsupported,
    ) -> BoxFuture<'a, Result<(), RecordError>> {
        Box::pin(async move {
            self.unsupported
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(host.clone(), mark);
            Ok(())
        })
    }

    fn unsupported<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Option<Unsupported>> {
        Box::pin(async move {
            self.unsupported
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(host)
                .cloned()
        })
    }

    fn clear_unsupported<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<(), RecordError>> {
        Box::pin(async move {
            self.unsupported
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(host);
            Ok(())
        })
    }

    fn finish<'a>(
        &'a self,
        _host: &'a HostId,
        id: &'a str,
        outcome: RunOutcome,
    ) -> BoxFuture<'a, Result<(), RecordError>> {
        Box::pin(async move {
            if *self
                .fail_finish
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
            {
                return Err(RecordError);
            }
            self.finished
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((id.to_owned(), outcome));
            Ok(())
        })
    }
}

/// The guard of the rig's host: its read, and whether reading it fails.
pub(super) struct Guard(pub(super) Arc<Mutex<GuardRead>>, pub(super) AtomicBool);

/// The guard's fence: a policy save changes the read under the same lock.
struct GuardFence {
    read: Arc<Mutex<GuardRead>>,
    revision: u64,
}

impl QueueFence for GuardFence {
    fn hold(&self, queue: &mut dyn FnMut()) -> Result<(), Withheld> {
        let read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        if read.revision != self.revision {
            return Err(Withheld::Stale);
        }
        queue();
        Ok(())
    }
}

impl InstallGuard for Guard {
    fn read<'a>(&'a self, _host: &'a HostRef) -> BoxFuture<'a, Result<GuardRead, ()>> {
        Box::pin(async move {
            if self.1.load(Ordering::SeqCst) {
                return Err(());
            }
            Ok(self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone())
        })
    }

    fn fence(&self, _host: &HostId, revision: u64) -> Arc<dyn QueueFence> {
        Arc::new(GuardFence {
            read: Arc::clone(&self.0),
            revision,
        })
    }
}

pub(super) struct Source(pub(super) Mutex<BTreeMap<String, Bundled>>);

impl HelperSource for Source {
    fn helper(&self, target: Target) -> BoxFuture<'_, Option<Bundled>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(target.triple())
                .cloned()
        })
    }
}

#[derive(Default)]
pub(super) struct Locator {
    pub(super) path: Mutex<Option<String>>,
    /// The next looks fail, as a dropped channel or a timeout does.
    pub(super) failing: Mutex<usize>,
    pub(super) forgot: Mutex<usize>,
    /// Keeps each look's verdict until a forget, as the production locator
    /// keeps one per connection: a `path` set later is not seen until then.
    pub(super) keeps: AtomicBool,
    kept: Mutex<Kept>,
    /// What the next looks answer, in order, before anything else.
    pub(super) script: Mutex<VecDeque<Located>>,
    /// The host's files: with no verified path, a file at the helper's path is
    /// [`Located::Unusable`] and none is [`Located::None`], as the production
    /// locator's fresh look says.
    pub(super) fs: std::sync::OnceLock<FakeFs>,
}

impl Locator {
    /// Whether a verdict is kept: no forget since the last look that kept one.
    pub(super) fn keeps_a_verdict(&self) -> bool {
        matches!(
            *self.kept.lock().unwrap_or_else(PoisonError::into_inner),
            Kept::Verdict(_)
        )
    }
}

/// The verdict the fake locator keeps.
#[derive(Clone, Default)]
enum Kept {
    #[default]
    Nothing,
    /// What the look said.
    Verdict(Located),
}

impl HelperLocator for Locator {
    fn path<'a>(&'a self, _host: &'a HostRef) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            self.path
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    }

    fn locate<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Located> {
        Box::pin(async move {
            if let Some(next) = self
                .script
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
            {
                return next;
            }
            {
                let mut failing = self.failing.lock().unwrap_or_else(PoisonError::into_inner);
                if *failing > 0 {
                    *failing -= 1;
                    return Located::Unknown;
                }
            }
            let kept = self
                .kept
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Kept::Verdict(said) = kept {
                return said;
            }
            let said = match self.path(host).await {
                Some(path) => Located::Verified(path),
                None if self
                    .fs
                    .get()
                    .is_some_and(|fs| fs.node(&helper_path()).is_some()) =>
                {
                    Located::Unusable
                }
                None => Located::None,
            };
            if self.keeps.load(Ordering::SeqCst) {
                *self.kept.lock().unwrap_or_else(PoisonError::into_inner) =
                    Kept::Verdict(said.clone());
            }
            said
        })
    }

    fn forget(&self, _host: &HostRef) {
        *self.forgot.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Kept::Nothing;
    }
}

/// The login a saved host resolves to now, set by the test.
pub(super) struct Bindings(pub(super) Mutex<String>);

impl crate::preflight::HostBindings for Bindings {
    fn current<'a>(&'a self, _host: &'a HostRef) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            Ok(Some(
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            ))
        })
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn unix_ms(&self) -> u64 {
        NOW * 1000
    }
}

/// Everything a test turns.
pub(super) struct Rig {
    pub(super) installer: Arc<HelperInstaller>,
    pub(super) fs: FakeFs,
    pub(super) hosts: Arc<Hosts>,
    pub(super) commands: Arc<Commands>,
    pub(super) records: Arc<Records>,
    pub(super) guard: Arc<Guard>,
    pub(super) source: Arc<Source>,
    pub(super) locator: Arc<Locator>,
    pub(super) bindings: Arc<Bindings>,
    pub(super) links: Arc<Links>,
    pub(super) log: Arc<Mutex<Vec<String>>>,
    pub(super) bytes: Vec<u8>,
}

pub(super) fn rig() -> Rig {
    rig_for_version(VERSION)
}

pub(super) fn rig_for_version(version: &str) -> Rig {
    let fs = FakeFs::with_home();
    let log = Arc::new(Mutex::new(Vec::new()));
    fs.state().log = Some(Arc::clone(&log));
    let bytes: Vec<u8> = (0..4096_u32).map(|n| (n % 251) as u8).collect();
    let bundled = Bundled::new(version, bytes.clone()).unwrap();
    let source = Arc::new(Source(Mutex::new(BTreeMap::from([(
        Target::LinuxX86_64.triple().to_owned(),
        bundled,
    )]))));
    let first = server(&fs, "login-a");
    let hosts = Arc::clone(&first.hosts);
    let commands = Arc::clone(&first.commands);
    if version != VERSION {
        *commands.says.lock().unwrap() = Some(expected_version_line(version));
    }
    *commands.working.lock().unwrap() = Some(bytes.clone());
    let links = Arc::new(Links {
        server: Mutex::new(Arc::new(first)),
        given: Mutex::new(0),
        refuse: Mutex::default(),
    });
    let records = Arc::new(Records::default());
    *records.log.lock().unwrap() = Some(Arc::clone(&log));
    let guard = Arc::new(Guard(
        Arc::new(Mutex::new(GuardRead {
            label: "web".to_owned(),
            confirm_name: None,
            revision: 4,
        })),
        AtomicBool::new(false),
    ));
    let locator = Arc::new(Locator::default());
    let _ = locator.fs.set(fs.clone());
    let bindings = Arc::new(Bindings(Mutex::new("login-a".to_owned())));
    let installer = Arc::new(HelperInstaller::new(InstallerDeps {
        new_nonce: rand::random,
        version: version.to_owned(),
        links: Arc::clone(&links) as _,
        source: Arc::clone(&source) as _,
        locator: Arc::clone(&locator) as _,
        records: Arc::clone(&records) as _,
        guard: Arc::clone(&guard) as _,
        clock: Arc::new(FixedClock),
        bindings: Arc::clone(&bindings) as _,
    }));
    Rig {
        installer,
        fs,
        hosts,
        commands,
        records,
        guard,
        source,
        locator,
        bindings,
        links,
        log,
        bytes,
    }
}

impl Rig {
    /// Another desktop's installer of the same host: the same host, records
    /// and guard, and its own installs.
    pub(super) fn another_installer(&self) -> Arc<HelperInstaller> {
        Arc::new(HelperInstaller::new(InstallerDeps {
            new_nonce: rand::random,
            version: VERSION.to_owned(),
            links: Arc::clone(&self.links) as _,
            source: Arc::clone(&self.source) as _,
            locator: Arc::clone(&self.locator) as _,
            records: Arc::clone(&self.records) as _,
            guard: Arc::clone(&self.guard) as _,
            clock: Arc::new(FixedClock),
            bindings: Arc::clone(&self.bindings) as _,
        }))
    }

    /// The saved address now resolves to `server`: the next look at the host
    /// reaches it, and the host resolves to its login.
    pub(super) fn retarget(&self, server: Server) {
        *self
            .bindings
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = server.binding.clone();
        self.links.reach(server);
    }
}
