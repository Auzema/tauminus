// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState } from "react";
import { WindowedRows } from "@/design/WindowedRows.tsx";
import type {
  GitClient,
  GitDiffScopeSpec,
  GitStatusEntryView,
  GitStatusView,
  GitRefreshTriggerSpec,
} from "@/ipc/git.ts";
import { onGitRefresh, notifyGitRefresh } from "@/ipc/git-refresh.ts";

import { gitRoot } from "./git-root.ts";
const groups = ["Merge conflicts", "Staged", "Changes", "Unversioned files"] as const;
const groupOf = (entry: GitStatusEntryView) =>
  entry.state === "conflicted"
    ? groups[0]
    : entry.staged
      ? groups[1]
      : entry.state === "untracked"
        ? groups[3]
        : groups[2];
const stateLetter = {
  conflicted: "U",
  modified: "M",
  deleted: "D",
  added: "A",
  untracked: "?",
  renamed: "R",
};
const scopeOf = (e: GitStatusEntryView): GitDiffScopeSpec => (e.staged ? "staged" : "unstaged");
const keyOf = (e: GitStatusEntryView) => JSON.stringify([e.path, e.staged]);
const reason = (error: unknown) =>
  error instanceof Error ? error.message : "Git operation failed.";

export function ChangesPanel({
  git,
  project,
  open,
  toast,
  reveal,
  projectRoot,
  onUnavailable,
}: {
  git: GitClient;
  project: string;
  open: (path: string, scope: GitDiffScopeSpec, editorPath?: string) => void;
  toast: (message: string) => void;
  projectRoot: string;
  onUnavailable: (reason: string) => void;
  reveal: (path: string) => void;
}) {
  const [status, setStatus] = useState<GitStatusView>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [message, setMessage] = useState("");
  const [closed, setClosed] = useState<Set<string>>(new Set());
  const mounted = useRef(false);
  const scroller = useRef<HTMLElement>(null);
  const generation = useRef(0);
  const mutation = useRef(false);
  const refresh = useCallback(
    async (trigger: GitRefreshTriggerSpec, announce = false) => {
      const ticket = ++generation.current;
      setLoading(true);
      try {
        const next = await git.status(project, trigger, true);
        if (mounted.current && ticket === generation.current) {
          onUnavailable("");
          setStatus(next);
          if (announce && !next.stale)
            notifyGitRefresh(project, trigger, { statusAlreadyRead: true });
          setError("");
        }
      } catch (e) {
        if (mounted.current && ticket === generation.current) {
          setStatus(undefined);
          onUnavailable(reason(e));
          setError(
            e instanceof Error && "code" in e && e.code === "not_a_repository"
              ? "Not a Git repository"
              : reason(e),
          );
        }
      } finally {
        if (mounted.current && ticket === generation.current) setLoading(false);
      }
    },
    [git, project, onUnavailable],
  );
  useEffect(() => {
    mounted.current = true;
    let active = true;
    queueMicrotask(() => {
      if (active) void refresh("openChanges");
    });
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = onGitRefresh((id, trigger, details) => {
      if (
        id === project &&
        !details?.statusAlreadyRead &&
        !(mutation.current && trigger === "manual")
      ) {
        clearTimeout(timer);
        timer = setTimeout(() => void refresh(trigger), 100);
      }
    });
    return () => {
      mounted.current = false;
      active = false;
      clearTimeout(timer);
      off();
    };
  }, [project, refresh]);
  const rows = status?.entries ?? [];
  const staged = rows.filter((e) => e.staged && e.state !== "conflicted");
  const unstaged = rows.filter((e) => !e.staged && e.state !== "conflicted");
  const branch =
    status?.branch.name ?? (status?.branch.detached ? "detached HEAD" : "unborn branch");
  const locked = !status || loading || busy || status.stale || status.truncated;
  const commitReason = !staged.length
    ? "Stage at least one file"
    : !message.trim()
      ? "Write a commit message"
      : rows.some((e) => e.state === "conflicted")
        ? "Resolve conflicts before committing"
        : "";
  const run = async (action: () => Promise<void>) => {
    if (locked || mutation.current) return;
    mutation.current = true;
    setBusy(true);
    let failure = "";
    try {
      await action();
      notifyGitRefresh(project, "manual");
    } catch (e) {
      failure = reason(e);
    } finally {
      if (mounted.current) {
        await refresh("manual");
        if (mounted.current) {
          setBusy(false);
          if (failure) setError(failure);
        }
      }
      if (!mounted.current && failure)
        toast("Git action failed for " + projectRoot + ": " + failure);
      mutation.current = false;
    }
  };
  const update = (items: GitStatusEntryView[], on: boolean) => {
    if (items.length && items.every((e) => e.exactPath))
      void run(() =>
        git[on ? "stage" : "unstage"](project, [...new Set(items.map((e) => e.path))]),
      );
  };
  const commit = () => {
    if (!commitReason)
      void run(async () => {
        const result = await git.commit(project, message);
        if (mounted.current) setMessage("");
        const count =
          result.fileCount === null
            ? ""
            : " " + result.fileCount + (result.fileCount === 1 ? " file" : " files");
        toast(
          "Committed" + count + " to " + (result.branch ?? "detached HEAD") + ": " + result.summary,
        );
      });
  };
  const treePath = (path: string) => {
    if (!status || !path || path.split("/").some((part) => !part || part === "." || part === ".."))
      return undefined;

    const root = gitRoot(projectRoot);
    const full = gitRoot(status.repoRoot) + "/" + path;
    return full.startsWith(root + "/") ? full.slice(root.length + 1) : undefined;
  };
  const totals = (items: GitStatusEntryView[], omitted = false) => {
    if (status?.stale) return "Unavailable";
    let additions = 0,
      deletions = 0,
      known = 0;
    for (const entry of items) {
      const count = entry.stats;
      if (entry.exactPath && entry.state !== "conflicted" && count && !count.binary) {
        additions += count.additions;
        deletions += count.deletions;
        known++;
      }
    }
    const partial = omitted || known < items.length;
    if (partial && !known) return "Unavailable";
    return "+" + additions + " \u2212" + deletions + (partial ? " (partial)" : "");
  };
  return (
    <section ref={scroller} className="changes-panel inspector-scroll" aria-label="Git changes">
      <header>
        <strong>Changes</strong>
        <button
          disabled={locked || !unstaged.length || unstaged.some((e) => !e.exactPath)}
          onClick={() => update(unstaged, true)}
        >
          Stage all
        </button>
        <button
          disabled={locked || !staged.length || staged.some((e) => !e.exactPath)}
          onClick={() => update(staged, false)}
        >
          Unstage all
        </button>
        <button disabled={busy || loading} onClick={() => void refresh("manual", true)}>
          Refresh
        </button>
      </header>
      {error && <p role="alert">{error}</p>}
      {loading && <output>Checking Git status...</output>}
      {status && (
        <>
          <p>
            {branch} {"\u00b7"} {new Set(rows.map((e) => e.path)).size} changed files {"\u00b7"}{" "}
            {totals(rows, status.truncated)}
          </p>
          {status.stale && <p>Offline. Showing last known Git status.</p>}
          {status.truncated && <p>Partial status. Git omitted some paths.</p>}
          {!rows.length && !status.stale && !status.truncated && <p>Working tree clean</p>}
          {groups.map((group) => {
            const items = rows.filter((e) => groupOf(e) === group);
            if (!items.length) return null;
            const checked = items.every((e) => e.staged);
            const mixed = !checked && items.some((entry) => entry.staged);
            return (
              <section key={group} aria-label={group}>
                <header>
                  <button
                    aria-expanded={!closed.has(group)}
                    onClick={() =>
                      setClosed((old) => {
                        const next = new Set(old);
                        if (next.has(group)) next.delete(group);
                        else next.add(group);
                        return next;
                      })
                    }
                  >
                    {group} ({items.length})
                  </button>
                  <span>{totals(items, status.truncated)}</span>
                  {group !== groups[0] && (
                    <input
                      type="checkbox"
                      aria-label={(checked ? "Unstage " : "Stage ") + group}
                      checked={checked}
                      ref={(el) => {
                        if (el) el.indeterminate = mixed;
                      }}
                      disabled={locked || items.some((e) => !e.exactPath)}
                      onChange={() => update(items, !checked)}
                    />
                  )}
                </header>
                {!closed.has(group) && (
                  <WindowedRows
                    rows={items}
                    scroller={scroller}
                    estimatedRowHeight={28}
                    renderRow={(e) => (
                      <div key={keyOf(e)} className="change-row">
                        <button
                          disabled={!e.exactPath}
                          onClick={() => open(e.path, scopeOf(e), treePath(e.path))}
                          title={e.path}
                        >
                          <strong>{e.path.split("/").at(-1)}</strong>{" "}
                          {e.origPath && <small>from {e.origPath} </small>}
                          <small>
                            {e.path.slice(0, Math.max(0, e.path.lastIndexOf("/")))}
                          </small>{" "}
                          <span>{totals([e])}</span>{" "}
                          <span aria-label={e.state}>{stateLetter[e.state]}</span>
                        </button>
                        {e.exactPath && treePath(e.path) !== undefined && (
                          <button onClick={() => reveal(treePath(e.path)!)}>Reveal in tree</button>
                        )}
                        {e.state === "conflicted" ? (
                          <span title="Resolve the conflict markers, then stage">Resolve</span>
                        ) : (
                          <input
                            type="checkbox"
                            aria-label={(e.staged ? "Unstage " : "Stage ") + e.path}
                            checked={e.staged}
                            disabled={locked || !e.exactPath}
                            onChange={() => update([e], !e.staged)}
                          />
                        )}
                      </div>
                    )}
                  />
                )}
              </section>
            );
          })}
          {!!rows.length && (
            <footer>
              <textarea
                aria-label={"Commit message for " + branch}
                placeholder="Message"
                value={message}
                disabled={busy}
                onChange={(e) => setMessage(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                    e.preventDefault();
                    commit();
                  }
                }}
              />
              <button
                disabled={locked || !!commitReason}
                title={commitReason}
                aria-keyshortcuts="Control+Enter"
                onClick={commit}
              >
                Commit ({staged.length})
              </button>
              {commitReason && <small>{commitReason}</small>}
            </footer>
          )}
        </>
      )}
    </section>
  );
}
