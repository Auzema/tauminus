// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use tauminus_domain::{LocalShell, SessionId, SessionMeta, TerminalSize};

use crate::agents::AgentSessions;
use crate::ports::{
    FoundShell, HeldNote, KeptSession, KeptShells, KeptState, OutputSink, PtyLauncher, ScreenModel,
    ShellFinder,
};
use crate::session::{SessionEnd, SessionError, SessionManager};

/// A shell asked for by path that is not one This computer offers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0} is not a shell found on this computer")]
pub struct UnknownShell(pub String);

/// Opens local shell sessions.
#[derive(Clone)]
pub struct LocalShells {
    launcher: Arc<dyn PtyLauncher>,
    sessions: Arc<SessionManager>,
    finder: Option<Arc<dyn ShellFinder>>,
}

impl std::fmt::Debug for LocalShells {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalShells").finish_non_exhaustive()
    }
}

impl LocalShells {
    pub fn new(launcher: Arc<dyn PtyLauncher>, sessions: Arc<SessionManager>) -> Self {
        Self {
            launcher,
            sessions,
            finder: None,
        }
    }

    /// Offers the shells `finder` finds. Without one only the default shell
    /// starts, and [`shells`](Self::shells) is empty.
    #[must_use]
    pub fn with_finder(mut self, finder: Arc<dyn ShellFinder>) -> Self {
        self.finder = Some(finder);
        self
    }

    /// The shells a new terminal may start: the default first. Looks at the
    /// file system, so async callers run it on a blocking thread.
    pub fn shells(&self) -> Vec<FoundShell> {
        self.finder.as_ref().map(|f| f.shells()).unwrap_or_default()
    }

    /// `base` started with the shell at `path` instead of the default one,
    /// for one session only (spec 7.2-R4). `None` and the default shell's
    /// path leave `base` as it is. Only a shell [`shells`](Self::shells)
    /// lists is started: a path from the view is never run as given.
    ///
    /// # Errors
    /// [`UnknownShell`] when `path` is not a listed shell.
    pub fn with_shell(
        &self,
        base: LocalShell,
        path: Option<&str>,
    ) -> Result<LocalShell, UnknownShell> {
        let Some(path) = path else { return Ok(base) };
        let found = self
            .shells()
            .into_iter()
            .find(|shell| shell.path == path)
            .ok_or_else(|| UnknownShell(path.to_owned()))?;
        if found.default {
            return Ok(base);
        }
        Ok(LocalShell {
            program: Some(found.path),
            args: found.args,
            ..base
        })
    }

    /// Starts the executable and argv chosen by the native agent planner, as
    /// session `id`.
    pub fn launch_agent(
        &self,
        id: SessionId,
        process: &LocalShell,
        size: TerminalSize,
        note: &HeldNote,
    ) -> Result<crate::ports::TerminalStream, SessionError> {
        self.launcher
            .launch_kept(id, process, size, note)
            .map_err(SessionError::Launch)
    }

    /// Where its sessions are.
    #[must_use]
    pub fn sessions(&self) -> &SessionManager {
        &self.sessions
    }

    /// Goes on with the shells from before this run of the app, and lists
    /// those that are over so their tabs can say how they ended. The agents
    /// among them are in `agents` again. Blocks, on a blocking thread of a tokio runtime.
    ///
    /// A session that cannot be reached is shown as such and never started
    /// again: it may still run. `false` when nothing could be listed, so that
    /// nobody takes that for no sessions.
    pub fn restore(
        &self,
        kept: &dyn KeptShells,
        agents: Option<(&Arc<AgentSessions>, &dyn ScreenModel)>,
    ) -> bool {
        let found = match kept.list() {
            Ok(found) => found,
            Err(why) => {
                tracing::warn!(%why, "the kept sessions could not be listed");
                return false;
            }
        };
        let (silent, here): (Vec<_>, Vec<_>) =
            (found.into_iter()).partition(|one| one.state == KeptState::Unreachable);
        for one in here {
            self.restore_one(kept, one, agents);
        }
        // Each is given its time to answer, and the window waits for the last.
        let runtime = tokio::runtime::Handle::current();
        std::thread::scope(|scope| {
            for one in silent {
                let runtime = &runtime;
                scope.spawn(move || {
                    let _runtime = runtime.enter();
                    self.restore_one(kept, one, agents);
                });
            }
        });
        true
    }

