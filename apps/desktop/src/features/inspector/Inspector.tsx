// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { displayPath } from "@/ipc/file-names.ts";
import {
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useId,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
} from "react";
import { useFrame } from "@/app/Frame.tsx";
import { projectFileActions } from "@/features/editor/project-file-actions.ts";
import { TextInput } from "@/design/Field.tsx";
import { Button, IconButton } from "@/design/Button.tsx";
import { Menu, type MenuEntry } from "@/design/Menu.tsx";
import {
  ArrowUp,
  ChevronRight,
  Copy,
  CollapseAll,
  ExpandAll,
  Eye,
  EyeOff,
  Folder,
  FolderOpen,
  GitBranch,
  Locked,
  More,
  Refresh,
  Reveal,
  Search,
} from "@/design/icons.tsx";
import { BrandMark } from "@/design/BrandMark.tsx";
import { vsCodeMark } from "@/design/brand.ts";
import { ProjectDialog } from "@/features/hosts/ProjectDialog.tsx";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import type { PromptKind, AnswerSpec } from "@/ipc/index.ts";
import { FOLDER_READ_ONLY } from "@/ipc/inspector.ts";
import type { Workbench } from "@/app/workbench.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import type { EditorStore } from "@/features/editor/editor-store.ts";
import { type InspectorStore, type ProjectTree, projectRelative } from "./inspector-store.ts";
import {
  CANDIDATE_LIMIT,
  filterLimited,
  flatten,
  parentOf,
  folderCards,
  traversable,
  type Row,
} from "./tree.ts";
import { useFileActions } from "./file-actions.tsx";
import { ChangesPanel } from "./ChangesPanel.tsx";
import { ProjectPorts, usePortScan } from "./ProjectPorts.tsx";
import type { GitClient, GitStatusView } from "@/ipc/git.ts";
import "./inspector.css";
import { FileIcon } from "@/design/FileIcon.tsx";
import type { FsEntryView } from "@/ipc/project-files.ts";

import { belowRoot, belowRoots, gitRoot } from "./git-root.ts";
import { useFollowedFolder, useHostBack, useProjectRoots } from "./project-root.ts";
import {
  VCS_WORD,
  folderStatuses,
  ignoreQuery,
  isIgnored,
  projectPrefix,
  vcsOf,
  type VcsStatus,
} from "./vcs.ts";

const noStore = () => () => {};
const noSnapshot = () => undefined;

/** Where a level of the Files tree starts, in px: 6 px, then 16 px a level. */
const indent = (level: number): number => 6 + level * 16;

/**
 * A row's tooltip: its name, then the metadata the source gives (spec 11):
 * size, modification time, permissions and owner.
 */
function rowTip(entry: FsEntryView, remote: boolean): string {
  const owner = entry.owner ?? entry.uid;
  const facts = [
    entry.kind !== "file" || entry.size === null
      ? undefined
      : remote && entry.size === 0
        ? "Size 0 B or unavailable"
        : `Size ${entry.size} B`,
    entry.modified === null
      ? undefined
      : `Modified ${new Date(entry.modified * 1000).toLocaleString()}`,
    entry.mode === null
      ? undefined
      : `Permissions ${(entry.mode & 0o7777).toString(8).padStart(3, "0")}`,
    owner === null ? undefined : `Owner ${owner}`,
  ].filter((fact) => fact !== undefined);
  return facts.length ? `${entry.name}\n${facts.join(" · ")}` : entry.name;
}

export type InspectorPanel = "files" | "changes" | "ports";
const CHECKING_GIT = "Checking Git repository...";
/**
 * The start of the host's answer when it has no Git (`GitError::NotInstalled`).
 * Many hosts have none: the tree says so with a quiet toolbar mark, not a
 * banner above the files.
 */
const GIT_MISSING = "Git isn't installed on this host";
const NONE_IGNORED: ReadonlySet<string> = new Set();
interface PhonePanel {
  panel: InspectorPanel;
  showFiles: () => void;
  showDiff: () => void;
}

/** `text` as a sentence: a capital first letter and a closing full stop. */
function sentence(text: string): string {
  const trimmed = text.trim();
  if (!trimmed) return trimmed;
  const body = trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
  return /[.!?]$/u.test(body) ? body : `${body}.`;
}

/**
 * Why a host is offline, without repeating that it is: the card already
 * says "Not connected". `the host is not connected: host requires
 * interactive sign-in; connect to the host first` reads "Host requires
 * interactive sign-in. Connect to the host first."
 */
function offlineCause(text: string): string {
  const cause = text.trim().replace(/^(?:the )?host is not connected[.:]?\s*/iu, "");
  return cause.split(";").map(sentence).filter(Boolean).join(" ");
}

/** A project-relative folder as a path on its host, in the root's own separators. */
function underRoot(root: string, relative: string): string {
  const windows = root.includes("\\");
  const tail = windows ? relative.replaceAll("/", "\\") : relative;
  return `${root.replace(/[\\/]$/u, "")}${windows ? "\\" : "/"}${tail}`;
}

/** The sign-in question open in the Inspector, and how it is answered. */
interface OpenPrompt {
  /** Keys the dialog: a question after another one starts with empty fields. */
  readonly id: number;
  readonly prompt: PromptKind;
  readonly answer: (a: AnswerSpec) => void;
}

