// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { WindowedRows } from "@/design/WindowedRows.tsx";
import { Button, IconButton } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Menu, type MenuEntry } from "@/design/Menu.tsx";
import {
  ChevronRight,
  CollapseAll,
  ExpandAll,
  Folder,
  GitBranch,
  GroupByFolder,
  Pencil,
  Refresh,
  ShowDiff,
  Undo,
} from "@/design/icons.tsx";
import type {
  GitClient,
  GitBranchView,
  GitCommitTrees,
  GitDiffScopeSpec,
  GitStatusEntryView,
  GitStatusView,
  GitRefreshTriggerSpec,
} from "@/ipc/git.ts";
import { onGitRefresh, notifyGitRefresh } from "@/ipc/git-refresh.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";

import { belowRoot, gitRoot } from "./git-root.ts";
import { draftIncludedMessage, draftRequest } from "./staged-message.ts";
import { Textarea } from "@/design/Field.tsx";
import { PullRequestDraft, type PullRequestEdits } from "./PullRequestDraft.tsx";
import { FileIcon } from "@/design/FileIcon.tsx";
import {
  type ChangeRow,
  type FileChange,
  anyOpen,
  baseName,
  changeGroups,
  changeRows,
  changesKey,
  diffScope,
  fileCheck,
  groupCheck,
  includable,
  includedCount,
  indexPlan,
  indexUsed,
  mergeEntries,
  nodeKeys,
  rollbackTarget,
} from "./changes-model.ts";

/** The word a file's state reads as, as the reference names it. */
const WORD = {
  conflicted: "Conflicted",
  modified: "Modified",
  deleted: "Deleted",
  added: "Added",
  untracked: "Unversioned",
  renamed: "Renamed",
} as const;
const reason = (error: unknown) =>
  error instanceof Error ? error.message : "Git operation failed.";
const plural = (count: number, one: string) => `${count} ${one}${count === 1 ? "" : "s"}`;

/** Why these files cannot return to HEAD, or "" when they all can. */
function rollbackReason(items: readonly Pick<GitStatusEntryView, "state" | "exactPath">[]): string {
  if (!items.length) return "Check the files to roll back";
  if (items.some((e) => e.state === "untracked"))
    return "Unversioned files have no committed version to roll back to";
  if (items.some((e) => e.state === "conflicted"))
    return "Resolve the conflict, or abort the merge in a terminal";
  if (items.some((e) => e.state === "added"))
    return "New files have no committed version to roll back to; unstage them instead";
  if (items.some((e) => e.state === "renamed")) return "Roll back a renamed file from a terminal";
  if (items.some((e) => !e.exactPath)) return "Git could not report one of these paths exactly";
  return "";
}

/** Why the branch cannot be pushed, or "" when it can; `adding` counts a commit about to be made. */
function pushReason(branch: GitStatusView["branch"], adding = 0): string {
  const name = branch.name;
  if (branch.detached || name === null) return "A detached HEAD has no branch to push";
  if (branch.upstream === null)
    return `${name} has no upstream branch; push it once from a terminal`;
  if (branch.behind > 0) return `${name} is behind ${branch.upstream}; pull in a terminal first`;
  if (branch.ahead + adding === 0) return "Nothing to push";
  return "";
}

/** Why the last commit cannot be amended, or "" when it can. */
function amendReason(branch: GitStatusView["branch"]): string {
  if (branch.oid === null) return "There is no commit to amend yet";
  if (branch.upstream !== null && branch.ahead === 0)
    return "The last commit is already pushed; amending it needs a force push from a terminal";
  return "";
}

type CommitPlan = ReturnType<typeof indexPlan> & { message: string; amend: boolean };
type ReviewedCommit = CommitPlan & { statusId: string; trees: GitCommitTrees };
type Confirm = { project: string; branch: GitBranchView } & (
  | { kind: "rollback"; paths: readonly string[] }
  | { kind: "push"; commit: ReviewedCommit | null; retry?: boolean }
);

type PushReview = Extract<Confirm, { kind: "push" }>;
type SubmittedReview =
  | PushReview
  | { kind: "commit"; project: string; branch: GitBranchView; commit: ReviewedCommit; retry: true };
