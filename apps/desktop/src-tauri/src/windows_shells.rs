// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows PATH discovery shared by local shell launches and the launcher.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauminus_app::ports::{FoundShell, ShellFinder};
use tauminus_domain::preflight::HostInventory;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::preflight::{
    InventoryCache, LAUNCH_CHECK_BUDGET, PathCheck, ShellChecks, runnable_here,
};

#[derive(Clone)]
struct Snapshot {
    profiles: Vec<FoundShell>,
    updated: Instant,
    complete: bool,
}

#[derive(Clone)]
struct Scan {
    result: watch::Receiver<Snapshot>,
    previous: Vec<FoundShell>,
}

#[derive(Clone, Copy)]
pub(crate) enum Request<'a> {
    List,
    Launch(Option<&'a str>),
}

impl Request<'_> {
    fn satisfied(self, snapshot: &Snapshot) -> bool {
        snapshot.updated.elapsed() < REUSE
            && (snapshot.complete || self.matches(&snapshot.profiles))
    }

    fn matches(self, profiles: &[FoundShell]) -> bool {
        match self {
            Self::List => false,
            Self::Launch(None) => profiles.iter().any(|s| s.default),
            Self::Launch(Some(path)) => profiles.iter().any(|s| s.path.eq_ignore_ascii_case(path)),
        }
    }
}

pub(crate) struct WindowsShells {
    finder: Arc<dyn ShellFinder>,
    scan: Mutex<Option<Scan>>,
    checks: Arc<ShellChecks>,
}

// A launcher click and its following opens can share the result. A newly installed
// shell becomes visible on a later lookup without restarting the desktop.
const REUSE: Duration = Duration::from_secs(5);

impl WindowsShells {
    pub(crate) fn new(finder: Arc<dyn ShellFinder>) -> Self {
        Self {
            finder,
            scan: Mutex::new(None),
            checks: Arc::new(ShellChecks::new(4)),
        }
    }

    fn shared_scan(&self) -> Scan {
        let mut current = self
            .scan
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = if let Some(scan) = current.as_ref() {
            let snapshot = scan.result.borrow();
            if (snapshot.complete && snapshot.updated.elapsed() < REUSE)
                || (!snapshot.complete && scan.result.has_changed().is_ok())
            {
                return scan.clone();
            }
            snapshot.profiles.clone()
        } else {
            Vec::new()
        };
        let (sender, result) = watch::channel(Snapshot {
            profiles: Vec::new(),
            updated: Instant::now(),
            complete: false,
        });
        let finder = Arc::clone(&self.finder);
        // Each verified path is observable even if a later PATH lookup never returns.
        tokio::task::spawn_blocking(move || {
            finder.visit_shells(&mut |shell| {
                sender.send_modify(|s| {
                    if s.profiles.is_empty() {
                        s.updated = Instant::now();
                    }
                    s.profiles.push(shell);
                });
            });
            sender.send_modify(|s| {
                s.complete = true;
                if s.profiles.is_empty() {
                    s.updated = Instant::now();
                }
            });
        });
        let scan = Scan { result, previous };
        *current = Some(scan.clone());
        scan
    }

    async fn native_until(&self, deadline: Instant, request: Request<'_>) -> Vec<FoundShell> {
        let Scan {
            result,
            mut previous,
        } = self.shared_scan();
        {
            let partial = result.borrow();
            if !partial.complete && partial.updated.elapsed() >= REUSE {
                // Revalidate the latest default first, even when the older default still runs.
                let mut latest = partial.profiles.clone();
                append_missing(&mut latest, &previous);
                previous = latest;
            }
        }
        let mut updates = result.clone();
        let fresh = async {
            let snapshot =
                tokio::time::timeout_at(deadline, updates.wait_for(|s| request.satisfied(s)))
                    .await
                    .ok()?
                    .ok()?;
            Some(snapshot.profiles.clone())
        };
        let cached = async {
            let paths = previous.iter().map(|s| s.path.clone()).collect();
            let check: Arc<PathCheck> = Arc::new(runnable_here);
            let runnable = self.checks.run(paths, &check, deadline).await;
            previous
                .into_iter()
                .zip(runnable)
                .filter_map(|(shell, valid)| (valid == Some(true)).then_some(shell))
                .collect::<Vec<_>>()
        };
        tokio::pin!(fresh, cached);
        let verified = tokio::select! {
            biased;
            current = &mut fresh => match current {
                Some(profiles) => return profiles,
                None => cached.await,
            },
            verified = &mut cached => {
                if request.matches(&verified) { return verified; }
                if let Some(profiles) = fresh.await { return profiles; }
                verified
            }
        };
        let partial = result.borrow();
        if partial.updated.elapsed() >= REUSE {
            return verified;
        }
        let mut profiles = partial.profiles.clone();
        append_missing(&mut profiles, &verified);
        profiles
    }

