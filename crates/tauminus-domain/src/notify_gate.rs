// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Device-local notification decisions (spec 17). Callers supply monotonic elapsed time.
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use crate::{ProjectId, SessionKey};

/// Wait for a result to settle before disturbing the user.
pub const HOLD: Duration = Duration::from_millis(1500);
const INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    NeedsInput,
    Completed,
    Failed,
    Interrupted,
}

impl Notice {
    #[must_use]
    pub const fn setting(self) -> &'static str {
        match self {
            Self::NeedsInput => "notify.input",
            Self::Completed => "notify.completed",
            Self::Failed => "notify.failed",
            Self::Interrupted => "notify.interrupted",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NeedsInput => "Needs input",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Interrupted => "Interrupted",
        }
    }
}

#[derive(Debug, Default)]
struct Session {
    pending: Option<(Duration, Notice)>,
    last: Option<Duration>,
    muted: bool,
    cancelled: bool,
}

/// Holds at most one candidate per session. Project deadlines expire in insertion order.
#[derive(Debug, Default)]
pub struct NotifyGate {
    sessions: HashMap<SessionKey, Session>,
    projects: HashMap<ProjectId, Duration>,
    expiry: VecDeque<(Duration, ProjectId)>,
    shown: Option<SessionKey>,
}

impl NotifyGate {
    pub fn shown(&mut self, key: Option<SessionKey>) {
        if let Some(key) = &key {
            self.seen(key);
        }
        self.shown = key;
    }

    pub fn seen(&mut self, key: &SessionKey) {
        if let Some(s) = self.sessions.get_mut(key) {
            s.pending = None;
        }
    }

    pub fn cancel(&mut self, key: &SessionKey) {
        let s = self.sessions.entry(key.clone()).or_default();
        s.cancelled = true;
        s.pending = None;
    }

    pub fn working(&mut self, key: &SessionKey) {
        if let Some(s) = self.sessions.get_mut(key) {
            s.cancelled = false;
            s.pending = None;
        }
    }

    #[must_use]
    pub fn is_muted(&self, key: &SessionKey) -> bool {
        self.sessions.get(key).is_some_and(|session| session.muted)
    }

    pub fn mute(&mut self, key: &SessionKey, muted: bool) {
        let s = self.sessions.entry(key.clone()).or_default();
        s.muted = muted;
        if muted {
            s.pending = None;
        }
    }

    pub fn remove(&mut self, key: &SessionKey) {
        self.sessions.remove(key);
        if self.shown.as_ref() == Some(key) {
            self.shown = None;
        }
    }

    /// Returns the candidate deadline. A repeated status is filtered by the event source.
    pub fn report(&mut self, now: Duration, key: &SessionKey, kind: Notice) -> Option<Duration> {
        let s = self.sessions.entry(key.clone()).or_default();
        s.pending = None;
        if s.muted || s.cancelled || self.shown.as_ref() == Some(key) {
            return None;
        }
        let due = if kind == Notice::NeedsInput {
            now
        } else {
            now.saturating_add(HOLD)
        };
        s.pending = Some((due, kind));
        Some(due)
    }