// A lost commit reply must be reconciled against the original HEAD and tree, even after remount.
type Submission = SubmittedReview | "submitting";
// Session-only state survives sidebar and tab unmounts. The client owns its
// lifetime. Never persist draft text or reuse a review in another checkout.
interface ChangesEdits {
  message: string;
  amend: boolean;
  prefilled?: string | undefined;
  picked: ReadonlyMap<string, boolean>;
  submission?: Submission | undefined;
  pullRequest?: { head: string; edits: PullRequestEdits };
}
const sessions = new WeakMap<GitClient, Map<string, ChangesEdits>>();
const emptyEdits: ChangesEdits = { message: "", amend: false, picked: new Map() };
const updates = new EventTarget();
function subscribe(listener: () => void) {
  updates.addEventListener("change", listener);
  return () => updates.removeEventListener("change", listener);
}

function useChangesEdits(git: GitClient, key: string) {
  const read = useCallback(() => sessions.get(git)?.get(key) ?? emptyEdits, [git, key]);
  const edits = useSyncExternalStore(subscribe, read);
  const update = useCallback(
    (change: Partial<ChangesEdits>) => {
      if (!key) return;
      const saved = sessions.get(git) ?? new Map<string, ChangesEdits>();
      sessions.set(git, saved);
      saved.set(key, { ...read(), ...change });
      updates.dispatchEvent(new Event("change"));
    },
    [git, key, read],
  );
  return { edits, read, update };
}

/**
 * The project's Git changes, after the reference's IDE commit panel: a
 * toolbar (Refresh, Roll back, Show diff, Expand or Collapse all, Group by
 * directory) with the branch and its unpushed commits on the right; the
 * Merge Conflicts, Changes and Unversioned Files lists, each file once with
 * a box that includes it in the commit; then Amend, the message, Commit
 * and Commit and Push….
 */