    pub(crate) async fn profiles(
        &self,
        cache: &InventoryCache,
        request: Request<'_>,
    ) -> Result<Vec<FoundShell>, crate::ipc::CommandError> {
        let deadline = Instant::now() + LAUNCH_CHECK_BUDGET;
        let inventory = cache.local_for_launch_until(deadline);
        let native = self.native_until(deadline, request);
        tokio::pin!(inventory, native);
        let (inventory, native) = tokio::select! {
            inventory = &mut inventory => {
                if let (Ok(Some(facts)), Request::Launch(requested)) = (&inventory, request)
                    && requested.or(facts.default_shell.as_deref()).and_then(|path| facts.shell(path)).is_some()
                {
                    return merge(Some(facts), &[], request);
                }
                (inventory, native.await)
            }
            native = &mut native => (inventory.await, native),
        };
        match (inventory, request) {
            (Ok(facts), _) => merge(facts.as_ref(), &native, request),
            (Err(error), Request::Launch(None)) => Err(error),
            // The launcher passes a path for every unmarked row. Keep verified shells
            // available as explicit choices while the preference cannot be read.
            (Err(_), _) => Ok(explicit_choices(native)),
        }
    }
}

fn explicit_choices(mut profiles: Vec<FoundShell>) -> Vec<FoundShell> {
    for shell in &mut profiles {
        shell.default = false;
    }
    profiles
}

fn append_missing(profiles: &mut Vec<FoundShell>, extra: &[FoundShell]) {
    let has_default = profiles.iter().any(|p| p.default);
    for shell in extra {
        if !profiles
            .iter()
            .any(|p| p.path.eq_ignore_ascii_case(&shell.path))
        {
            profiles.push(FoundShell {
                default: !has_default && shell.default,
                ..shell.clone()
            });
        }
    }
}

