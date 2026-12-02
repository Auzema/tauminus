// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-memory [`StateStore`] for tests. It passes the same contract suite
//! as the SQLite adapter ([`super::contract`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::{
    DeviceClass, InventoryCacheRecord, MAX_INVENTORY_HOSTS, MAX_MAPPINGS, MAX_RECENT_KINDS,
    MAX_RECENTS_PER_KIND, MAX_SEEN_MARKS, MAX_SESSIONS, MAX_SETTINGS, MAX_TABS, MAX_WORKSPACES,
    QuarantineNotice, RecentRecord, SessionRecord, StateError, StateStore, TabRecord,
    WorkspaceRecord, check_inventory, check_key, check_layout, check_lookup, check_pane_tree,
    check_replacement, check_seen, check_setting,
};
use crate::ports::BoxFuture;

#[derive(Debug, Default)]
struct Inner {
    workspaces: BTreeMap<String, WorkspaceRecord>,
    tabs: BTreeMap<String, TabRecord>,
    pane_trees: BTreeMap<String, String>,
    layouts: BTreeMap<DeviceClass, String>,
    settings: BTreeMap<String, String>,
    sessions: BTreeMap<String, SessionRecord>,
    seen: BTreeMap<String, u64>,
    mappings: BTreeMap<String, String>,
    inventory: BTreeMap<String, InventoryCacheRecord>,
    recents: BTreeMap<String, Vec<RecentRecord>>,
    notice: Option<QuarantineNotice>,
    /// Test hooks: calls to these fail with `Unavailable` while set.
    fail_setting_deletes: bool,
    fail_settings_reads: bool,
    fail_make_durable: bool,
    /// The settings as they were at the last `make_durable` call.
    settings_at_barrier: Option<BTreeMap<String, String>>,
    /// `put_setting` commits this long after it is called, on a task the
    /// caller cannot cancel, as a slow disk finishing after a timeout would.
    put_setting_delay: std::time::Duration,
}

/// The state store held in memory. Calls apply when made, under one lock.
#[derive(Debug, Default)]
pub struct MemoryStateStore {
    inner: Arc<Mutex<Inner>>,
}

impl MemoryStateStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A store that starts with a quarantine notice pending.
    #[must_use]
    pub fn with_notice(notice: QuarantineNotice) -> Self {
        let store = Self::default();
        store.lock().notice = Some(notice);
        store
    }

    /// Makes `delete_setting` fail, to test a failure between two writes.
    pub fn fail_setting_deletes(&self, fail: bool) {
        self.lock().fail_setting_deletes = fail;
    }

    /// Makes `make_durable` fail, to test a barrier that cannot be reached.
    pub fn fail_make_durable(&self, fail: bool) {
        self.lock().fail_make_durable = fail;
    }

    /// The device settings as they were when `make_durable` last ran, to
    /// check what the barrier covered.
    pub fn settings_at_barrier(&self) -> Option<BTreeMap<String, String>> {
        self.lock().settings_at_barrier.clone()
    }

    /// Makes `put_setting` commit `delay` after the call, even when the caller
    /// stops waiting for it.
    pub fn set_put_setting_delay(&self, delay: std::time::Duration) {
        self.lock().put_setting_delay = delay;
    }

    /// Makes `settings` fail, to test a device store that cannot be read.
    pub fn fail_settings_reads(&self, fail: bool) {
        self.lock().fail_settings_reads = fail;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Inner) -> Result<T, StateError>,
    ) -> BoxFuture<'_, Result<T, StateError>> {
        let result = f(&mut self.lock());
        Box::pin(std::future::ready(result))
    }
}

fn full<V>(
    map: &BTreeMap<String, V>,
    key: &str,
    max: usize,
    what: &'static str,
) -> Result<(), StateError> {
    if !map.contains_key(key) && map.len() >= max {
        return Err(StateError::Limit { what, max });
    }
    Ok(())
}