export function ChangesPanel({
  checkoutContext,
  git,
  project,
  open,
  toast,
  projectRoot,
  reveal,
  onUnavailable,
  onVerified,
  openPath,
  openOnTap = false,
}: {
  /** On a phone one tap opens a file's diff; elsewhere a click selects and a double click opens. */
  openOnTap?: boolean;
  checkoutContext: string;
  git: GitClient;
  project: string;
  open: (path: string, scope: GitDiffScopeSpec, editorPath?: string) => void;
  toast: (message: string) => void;
  projectRoot: string;
  onUnavailable: (reason: string, plain?: boolean) => void;
  onVerified?: (status: GitStatusView) => void;
  /** Shows a file in the Files tree; the row's menu offers it. */
  reveal?: ((path: string) => void) | undefined;
  /** The project path of the file open in the editor, marked in the list. */
  openPath?: string | undefined;
}) {
  const [status, setStatus] = useState<GitStatusView>();
  const [error, setError] = useState("");
  const [noRepository, setNoRepository] = useState(false);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [confirm, setConfirm] = useState<Confirm>();
  const key = status
    ? JSON.stringify([project, projectRoot, checkoutContext, status.repoRoot])
    : "";
  const { edits, read, update } = useChangesEdits(git, key);
  const { message, amend, picked, submission, prefilled } = edits;
  const retry = submission === "submitting" ? undefined : submission;
  const setSubmission = (next?: Submission) => update({ submission: next });
  const setPicked = (change: (old: ReadonlyMap<string, boolean>) => ReadonlyMap<string, boolean>) =>
    update({ picked: change(read().picked) });
  const [pushing, setPushing] = useState("");
  const head = JSON.stringify([status?.branch.name, status?.branch.oid]);
  const [byDir, setByDir] = useState(false);
  const [shut, setShut] = useState<ReadonlyMap<string, boolean>>(new Map());
  const [selected, setSelected] = useState<string>();
  const [menu, setMenu] = useState<{ row: ChangeRow; x: number; y: number; opener: HTMLElement }>();
  const amendNoteId = useId();
  const whyId = useId();
  const mounted = useRef(false);
  const scroller = useRef<HTMLDivElement>(null);
  const generation = useRef(0);
  const mutation = useRef(false);
  /**
   * The boxes when Draft commit message was asked for, until the draft is
   * written. Each fresh status starts the draft again and only the newest
   * run writes; typing, Amend or another request drops it.
   */
  const draftRequested = useRef<{
    boxes: ReadonlyMap<string, boolean>;
    root: string;
    apply: (text: string) => void;
    run?: number;
  }>(undefined);
  /**
   * Drafts from the tree the commit would record: the backend previews the
   * index plan on a private index and lists what that tree changes against
   * HEAD, so a file whose staged and working edits cancel is left out.
   */
  const writeDraft = useCallback(
    async (next: GitStatusView, ticket: number) => {
      const request = draftRequested.current;
      if (!request || request.root !== next.repoRoot) return;
      request.run = ticket;
      const current = () =>
        mounted.current && draftRequested.current === request && request.run === ticket;
      try {
        const { plan, counted } = draftRequest(next, request.boxes);
        const trees = await git.selectCommitTree(
          project,
          plan.stage,
          plan.unstage,
          next.reviewId,
          next.branch,
          null,
        );
        const changed = await git.commitTreeChanges(project, trees.after, next.branch.oid);
        if (!current()) return;
        // Formatting can refuse an empty change; the catch must still see this request.
        const text = draftIncludedMessage(changed, counted);
        draftRequested.current = undefined;
        request.apply(text);
      } catch (cause) {
        if (!current()) return;
        draftRequested.current = undefined;
        setError(reason(cause));
      }
    },
    [git, project],
  );
  const refresh = useCallback(
    async (trigger: GitRefreshTriggerSpec, announce = false) => {
      const ticket = ++generation.current;
      setLoading(true);
      try {
        const next = await git.status(project, trigger, true);
        if (mounted.current && ticket === generation.current) {
          if (!next.stale) onVerified?.(next);
          setNoRepository(false);
          setStatus((last) => (next.stale && last ? { ...last, stale: true } : next));
          if (announce && !next.stale)
            notifyGitRefresh(project, trigger, { statusAlreadyRead: true });
          setError("");
          if (next.stale) draftRequested.current = undefined;
          else void writeDraft(next, ticket);
        }
      } catch (e) {
        if (mounted.current && ticket === generation.current) {
          draftRequested.current = undefined;
          const plain = e instanceof Error && "code" in e && e.code === "not_a_repository";
          onUnavailable(reason(e), plain);
          setStatus((last) => (plain || !last ? undefined : { ...last, stale: true }));
          setNoRepository(plain);
          setError(plain ? "Not a Git repository" : reason(e));
        }
      } finally {
        if (mounted.current && ticket === generation.current) setLoading(false);
      }
    },
    [git, project, onUnavailable, onVerified, writeDraft],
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
  const entries = status?.entries;
  const changes = useMemo(() => mergeEntries(entries ?? []), [entries]);
  const groups = useMemo(() => changeGroups(changes), [changes]);
  const rows = useMemo(() => changeRows(groups, byDir, shut), [groups, byDir, shut]);
  const index = indexUsed(changes);
  const included = includedCount(changes, picked, index);
  const conflicts = changes.some((c) => c.state === "conflicted");
  const branchName =
    status?.branch.name ?? (status?.branch.detached ? "detached HEAD" : "unborn branch");
  const ahead = status?.branch.ahead ?? 0;
  const locked =
    !status || loading || busy || submission === "submitting" || status.stale || status.truncated;
  const stagedNameReason = changes.some((change) => change.staged && !change.exactPath)
    ? "A staged filename cannot be displayed exactly. Unstage it in a terminal before committing or amending."
    : "";
  const noAmend = stagedNameReason || (status ? amendReason(status.branch) : "");
  const amending = amend && !noAmend;
  const pendingReason = submission ? "Resolve the previous commit first" : "";
  const commitReason =
    pendingReason ||
    stagedNameReason ||
    (!included && !amending
      ? "Select at least one file to commit"
      : !message.trim()
        ? "Write a commit message"
        : conflicts
          ? "Resolve conflicts before committing"
          : "");
  const draftReason = message
    ? "Clear the message to draft a new one"
    : stagedNameReason ||
      (!included
        ? "Select at least one file to draft from"
        : conflicts
          ? "Resolve conflicts before drafting"
          : "");
  const draft = () => {
    if (locked || draftReason || !status) return;
    draftRequested.current = {
      boxes: picked,
      root: status.repoRoot,
      apply: (text) => update({ message: text }),
    };
    void refresh("manual");
  };
  const currentIndex = selected === undefined ? -1 : rows.findIndex((r) => r.key === selected);
  const current = rows[currentIndex];
  const shownFile = current?.kind === "file" ? current.change : undefined;
  const target = rollbackTarget(current);
  const noRollback = pendingReason || target.reason || rollbackReason(target.items);
  const run = async (action: () => Promise<void>, refreshAfter = true) => {
    if (mutation.current || locked) return;
    mutation.current = true;
    setBusy(true);
    let failure = "";
    try {
      await action();
      if (refreshAfter) notifyGitRefresh(project, "manual");
    } catch (e) {
      failure = reason(e);
    } finally {
      if (mounted.current) {
        if (refreshAfter || failure) await refresh("manual");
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
  const reviewCommit = async (statusId: string, branch: GitBranchView): Promise<ReviewedCommit> => {
    const plan = { ...indexPlan(changes, picked, index), message, amend: amending };
    const trees = await git.selectCommitTree(
      project,
      plan.stage,
      plan.unstage,
      statusId,
      branch,
      null,
    );
    return { ...plan, statusId, trees };
  };
  const applySelection = (plan: ReviewedCommit, branch: GitBranchView) =>
    git.selectCommitTree(project, plan.stage, plan.unstage, plan.statusId, branch, plan.trees);
  const submit = (action: () => Promise<void>, original?: SubmittedReview) => {
    if (read().submission !== original) return;
    void run(async () => {
      setSubmission("submitting");
      try {
        await action();
      } finally {
        if (read().submission === "submitting") setSubmission();
      }
    }, true);
  };
  const commitNow = async (
    plan: ReviewedCommit,
    branch: GitBranchView,
    kind: "commit" | "push",
  ) => {
    let result: Awaited<ReturnType<GitClient["commit"]>>;
    try {
      result = await git.commit(project, plan.message, plan.amend, branch, plan.trees.after);
    } catch (cause) {
      if (
        !(cause instanceof SessionCommandError) ||
        !cause.code ||
        ["unconfirmed", "connect_failed", "timed_out"].includes(cause.code)
      ) {
        setSubmission({ kind, project, branch, commit: plan, retry: true });
      }
      throw cause;
    }
    update({ message: "", amend: false, picked: new Map(), prefilled: undefined });
    const count =
      result.fileCount === null
        ? ""
        : " " + result.fileCount + (result.fileCount === 1 ? " file" : " files");
    toast(
      (plan.amend ? "Amended the last commit on " : "Committed" + count + " to ") +
        (result.branch ?? "detached HEAD") +
        ": " +
        result.summary,
    );
    return result;
  };
  const commit = () => {
    if (retry?.kind === "commit") {
      submit(async () => {
        await commitNow(retry.commit, retry.branch, "commit");
      }, retry);
    } else if (status && !commitReason) {
      submit(async () => {
        const plan = await reviewCommit(status.reviewId, status.branch);
        await applySelection(plan, status.branch);
        await commitNow(plan, status.branch, "commit");
      });
    }
  };
  // Amend starts from the last commit's message when nothing is typed yet,
  // and unticking it takes back a message it filled in and nobody changed.
  const toggleAmend = (on: boolean) => {
    // Amend starts its own message; a draft still reading the status yields to it.
    draftRequested.current = undefined;
    if (!on) {
      update({ amend: false, prefilled: undefined, message: message === prefilled ? "" : message });
      return;
    }
    update({ amend: true });
    if (message.trim()) return;
    void git
      .headMessage(project)
      .then((last) => {
        if (!mounted.current || last === null) return;
        if (read().amend && !read().message.trim()) update({ prefilled: last, message: last });
      })
      // Without the last message, Amend starts from an empty one.
      .catch(() => {});
  };
  const noPush = status ? pushReason(status.branch) : "";
  const noCommitPush = commitReason || (status ? pushReason(status.branch, amending ? 0 : 1) : "");
  const requestPush = (withCommit: boolean) => {
    if (!status || read().submission) return;
    const branch = { ...status.branch };
    if (!withCommit) {
      setConfirm({ kind: "push", project, branch, commit: null });
      return;
    }
    void run(async () => {
      const reviewed = await reviewCommit(status.reviewId, branch);
      if (mounted.current) setConfirm({ kind: "push", project, branch, commit: reviewed });
    }, false);
  };
  const requestRollback = (items: readonly FileChange[]) => {
    if (status)
      setConfirm({
        kind: "rollback",
        project,
        branch: { ...status.branch },
        paths: [...new Set(items.map((c) => c.path))],
      });
  };
  const push = (snapshot: PushReview) => {
    submit(
      async () => {
        setConfirm(undefined);
        let branch = snapshot.branch;
        if (snapshot.commit) {
          const plan = snapshot.commit;
          if (!snapshot.retry) await applySelection(plan, branch);
          const result = await commitNow(plan, branch, "push");
          branch = { ...branch, oid: result.oid };
        }
        if (mounted.current) setPushing(branch.upstream ?? "");
        try {
          const result = await git.push(project, branch);
          toast(`Pushed ${plural(result.commits, "commit")} to ${result.upstream}`);
        } finally {
          if (mounted.current) setPushing("");
        }
      },
      snapshot.retry ? snapshot : undefined,
    );
  };
  const rollback = ({ paths, branch }: Extract<Confirm, { kind: "rollback" }>) => {
    void run(async () => {
      setConfirm(undefined);
      await git.rollback(project, paths, branch);
      if (mounted.current) {
        setSelected(undefined);
        setPicked((old) => {
          const next = new Map(old);
          for (const path of paths) next.delete(path);
          return next;
        });
      }
      toast(`Rolled back ${plural(paths.length, "file")} to HEAD`);
    });
  };
  /**
   * Where a repository path sits in the project's Files tree. The project
   * folder itself is no file there: a deleted tracked file the folder now
   * replaces has no editor path, and an empty one would fail every save.
   */
  const treePath = (path: string) => {
    if (!status || !path || path.split("/").some((part) => !part || part === "." || part === ".."))
      return undefined;
    return belowRoot(gitRoot(status.repoRoot) + "/" + path, gitRoot(projectRoot)) || undefined;
  };
  const showDiff = (c: FileChange) => {
    if (c.exactPath) open(c.path, diffScope(c), treePath(c.path));
  };
  const check = (r: ChangeRow) => {
    const items = r.items.filter(includable);
    if (!items.length || locked || submission) return;
    const on =
      (r.kind === "file"
        ? fileCheck(r.change!, picked, index)
        : groupCheck(items, picked, index)) !== "on";
    setPicked((old) => {
      const next = new Map(old);
      for (const c of items) next.set(c.path, on);
      return next;
    });
  };
  // A group toggle or status refresh can move a keyed row to another window.
  const detachedFocus = useRef<string | undefined>(undefined);
  const trackRow = useCallback((node: HTMLDivElement | null) => {
    if (!node) return undefined;
    return () => {
      if (document.activeElement === node) detachedFocus.current = node.dataset["changeKey"];
    };
  }, []);
  const focusKey = useCallback((rowKey: string) => {
    scroller.current
      ?.querySelector<HTMLElement>(`[data-change-key="${CSS.escape(rowKey)}"]`)
      ?.focus();
  }, []);
  useLayoutEffect(() => {
    const rowKey = detachedFocus.current;
    detachedFocus.current = undefined;
    if (rowKey && document.activeElement === document.body && rows.some((r) => r.key === rowKey))
      focusKey(rowKey);
  }, [rows, focusKey]);
  const toggleNode = (r: ChangeRow) => setShut((old) => new Map(old).set(r.key, r.open));
  const focusRow = (i: number) => {
    const row = rows[i];
    if (!row) return;
    setSelected(row.key);
    requestAnimationFrame(() => focusKey(row.key));
  };
  const menuItems = (r: ChangeRow): MenuEntry[] => {
    const c = r.change;
    const back = rollbackTarget(r);
    const why = pendingReason || back.reason || rollbackReason(back.items);
    const inTree = c ? treePath(c.path) : undefined;
    return [
      ...(c
        ? [
            { label: "Show diff", ...(c.exactPath && { run: () => showDiff(c) }) },
            {
              label: "Reveal in tree",
              ...(reveal && inTree
                ? { run: () => reveal(inTree) }
                : { reason: "The file is outside this project's folder" }),
            },
            "sep" as const,
          ]
        : []),
      {
        label: "Roll back…",
        danger: true,
        ...(why || locked
          ? { reason: why || "Git is busy" }
          : {
              run: () => requestRollback(back.items),
            }),
      },
    ];
  };
  const keyDown = (e: React.KeyboardEvent<HTMLElement>, i: number) => {
    if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
      e.preventDefault();
      const r = rows[i]!;
      const box = e.currentTarget.getBoundingClientRect();
      setSelected(r.key);
      setMenu({ row: r, x: box.left + 24, y: box.bottom, opener: e.currentTarget });
      return;
    }
    const a = changesKey(rows, i, e.key);
    if (!a) return;
    e.preventDefault();
    const r = rows[a.i]!;
    if (a.kind === "focus") focusRow(a.i);
    else if (a.kind === "toggle") toggleNode(r);
    else if (a.kind === "open") showDiff(r.change!);
    else check(r);
  };
  const folded = !anyOpen(groups, byDir, shut);
  const setAll = (closed: boolean) =>
    setShut(new Map(nodeKeys(groups, byDir).map((k) => [k, closed])));
  // A plain folder, as the reference shows it: no toolbar, one quiet note.
  if (noRepository && !status)
    return (
      <section className="changes-panel" aria-label="Git changes">
        <div className="changes-empty">
          <strong>Not a Git repository</strong>
          <p>{projectRoot} works as a plain folder. Files are in the Files tab.</p>
        </div>
      </section>
    );
  const upstream = status?.branch.upstream;
  const aheadText = `${plural(ahead, "commit")} ahead of ${upstream ?? "its upstream"}`;
  return (
    <section className="changes-panel" aria-label="Git changes">
      <div className="changes-bar">
        <span className="changes-tools" role="toolbar" aria-label="Changes actions">
          <IconButton
            size="sm"
            label="Refresh"
            icon={<Refresh />}
            disabled={busy || loading}
            onClick={() => void refresh("manual", true)}
          />
          <IconButton
            size="sm"
            label="Roll back…"
            data-tip="Roll back"
            icon={<Undo />}
            disabled={locked || !!noRollback}
            {...(noRollback && { reason: noRollback })}
            onClick={() => requestRollback(target.items)}
          />
          <IconButton
            size="sm"
            label="Show diff"
            icon={<ShowDiff />}
            disabled={!shownFile?.exactPath}
            {...(!shownFile && { reason: "Select a file to show its diff" })}
            onClick={() => shownFile && showDiff(shownFile)}
          />
          {/* One button that turns, as the reference has. */}
          <IconButton
            size="sm"
            label={folded ? "Expand all" : "Collapse all"}
            icon={folded ? <ExpandAll /> : <CollapseAll />}
            disabled={!changes.length}
            {...(!changes.length && { reason: "No changes" })}
            onClick={() => setAll(!folded)}
          />
          <IconButton
            size="sm"
            label="Group by directory"
            icon={<GroupByFolder />}
            pressed={byDir}
            onClick={() => setByDir(!byDir)}
          />
        </span>
        {status && (
          <span
            className="changes-branch"
            title={ahead > 0 ? `${branchName}, ${aheadText}` : branchName}
          >
            <GitBranch aria-hidden />
            <span className="changes-branch-name">{branchName}</span>
            {ahead > 0 && (
              <span className="changes-ahead" aria-label={aheadText}>
                ↑{ahead}
              </span>
            )}
          </span>
        )}
      </div>
      {status && !!changes.length && (
        <div className="changes-commit">
          <Textarea
            className="changes-message"
            aria-label={"Commit message for " + branchName}
            placeholder="Commit message"
            rows={4}
            spellCheck
            value={message}
            disabled={busy}
            readOnly={!!submission}
            onChange={(e) => {
              draftRequested.current = undefined;
              update({ message: e.target.value });
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                commit();
              }
            }}
          />
          <div className="changes-commit-row">
            <label className="changes-amend" title={noAmend || undefined}>
              <input
                type="checkbox"
                className="tm-checkbox"
                checked={amending}
                disabled={busy || !!submission || !!noAmend}
                aria-describedby={noAmend ? amendNoteId : undefined}
                onChange={(e) => toggleAmend(e.target.checked)}
              />
              Amend
            </label>
            {noAmend && (
              <span id={amendNoteId} className="sr-only">
                {noAmend}
              </span>
            )}
            <span className="changes-commit-meta" aria-live="polite">
              {stagedNameReason
                ? "Included file count unavailable"
                : included
                  ? `${plural(included, "file")} included`
                  : "No files included"}
            </span>
            <IconButton
              size="sm"
              label="Draft commit message"
              icon={<Pencil />}
              disabled={locked || !!draftReason}
              {...(draftReason && { reason: draftReason })}
              onClick={draft}
            />
          </div>
          <span className="changes-commit-actions tm-form-actions">
            <Button
              variant="primary"
              size="sm"
              disabled={locked || !!commitReason}
              aria-describedby={commitReason ? whyId : undefined}
              aria-keyshortcuts="Control+Enter"
              onClick={commit}
            >
              Commit
            </Button>
            <Button
              size="sm"
              disabled={locked || !!noCommitPush}
              aria-describedby={commitReason ? whyId : undefined}
              reason={commitReason ? "" : noCommitPush}
              onClick={() => requestPush(true)}
            >
              Commit and Push…
            </Button>
          </span>
          {commitReason && (
            <small id={whyId} className="changes-commit-reason">
              {commitReason}
            </small>
          )}
        </div>
      )}
      <div ref={scroller} className="changes-list">
        {error && (
          <p role="alert" className="changes-note">
            {error}
          </p>
        )}
        {!loading && (!status || status.stale) && (
          <Button size="sm" disabled={busy} onClick={() => void refresh("manual", true)}>
            Retry Git status
          </Button>
        )}
        {retry && !busy && (
          <div className="changes-note">
            {retry.kind === "push" ? (
              <>
                <p>Check the previous commit before pushing to {retry.branch.upstream}.</p>
                <Button size="sm" disabled={locked} onClick={() => setConfirm(retry)}>
                  Retry Commit and Push…
                </Button>
              </>
            ) : (
              <>
                <p>Git has not confirmed “{retry.commit.message}”.</p>
                <Button size="sm" disabled={locked} onClick={commit}>
                  {retry.commit.amend ? "Retry Amend" : "Retry Commit"}
                </Button>
              </>
            )}
          </div>
        )}
        {pushing ? (
          <output className="changes-note">Pushing to {pushing}…</output>
        ) : (
          loading && <output className="changes-note">Checking Git status...</output>
        )}
        {status && (
          <>
            <p className="sr-only">
              {branchName} {"·"} {plural(changes.length, "changed file")}
            </p>
            {status.stale && (
              <p className="changes-note">Offline. Showing last known Git status.</p>
            )}
            {status.truncated && (
              <p className="changes-note">Partial status. Git omitted some paths.</p>
            )}
            {!changes.length && !status.stale && !status.truncated && (
              <div className="changes-empty">
                <strong>Working tree clean</strong>
                <p>No changes on {branchName}.</p>
                {!noPush && !submission && (
                  <Button size="sm" disabled={locked} onClick={() => requestPush(false)}>
                    Push {plural(ahead, "commit")}…
                  </Button>
                )}
              </div>
            )}
            {status.branch.name && status.branch.oid && (
              <PullRequestDraft
                key={JSON.stringify([key, head])}
                value={edits.pullRequest?.head === head ? edits.pullRequest.edits : undefined}
                onEdit={(value) => update({ pullRequest: { head, edits: value } })}
                disabled={status.stale}
                compare={(base) => git.pullRequestText(project, base)}
              />
            )}
            {!!rows.length && (
              <div role="tree" aria-label="Changes" aria-multiselectable="false">
                <WindowedRows
                  rows={rows}
                  scroller={scroller}
                  estimatedRowHeight={28}
                  activeIndex={Math.max(currentIndex, 0)}
                  renderRow={(r) => {
                    const i = rows.indexOf(r);
                    const c = r.change;
                    const state =
                      r.kind === "file"
                        ? fileCheck(c!, picked, index)
                        : groupCheck(r.items, picked, index);
                    const can = r.items.some(includable);
                    const dir = c ? c.path.slice(0, Math.max(0, c.path.lastIndexOf("/"))) : "";
                    const files = plural(r.items.length, "file");
                    const label =
                      r.kind === "file"
                        ? `${r.label}, ${c!.origPath ? `Renamed from ${c!.origPath}` : WORD[c!.state]}${!byDir && dir ? `, in ${dir}` : ""}`
                        : `${r.label}, ${files}`;
                    const why = can
                      ? undefined
                      : r.group === "conflicts"
                        ? "Resolve the conflict markers, then stage"
                        : "Git could not report this path exactly";
                    const tabbable = currentIndex >= 0 ? currentIndex === i : i === 0;
                    return (
                      <div
                        key={r.key}
                        role="treeitem"
                        ref={trackRow}
                        data-change-key={r.key}
                        data-state={c?.state}
                        aria-level={r.depth + 1}
                        aria-expanded={r.kind === "file" ? undefined : r.open}
                        aria-selected={selected === r.key}
                        aria-label={label}
                        tabIndex={tabbable ? 0 : -1}
                        className={cx(
                          "change-row",
                          `k-${r.kind}`,
                          c && !!openPath && treePath(c.path) === openPath && "is-open",
                        )}
                        style={{ paddingLeft: 4 + r.depth * 18 }}
                        title={c ? (c.origPath ? `${c.origPath} → ${c.path}` : c.path) : undefined}
                        onClick={() => {
                          setSelected(r.key);
                          if (openOnTap && c) showDiff(c);
                        }}
                        onDoubleClick={() => (c ? showDiff(c) : toggleNode(r))}
                        onKeyDown={(e) => keyDown(e, i)}
                        onContextMenu={(e) => {
                          e.preventDefault();
                          setSelected(r.key);
                          setMenu({ row: r, x: e.clientX, y: e.clientY, opener: e.currentTarget });
                        }}
                      >
                        <span
                          className="change-chevron"
                          aria-hidden="true"
                          onClick={(e) => {
                            if (r.kind === "file") return;
                            e.stopPropagation();
                            setSelected(r.key);
                            toggleNode(r);
                          }}
                        >
                          {r.kind !== "file" && (
                            <ChevronRight className={r.open ? "open" : undefined} />
                          )}
                        </span>
                        <input
                          type="checkbox"
                          className="tm-checkbox"
                          tabIndex={-1}
                          checked={state === "on"}
                          ref={(el) => {
                            if (el) el.indeterminate = state === "mixed";
                          }}
                          disabled={!can || locked || !!submission}
                          title={pendingReason || why}
                          aria-label={`Include ${r.label} in the commit`}
                          onMouseDown={(e) => e.preventDefault()}
                          onClick={(e) => e.stopPropagation()}
                          onChange={() => {
                            setSelected(r.key);
                            check(r);
                          }}
                        />
                        {r.kind === "group" ? (
                          <>
                            <span className={cx("change-group-name", `cg-${r.group}`)}>
                              {r.label}
                            </span>
                            <span className="change-meta">{files}</span>
                          </>
                        ) : r.kind === "dir" ? (
                          <>
                            <Folder aria-hidden className="inspector-folder" />
                            <span className="change-name">{r.label}</span>
                            <span className="change-meta">{files}</span>
                          </>
                        ) : (
                          <>
                            <FileIcon name={baseName(c!.path)} />
                            <span className={cx("change-name", `vcs-${c!.state}`)}>{r.label}</span>
                            {!byDir && dir && <span className="change-meta">{dir}</span>}
                          </>
                        )}
                      </div>
                    );
                  }}
                />
              </div>
            )}
          </>
        )}
      </div>

      {menu && (
        <Menu
          label={`Actions for ${menu.row.label}`}
          x={menu.x}
          y={menu.y}
          items={menuItems(menu.row)}
          opener={menu.opener}
          onClose={(refocus) => {
            if (refocus) menu.opener.focus();
            setMenu(undefined);
          }}
        />
      )}
      {confirm?.kind === "rollback" && confirm.project === project && (
        <Dialog
          size="sm"
          destructive
          title={`Roll back ${plural(confirm.paths.length, "file")}?`}
          onClose={() => setConfirm(undefined)}
          footer={
            <>
              <Button data-autofocus onClick={() => setConfirm(undefined)}>
                Cancel
              </Button>
              <Button variant="danger" disabled={locked} onClick={() => rollback(confirm)}>
                Roll back
              </Button>
            </>
          }
        >
          <p>
            Local changes in these files are lost. They return to the version in HEAD on{" "}
            {confirm.branch.name ?? "detached HEAD"}.
          </p>
          <ul className="changes-confirm-list">
            {confirm.paths.slice(0, 8).map((path) => (
              <li key={path}>{path}</li>
            ))}
            {confirm.paths.length > 8 && <li>and {confirm.paths.length - 8} more</li>}
          </ul>
        </Dialog>
      )}
      {confirm?.kind === "push" && confirm.project === project && (
        <Dialog
          size="sm"
          title={
            confirm.commit
              ? `Commit and push to ${confirm.branch.upstream ?? ""}?`
              : `Push ${plural(confirm.branch.ahead, "commit")} to ${confirm.branch.upstream ?? ""}?`
          }
          description={confirm.branch.name ?? "detached HEAD"}
          onClose={() => setConfirm(undefined)}
          footer={
            <>
              <Button onClick={() => setConfirm(undefined)}>Cancel</Button>
              <Button
                variant="primary"
                data-autofocus
                disabled={locked}
                reason={loading ? "Refreshing Git status" : ""}
                onClick={() => push(confirm)}
              >
                {confirm.commit ? "Commit and Push" : "Push"}
              </Button>
            </>
          }
        >
          {confirm.retry && (
            <p>Check whether “{confirm.commit?.message}” was committed before pushing.</p>
          )}
          <p>
            {confirm.commit
              ? `${confirm.commit.amend ? "The amended commit" : "The new commit"} and the ${plural(
                  confirm.branch.ahead,
                  "earlier commit",
                )} that ${confirm.branch.upstream ?? "the upstream"} does not have yet go there.`
              : `The commits on ${confirm.branch.name} that ${confirm.branch.upstream ?? "the upstream"} does not have yet go there.`}{" "}
            Nothing is forced: if the upstream has moved on, the push is refused.
          </p>
        </Dialog>
      )}
    </section>
  );
}

const cx = (...parts: (string | false | undefined)[]) => parts.filter(Boolean).join(" ");