pub(super) fn merge(
    inventory: Option<&HostInventory>,
    native: &[FoundShell],
    request: Request<'_>,
) -> Result<Vec<FoundShell>, crate::ipc::CommandError> {
    let saved = inventory.and_then(|i| i.default_shell.as_deref());
    let mut profiles: Vec<_> = inventory
        .into_iter()
        .flat_map(HostInventory::launch_shells)
        .map(|s| FoundShell {
            name: s.name.clone(),
            path: s.path.clone(),
            args: s.args.clone(),
            default: false,
        })
        .collect();
    for shell in native {
        let default = shell.default;
        if let Some(existing) = profiles
            .iter_mut()
            .find(|s| s.path.eq_ignore_ascii_case(&shell.path))
        {
            existing.default |= default;
        } else {
            profiles.push(FoundShell {
                default,
                ..shell.clone()
            });
        }
    }
    if let Some(path) = saved {
        if let Some(selected) = profiles
            .iter()
            .position(|p| p.path.eq_ignore_ascii_case(path))
        {
            for (index, shell) in profiles.iter_mut().enumerate() {
                shell.default = index == selected;
            }
        } else if matches!(request, Request::Launch(choice) if choice.is_none_or(|picked| picked.eq_ignore_ascii_case(path)))
        {
            return Err(crate::ipc::CommandError::new(
                crate::ipc::ErrorCode::Unavailable,
                "The saved local shell could not be verified. Try again.",
            ));
        } else {
            return Ok(explicit_choices(profiles));
        }
    }
    if !profiles.iter().any(|s| s.default) && !profiles.is_empty() {
        // A slow native scan leaves the already validated inventory usable. Keep
        // the Windows PowerShell priority even when the probe tags CMD as login.
        let login = inventory.and_then(HostInventory::default_launch);
        let at = ["pwsh.exe", "powershell.exe"]
            .into_iter()
            .find_map(|name| {
                profiles.iter().position(|s| {
                    s.path
                        .rsplit(['\\', '/'])
                        .next()
                        .is_some_and(|file| file.eq_ignore_ascii_case(name))
                })
            })
            .or_else(|| {
                profiles
                    .iter()
                    .position(|s| login.is_some_and(|l| s.path == l.path))
            })
            .unwrap_or(0);
        profiles[at].default = true;
    }
    profiles.sort_by_key(|s| !s.default);
    Ok(profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unavailable_preference_store_needs_an_explicit_shell() {
        struct Installed(FoundShell);
        impl ShellFinder for Installed {
            fn shells(&self) -> Vec<FoundShell> {
                vec![self.0.clone()]
            }
        }
        let pwsh = FoundShell {
            name: "pwsh".into(),
            path: r"C:\Store\pwsh.exe".into(),
            args: Vec::new(),
            default: true,
        };
        let resolver = WindowsShells::new(Arc::new(Installed(pwsh.clone())));
        let unavailable = InventoryCache(None);
        let default = resolver.profiles(&unavailable, Request::Launch(None)).await;
        assert_eq!(
            default.unwrap_err().code,
            crate::ipc::ErrorCode::Unavailable
        );
        let choices = resolver
            .profiles(&unavailable, Request::List)
            .await
            .unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].path, pwsh.path);
        assert!(!choices[0].default);
        let explicit = resolver
            .profiles(&unavailable, Request::Launch(Some(&choices[0].path)))
            .await
            .unwrap();
        assert_eq!(explicit, choices);
    }

    #[test]
    fn an_unverified_saved_shell_needs_exact_native_evidence_before_a_default_launch() {
        let cmd = FoundShell {
            name: "cmd".into(),
            path: r"C:\Windows\System32\cmd.exe".into(),
            args: Vec::new(),
            default: false,
        };
        let pwsh = FoundShell {
            name: "pwsh".into(),
            path: r"C:\Store\pwsh.exe".into(),
            args: Vec::new(),
            default: true,
        };
        let inventory = HostInventory {
            default_shell: Some(cmd.path.clone()),
            ..HostInventory::default()
        };
        let choices = merge(Some(&inventory), std::slice::from_ref(&pwsh), Request::List).unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].path, pwsh.path);
        assert!(!choices[0].default);
        for request in [Request::Launch(None), Request::Launch(Some(&cmd.path))] {
            let error = merge(Some(&inventory), std::slice::from_ref(&pwsh), request).unwrap_err();
            assert_eq!(error.code, crate::ipc::ErrorCode::Unavailable);
            let verified = merge(Some(&inventory), &[pwsh.clone(), cmd.clone()], request).unwrap();
            assert_eq!(verified[0].path, cmd.path);
            assert!(verified[0].default);
        }
        assert!(
            merge(
                Some(&inventory),
                std::slice::from_ref(&pwsh),
                Request::Launch(Some(&pwsh.path))
            )
            .is_ok()
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_blocked_refresh_keeps_only_native_profiles_that_are_still_runnable() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Refresh {
            first: Vec<FoundShell>,
            calls: AtomicUsize,
            release: Mutex<std::sync::mpsc::Receiver<()>>,
        }
        impl ShellFinder for Refresh {
            fn shells(&self) -> Vec<FoundShell> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    return self.first.clone();
                }
                let _ = self.release.lock().unwrap().recv();
                Vec::new()
            }
        }
        let removed =
            std::env::temp_dir().join(format!("tauminus-removed-shell-{}.exe", std::process::id()));
        std::fs::write(&removed, []).unwrap();
        let native = FoundShell {
            name: "pwsh".into(),
            path: std::env::current_exe().unwrap().to_str().unwrap().into(),
            args: Vec::new(),
            default: true,
        };
        let gone = FoundShell {
            path: removed.to_str().unwrap().into(),
            default: false,
            ..native.clone()
        };
        let (release, wait) = std::sync::mpsc::channel();
        let finder = Arc::new(Refresh {
            first: vec![native.clone(), gone.clone()],
            calls: AtomicUsize::new(0),
            release: Mutex::new(wait),
        });
        let handle = WindowsShells::new(finder.clone());
        assert_eq!(
            handle
                .native_until(Instant::now() + LAUNCH_CHECK_BUDGET, Request::List)
                .await,
            [native.clone(), gone]
        );
        std::fs::remove_file(removed).unwrap();
        tokio::time::sleep(REUSE).await;
        for _ in 0..2 {
            let profiles = handle
                .native_until(Instant::now() + LAUNCH_CHECK_BUDGET, Request::List)
                .await;
            assert_eq!(profiles, std::slice::from_ref(&native));
        }
        assert_eq!(finder.calls.load(Ordering::SeqCst), 2);
        drop(release);
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn a_blocked_refresh_keeps_its_new_default_after_revalidation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Refresh {
            old: FoundShell,
            new: FoundShell,
            calls: AtomicUsize,
            wait: Mutex<std::sync::mpsc::Receiver<()>>,
        }
        impl ShellFinder for Refresh {
            fn shells(&self) -> Vec<FoundShell> {
                unreachable!("use the streaming finder")
            }
            fn visit_shells(&self, found: &mut dyn FnMut(FoundShell)) {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    found(self.old.clone());
                } else {
                    found(self.new.clone());
                    let _ = self.wait.lock().unwrap().recv();
                }
            }
        }
        let old = FoundShell {
            name: "previous".into(),
            path: std::env::var("ComSpec").unwrap(),
            args: Vec::new(),
            default: true,
        };
        let new = FoundShell {
            name: "new".into(),
            path: std::env::current_exe().unwrap().to_str().unwrap().into(),
            ..old.clone()
        };
        let (release, wait) = std::sync::mpsc::channel();
        let finder = Arc::new(Refresh {
            old: old.clone(),
            new: new.clone(),
            calls: AtomicUsize::new(0),
            wait: Mutex::new(wait),
        });
        let shells = WindowsShells::new(finder.clone());
        let mut first = shells.shared_scan().result;
        first.wait_for(|s| s.complete).await.unwrap();
        tokio::time::advance(REUSE).await;
        let mut refresh = shells.shared_scan().result;
        refresh.wait_for(|s| !s.profiles.is_empty()).await.unwrap();
        for elapsed in [Duration::ZERO, REUSE] {
            tokio::time::advance(elapsed).await;
            let profiles = shells
                .native_until(Instant::now() + LAUNCH_CHECK_BUDGET, Request::Launch(None))
                .await;
            assert_eq!(profiles.iter().find(|s| s.default), Some(&new));
            if elapsed == REUSE {
                assert!(profiles.iter().any(|s| s.path == old.path && !s.default));
            }
        }
        assert_eq!(finder.calls.load(Ordering::SeqCst), 2);
        drop(release);
    }

    #[tokio::test(start_paused = true)]
    async fn a_verified_default_does_not_wait_for_optional_shells() {
        struct OptionalLookup {
            started: std::sync::mpsc::Sender<()>,
            release: Mutex<std::sync::mpsc::Receiver<()>>,
            default: FoundShell,
        }
        impl ShellFinder for OptionalLookup {
            fn shells(&self) -> Vec<FoundShell> {
                unreachable!("use the streaming finder")
            }
            fn visit_shells(&self, found: &mut dyn FnMut(FoundShell)) {
                found(self.default.clone());
                self.started.send(()).unwrap();
                let _ = self.release.lock().unwrap().recv();
            }
        }
        let default = FoundShell {
            name: "pwsh".into(),
            path: r"C:\Store\pwsh.exe".into(),
            args: Vec::new(),
            default: true,
        };
        let (release, wait) = std::sync::mpsc::channel();
        let (started, optional) = std::sync::mpsc::channel();
        let shells = WindowsShells::new(Arc::new(OptionalLookup {
            default: default.clone(),
            started,
            release: Mutex::new(wait),
        }));
        let _scan = shells.shared_scan();
        optional.recv_timeout(Duration::from_secs(5)).unwrap();
        let start = Instant::now();
        for requested in [None, Some(default.path.as_str())] {
            assert_eq!(
                shells
                    .native_until(start + LAUNCH_CHECK_BUDGET, Request::Launch(requested))
                    .await,
                std::slice::from_ref(&default)
            );
            assert_eq!(
                start.elapsed(),
                Duration::ZERO,
                "optional discovery delayed opening the shell"
            );
        }
        drop(release);
    }

    #[tokio::test(start_paused = true)]
    async fn callers_leave_the_shared_scan_at_their_deadline() {
        struct Blocked(Mutex<std::sync::mpsc::Receiver<()>>);
        impl ShellFinder for Blocked {
            fn shells(&self) -> Vec<FoundShell> {
                let _ = self.0.lock().unwrap().recv();
                Vec::new()
            }
        }
        let (release, wait) = std::sync::mpsc::channel();
        let shells = Arc::new(WindowsShells::new(Arc::new(Blocked(Mutex::new(wait)))));
        let start = Instant::now();
        let first = Arc::clone(&shells);
        let pending = tokio::spawn(async move {
            first
                .native_until(start + LAUNCH_CHECK_BUDGET, Request::List)
                .await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(
            LAUNCH_CHECK_BUDGET
                .checked_sub(Duration::from_millis(1))
                .unwrap(),
        )
        .await;
        assert!(!pending.is_finished());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(pending.await.unwrap(), []);
        assert_eq!(start.elapsed(), LAUNCH_CHECK_BUDGET);
        drop(release);
    }
}