export function Inspector({
  store,
  project,
  shell,
  visible,
  editor,
  onOpenFile,
  phone,
  screenTab,
  followFolder,
}: {
  /** The folder the focused shell is in, for the tree to open and mark. */
  followFolder?: string | undefined;
  phone?: PhonePanel | undefined;
  screenTab?: "files" | "changes" | undefined;
  onOpenFile?: () => void;
  store: InspectorStore;
  project: ProjectView | undefined;
  shell: Workbench;
  visible: boolean;
  /** Where a file opens. Without one, a file opens in the read-only preview. */
  editor?: EditorStore;
}) {
  const frame = useFrame();
  const active = visible && (screenTab !== undefined || (frame.inspectorVisible ?? true));
  const [adding, setAdding] = useState(false);
  const hostSnapshot = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const vaultSnapshot = useSyncExternalStore(shell.vault.subscribe, shell.vault.getSnapshot);
  const connectionFeed = useMemo(
    () => shell.settings.connectionScope(project?.host ?? null),
    [shell, project?.host],
  );
  const settingsScope = useSyncExternalStore(connectionFeed.subscribe, connectionFeed.current);
  const [contextTick, setContextTick] = useState(0);
  const [portsProject, setPortsProject] = useState<string>();
  const projectScope = JSON.stringify([project?.id, project?.host, project?.path]);
  const requestKey = JSON.stringify([
    contextTick,
    project?.id,
    project?.host,
    project?.path,
    hostSnapshot.view,
    vaultSnapshot.identities.map((i) => [i.id, i.user]),
    settingsScope,
  ]);
  const [resolved, setResolved] = useState<{ key: string; context: string } | undefined>();
  const [contextError, setContextError] = useState<{ key: string; reason: string } | undefined>();
  useEffect(() => {
    if (!active || !project) return undefined;
    let current = true;
    void store.client
      .context(project.id)
      .then((context) => {
        if (current) setResolved({ key: requestKey, context });
      })
      .catch((error: unknown) => {
        if (current)
          setContextError({
            key: requestKey,
            reason:
              error instanceof Error
                ? error.message
                : "The connection context could not be verified.",
          });
      });
    return () => {
      current = false;
    };
  }, [active, project, requestKey, store]);
  const context = resolved?.key === requestKey ? resolved.context : undefined;
  // A project added through a link is inside at its physical path too,
  // and so is a folder that only resolves into it (another link, another
  // letter case).
  const { roots, askAgain } = useProjectRoots(store.client, project, context);
  const {
    folder: followed,
    settled: followSettled,
    askAgain: askFolderAgain,
  } = useFollowedFolder(store.client, project, context, roots, followFolder);
  // Project root holds for the folder this project's shell was in when it
  // was pressed, inside the project or outside it. Another project's shell
  // says nothing about it. The next cd of this project's shell follows
  // again once its folder is settled, so the folder left does not flash back
  // while the new one is looked up.
  const rootChoices = useSyncExternalStore(
    store.rootChoices.subscribe,
    store.rootChoices.getSnapshot,
  );
  const heldFor = project ? rootChoices.get(project.id) : undefined;
  const leaving = heldFor !== undefined && heldFor !== followFolder;
  const rootChoice =
    heldFor !== undefined && followFolder !== undefined && (!leaving || !followSettled);
  useEffect(() => {
    if (project && heldFor !== undefined && followFolder !== undefined && leaving && followSettled)
      store.rootChoices.release(project.id, heldFor);
  }, [store, project, heldFor, followFolder, leaving, followSettled]);
  const holdRoot = () => {
    if (project && followFolder !== undefined) store.rootChoices.hold(project.id, followFolder);
  };
  // A Changes request from the project menu shows the project first: held
  // here for its folder until the store has the choice.
  const [askedFor, setAskedFor] = useState<string>();
  if (askedFor !== undefined && (rootChoice || askedFor !== followFolder)) setAskedFor(undefined);
  const rootHeld = rootChoice || (askedFor !== undefined && askedFor === followFolder);
  const outsideRoot =
    roots && followed && !rootHeld && belowRoots(followed, roots) === undefined
      ? followed
      : undefined;
  const folderTree =
    project && outsideRoot && context !== undefined
      ? store.folderTree(project, outsideRoot, context)
      : undefined;
  // The project's tree stays mounted behind a folder outside it, so its
  // listings, preview, clipboard and running copies are kept, and Ports
  // always scans the project.
  const tree = project && context !== undefined && roots ? store.tree(project, context) : undefined;
  // The host back, by its link or a Reconnect in either tree: a lookup that
  // failed while it was down is asked again.
  const hostBack = useCallback(() => {
    askAgain();
    askFolderAgain();
  }, [askAgain, askFolderAgain]);
  useHostBack(shell.hostLinks, project?.host, { project: tree, folder: folderTree }, hostBack);
  const portScan = usePortScan(projectScope, tree);
  const backToProject = holdRoot;
  const request = useSyncExternalStore(
    shell.inspectorRequests.subscribe,
    shell.inspectorRequests.getSnapshot,
  );
  // It is read once this project's roots and the shell's folder are known:
  // a request from another project's menu arrives before the Inspector has
  // switched to this one, and the folder outside may cover the tree later.
  const [seenRequest, setSeenRequest] = useState(() => request?.seq ?? 0);
  if (
    request &&
    request.seq > seenRequest &&
    request.project === project?.id &&
    tree &&
    followSettled
  ) {
    setSeenRequest(request.seq);
    if (folderTree && request.view === "changes") setAskedFor(followFolder);
  }
  const holdAsked = useEffectEvent(holdRoot);
  useLayoutEffect(() => {
    if (askedFor !== undefined) holdAsked();
  }, [askedFor]);
  // One sign-in prompt for both panes, from a Reconnect in either: it stays
  // while a pane goes (a cd, Project root, a project switch). Only the
  // Inspector going, or hidden behind an overlay where no dialog shows,
  // answers it with `cancel`.
  const [prompt, setPrompt] = useState<OpenPrompt>();
  const promptRef = useRef<OpenPrompt>(undefined);
  const promptId = useRef(0);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      promptRef.current?.answer({ kind: "cancel" });
    };
  }, []);
  const ask = useCallback(
    (question: PromptKind, withdrawn?: AbortSignal) =>
      new Promise<AnswerSpec>((resolve) => {
        // While a question is open, a newer one (another pane's Reconnect)
        // is answered with `cancel` and the open dialog is left alone, so
        // what was typed or chosen for one host never goes to another. That
        // connect fails as usual and Reconnect can be pressed again. A second
        // factor in the same connect comes after the first answer closed
        // its question.
        if (!mounted.current || withdrawn?.aborted || promptRef.current) {
          resolve({ kind: "cancel" });
          return;
        }
        const open: OpenPrompt = {
          id: ++promptId.current,
          prompt: question,
          answer: (a) => {
            if (promptRef.current !== open) return;
            promptRef.current = undefined;
            setPrompt(undefined);
            resolve(a);
          },
        };
        promptRef.current = open;
        setPrompt(open);
        // The backend took the question back: the dialog goes, and the
        // answer goes nowhere.
        withdrawn?.addEventListener("abort", () => open.answer({ kind: "cancel" }), {
          once: true,
        });
      }),
    [],
  );
  const section = useRef<HTMLElement>(null);
  // Project root from a folder outside the project removes that pane, so
  // focus goes to the project's root row, or to its selected tab when that
  // pane shows Changes or Ports and has no root row.
  const folderToProject = () => {
    backToProject();
    requestAnimationFrame(() =>
      (
        section.current?.querySelector<HTMLElement>(".inspector-shelf .inspector-root") ??
        section.current?.querySelector<HTMLElement>(
          '.inspector-shelf [role="tab"][aria-selected="true"]',
        )
      )?.focus(),
    );
  };
  return (
    <section ref={section} className="inspector" aria-label="Project Inspector">
      {!project?.path ? (
        <div className="inspector-note">
          <p>Select a project folder to inspect its files.</p>
          <Button size="sm" onClick={() => setAdding(true)}>
            Open folder
          </Button>
        </div>
      ) : !tree ? (
        <p className="inspector-note">
          {contextError?.key === requestKey
            ? contextError.reason
            : "Verifying connection context..."}
        </p>
      ) : (
        <>
          <div className="inspector-shelf" hidden={!!folderTree}>
            <TreePane
              key={JSON.stringify([project.id, project.host, tree.project.path, context])}
              phone={phone}
              screenTab={screenTab}
              gitClient={store.git}
              tree={tree}
              portsSelected={portsProject === project.id}
              portScan={portScan}
              selectPorts={(selected) => setPortsProject(selected ? project.id : undefined)}
              shell={shell}
              visible={active && !folderTree}
              {...(folderTree && active && { shelved: backToProject })}
              ask={ask}
              refreshContext={() => setContextTick((t) => t + 1)}
              followFolder={followed}
              rootHeld={rootHeld}
              holdRoot={holdRoot}
              projectRoots={roots}
              {...(onOpenFile ? { onOpenFile } : {})}
              {...(editor ? { editor } : {})}
            />
          </div>
          {folderTree && (
            <div className="inspector-shelf">
              <TreePane
                key={JSON.stringify([project.id, project.host, folderTree.project.path, context])}
                phone={phone}
                screenTab={screenTab}
                gitClient={undefined}
                tree={folderTree}
                portsSelected={portsProject === project.id}
                portScan={portScan}
                selectPorts={(selected) => setPortsProject(selected ? project.id : undefined)}
                shell={shell}
                visible={active}
                ask={ask}
                refreshContext={() => setContextTick((t) => t + 1)}
                rootHeld={false}
                holdRoot={folderToProject}
                readOnly={FOLDER_READ_ONLY}
                onProjectRoot={folderToProject}
                portsTree={tree}
                {...(onOpenFile ? { onOpenFile } : {})}
              />
            </div>
          )}
        </>
      )}
      {prompt && <PromptDialog key={prompt.id} prompt={prompt.prompt} onAnswer={prompt.answer} />}
      {adding && (
        <ProjectDialog
          shell={shell}
          mode={{ kind: "add", host: null }}
          onClose={() => setAdding(false)}
        />
      )}
    </section>
  );
}

