// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import type { ProjectView, TaskWorktreeView } from "@/ipc/projects.ts";
import { hostKey, projectKey } from "./tree-state.ts";

export function useTaskWorktrees(shell: Workbench, projects: readonly ProjectView[]) {
  const open = useSyncExternalStore(shell.tree.subscribe, shell.tree.getSnapshot);
  const expanded = useCallback(
    (id: string, host: string | null) => open.isOpen(hostKey(host)) && open.isOpen(projectKey(id)),
    [open],
  );
  const [loaded, setLoaded] = useState<
    ReadonlyMap<string, { path: string; host: string | null; entries: readonly TaskWorktreeView[] }>
  >(new Map());
  const [previousOpen, setPreviousOpen] = useState(open);
  if (previousOpen !== open) {
    setPreviousOpen(open);
    const retained = new Map(loaded);
    for (const [id, project] of loaded) {
      if (!expanded(id, project.host)) retained.delete(id);
    }
    if (retained.size !== loaded.size) setLoaded(retained);
  }
  const observations = useRef(new Map<string, Pick<ProjectView, "path" | "host">>());
  const received = useCallback(
    (project: ProjectView, entries: readonly TaskWorktreeView[]) => {
      const current = shell.projects
        .getSnapshot()
        .projects.find((entry) => entry.id === project.id);
      if (current?.path !== project.path || current.host !== project.host) return;
      observations.current.set(project.id, { path: project.path, host: project.host });
      setLoaded((prior) => {
        const next = new Map(prior);
        for (const id of next.keys()) if (!observations.current.has(id)) next.delete(id);
        next.set(project.id, { path: project.path, host: project.host, entries });
        return next;
      });
    },
    [shell],
  );

  useEffect(() => {
    const active = observations.current;
    const unsubscribe = shell.projects.onTaskWorktrees(received);
    return () => {
      unsubscribe();
      active.clear();
    };
  }, [shell, received]);

  useEffect(() => {
    const visible = projects.filter((p) => !p.home && expanded(p.id, p.host));
    const paths = new Map(visible.map((project) => [project.id, project]));
    for (const [id, observation] of observations.current) {
      const target = paths.get(id);
      if (observation.path !== target?.path || observation.host !== target.host)
        observations.current.delete(id);
    }
    const missing = visible.filter((project) => !observations.current.has(project.id));
    let cancelled = false;
    const refresh = async (project: ProjectView, read: () => Promise<TaskWorktreeView[]>) => {
      const observation = { path: project.path, host: project.host };
      observations.current.set(project.id, observation);
      try {
        const entries = await read();
        if (
          observations.current.get(project.id) === observation &&
          expanded(project.id, project.host)
        )
          shell.projects.publishTaskWorktrees(project, entries);
      } catch {
        // A non-Git project also expands normally. Its action reports Git errors.
      }
    };
    const unsubscribe = shell.projects.onTaskWorktreesChanged((id, read) => {
      const project = paths.get(id);
      if (project && expanded(id, project.host)) {
        void refresh(project, read);
      } else {
        // A rail dialog can publish rows without expanding the project.
        observations.current.delete(id);
        setLoaded((prior) => {
          if (!prior.has(id)) return prior;
          const next = new Map(prior);
          next.delete(id);
          return next;
        });
      }
    });
    const load = async () => {
      for (const project of missing) {
        if (cancelled) break;
        if (observations.current.has(project.id)) continue;
        // oxlint-disable-next-line no-await-in-loop -- Expand all must not start hundreds of Git processes together.
        await refresh(project, () => shell.projects.taskWorktrees(project.id));
      }
    };
    void load();
    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, [shell, projects, expanded]);
  const taskTrees = useMemo(() => {
    const rows = new Map<string, readonly TaskWorktreeView[]>();
    for (const project of projects) {
      const saved = loaded.get(project.id);
      if (saved?.path === project.path && saved.host === project.host)
        rows.set(project.id, saved.entries);
    }
    return rows;
  }, [projects, loaded]);
  return taskTrees;
}
