// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useEffectEvent, useState } from "react";
import { onGitRefresh } from "@/ipc/git-refresh.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import type { ProjectCheck } from "@/ipc/index.ts";

/** What the status bar needs to read a local project's Git branch. */
export interface BranchSource {
  checkLocal(project: ProjectView): Promise<ProjectCheck | undefined>;
}

/**
 * The Git branch of a project on This computer, for the status bar as the
 * reference shows it (`⑂ main`). Read again when the project changes and
 * whenever its Git status is refreshed; `undefined` outside a repository,
 * on a detached HEAD and for a project on a saved host, which is never
 * contacted for this.
 */
export function useBranch(
  source: BranchSource,
  project: ProjectView | undefined,
): string | undefined {
  const [read, setRead] = useState<{ id: string; branch: string | undefined }>();
  const id = project?.host === null && project.path ? project.id : undefined;
  const path = project?.path;
  // The latest view of the project, without reading again on each new snapshot of it.
  const latest = useEffectEvent(() => project);
  useEffect(() => {
    if (id === undefined || path === undefined) return undefined;
    let current = true;
    const check = () => {
      const now = latest();
      if (!now) return;
      void source.checkLocal(now).then(
        (result) => {
          const branch = result && !result.problem ? (result.git?.branch ?? undefined) : undefined;
          if (current) setRead({ id, branch });
        },
        () => {
          if (current) setRead({ id, branch: undefined });
        },
      );
    };
    check();
    const stop = onGitRefresh((changed) => {
      if (changed === id) check();
    });
    return () => {
      current = false;
      stop();
    };
  }, [source, id, path]);
  return read && read.id === id ? read.branch : undefined;
}