function TreePane({
  portScan,
  portsSelected,
  selectPorts,
  gitClient,
  tree,
  shell,
  visible,
  refreshContext,
  editor,
  onOpenFile,
  phone,
  screenTab,
  followFolder,
  shelved,
  projectRoots,
  readOnly,
  onProjectRoot,
  portsTree,
  ask,
  rootHeld,
  holdRoot,
}: {
  followFolder?: string | undefined;
  /** Project root was pressed for the shell's folder: the tree shows the project root. */
  rootHeld: boolean;
  /** Shows the project root until the shell's next cd. */
  holdRoot: () => void;
  /**
   * Set while a folder outside the project covers this tree: it stays
   * listed, and the editor's Reveal in tree and View diff call this to show
   * the project again before they act.
   */
  shelved?: (() => void) | undefined;
  /** Where the project starts, the stored root first: see `useProjectRoots`. */
  projectRoots?: readonly string[] | undefined;
  /** Why nothing here may change: a folder outside the project. */
  readOnly?: string | undefined;
  /** Shows the project again, from a folder outside it. */
  onProjectRoot?: (() => void) | undefined;
  /** The project's tree, which Ports scans while this pane shows another folder. */
  portsTree?: ProjectTree | undefined;
  /** Asks a sign-in question from Reconnect in the Inspector's one dialog. */
  ask: (question: PromptKind, withdrawn?: AbortSignal) => Promise<AnswerSpec>;
  phone?: PhonePanel | undefined;
  screenTab?: "files" | "changes" | undefined;
  onOpenFile?: () => void;
  gitClient: GitClient | undefined;
  portsSelected: boolean;
  portScan: ReturnType<typeof usePortScan>;
  selectPorts: (selected: boolean) => void;
  refreshContext: () => void;
  tree: ProjectTree;
  shell: Workbench;
  visible: boolean;
  editor?: EditorStore;
}) {
  const frame = useFrame();
  // The project row's menu can ask for Files or Changes. A request newer than
  // the user's last pick of a tab wins; the pick remembers the request it saw.
  const request = useSyncExternalStore(
    shell.inspectorRequests.subscribe,
    shell.inspectorRequests.getSnapshot,
  );
  const asked = request?.project === tree.project.id ? request : undefined;
  const [picked, setPicked] = useState<{ tab: "files" | "changes"; seq: number }>({
    tab: "files",
    seq: 0,
  });
  const requested = asked && asked.seq > picked.seq ? asked.view : undefined;
  const [repository, setRepository] = useState<GitStatusView>();
  const [changesError, setChangesError] = useState(CHECKING_GIT);
  const gitMissing = changesError.startsWith(GIT_MISSING);
  const filesTab = useRef<HTMLButtonElement>(null);
  const desired = requested ?? (portsSelected ? "ports" : picked.tab);
  const tab =
    phone?.panel ?? screenTab ?? (desired === "changes" && !repository ? "files" : desired);
  const setTab = (next: "files" | "changes" | "ports") => {
    selectPorts(next === "ports");
    const seq = asked?.seq ?? 0;
    setPicked((last) => ({ tab: next === "ports" ? last.tab : next, seq }));
  };
  const state = useSyncExternalStore(tree.subscribe, tree.getSnapshot);
  const panelId = useId();
  const isShelved = shelved !== undefined;
  const unshelve = useEffectEvent(() => shelved?.());

  // What Git ignores is dimmed, as the reference shows it: asked once per
  // listed folder (and again when its listing changes), project-relative.
  // Answers belong to one tree and repository; another one starts empty.
  const repoRoot = repository?.repoRoot;
  const [ignoredRead, setIgnoredRead] = useState<{
    tree: ProjectTree;
    repoRoot: string;
    paths: ReadonlySet<string>;
  }>();
  const ignoredPaths =
    ignoredRead && ignoredRead.tree === tree && ignoredRead.repoRoot === repoRoot
      ? ignoredRead.paths
      : NONE_IGNORED;
  const askedIgnore = useRef<{
    tree: ProjectTree;
    repoRoot: string;
    folders: Map<string, readonly FsEntryView[]>;
  }>(undefined);
  useEffect(() => {
    if (!gitClient || !repoRoot || !visible) return;
    const prefix = projectPrefix(gitRoot(tree.project.path), gitRoot(repoRoot));
    if (prefix === undefined) return;
    let round = askedIgnore.current;
    if (round?.tree !== tree || round.repoRoot !== repoRoot) {
      round = { tree, repoRoot, folders: new Map() };
      askedIgnore.current = round;
    }
    const mine = round;
    for (const [folder, listing] of state.folders) {
      if (listing.state !== "ready" || mine.folders.get(folder) === listing.entries) continue;
      mine.folders.set(folder, listing.entries);
      const names = listing.entries.map((entry) => entry.rawName);
      const paths = ignoreQuery(prefix, folder, names, ignoredPaths);
      if (!paths.length) continue;
      gitClient.ignored(tree.project.id, paths).then(
        (found) => {
          if (askedIgnore.current !== mine || !found.length) return;
          setIgnoredRead((last) => {
            const next = new Set(
              last && last.tree === tree && last.repoRoot === repoRoot ? last.paths : [],
            );
            for (const path of found) next.add(path.slice(prefix.length));
            return { tree, repoRoot, paths: next };
          });
        },
        // Dimming is a hint: without an answer the rows keep their colours.
        () => {},
      );
    }
  }, [gitClient, repoRoot, visible, tree, state.folders, ignoredPaths]);
  const probeRevision = useRef({ revision: 0 });
  const verified = useCallback((status: GitStatusView) => {
    probeRevision.current.revision++;
    setRepository(status);
    setChangesError("");
  }, []);
  const unavailable = useCallback((reason: string, plain = false) => {
    probeRevision.current.revision++;
    setChangesError(plain ? "" : reason);
    if (plain) {
      setRepository(undefined);
      const files = filesTab.current;
      if (
        files
          ?.closest(".inspector")
          ?.querySelector(
            '[aria-label="Git changes"]:focus-within, [data-inspector-tab="changes"]:focus',
          )
      )
        files.focus();
    }
  }, []);
  // A folder may have become a repository since the last menu request.
  const changesRequest = asked?.view === "changes" ? asked.seq : 0;
  const [checkedRequest, setCheckedRequest] = useState(0);
  if (
    !phone &&
    !screenTab &&
    desired === "changes" &&
    !repository &&
    !changesError &&
    checkedRequest === changesRequest
  ) {
    setPicked({ tab: "files", seq: asked?.seq ?? 0 });
  }
  const probeRepository = useCallback(async () => {
    const revision = ++probeRevision.current.revision;
    if (!gitClient) {
      unavailable("Git is unavailable for this folder.");
      return;
    }
    setChangesError(CHECKING_GIT);
    try {
      const status = await gitClient.status(tree.project.id, "manual");
      if (revision !== probeRevision.current.revision) return;
      if (status.stale) unavailable("Offline. Git status could not be verified.");
      else verified(status);
    } catch (error) {
      if (revision === probeRevision.current.revision) {
        unavailable(
          error instanceof Error ? error.message : "Git unavailable.",
          error instanceof Error && "code" in error && error.code === "not_a_repository",
        );
      }
    }
  }, [gitClient, tree, unavailable, verified]);
  // Changes reads its own status on open and reports availability from that request.
  const changesIsOpen = useEffectEvent(() => tab === "changes");
  useEffect(() => {
    if (!visible) return undefined;
    const probe = probeRevision.current;
    let active = true;
    queueMicrotask(() => {
      if (!active) return;
      setCheckedRequest(changesRequest);
      if (!changesIsOpen()) void probeRepository();
    });
    return () => {
      active = false;
      probe.revision++;
    };
  }, [visible, probeRepository, changesRequest]);
  const [query, setQuery] = useState("");
  const [filterOpen, setFilterOpen] = useState(false);
  const filterButton = useRef<HTMLButtonElement>(null);
  const filterField = useRef<HTMLInputElement>(null);
  const mobile = !!phone || !!screenTab;
  const toggleFilter = () => {
    setFilterOpen(!filterOpen);
    if (filterOpen) setQuery("");
    else requestAnimationFrame(() => filterField.current?.focus());
  };
  useSyncExternalStore(shell.settings.subscribeApp, shell.settings.getViews);
  const preferences = shell.settings.fileSettings;
  const [hiddenOverride, setHidden] = useState<boolean>();
  const [previousHidden, setPreviousHidden] = useState(preferences.hidden);
  if (preferences.hidden !== previousHidden) {
    setPreviousHidden(preferences.hidden);
    setHidden(undefined);
  }
  const hidden = hiddenOverride ?? preferences.hidden;
  const [selected, setSelected] = useState("");
  const [scroll, setScroll] = useState(0);
  const [menu, setMenu] = useState<
    { row?: Row; x: number; y: number; opener: HTMLElement } | undefined
  >();
  const [preview, setPreview] = useState<{ path: string; diff: boolean } | undefined>();
  // Files open now, marked in the tree as the reference does: the editor's
  // file (or the preview's) is open, a file in a diff tab is tabbed.
  const editorView = useSyncExternalStore(
    editor?.subscribe ?? noStore,
    editor?.getSnapshot ?? noSnapshot,
  );
  const openDoc = editorView?.docs.get(tree.project.id);
  const openPath = openDoc?.path ?? preview?.path;
  const tabs = useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot).tabs;
  // A diff tab holds a project file: a folder outside the project shares
  // the project's id, but no file in it is one of those.
  const tabbed = useMemo(
    () =>
      new Set(
        readOnly
          ? []
          : tabs.flatMap((t) =>
              t.project === tree.project.id && t.diff?.editorPath ? [t.diff.editorPath] : [],
            ),
      ),
    [tabs, tree.project.id, readOnly],
  );
  // The selection follows the file that opens.
  const [followed, setFollowed] = useState(openPath);
  if (followed !== openPath) {
    setFollowed(openPath);
    if (openPath) setSelected(openPath);
  }
  // The listing line shows only after the person asks for a Refresh.
  const [listing, setListing] = useState<"idle" | "running" | "done">("idle");
  // The root row opens and closes the whole listing; closing it keeps what is listed.
  const [rootOpen, setRootOpen] = useState(true);
  const rootRow = useRef<HTMLButtonElement>(null);
  const rowHeight = frame.phone ? 40 : 22;
  const listingRun = useRef(0);
  const [connecting, setConnecting] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  const entries = useRef<HTMLDivElement>(null);
  // Virtual row offsets start below the root and any inline naming field.
  const syncScroll = () =>
    setScroll((list.current?.scrollTop ?? 0) - (entries.current?.offsetTop ?? 0));
  const [height, setHeight] = useState(600);
  // Disconnect before the dock leaves the document during a frame resize.
  // A parked tree has no height and must keep its last usable row window.
  useLayoutEffect(() => {
    if (!visible || tab !== "files") return undefined;
    const element = list.current;
    if (!element) return undefined;
    const observer = new ResizeObserver(() => setHeight(element.clientHeight));
    observer.observe(element);
    return () => observer.disconnect();
  }, [tab, visible]);
  // Following the focused shell: the tree starts at the folder it is in,
  // until Project root takes it back for that folder.
  // A reported folder with an empty or `.` part is not one the tree can
  // start at: the project root shows instead.
  const below = followFolder && belowRoots(followFolder, projectRoots ?? [tree.project.path]);
  const shellFolder = below && projectRelative(below) ? below : "";
  const target = shellFolder && !rootHeld ? shellFolder : "";
  // The tree moves only once the new folder is listed (or failed), so a cd
  // swaps one listing for the next instead of flashing an empty one. A
  // folder that Refresh left stale is listed again first; offline, its last
  // listing is what there is to show.
  const [base, setBase] = useState(target);
  const targetFolder = target ? state.folders.get(target) : undefined;
  const settled =
    !target ||
    (targetFolder !== undefined &&
      targetFolder.state !== "loading" &&
      (targetFolder.state !== "stale" || !!targetFolder.offline));
  if (base !== target && settled) setBase(target);
  const rows = useMemo(
    () => flatten(state.folders, state.open, hidden, query, state.index, base),
    [state.folders, state.open, hidden, query, state.index, base],
  );
  const limited = useMemo(
    () => filterLimited(state.index, query, hidden),
    [state.index, query, hidden],
  );
  const tabsShown = repository
    ? (["files", "changes", "ports"] as const)
    : (["files", "ports"] as const);
  const root = state.folders.get(base);
  const shownPath = base ? underRoot(tree.project.path, base) : tree.project.path;
  const { host, download, viewInTerminal, editorRequest } = projectFileActions(shell, tree);
  useEffect(() => {
    if (visible && tab === "files") void tree.load();
    else if (visible || isShelved) tree.suspend();
    else tree.deactivate();
  }, [tree, visible, tab, isShelved]);
  useEffect(() => () => tree.deactivate(), [tree]);
  const fileActions = useFileActions(tree, host, (text) => shell.toast(text));
  // A new file or folder at the top level is named inside the tree, so it shows.
  if (fileActions.editAnchor === base && !rootOpen) setRootOpen(true);
  // A file opens over the work area in the editor; a narrow window's sheet
  // goes away so it shows. Without an editor it opens in the preview.
  const openFile = (file: string, action?: "preview" | "keep" | "edit") => {
    if (!editor || (!phone && preferences.preview && action !== "edit")) {
      setPreview({ path: file, diff: false });
      return;
    }
    setPreview(undefined);
    onOpenFile?.();
    editor.open({
      ...editorRequest(editor, file),
      ...(!phone && (action === "keep" || action === "preview") && { keepTab: action === "keep" }),
    });
    if (!phone) frame.dismiss();
  };
  // Filtering/collapse may remove the focused row. Keep roving focus on a visible ancestor.
  const focusPath =
    !selected || rows.some((r) => r.path === selected)
      ? selected
      : (rows.find((r) => selected.startsWith(`${r.path}/`))?.path ?? rows[0]?.path);
  const focus = (index: number) => {
    if (index < 0) {
      rootRow.current?.focus();
      return;
    }
    const row = rows[index];
    if (!row) return;
    setSelected(row.path);
    if (list.current) {
      const top = (entries.current?.offsetTop ?? 0) + index * rowHeight;
      if (top < list.current.scrollTop) list.current.scrollTop = top;
      else if (top + rowHeight > list.current.scrollTop + list.current.clientHeight)
        list.current.scrollTop = top + rowHeight - list.current.clientHeight;
      syncScroll();
    }
    const existing = list.current?.querySelector<HTMLElement>(
      `[data-file-path="${CSS.escape(row.path)}"]`,
    );
    if (existing) existing.focus();
    else
      requestAnimationFrame(() =>
        list.current
          ?.querySelector<HTMLElement>(`[data-file-path="${CSS.escape(row.path)}"]`)
          ?.focus(),
      );
  };
  // Filtering may expose cached descendants of a collapsed folder or hide all
  // children of an expanded one. Toggle only when it matches the displayed action.
  const canToggle = (row: Row) =>
    !query || row.open === (state.open.has(row.path) && traversable(state.folders.get(row.path)));
  // A file by its own state, a folder by what is below it; the state is
  // also in the row's name, so it never rests on colour alone.
  const rowStatus = (row: Row): VcsStatus | undefined =>
    isIgnored(ignoredPaths, row.path)
      ? undefined
      : row.mark
        ? vcsOf(row.mark)
        : row.entry.kind === "dir"
          ? statuses.get(row.path)
          : undefined;
  const rowLabel = (row: Row) => {
    if (isIgnored(ignoredPaths, row.path)) return `${row.entry.name}, Ignored`;
    const status = rowStatus(row);
    if (!status) return row.entry.name;
    const word =
      row.entry.kind !== "dir"
        ? VCS_WORD[status]
        : status === "unversioned"
          ? "Unversioned"
          : `${row.count} ${row.count === 1 ? "change" : "changes"} inside`;
    return `${row.entry.name}, ${state.git === "ready" ? word : `${word} (last known)`}`;
  };
  const pendingLink = useRef<{
    path: string;
    action: "preview" | "keep" | undefined;
    valid: (path?: string) => boolean;
  }>(undefined);
  const open = (row: Row, action?: "preview" | "keep") => {
    setSelected(row.path);
    if (
      row.entry.kind === "link" &&
      action === "keep" &&
      !phone &&
      !preferences.preview &&
      (openDoc?.path === row.path ||
        shell.getState().fileTabs.get(tree.project.id)?.preview === row.path)
    ) {
      // An existing file tab already identifies the link as a file, even behind another tab.
      pendingLink.current = undefined;
      openFile(row.path, action);
      return;
    }
    const previous = pendingLink.current;
    if (row.entry.kind === "link" && previous?.path === row.path && previous.valid(row.path)) {
      if (action === "keep") previous.action = action;
      return;
    }
    pendingLink.current = undefined;
    if (row.entry.kind === "noAccess") {
      shell.toast("Permission denied. Refresh or Retry the containing folder.", { kind: "error" });
      return;
    }
    if (row.entry.kind === "link") {
      const link = { path: row.path, action, valid: tree.captureIntent() };
      pendingLink.current = link;
      const current = (path?: string) =>
        pendingLink.current === link && link.valid(row.path) && link.valid(path);
      void tree.client
        .linkTarget(tree.project.id, row.path)
        .then(async (resolved) => {
          if (!current(resolved.path)) return;
          if (resolved.directory) {
            // A target outside the shell's folder shows from the project root.
            if (base && resolved.path !== base && !resolved.path.startsWith(`${base}/`)) holdRoot();
            if (!resolved.path) {
              setQuery("");
              tree.collapse();
              shell.toast(
                readOnly
                  ? "Link opens the folder this tree shows."
                  : "Link opens the project root.",
              );
              return;
            }
            if (await tree.openDirectory(resolved.path, current)) showRevealed(resolved.path);
          } else openFile(row.path, link.action);
        })
        .catch((error: unknown) => {
          if (current())
            shell.toast(
              error instanceof Error ? error.message : "The link target could not be opened.",
              { kind: "error" },
            );
        })
        .finally(() => {
          if (pendingLink.current === link) pendingLink.current = undefined;
        });
    } else if (row.entry.kind === "dir") {
      if (canToggle(row)) void tree.toggle(row.path);
    } else openFile(row.path, action);
  };
  const key = (event: KeyboardEvent<HTMLElement>, index: number) => {
    const row = rows[index];
    if (!row) return;
    const keys = ["ArrowDown", "ArrowUp", "ArrowRight", "ArrowLeft", "Home", "End", "Enter"];
    if (keys.includes(event.key)) event.preventDefault();
    if (event.key === "F2") {
      event.preventDefault();
      if (readOnly) return;
      fileActions.name("Rename", parentOf(row.path), row);
    } else if (event.key === "ArrowDown") focus(index + 1);
    else if (event.key === "ArrowUp") focus(index - 1);
    else if (event.key === "Home") focus(-1);
    else if (event.key === "End") focus(rows.length - 1);
    else if (event.key === "ArrowRight" && row.entry.kind === "dir") {
      if (row.open) {
        if ((rows[index + 1]?.depth ?? 0) > row.depth) focus(index + 1);
      } else if (canToggle(row)) void tree.toggle(row.path);
    } else if (event.key === "ArrowLeft") {
      if (row.open && canToggle(row)) void tree.toggle(row.path);
      else {
        const parent = rows.findIndex((r) => r.path === parentOf(row.path));
        focus(parent);
      }
    } else if (event.key === "Enter") open(row, "keep");
    else if (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey)) {
      event.preventDefault();
      const rect = event.currentTarget.getBoundingClientRect();
      setMenu({ row, x: rect.left, y: rect.bottom, opener: event.currentTarget });
    }
  };
  const notify = (error: unknown) =>
    shell.toast(error instanceof Error ? error.message : "The action could not finish.", {
      kind: "error",
    });
  const reconnect = async (failedPath: string) => {
    if (!tree.project.host) return;
    const current = tree.captureIntent();
    setConnecting(true);
    try {
      await shell.projects.connect(tree.project.host, ask);
      if (!current(failedPath)) return;
      const context = await tree.client.context(tree.project.id);
      if (!current(failedPath)) return;
      if (context !== tree.context) refreshContext();
      else if (await tree.relist(failedPath)) {
        // The folder the tree starts at shows without being opened.
        if (
          failedPath &&
          failedPath !== tree.start &&
          current(failedPath) &&
          !tree.getSnapshot().open.has(failedPath)
        )
          await tree.openDirectory(failedPath, current);
      }
    } catch (error) {
      notify(error);
    } finally {
      setConnecting(false);
    }
  };
  const showRevealed = (value: string) => {
    // Dotfiles are only switched on when the target itself lives under a
    // dot-prefixed segment below the folder the tree starts at.
    const from = value.startsWith(`${base}/`) ? base : "";
    const needsHidden = (from ? value.slice(from.length + 1) : value)
      .split("/")
      .some((part) => part.startsWith("."));
    const showHidden = hidden || needsHidden;
    setTab("files");
    phone?.showFiles();
    setRootOpen(true);
    setQuery("");
    if (needsHidden) setHidden(true);
    setSelected(value);
    requestAnimationFrame(() => {
      const revealedRows = flatten(
        tree.getSnapshot().folders,
        tree.getSnapshot().open,
        showHidden,
        "",
        tree.getSnapshot().changes,
        from,
      );
      const i = revealedRows.findIndex((r) => r.path === value);
      if (list.current && i >= 0) {
        list.current.scrollTop = (entries.current?.offsetTop ?? 0) + i * rowHeight;
        syncScroll();
        requestAnimationFrame(() =>
          list.current
            ?.querySelector<HTMLElement>(`[data-file-path="${CSS.escape(value)}"]`)
            ?.focus(),
        );
      }
    });
  };
  const revealTree = async (value: string) => {
    // A file outside the shell's folder shows from the project root.
    if (base && !value.startsWith(`${base}/`)) holdRoot();
    try {
      if (await tree.reveal(value)) showRevealed(value);
    } catch (error) {
      notify(error);
    }
  };
  // A new start folder shows open, as the root does when the tree first shows.
  const [openedFor, setOpenedFor] = useState("");
  if (target && visible && openedFor !== target) {
    setOpenedFor(target);
    setRootOpen(true);
  }
  if (!target && openedFor) setOpenedFor("");
  // The folder the tree starts at is listed, but not opened or saved as a
  // folder the person opened; the terminal keeps focus. Its parents need not
  // list it: the index takes it as a root, so a link or a folder newer than
  // its parent's listing shows.
  // A Refresh while it was listed leaves it stale: it is listed again. Once
  // the tree starts there, Refresh lists it itself.
  const restale = base !== target && targetFolder?.state === "stale" && !targetFolder.offline;
  useEffect(() => {
    if (!target || !visible) return;
    void tree.follow(target);
    // oxlint-disable-next-line react/exhaustive-effect-dependencies -- `restale` is the trigger: a Refresh left the folder stale
  }, [target, visible, tree, restale]);
  // Before paint, so the rows never start at a folder the index lacks.
  useLayoutEffect(() => tree.setStart(base), [tree, base]);
  const statuses = folderStatuses(state.changes);
  // While this tree shows, the editor's Reveal in tree and View diff come here.
  const changed = useMemo(
    () =>
      new Set(
        state.git === "ready"
          ? state.changes.filter((c) => c.status !== "??").map((c) => c.path)
          : [],
      ),
    [state.git, state.changes],
  );
  const openDiff = (file: string) => {
    const repo = repository?.repoRoot;
    if (!gitClient) {
      setPreview({ path: file, diff: true });
      return;
    }
    if (!repo || changesError) {
      shell.toast(changesError || "Refresh Git status to open this diff.");
      return;
    }
    const repoPath = belowRoot(gitRoot(tree.project.path) + "/" + file, gitRoot(repo));
    if (repoPath === undefined) {
      shell.toast("The file is outside this Git repository.");
      return;
    }
    if (shell.workspace.openDiff(tree.project, repoPath, "head", file)) phone?.showDiff();
  };
  // View diff from the editor before this pane checked Git, as when it
  // just came back from behind a folder outside the project: the diff opens
  // once the check answers, instead of on a second click.
  const diffAfterCheck = useRef<string>(undefined);
  const gitUnchecked = !!gitClient && !repository && changesError === CHECKING_GIT;
  const openCheckedDiff = useEffectEvent((file: string) => openDiff(file));
  // Hidden again before the check answered: the click is too old to act on.
  useEffect(() => {
    if (!visible) diffAfterCheck.current = undefined;
  }, [visible]);
  useEffect(() => {
    const file = diffAfterCheck.current;
    if (file === undefined || gitUnchecked) return;
    diffAfterCheck.current = undefined;
    openCheckedDiff(file);
  }, [gitUnchecked]);
  const navigate = useRef({ reveal: revealTree, diff: (_file: string) => {} });
  useEffect(() => {
    navigate.current = {
      reveal: revealTree,
      diff: (file) => {
        if (gitUnchecked) diffAfterCheck.current = file;
        else openDiff(file);
      },
    };
  });
  const projectId = tree.project.id;
  useEffect(() => {
    if (!editor || !(visible || isShelved)) return undefined;
    const id = projectId;
    editor.setNavigator(id, {
      reveal: (file) => {
        unshelve();
        void navigate.current.reveal(file);
      },
      diff: (file) => {
        unshelve();
        navigate.current.diff(file);
      },
      changed,
    });
    return () => editor.setNavigator(id, undefined);
  }, [editor, projectId, visible, isShelved, changed, navigate]);
  const actions = (row: Row): MenuEntry[] => [
    // oxlint-disable-next-line react-hooks-js/refs -- The menu invokes this handler on click.
    { label: "Open", run: () => open(row) },
    {
      label: "Open diff",
      ...(state.git === "ready" &&
      state.changes.some((c) => c.path === row.path && c.status !== "??") &&
      row.entry.kind !== "dir"
        ? { run: () => openDiff(row.path) }
        : { reason: state.git === "ready" ? "No tracked change for this file." : state.gitReason }),
    },
    // A file on a host: bring it here, read it there, or do more in SFTP.
    ...(tree.project.host && !readOnly
      ? hostFileActions(row, tree.project.host, {
          download,
          viewInTerminal,
          openSftp: shell.files
            ? (id) => shell.hostActions.openHostTools(id, false, "SFTP")
            : undefined,
          notify,
        })
      : []),
    "sep",
    ...(readOnly
      ? []
      : [
          ...fileActions.actions(row.entry.kind === "dir" ? row.path : parentOf(row.path), row),
          "sep" as const,
        ]),
    { label: "Copy relative path", run: () => shell.terminalTools.copyText(row.path) },
    ...(readOnly
      ? []
      : [
          {
            label: "Send path to agent",
            run: () => shell.agentContext.showAgentPath(projectId, row.path),
          },
        ]),
    {
      label: "Copy absolute path",
      run: () =>
        shell.terminalTools.copyText(
          tree.project.path.includes("\\")
            ? `${tree.project.path.replace(/[\\/]$/u, "")}\\${row.path.replaceAll("/", "\\")}`
            : `${tree.project.path.replace(/[\\/]$/u, "")}/${row.path}`,
        ),
    },
    {
      label: "Reveal in file manager",
      ...(readOnly
        ? { reason: readOnly }
        : tree.project.host
          ? { reason: "Reveal works on This computer only" }
          : {
              run: () => {
                void tree.client.reveal(tree.project.id, row.path).catch(notify);
              },
            }),
    },
  ];
  const virtual = rows.length > 500;
  const start = virtual
    ? Math.min(Math.max(0, rows.length - 1), Math.max(0, Math.floor(scroll / rowHeight) - 10))
    : 0;
  const end = virtual
    ? Math.min(rows.length, start + Math.ceil(height / rowHeight) + 20)
    : rows.length;
  const tabFocusPath =
    !rootOpen || !focusPath
      ? ""
      : rows.slice(start, end).some((row) => row.path === focusPath)
        ? focusPath
        : rows[start]?.path;
  const errors = useMemo(
    () =>
      folderCards(
        state.folders,
        base,
        rows.map((row) => row.path),
      ),
    [base, rows, state.folders],
  );
  // Only the folders on screen: one left behind by a cd says nothing here.
  const truncated = [base, ...rows.filter((row) => row.open).map((row) => row.path)].some(
    (path) => (state.folders.get(path)?.more ?? 0) > 0,
  );
  const folderMenuOpen = menu !== undefined && !menu.row;
  /** A folder failed because the host is down: its card is the one notice. */
  const hostDown = errors.some(([, folder]) => folder.offline);
  // Git's answer from while the host was down is stale once it is back.
  const offline = Boolean(root?.offline) || hostDown;
  // Why Git is unavailable. A host that is down says so once, with
  // Reconnect, below.
  const gitNote = !!changesError && changesError !== CHECKING_GIT && !gitMissing && !offline;
  const wasOffline = useRef(offline);
  useEffect(() => {
    if (wasOffline.current && !offline && visible) void probeRepository();
    wasOffline.current = offline;
  }, [offline, visible, probeRepository]);
  const listingStatus =
    listing === "running" || root?.state === "loading"
      ? "Listing…"
      : root?.offline
        ? "Offline; showing the last listing."
        : listing === "done" && root?.state === "ready"
          ? `Listed just now, ${rows.length} visible`
          : "";
  const expansionScope = useRef({ hidden, query });
  useEffect(() => {
    const previous = expansionScope.current;
    if (!rootOpen || previous.hidden !== hidden || previous.query !== query) tree.cancelExpansion();
    expansionScope.current = { hidden, query };
  }, [tree, rootOpen, hidden, query]);
  const expandAll = () => {
    setRootOpen(true);
    void tree.expandAll(hidden, query ? new Set(rows.map((row) => row.path)) : undefined);
  };
  const refreshListing = () => {
    const run = ++listingRun.current;
    setListing("running");
    void tree.refresh().finally(() => {
      if (run === listingRun.current) setListing("done");
    });
    void probeRepository();
  };
  return (
    <>
      {!phone && !screenTab && (
        <div
          className="inspector-tabs"
          role="tablist"
          tabIndex={-1}
          aria-label="Inspector"
          onKeyDown={(e) => {
            if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
              e.preventDefault();
              const buttons = Array.from(
                e.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"),
              );
              const i = e.target instanceof HTMLButtonElement ? buttons.indexOf(e.target) : -1;
              const next =
                buttons[(i + (e.key === "ArrowRight" ? 1 : buttons.length - 1)) % buttons.length];
              // An unavailable tab takes focus, so its reason is read, but does not open.
              if (next?.getAttribute("aria-disabled") !== "true") next?.click();
              next?.focus();
            }
          }}
        >
          {tabsShown.map((t) => (
            <button
              key={t}
              role="tab"
              data-inspector-tab={t}
              ref={t === "files" ? filesTab : undefined}
              tabIndex={tab === t ? 0 : -1}
              aria-selected={tab === t}
              aria-controls={panelId}
              onClick={() => setTab(t)}
            >
              {t.charAt(0).toUpperCase() + t.slice(1)}
            </button>
          ))}
        </div>
      )}
      <div
        role={phone ? "region" : "tabpanel"}
        id={panelId}
        aria-label={tab.charAt(0).toUpperCase() + tab.slice(1)}
        className="inspector-panel"
      >
        {!phone && !screenTab && tab === "files" && (readOnly || gitNote) && (
          <div className="inspector-note inspector-git-note">
            {/* A folder outside the project says why its actions are gone,
                politely, with its host up or down. */}
            {readOnly && <output className="block">{readOnly}</output>}
            {gitNote && <p role={readOnly ? "status" : "alert"}>{changesError}</p>}
            {gitNote && gitClient && (
              <Button size="sm" onClick={() => void probeRepository()}>
                Retry Git status
              </Button>
            )}
          </div>
        )}
        {state.notice && <output className="inspector-note">{state.notice}</output>}
        {tab === "ports" ? (
          visible && <ProjectPorts shell={shell} tree={portsTree ?? tree} scan={portScan} />
        ) : tab === "changes" && gitClient ? (
          visible && (
            <ChangesPanel
              checkoutContext={JSON.stringify([tree.project.host, tree.context])}
              projectRoot={tree.project.path}
              openPath={openDoc?.path}
              openOnTap={!!phone}
              reveal={(value) => void revealTree(value)}
              key={repoRoot}
              onVerified={verified}
              onUnavailable={unavailable}
              git={gitClient}
              project={tree.project.id}
              toast={(message) => shell.toast(message)}
              open={(file, scope, editorPath) => {
                if (shell.workspace.openDiff(tree.project, file, scope, editorPath))
                  phone?.showDiff();
              }}
            />
          )
        ) : tab === "changes" ? (
          <div className="inspector-note inspector-scroll">
            <Button size="sm" busy={state.git === "loading"} onClick={() => void tree.git()}>
              Refresh Git status
            </Button>
            {state.git !== "ready" ? (
              <p>{state.gitReason}</p>
            ) : state.changes.length === 0 ? (
              <p>No proven raw-byte changes. {state.skipped} working files not inspected.</p>
            ) : (
              <ul>
                {state.changes.map((c) => (
                  <li key={c.path}>
                    <button
                      onClick={() =>
                        c.status === "??"
                          ? openFile(c.path)
                          : setPreview({ path: c.path, diff: true })
                      }
                    >
                      {c.status} {display(c.path)}
                    </button>
                    <button onClick={() => void revealTree(c.path)}>Reveal in tree</button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        ) : (
          <>
            <div
              className="inspector-tools"
              {...(!readOnly && {
                onDragOver: fileActions.dragOver,
                onDrop: (e: React.DragEvent) => fileActions.drop(e, base),
              })}
            >
              {(mobile || filterOpen) && (
                <TextInput
                  className="inspector-search"
                  ref={filterField}
                  aria-label={`Filter files in ${tree.project.name}`}
                  aria-keyshortcuts="ArrowDown"
                  placeholder="Filter files"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Escape" && (query || !mobile)) {
                      e.preventDefault();
                      e.stopPropagation();
                      if (query) setQuery("");
                      else {
                        setFilterOpen(false);
                        filterButton.current?.focus();
                      }
                    } else if (e.key === "ArrowDown" && !e.nativeEvent.isComposing) {
                      // Down from the filter goes to the first match, or the focused row.
                      const needle = query.toLowerCase();
                      const index = rows.findIndex((row) =>
                        needle
                          ? row.entry.name.toLowerCase().includes(needle)
                          : row.path === tabFocusPath,
                      );
                      if (!rootOpen || (!needle && !tabFocusPath)) {
                        e.preventDefault();
                        focus(-1);
                      } else if (index >= 0) {
                        e.preventDefault();
                        focus(index);
                      }
                    }
                  }}
                />
              )}
              <span className="inspector-tool-row" role="toolbar" aria-label="File tree actions">
                {!mobile && (
                  <IconButton
                    size="sm"
                    ref={filterButton}
                    label="Filter files"
                    aria-expanded={filterOpen}
                    icon={<Search />}
                    onClick={toggleFilter}
                  />
                )}
                {(base || onProjectRoot) && (
                  <IconButton
                    size="sm"
                    label="Project root"
                    data-tip="Show the project from its root"
                    icon={<ArrowUp />}
                    onClick={() => {
                      if (onProjectRoot) onProjectRoot();
                      else holdRoot();
                      // The button goes away with the shell's folder: focus the root row.
                      requestAnimationFrame(() => rootRow.current?.focus());
                    }}
                  />
                )}
                <IconButton
                  size="sm"
                  label="Refresh"
                  className="inspector-refresh"
                  data-tip="Refresh listing"
                  icon={<Refresh />}
                  onClick={refreshListing}
                />
                {gitMissing && gitClient && (
                  <IconButton
                    size="sm"
                    label="Git isn't installed on this host. Check again"
                    className="inspector-no-git"
                    data-tip="Git isn't installed here. Click to check again."
                    icon={<GitBranch />}
                    onClick={() => void probeRepository()}
                  />
                )}
                {rootOpen || !mobile ? (
                  <IconButton
                    size="sm"
                    label="Collapse all folders"
                    data-tip="Collapse all"
                    icon={<CollapseAll />}
                    onClick={() => {
                      tree.collapse();
                      setRootOpen(false);
                    }}
                  />
                ) : (
                  <IconButton
                    size="sm"
                    label="Expand all folders"
                    data-tip="Expand all"
                    icon={<ExpandAll />}
                    onClick={expandAll}
                  />
                )}
                {mobile && (
                  <>
                    {" "}
                    <IconButton
                      size="sm"
                      label={hidden ? "Hide hidden files" : "Show hidden files"}
                      pressed={hidden}
                      icon={hidden ? <Eye /> : <EyeOff />}
                      onClick={() => setHidden(!hidden)}
                    />
                    <IconButton
                      size="sm"
                      label="Locate opened file"
                      data-tip="Locate opened file"
                      icon={<Reveal />}
                      disabled={!openPath}
                      reason="No file is open"
                      onClick={() => openPath && void revealTree(openPath)}
                    />
                  </>
                )}
                <IconButton
                  size="sm"
                  label="Project folder actions"
                  data-tip="Folder actions"
                  aria-haspopup="menu"
                  aria-expanded={folderMenuOpen}
                  aria-controls={folderMenuOpen ? `${panelId}-folder-menu` : undefined}
                  icon={<More />}
                  onClick={(e) => {
                    const rect = e.currentTarget.getBoundingClientRect();
                    setMenu(
                      folderMenuOpen
                        ? undefined
                        : { x: rect.left, y: rect.bottom, opener: e.currentTarget },
                    );
                  }}
                />
              </span>
              <output className="sr-only">{listingStatus}</output>
            </div>
            {state.expansion === "running" && (
              <output className="inspector-note">Expanding folders…</output>
            )}
            {state.expansion === "partial" && (
              <div className="inspector-note">
                <output>Some folders remain closed.</output>{" "}
                <Button size="sm" onClick={expandAll}>
                  Continue expanding
                </Button>
              </div>
            )}
            {root?.offline && !hostDown && (
              // The status above announces it; this line shows it.
              <p className="inspector-note" aria-hidden="true">
                Offline; showing the last listing.
              </p>
            )}
            {limited && (
              <output className="inspector-note">
                Filter checked the first {CANDIDATE_LIMIT.toLocaleString("en-US")} listed names.
                Type more to narrow it.
              </output>
            )}
            {fileActions.editAnchor &&
              fileActions.editAnchor !== base &&
              !rows.slice(start, end).some((row) => row.path === fileActions.editAnchor) &&
              fileActions.editor}
            {fileActions.confirmation}
            {errors.length > 0 && (
              <section className="inspector-errors" aria-label="Folder errors">
                {errors.map(([failedPath, folder]) => (
                  <div key={failedPath} className="inspector-error">
                    <strong>{failedPath ? display(failedPath) : host}</strong>
                    {folder.offline ? (
                      <>
                        <p>
                          {folder.entries.length > 0 || (folder.more ?? 0) > 0
                            ? "Not connected. The files shown are from the last listing."
                            : "Not connected."}
                        </p>
                        {offlineCause(folder.error ?? "") && (
                          <p className="inspector-error-detail">
                            {offlineCause(folder.error ?? "")}
                          </p>
                        )}
                      </>
                    ) : (
                      <p>{folder.error}</p>
                    )}
                    {folder.offline && tree.project.host ? (
                      <Button
                        size="sm"
                        busy={connecting}
                        onClick={() => void reconnect(failedPath)}
                      >
                        Reconnect
                      </Button>
                    ) : (
                      <Button
                        size="sm"
                        onClick={() =>
                          void (failedPath && failedPath !== base
                            ? tree.toggle(failedPath)
                            : tree.relist(base))
                        }
                      >
                        Retry
                      </Button>
                    )}
                  </div>
                ))}
              </section>
            )}
            <div
              ref={list}
              role="tree"
              aria-label={`Files in ${tree.project.name}`}
              className="inspector-tree"
              onScroll={syncScroll}
            >
              <button
                ref={rootRow}
                type="button"
                role="treeitem"
                aria-level={1}
                aria-selected={tabFocusPath === ""}
                tabIndex={tabFocusPath === "" ? 0 : -1}
                className="inspector-root"
                style={{ height: rowHeight, minHeight: rowHeight }}
                aria-expanded={rootOpen}
                aria-controls={`${panelId}-entries`}
                title={`${host}: ${displayPath(shownPath)}`}
                onFocus={() => setSelected("")}
                onClick={() => setRootOpen(!rootOpen)}
                onKeyDown={(e) => {
                  switch (e.key) {
                    case "ArrowLeft":
                      setRootOpen(false);
                      break;
                    case "ArrowRight":
                      if (!rootOpen) setRootOpen(true);
                      else focus(0);
                      break;
                    case "ArrowDown":
                      if (rootOpen) focus(0);
                      break;
                    case "End":
                      if (rootOpen) focus(rows.length - 1);
                      break;
                    case "Home":
                    case "ArrowUp":
                      break;
                    default:
                      return;
                  }
                  e.preventDefault();
                }}
              >
                <ChevronRight aria-hidden className={rootOpen ? "open" : undefined} />
                <Folder aria-hidden />
                <span className="inspector-root-name">
                  {base ? base.slice(base.lastIndexOf("/") + 1) : tree.project.name}
                </span>
                <span className="inspector-root-path">{displayPath(shownPath)}</span>
              </button>
              {rootOpen && fileActions.editAnchor === base && fileActions.editor}
              {rootOpen && !rows.length && root?.state === "ready" && (
                <p className="inspector-note">
                  {query ? "No listed file matches." : "Empty folder."}
                </p>
              )}
              {rootOpen && !rows.length && root?.state === "loading" && (
                <p className="inspector-note">Listing…</p>
              )}
              <div
                ref={entries}
                id={`${panelId}-entries`}
                hidden={!rootOpen}
                style={{
                  height: virtual ? rows.length * rowHeight : undefined,
                  position: "relative",
                }}
              >
                {rows.slice(start, end).map((row, offset) => (
                  <div
                    key={row.path}
                    role="treeitem"
                    aria-level={row.depth + 2}
                    aria-expanded={row.entry.kind === "dir" ? row.open : undefined}
                    aria-selected={focusPath === row.path}
                    tabIndex={tabFocusPath === row.path ? 0 : -1}
                    data-file-path={row.path}
                    aria-label={rowLabel(row)}
                    className={[
                      "inspector-row",
                      openPath === row.path && "is-open",
                      row.entry.kind !== "dir" &&
                        openPath !== row.path &&
                        tabbed.has(row.path) &&
                        "is-tabbed",
                      row.entry.name.startsWith(".") && "hidden-file",
                      isIgnored(ignoredPaths, row.path) && "vcs-ignored",
                    ]
                      .filter(Boolean)
                      .join(" ")}
                    title={rowTip(row.entry, tree.project.host !== null)}
                    style={{
                      height: rowHeight,
                      paddingLeft: indent(row.depth + 1),
                      ...(virtual
                        ? { position: "absolute", top: (start + offset) * rowHeight, width: "100%" }
                        : {}),
                    }}
                    draggable={!readOnly && fileActions.editAnchor !== row.path}
                    onDragStart={(e) => fileActions.dragStart(e, row)}
                    onDragEnd={fileActions.dragEnd}
                    onDragOver={
                      row.entry.kind === "dir" && !readOnly ? fileActions.dragOver : undefined
                    }
                    onDrop={
                      row.entry.kind === "dir" && !readOnly
                        ? (e) => fileActions.drop(e, row.path)
                        : undefined
                    }
                    onClick={(event) => {
                      if (event.detail === 2) open(row, "keep");
                      else if (preferences.doubleClick && row.entry.kind !== "dir")
                        setSelected(row.path);
                      else open(row, event.detail === 1 ? "preview" : undefined);
                    }}
                    onFocus={() => setSelected(row.path)}
                    onKeyDown={(e) => key(e, start + offset)}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      setSelected(row.path);
                      setMenu({ row, x: e.clientX, y: e.clientY, opener: e.currentTarget });
                    }}
                  >
                    {Array.from({ length: row.depth + 1 }, (_, i) => (
                      <span key={i} className="inspector-guide" style={{ left: indent(i) + 7 }} />
                    ))}
                    <span className="inspector-chevron">
                      {row.entry.kind === "dir" && (
                        <ChevronRight
                          style={{ transform: row.open ? "rotate(90deg)" : undefined }}
                        />
                      )}
                    </span>
                    {row.entry.kind === "noAccess" ||
                    (state.folders.get(row.path)?.state === "failed" &&
                      !state.folders.get(row.path)?.offline) ? (
                      <Locked aria-label="Permission denied" />
                    ) : row.entry.kind === "dir" ? (
                      row.open ? (
                        <FolderOpen className="inspector-folder" />
                      ) : (
                        <Folder className="inspector-folder" />
                      )
                    ) : (
                      <FileIcon name={row.entry.name} />
                    )}
                    {fileActions.editAnchor === row.path ? (
                      fileActions.editor
                    ) : (
                      <span
                        className={
                          rowStatus(row) ? `inspector-name vcs-${rowStatus(row)}` : "inspector-name"
                        }
                      >
                        {row.entry.name}
                        {row.entry.kind === "link" ? " ↗" : ""}
                      </span>
                    )}
                    {row.emptyLabel && <span>{row.emptyLabel}</span>}
                    {state.folders.get(parentOf(row.path))?.offline && (
                      <span aria-label="Cached offline listing">Cached</span>
                    )}
                    {openDoc?.dirty && openDoc.path === row.path && (
                      <span
                        className="inspector-unsaved"
                        aria-label="Unsaved changes"
                        data-tip="Unsaved changes"
                      />
                    )}
                    {state.folders.get(row.path)?.state === "loading" && <span>Loading…</span>}
                    <button
                      tabIndex={-1}
                      aria-label={`Actions for ${row.entry.name}`}
                      onClick={(e) => {
                        e.stopPropagation();
                        const r = e.currentTarget.getBoundingClientRect();
                        setMenu({ row, x: r.left, y: r.bottom, opener: e.currentTarget });
                      }}
                    >
                      <More />
                    </button>
                  </div>
                ))}
              </div>
            </div>
            {truncated && (
              <p className="inspector-note">
                Only the first 5,000 entries per folder are listed. Filter searches listed files.
              </p>
            )}
          </>
        )}
      </div>
      {menu && (
        <Menu
          label={menu.row ? `Actions for ${menu.row.entry.name}` : "Project folder actions"}
          x={menu.x}
          y={menu.y}
          id={`${panelId}-folder-menu`}
          items={
            menu.row
              ? actions(menu.row)
              : [
                  ...(!mobile
                    ? [
                        {
                          label: "Expand all",
                          icon: <ExpandAll />,
                          ...(state.expansion === "running"
                            ? { reason: "Expansion in progress" }
                            : root?.state !== "ready"
                              ? { reason: "The project folder has not been listed" }
                              : { run: expandAll }),
                        },
                        {
                          label: hidden ? "Hide hidden files" : "Show hidden files",
                          icon: hidden ? <Eye /> : <EyeOff />,
                          run: () => setHidden(!hidden),
                        },
                        {
                          label: "Locate opened file",
                          icon: <Reveal />,
                          ...(openPath
                            ? { run: () => void revealTree(openPath) }
                            : { reason: "No file is open" }),
                        },
                        "sep" as const,
                      ]
                    : []),
                  // The folder shown: the shell's, or the project's root.
                  ...(readOnly ? [] : [...fileActions.actions(base), "sep" as const]),
                  {
                    label: "Copy absolute path",
                    icon: <Copy />,
                    run: () => {
                      void shell.terminalTools.writeClipboardText(shownPath).catch(notify);
                    },
                  },
                  ...(!mobile
                    ? [
                        {
                          label: "Open in VS Code",
                          icon: <BrandMark mark={vsCodeMark} />,
                          reason:
                            tree.project.host === null
                              ? "No launcher in this build"
                              : "Remote launch unavailable",
                        },
                      ]
                    : []),
                ]
          }
          opener={menu.opener}
          onClose={(refocus) => {
            if (refocus) menu.opener.focus();
            setMenu(undefined);
          }}
        />
      )}
      {preview && visible && (
        <Preview
          tree={tree}
          path={preview.path}
          diff={preview.diff}
          key={JSON.stringify([preview.path, preview.diff])}
          onClose={() => setPreview(undefined)}
          {...(editor ? { onEdit: () => openFile(preview.path, "edit") } : {})}
          onReveal={() => {
            setPreview(undefined);
            void revealTree(preview.path);
          }}
        />
      )}
    </>
  );
}

