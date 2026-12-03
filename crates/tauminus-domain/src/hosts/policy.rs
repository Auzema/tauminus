// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Policy revisions: which version of a host's effective guard policy is
//! current (ADR 0045, plan item `M6-02`). A host's revision takes the next
//! value whenever its effective policy changes: its own guard settings or
//! `prod` tag, a group's guard settings, a move to another group, or a
//! sync or import that does any of these. An edit that leaves the
//! effective policy as it was, such as a new address or a removed group
//! whose patterns its members take over, keeps the revision.
//!
//! The revision is local to this device and never synced: each device
//! numbers the policies it hands to its own brokers.
//!
//! Revisions are monotonic per device, across hosts: the inventory
//! keeps the highest revision it has handed out (its high water), and a
//! host new to an inventory, including one removed and added again under
//! the same id, starts above it. An approval bound to a removed host's
//! revision then never applies to the policy of the host that replaces it.

use std::collections::BTreeMap;

use super::{GuardSettings, Host, HostId, HostsError, Inventory, PROD_TAG};
use crate::guard::PolicyRevision;

impl Inventory {
    /// The revision of a host's policy. O(log H).
    pub fn policy_revision(&self, id: &HostId) -> Result<PolicyRevision, HostsError> {
        if !self.hosts.contains_key(id) {
            return Err(HostsError::NoSuchHost(id.clone()));
        }
        Ok(self.revision_of(id))
    }

    /// Sets a host's revision as a saved file holds it. O(log H).
    pub fn set_policy_revision(
        &mut self,
        id: &HostId,
        revision: PolicyRevision,
    ) -> Result<(), HostsError> {
        if !self.hosts.contains_key(id) {
            return Err(HostsError::NoSuchHost(id.clone()));
        }
        if revision == PolicyRevision::FIRST {
            self.revisions.remove(id);
        } else {
            self.revisions.insert(id.clone(), revision);
        }
        Ok(())
    }

    /// The highest revision this device has handed out: to a host here,
    /// or to one removed since. `None` before the first host. O(R) for R
    /// revisions past the first.
    pub fn policy_high_water(&self) -> Option<PolicyRevision> {
        let live = self.revisions.values().max().copied();
        let first = (!self.hosts.is_empty()).then_some(PolicyRevision::FIRST);
        self.high_water.max(live).max(first)
    }

    /// The part of the high water a saved file holds: the revisions of
    /// hosts here are saved with them. O(1).
    pub fn stored_high_water(&self) -> Option<PolicyRevision> {
        self.high_water
    }

    /// Raises the high water to `revision`, as a saved file holds it. A
    /// lower value changes nothing: the high water never falls. O(1).
    pub fn raise_high_water(&mut self, revision: PolicyRevision) {
        self.high_water = self.high_water.max(Some(revision));
    }

    /// Hosts whose revision is past the first, for the store. O(R).
    pub fn policy_revisions(&self) -> impl Iterator<Item = (&HostId, PolicyRevision)> {
        self.revisions.iter().map(|(id, revision)| (id, *revision))
    }

    /// Makes this inventory, the result of a change to `before`, carry the
    /// revisions on: each host keeps the higher of its revision here and in
    /// `before`, and takes the next one when its effective policy differs
    /// from the one it had in `before`. A host new here, absent from
    /// `before`, starts above `before`'s high water unless its own revision
    /// already is, so a host removed and added again never repeats a
    /// revision. Returns the hosts whose revision changed.
    ///
    /// A host whose revision is at [`PolicyRevision::MAX`] and whose policy
    /// changes, or a new host with the high water there, fails the whole
    /// change with [`HostsError::PolicyRevisions`]: a revision never wraps
    /// or repeats.
    ///
    /// O(H·d·p) for H hosts, d ≤ 16 levels and p patterns per level, to
    /// compare each host's levels; a host whose levels differ also costs
    /// O(P log P) to compare its P merged patterns.
    pub fn carry_policy_revisions(&mut self, before: &Self) -> Result<Vec<HostId>, HostsError> {
        let mut revisions = BTreeMap::new();
        let mut changed = Vec::new();
        let mark = before.policy_high_water();
        for (id, host) in &self.hosts {
            let own = self.revision_of(id);
            let revision = match before.hosts.get(id) {
                Some(old) => {
                    let revision = own.max(before.revision_of(id));
                    if self.same_policy(host, before, old) {
                        revision
                    } else {
                        revision
                            .next()
                            .ok_or_else(|| HostsError::PolicyRevisions(id.clone()))?
                    }
                }
                None => match mark {
                    Some(mark) if own <= mark => mark
                        .next()
                        .ok_or_else(|| HostsError::PolicyRevisions(id.clone()))?,
                    _ => own,
                },
            };
            if revision != own {
                changed.push(id.clone());
            }
            if revision != PolicyRevision::FIRST {
                revisions.insert(id.clone(), revision);
            }
        }
        self.revisions = revisions;
        // `before`'s stored high water, and the revisions of its hosts that
        // this list dropped (a merge, a removal), stay handed out. O(H_before).
        let dropped = before
            .hosts
            .keys()
            .filter(|id| !self.hosts.contains_key(*id))
            .map(|id| before.revision_of(id))
            .max();
        self.high_water = self.high_water.max(before.high_water).max(dropped);
        Ok(changed)
    }

    /// Whether both hold the same groups and hosts, whatever their
    /// revisions: a list merged by sync carries none until it is saved.
    /// O(H + G).
    pub fn same_lists(&self, other: &Self) -> bool {
        self.groups == other.groups && self.hosts == other.hosts
    }

    pub(super) fn revision_of(&self, id: &HostId) -> PolicyRevision {
        self.revisions
            .get(id)
            .copied()
            .unwrap_or(PolicyRevision::FIRST)
    }

    /// The guard settings that make up a host's policy, its own first.
    fn guard_levels<'a>(&'a self, host: &'a Host) -> impl Iterator<Item = &'a GuardSettings> {
        std::iter::once(&host.settings.guard).chain(
            self.ancestry(host.group.as_ref())
                .map(|g| &g.settings.guard),
        )
    }

    /// Whether `host` here has the policy `old` had in `before`. The same
    /// levels and tag give the same policy; otherwise the merged policies
    /// decide, so patterns a removed group hands to its members change
    /// nothing.
    fn same_policy(&self, host: &Host, before: &Self, old: &Host) -> bool {
        let prod = |h: &Host| h.tags.iter().any(|t| t.as_str() == PROD_TAG);
        if prod(host) == prod(old) && self.guard_levels(host).eq(before.guard_levels(old)) {
            return true;
        }
        let rules = |inventory: &Self, id: &HostId| {
            inventory
                .guard_policy(id)
                .ok()
                .map(|p| (p.active, p.prod, p.allow, p.deny))
        };
        rules(self, &host.id) == rules(before, &old.id)
    }
}
