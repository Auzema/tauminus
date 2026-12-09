// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ReactNode } from "react";
import { ChevronRight, GitBranch } from "@/design/icons.tsx";

/** What the Files header knows about Git for the folder. */
export type FilesGit =
  | { kind: "checking" }
  | { kind: "branch"; name: string }
  | { kind: "none" }
  | { kind: "unavailable"; reason: string };

/**
 * The folder's path as the breadcrumb shows it, each segment keyed by its own
 * path: at most the parent and the folder itself, with "…" for the segments
 * before them. The whole path is the breadcrumb's tooltip. O(segments).
 */
function crumbs(path: string): { key: string; name: string; folded?: string }[] {
  const names = path.split(/[\\/]/u).filter(Boolean);
  const all = names.map((name, i) => ({ key: names.slice(0, i + 1).join("/"), name }));
  if (all.length <= 2) return all;
  // The folded segments stay readable to assistive technology, not only in the tooltip.
  return [{ key: "…", name: "…", folded: names.slice(0, -2).join("/") }, ...all.slice(-2)];
}

/**
 * The Files tab header: where the folder is, the listing tools, and one dim
 * line for Git and the listing state.
 */
export function FilesHead({
  host,
  path,
  git,
  status,
  tools,
}: {
  host: string;
  path: string;
  git: FilesGit;
  /** Offline or a listing the person asked for; empty otherwise. */
  status: string;
  tools: ReactNode;
}) {
  const segments = crumbs(path);
  return (
    <header className="inspector-head">
      <div className="inspector-head-row">
        <nav className="inspector-crumbs" aria-label="Current folder" title={`${host}: ${path}`}>
          <span className={segments.length === 0 ? "current" : undefined}>
            <span>{host}</span>
          </span>
          {segments.map((segment, i) => (
            <span key={segment.key} className={i === segments.length - 1 ? "current" : undefined}>
              <ChevronRight />
              {segment.folded === undefined ? (
                <span>{segment.name}</span>
              ) : (
                <>
                  <span aria-hidden="true">{segment.name}</span>
                  <span className="sr-only">{segment.folded}</span>
                </>
              )}
            </span>
          ))}
        </nav>
        <span className="inspector-head-tools">{tools}</span>
      </div>
      <div className="inspector-head-meta">
        {git.kind === "branch" ? (
          <span className="inspector-branch" data-tip={`Branch ${git.name}`}>
            <GitBranch />
            {git.name}
          </span>
        ) : git.kind === "none" ? (
          <span>Not a repository</span>
        ) : git.kind === "unavailable" ? (
          // Visible, not hover-only: keyboard and touch users read why Changes is off.
          <span title={git.reason}>Git unavailable: {git.reason}</span>
        ) : null}
        <output>{status}</output>
      </div>
    </header>
  );
}