/** Bytes are written to a read-only DOM document; React holds only path and metadata. */
function Preview({
  tree,
  path,
  diff,
  onClose,
  onEdit,
  onReveal,
}: {
  tree: ProjectTree;
  path: string;
  diff: boolean;
  onClose: () => void;
  onEdit?: () => void;
  onReveal: () => void;
}) {
  const doc = useRef<HTMLTextAreaElement>(null);
  const [status, setStatus] = useState("Loading…");
  const editable = onEdit !== undefined;
  useEffect(() => {
    let active = true;
    const document = doc.current;
    const load = async () => {
      try {
        const scope = { host: tree.project.host, root: tree.project.path, context: tree.context };
        let bytes: Uint8Array;
        if (diff) {
          const change = tree.getSnapshot().changes.find((c) => c.path === path);
          bytes = await tree.client.diff(tree.project.id, path, change?.status[1] === " ");
        } else {
          const file = await tree.client.read(tree.project.id, path, scope);
          if (!active) return;
          if (file.kind === "image" || file.kind === "pdf") {
            const format = file.kind === "pdf" ? "PDF" : "Image";
            setStatus(
              editable
                ? `${format} file. Open it in the editor to preview.`
                : `${format} file. It cannot be previewed here.`,
            );
            return;
          }
          if (file.kind === "metadataOnly") {
            if (active) setStatus(`Metadata only: ${file.reason}.`);
            return;
          }
          if (file.kind === "readOnlyRange") {
            const range = await tree.client.readRange(tree.project.id, path, 0, 1024 * 1024, scope);
            if (active && document) {
              if (
                range.bom !== file.bom ||
                range.entry.size !== file.entry.size ||
                range.entry.modified !== file.entry.modified
              )
                throw new Error("The file changed. Reopen it to continue reading.");
              // A range may end midway through a character. Only a malformed
              // sequence within the range confirms the BOM-less fallback.
              const decoder = new TextDecoder(file.encoding, { fatal: file.encodingProvisional });
              try {
                document.value = decoder.decode(range.bytes, { stream: !range.eof });
              } catch (error) {
                if (!file.encodingProvisional) throw error;
                document.value = new TextDecoder("windows-1252").decode(range.bytes);
              }
              setStatus(`Read-only first ${range.length ?? 0} bytes of ${file.entry.size ?? 0}.`);
            }
            return;
          }
          bytes = file.bytes;
        }
        if (active && document) {
          document.value = new TextDecoder().decode(bytes);
          setStatus(diff ? "Read-only snapshot comparison (changed span)" : "Read-only preview");
        }
      } catch (error) {
        if (active)
          setStatus(error instanceof Error ? error.message : "The file could not be read.");
      }
    };
    void load();
    return () => {
      active = false;
      if (document) document.value = "";
    };
  }, [tree, path, diff, editable]);
  return (
    <section
      className="inspector-preview"
      aria-label={`${diff ? "Diff" : "Preview"} ${display(path)}`}
    >
      <header>
        <strong>{display(path)}</strong>
        {onEdit && (
          <Button size="sm" onClick={onEdit}>
            Open in editor
          </Button>
        )}
        <Button size="sm" onClick={onReveal}>
          Reveal in tree
        </Button>
        <Button size="sm" onClick={onClose}>
          Close preview
        </Button>
      </header>
      <output>{status}</output>
      <textarea ref={doc} readOnly spellCheck={false} aria-label="Read-only file contents" />
    </section>
  );
}

function display(text: string): string {
  return text.replace(/[\p{Cc}\p{Cf}]/gu, "");
}

/** The tree menu's actions for a file or folder of a project on a saved host. */
function hostFileActions(
  row: Row,
  host: string,
  act: {
    download: ((file: string) => Promise<void>) | undefined;
    viewInTerminal: (file: string) => Promise<void>;
    openSftp: ((host: string) => void) | undefined;
    notify: (error: unknown) => void;
  },
): MenuEntry[] {
  const folder = row.entry.kind === "dir";
  const { download } = act;
  return [
    "sep",
    {
      label: "Download",
      ...(folder
        ? { reason: "Download a folder from Host tools, SFTP." }
        : download
          ? { run: () => void download(row.path).catch(act.notify) }
          : { reason: "Downloads are not available for this project." }),
    },
    {
      label: "Open in terminal",
      ...(folder
        ? { reason: "Open a file to read it in a terminal." }
        : { run: () => void act.viewInTerminal(row.path).catch(act.notify) }),
    },
    {
      label: "Open in SFTP",
      ...(act.openSftp
        ? { run: () => act.openSftp?.(host) }
        : { reason: "SFTP is not available here." }),
    },
  ];
}