    fn restore_one(
        &self,
        kept: &dyn KeptShells,
        KeptSession { id, state }: KeptSession,
        agents: Option<(&Arc<AgentSessions>, &dyn ScreenModel)>,
    ) {
        let slot = match self.sessions.reserve_as(id) {
            Ok(slot) => slot,
            // A later look finds those that this run opened too.
            Err(SessionError::Here(_)) => return,
            Err(error) => {
                // It goes on, and the next start may have a place for it.
                tracing::warn!(%id, %error, "a kept session is not shown");
                return;
            }
        };
        let meta = SessionMeta::local();
        let orphan;
        let (words, code, lost) = match state {
            KeptState::Here | KeptState::Unreachable => match kept.attach(id) {
                Ok((note, size, stream)) => {
                    let meta = SessionMeta {
                        agent: note.agent.is_some(),
                        ..meta
                    };
                    let slot = slot.with_size(size);
                    let back = note.agent.as_ref().zip(agents);
                    let back = back.and_then(|(agent, (list, screens))| {
                        let back = list.returning(agent, &tauminus_domain::HostRef::Local);
                        let back = back.inspect_err(|error| {
                            tracing::warn!(%id, %error, "a kept agent is not in the list");
                        });
                        Some((back.ok()?, list, screens))
                    });
                    let follower = back.as_ref().map(|(one, ..)| Arc::clone(&one.follower));
                    self.sessions.attach_kept(slot, stream, meta, follower);
                    if let Some((one, list, screens)) = back {
                        list.returned(one, id, screens, size, &self.sessions);
                    }
                    return;
                }
                Err(why) => {
                    tracing::warn!(%id, %why, "a kept session could not be reached");
                    let words = "This session does not answer. It may still run.";
                    (words, None, true)
                }
            },
            KeptState::Ended { code } => {
                ("This session ended while Tauminus was closed.", code, false)
            }
            KeptState::Lost { restarted: true } => (
                "This session ended because the computer restarted.",
                None,
                true,
            ),
            KeptState::Orphaned { pid } => {
                orphan = crate::held::orphan_words(pid);
                (&*orphan, None, true)
            }
            KeptState::Lost { restarted: false } => (
                "This session was lost: the process that kept it is gone.",
                None,
                true,
            ),
        };
        self.sessions
            .keep_ended(slot, meta, words, SessionEnd { code, lost });
        if !matches!(state, KeptState::Here | KeptState::Unreachable) {
            kept.forget(id);
        }
    }

    /// Starts a local shell and streams its output to `sink` until it exits.
    ///
    /// Launching a process blocks for the length of a fork and exec, so async
    /// callers should run this on a blocking thread. Must run inside a tokio
    /// runtime, which blocking threads spawned by tokio are.
    pub fn open(
        &self,
        shell: &LocalShell,
        size: TerminalSize,
        sink: impl OutputSink,
    ) -> Result<SessionId, SessionError> {
        let slot = self.sessions.reserve()?;
        let stream = self
            .launcher
            .launch_kept(slot.id(), shell, size, &HeldNote::default())
            .map_err(SessionError::Launch)?;
        Ok(self
            .sessions
            .attach(slot.with_size(size), stream, sink, SessionMeta::local()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionConfig;

    struct Unused;

    impl PtyLauncher for Unused {
        fn launch(
            &self,
            _: &LocalShell,
            _: TerminalSize,
        ) -> Result<crate::ports::TerminalStream, crate::ports::LaunchError> {
            unreachable!("no shell is started")
        }
    }

    struct Found(Vec<FoundShell>);

    impl ShellFinder for Found {
        fn shells(&self) -> Vec<FoundShell> {
            self.0.clone()
        }
    }

    fn shell(path: &str, default: bool) -> FoundShell {
        FoundShell {
            path: path.to_owned(),
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            default,
            args: vec!["-l".to_owned()],
        }
    }

    fn shells() -> LocalShells {
        LocalShells::new(
            Arc::new(Unused),
            Arc::new(SessionManager::new(SessionConfig::default())),
        )
        .with_finder(Arc::new(Found(vec![
            shell("/bin/zsh", true),
            shell("/bin/bash", false),
        ])))
    }

    fn in_folder() -> LocalShell {
        LocalShell {
            cwd: Some("/srv/api".into()),
            ..LocalShell::default()
        }
    }

    #[test]
    fn a_picked_shell_starts_in_the_same_folder_with_its_arguments() {
        let picked = shells().with_shell(in_folder(), Some("/bin/bash")).unwrap();
        assert_eq!(picked.program.as_deref(), Some("/bin/bash"));
        assert_eq!(picked.args, ["-l"]);
        assert_eq!(picked.cwd, in_folder().cwd);
    }

    #[test]
    fn no_pick_and_the_default_shell_start_as_before() {
        assert_eq!(shells().with_shell(in_folder(), None).unwrap(), in_folder());
        assert_eq!(
            shells().with_shell(in_folder(), Some("/bin/zsh")).unwrap(),
            in_folder()
        );
    }

    #[test]
    fn a_path_that_is_not_a_found_shell_is_refused() {
        for path in ["/usr/bin/python3", "/bin/bash -c id", "bash", ""] {
            assert_eq!(
                shells().with_shell(in_folder(), Some(path)),
                Err(UnknownShell(path.to_owned())),
                "{path}"
            );
        }
        // Without a finder nothing but the default starts.
        let bare = LocalShells::new(
            Arc::new(Unused),
            Arc::new(SessionManager::new(SessionConfig::default())),
        );
        assert_eq!(bare.shells(), []);
        assert!(bare.with_shell(in_folder(), Some("/bin/bash")).is_err());
    }
}