    /// Resolve the currently pending report, rechecking settings at dispatch.
    pub fn take(
        &mut self,
        now: Duration,
        key: &SessionKey,
        project: Option<&ProjectId>,
        enabled: impl FnOnce(Notice) -> bool,
    ) -> Option<Notice> {
        let s = self.sessions.get_mut(key)?;
        let (due, kind) = s.pending?;
        if now < due {
            return None;
        }
        s.pending = None;
        if self.shown.as_ref() == Some(key) || s.muted || s.cancelled || !enabled(kind) {
            return None;
        }
        // Each successful dispatch enqueues at most one deadline. Retire at most one
        // here too, even when a burst of projects expired at the same instant.
        if let Some((until, id)) = self.expiry.pop_front_if(|(until, _)| *until <= now)
            && self.projects.get(&id) == Some(&until)
        {
            self.projects.remove(&id);
        }
        if s.last
            .is_some_and(|last| now.saturating_sub(last) < INTERVAL)
            || project
                .and_then(|id| self.projects.get(id))
                .is_some_and(|until| now < *until)
        {
            return None;
        }
        s.last = Some(now);
        if let Some(id) = project {
            let until = now.saturating_add(INTERVAL);
            self.projects.insert(id.clone(), until);
            self.expiry.push_back((until, id.clone()));
        }
        Some(kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_launch::LaunchToken;
    use crate::{HostRef, RuntimeId, RuntimeInstance};
    fn key(id: &str) -> SessionKey {
        SessionKey::new(
            HostRef::Local,
            RuntimeInstance::plain_agent(&LaunchToken::from_bytes([1; 16])),
            RuntimeId::parse(id).unwrap(),
        )
    }
    #[test]
    fn a_new_turn_seen_focus_and_cancel_each_discard_a_held_result() {
        let key = key("1");
        let before_hold = HOLD.checked_sub(Duration::from_millis(1)).unwrap();
        for interrupt in 0..4 {
            let mut gate = NotifyGate::default();
            assert_eq!(
                gate.report(Duration::ZERO, &key, Notice::Completed),
                Some(HOLD)
            );
            assert_eq!(gate.take(before_hold, &key, None, |_| true), None);
            match interrupt {
                0 => gate.working(&key),
                1 => gate.seen(&key),
                2 => {
                    gate.shown(Some(key.clone()));
                    gate.shown(None);
                }
                _ => gate.cancel(&key),
            }
            assert_eq!(gate.take(HOLD, &key, None, |_| true), None);
        }
    }

    #[test]
    fn renewing_a_project_in_a_backlog_keeps_its_new_deadline() {
        let mut gate = NotifyGate::default();
        let target = ProjectId::parse("project-63").unwrap();
        let send =
            |gate: &mut NotifyGate, now, session: &SessionKey, project: Option<&ProjectId>| {
                gate.report(now, session, Notice::NeedsInput);
                gate.take(now, session, project, |_| true)
            };
        for i in 0..64 {
            let id = ProjectId::parse(&format!("project-{i}")).unwrap();
            assert!(send(&mut gate, Duration::ZERO, &key(&i.to_string()), Some(&id)).is_some());
        }
        assert!(send(&mut gate, INTERVAL, &key("renew"), Some(&target)).is_some());
        // Exactly one retired and one added on renewal. The old deadline is still queued.
        assert_eq!(gate.expiry.len(), 64);
        let before = INTERVAL + Duration::from_secs(4);
        for _ in 0..63 {
            assert_eq!(send(&mut gate, before, &key("other"), Some(&target)), None);
        }
        assert_eq!(gate.expiry.len(), 1);
        assert_eq!(gate.projects.get(&target), Some(&(INTERVAL * 2)));
        assert!(send(&mut gate, INTERVAL * 2, &key("other"), Some(&target)).is_some());
    }

    #[test]
    fn focus_mute_preferences_and_session_and_project_cooldowns_apply_at_delivery() {
        let mut gate = NotifyGate::default();
        let a = key("1");
        let b = key("2");
        let p = ProjectId::parse("my-project").unwrap();
        gate.shown(Some(a.clone()));
        assert_eq!(gate.report(Duration::ZERO, &a, Notice::NeedsInput), None);
        gate.shown(None);
        gate.mute(&a, true);
        assert_eq!(gate.report(Duration::ZERO, &a, Notice::Failed), None);
        gate.mute(&a, false);
        for (key, time, enabled, expected) in [
            (&a, 0, false, false),
            (&a, 0, true, true),
            (&a, 3, true, false),
            (&b, 3, true, false),
            (&b, 5, true, true),
        ] {
            let now = Duration::from_secs(time);
            gate.report(now, key, Notice::NeedsInput);
            assert_eq!(
                gate.take(now, key, Some(&p), |_| enabled).is_some(),
                expected
            );
        }
    }
}
