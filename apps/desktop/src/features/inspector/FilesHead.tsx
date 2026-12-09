// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ReactNode } from "react";
import { ChevronRight, GitBranch } from "@/design/icons.tsx";

/** What the Files header knows about Git for the folder. */
export type FilesGit =
  | { kind: "idle" | "checking" }
  | { kind: "branch"; name: string }
  | { kind: "none" }
  | { kind: "unavailable"; reason: string };

/** Folder context and Git/listing feedback below the file tree controls. */
export function FilesHead({
  host,
  path,
  git,
  status,
  children,
}: {
  host: string;
  path: string;
  git: FilesGit;
  status: string;
  children: ReactNode;
}) {
  const parts = path.split(/[\\/]/u).filter(Boolean);
  const parent = parts.at(-2);
  return (
    <header className="inspector-head">
      {children}
      <div className="inspector-location">
        <nav className="inspector-crumbs" aria-label="Current folder" title={`${host}: ${path}`}>
          <span className="sr-only">
            {host}: {path}
          </span>
          <span className="inspector-crumb-host" aria-hidden="true">
            <span>{host}</span>
          </span>
          {parts.length > 2 && (
            <span className="inspector-crumb-fold" aria-hidden="true">
              <ChevronRight />…
            </span>
          )}
          {parent && (
            <span className="parent" aria-hidden="true">
              <ChevronRight />
              <span>{parent}</span>
            </span>
          )}
          <span className="current" aria-hidden="true">
            <ChevronRight />
            <span>{parts.at(-1) ?? path}</span>
          </span>
        </nav>
        <div className="inspector-head-meta">
          <output
            className={git.kind === "unavailable" ? "inspector-git-error" : undefined}
            // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- Keyboard users can scroll a long diagnostic.
            tabIndex={git.kind === "unavailable" ? 0 : undefined}
          >
            {git.kind === "branch" ? (
              <span className="inspector-branch">
                <GitBranch />
                <span className="sr-only">Branch </span>
                <span title={git.name}>{git.name}</span>
              </span>
            ) : git.kind === "none" ? (
              <span>Not a repository</span>
            ) : git.kind === "unavailable" ? (
              `Git unavailable: ${git.reason}`
            ) : git.kind === "checking" ? (
              <span>Checking Git…</span>
            ) : null}
          </output>
          <output>{status}</output>
        </div>
      </div>
    </header>
  );
}