impl StateStore for MemoryStateStore {
    fn put_workspace(&self, workspace: WorkspaceRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            workspace.check()?;
            full(&s.workspaces, &workspace.id, MAX_WORKSPACES, "workspaces")?;
            s.workspaces.insert(workspace.id.clone(), workspace);
            Ok(())
        })
    }

    fn workspaces(&self) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StateError>> {
        self.run(|s| {
            let mut all: Vec<_> = s.workspaces.values().cloned().collect();
            all.sort_by(|a, b| (a.position, &a.id).cmp(&(b.position, &b.id)));
            Ok(all)
        })
    }

    fn delete_workspace(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(|s| {
            check_lookup("key", &id)?;
            let existed = s.workspaces.remove(&id).is_some();
            let gone: Vec<String> = s
                .tabs
                .values()
                .filter(|t| t.workspace_id == id)
                .map(|t| t.id.clone())
                .collect();
            for tab in gone {
                s.tabs.remove(&tab);
                s.pane_trees.remove(&tab);
            }
            Ok(existed)
        })
    }

    fn put_tab(&self, tab: TabRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            tab.check()?;
            if !s.workspaces.contains_key(&tab.workspace_id) {
                return Err(StateError::Missing("workspace"));
            }
            full(&s.tabs, &tab.id, MAX_TABS, "tabs")?;
            s.tabs.insert(tab.id.clone(), tab);
            Ok(())
        })
    }

    fn tabs(&self, workspace_id: String) -> BoxFuture<'_, Result<Vec<TabRecord>, StateError>> {
        self.run(|s| {
            check_lookup("key", &workspace_id)?;
            let mut all: Vec<_> = s
                .tabs
                .values()
                .filter(|t| t.workspace_id == workspace_id)
                .cloned()
                .collect();
            all.sort_by(|a, b| (a.position, &a.id).cmp(&(b.position, &b.id)));
            Ok(all)
        })
    }

    fn all_tabs(&self) -> BoxFuture<'_, Result<Vec<TabRecord>, StateError>> {
        self.run(|s| {
            let mut all: Vec<_> = s.tabs.values().cloned().collect();
            all.sort_by(|a, b| {
                (&a.workspace_id, a.position, &a.id).cmp(&(&b.workspace_id, b.position, &b.id))
            });
            Ok(all)
        })
    }

    fn replace_workspace(
        &self,
        workspace: WorkspaceRecord,
        tabs: Vec<TabRecord>,
        pane_trees: Vec<(String, String)>,
    ) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            check_replacement(&workspace, &tabs, &pane_trees)?;
            full(&s.workspaces, &workspace.id, MAX_WORKSPACES, "workspaces")?;
            if tabs.iter().any(|t| {
                s.tabs
                    .get(&t.id)
                    .is_some_and(|old| old.workspace_id != workspace.id)
            }) {
                return Err(StateError::Invalid {
                    what: "tab id",
                    why: "another workspace uses it",
                });
            }
            let others = s
                .tabs
                .values()
                .filter(|t| t.workspace_id != workspace.id)
                .count();
            if others + tabs.len() > MAX_TABS {
                return Err(StateError::Limit {
                    what: "tabs",
                    max: MAX_TABS,
                });
            }
            let old: Vec<String> = s
                .tabs
                .values()
                .filter(|t| t.workspace_id == workspace.id)
                .map(|t| t.id.clone())
                .collect();
            for id in old {
                s.tabs.remove(&id);
                s.pane_trees.remove(&id);
            }
            for tab in tabs {
                s.tabs.insert(tab.id.clone(), tab);
            }
            for (tab_id, tree) in pane_trees {
                s.pane_trees.insert(tab_id, tree);
            }
            s.workspaces.insert(workspace.id.clone(), workspace);
            Ok(())
        })
    }

    fn delete_tab(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(|s| {
            check_lookup("key", &id)?;
            s.pane_trees.remove(&id);
            Ok(s.tabs.remove(&id).is_some())
        })
    }

    fn put_pane_tree(&self, tab_id: String, tree: String) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            check_key("tab id", &tab_id)?;
            check_pane_tree(&tree)?;
            if !s.tabs.contains_key(&tab_id) {
                return Err(StateError::Missing("tab"));
            }
            s.pane_trees.insert(tab_id, tree);
            Ok(())
        })
    }

    fn pane_tree(&self, tab_id: String) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(|s| {
            check_lookup("key", &tab_id)?;
            Ok(s.pane_trees.get(&tab_id).cloned())
        })
    }

    fn put_layout(
        &self,
        class: DeviceClass,
        layout: String,
    ) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            check_layout(&layout)?;
            s.layouts.insert(class, layout);
            Ok(())
        })
    }

    fn layout(&self, class: DeviceClass) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(|s| Ok(s.layouts.get(&class).cloned()))
    }

    fn put_setting(&self, id: String, value: String) -> BoxFuture<'_, Result<(), StateError>> {
        let delay = self.lock().put_setting_delay;
        if !delay.is_zero() {
            let inner = Arc::clone(&self.inner);
            let task = tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let mut s = inner.lock().unwrap_or_else(PoisonError::into_inner);
                check_setting(&id, &value)?;
                full(&s.settings, &id, MAX_SETTINGS, "settings")?;
                s.settings.insert(id, value);
                Ok(())
            });
            return Box::pin(async move {
                task.await
                    .map_err(|e| StateError::Database(e.to_string()))?
            });
        }
        self.run(|s| {
            check_setting(&id, &value)?;
            full(&s.settings, &id, MAX_SETTINGS, "settings")?;
            s.settings.insert(id, value);
            Ok(())
        })
    }

    fn setting(&self, id: String) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(|s| {
            check_lookup("key", &id)?;
            Ok(s.settings.get(&id).cloned())
        })
    }

    fn settings(&self) -> BoxFuture<'_, Result<Vec<(String, String)>, StateError>> {
        self.run(|s| {
            if s.fail_settings_reads {
                return Err(StateError::Unavailable("reads are failing".to_owned()));
            }
            Ok(s.settings
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect())
        })
    }

    fn delete_setting(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(|s| {
            check_lookup("key", &id)?;
            if s.fail_setting_deletes {
                return Err(StateError::Unavailable("deletes are failing".to_owned()));
            }
            Ok(s.settings.remove(&id).is_some())
        })
    }

    fn make_durable(&self) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            s.settings_at_barrier = Some(s.settings.clone());
            if s.fail_make_durable {
                return Err(StateError::Unavailable("the barrier is failing".to_owned()));
            }
            Ok(())
        })
    }

    fn put_session(&self, session: SessionRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            session.check()?;
            full(&s.sessions, &session.id, MAX_SESSIONS, "session records")?;
            s.sessions.insert(session.id.clone(), session);
            Ok(())
        })
    }

    fn session(&self, id: String) -> BoxFuture<'_, Result<Option<SessionRecord>, StateError>> {
        self.run(|s| {
            check_lookup("key", &id)?;
            Ok(s.sessions.get(&id).cloned())
        })
    }

    fn sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StateError>> {
        self.run(|s| Ok(s.sessions.values().cloned().collect()))
    }

    fn delete_session(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(|s| {
            check_lookup("key", &id)?;
            Ok(s.sessions.remove(&id).is_some())
        })
    }

    fn note_seen(&self, session_id: String, seq: u64) -> BoxFuture<'_, Result<u64, StateError>> {
        self.run(|s| {
            check_seen(&session_id, seq)?;
            full(&s.seen, &session_id, MAX_SEEN_MARKS, "seen marks")?;
            let mark = s.seen.entry(session_id).or_insert(seq);
            *mark = (*mark).max(seq);
            Ok(*mark)
        })
    }

    fn seen(&self, session_id: String) -> BoxFuture<'_, Result<Option<u64>, StateError>> {
        self.run(|s| {
            check_lookup("key", &session_id)?;
            Ok(s.seen.get(&session_id).copied())
        })
    }

    fn forget_seen(&self, session_id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(|s| {
            check_lookup("key", &session_id)?;
            Ok(s.seen.remove(&session_id).is_some())
        })
    }

    fn put_mapping(
        &self,
        session_id: String,
        project_id: String,
    ) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            check_key("session id", &session_id)?;
            check_key("project id", &project_id)?;
            full(&s.mappings, &session_id, MAX_MAPPINGS, "mappings")?;
            s.mappings.insert(session_id, project_id);
            Ok(())
        })
    }

    fn mapping(&self, session_id: String) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(|s| {
            check_lookup("key", &session_id)?;
            Ok(s.mappings.get(&session_id).cloned())
        })
    }

    fn mappings(&self) -> BoxFuture<'_, Result<Vec<(String, String)>, StateError>> {
        self.run(|s| {
            Ok(s.mappings
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect())
        })
    }

    fn delete_mapping(&self, session_id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(|s| {
            check_lookup("key", &session_id)?;
            Ok(s.mappings.remove(&session_id).is_some())
        })
    }

    fn put_inventory(
        &self,
        host_id: String,
        entry: InventoryCacheRecord,
    ) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            check_inventory(&host_id, &entry)?;
            full(
                &s.inventory,
                &host_id,
                MAX_INVENTORY_HOSTS,
                "cached inventories",
            )?;
            s.inventory.insert(host_id, entry);
            Ok(())
        })
    }

    fn inventory(
        &self,
        host_id: String,
    ) -> BoxFuture<'_, Result<Option<InventoryCacheRecord>, StateError>> {
        self.run(|s| {
            check_lookup("key", &host_id)?;
            Ok(s.inventory.get(&host_id).cloned())
        })
    }

    fn delete_inventory(&self, host_id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(|s| {
            check_lookup("key", &host_id)?;
            Ok(s.inventory.remove(&host_id).is_some())
        })
    }

    fn push_recent(&self, recent: RecentRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            recent.check()?;
            if !s.recents.contains_key(&recent.kind) && s.recents.len() >= MAX_RECENT_KINDS {
                return Err(StateError::Limit {
                    what: "recent kinds",
                    max: MAX_RECENT_KINDS,
                });
            }
            let list = s.recents.entry(recent.kind.clone()).or_default();
            list.retain(|r| r.item != recent.item);
            list.push(recent);
            list.sort_by(|a, b| b.used_ms.cmp(&a.used_ms).then_with(|| a.item.cmp(&b.item)));
            list.truncate(MAX_RECENTS_PER_KIND);
            Ok(())
        })
    }

    fn recents(&self, kind: String) -> BoxFuture<'_, Result<Vec<RecentRecord>, StateError>> {
        self.run(|s| {
            check_lookup("key", &kind)?;
            Ok(s.recents.get(&kind).cloned().unwrap_or_default())
        })
    }

    fn pending_notice(&self) -> BoxFuture<'_, Result<Option<QuarantineNotice>, StateError>> {
        self.run(|s| Ok(s.notice.clone()))
    }

    fn dismiss_notice(&self) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(|s| {
            s.notice = None;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::state::contract::Fixture;

    fn make() -> Fixture {
        (Arc::new(MemoryStateStore::new()), Box::new(()))
    }

    crate::state_store_contract_tests!(make);

    #[tokio::test]
    async fn a_pending_notice_stays_until_it_is_dismissed() {
        let notice = QuarantineNotice {
            folder: "/data".into(),
            files: vec!["state.db.broken-20261201T000000Z".into()],
        };
        let store = MemoryStateStore::with_notice(notice.clone());
        assert_eq!(store.pending_notice().await.unwrap(), Some(notice.clone()));
        assert_eq!(store.pending_notice().await.unwrap(), Some(notice));
        store.dismiss_notice().await.unwrap();
        assert_eq!(store.pending_notice().await.unwrap(), None);
    }
}
