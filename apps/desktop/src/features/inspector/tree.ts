// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { FsEntryView } from "@/ipc/project-files.ts";
import type { Change } from "@/ipc/inspector.ts";

export interface Folder {
  readonly entries: readonly FsEntryView[];
  readonly state: "loading" | "ready" | "failed" | "stale";
  readonly error?: string;
  readonly offline?: boolean;
  readonly more?: number;
}
export const traversable = (folder: Folder | undefined): boolean =>
  folder?.state === "ready" || !!folder?.offline;

/**
 * The error cards above the tree: one for each failed folder on screen, the
 * folder the tree starts at (`base`) first, then the `shown` rows.
 *
 * Any folder that failed offline means the host is down, whichever one it
 * was and whether or not it is on screen. A `base` that still shows its last
 * listing from before an outage needs Reconnect too, even once another folder
 * has been listed. Unless `base` shows a current listing (or is listing), or
 * a card on screen already offers Reconnect, `base` gets the card: offline,
 * so it offers Reconnect, with the project root's cause if that failed
 * offline, else another offline folder's, else its own. It replaces a Retry
 * card for `base`.
 *
 * The host being down is one cause, so it shows once: only the first card
 * that offers Reconnect stays. Other cards stay as they are.
 */
export function folderCards(
  folders: ReadonlyMap<string, Folder>,
  base: string,
  shown: readonly string[],
): (readonly [string, Folder])[] {
  const failed = [...folders].filter(([, folder]) => folder.state === "failed");
  const start = folders.get(base);
  if (failed.length === 0 && !start?.offline) return [];
  const cards = oneOffline(
    [base, ...shown].flatMap((path) => {
      const folder = folders.get(path);
      return folder?.state === "failed" ? [[path, folder] as const] : [];
    }),
  );
  const down = failed.filter(([, folder]) => folder.offline);
  if (
    (down.length === 0 && !start?.offline) ||
    start?.state === "ready" ||
    start?.state === "loading" ||
    cards.some(([, folder]) => folder.offline)
  )
    return cards;
  const projectRoot = folders.get("");
  const cause =
    projectRoot?.state === "failed" && projectRoot.offline
      ? projectRoot.error
      : (down.find(([, folder]) => folder.error !== undefined)?.[1].error ?? start?.error);
  const card: Folder = {
    entries: start?.entries ?? [],
    more: start?.more ?? 0,
    state: "failed",
    offline: true,
    ...(cause === undefined ? {} : { error: cause }),
  };
  return oneOffline([[base, card] as const, ...cards.filter(([path]) => path !== base)]);
}

/** `cards` with only the first offline card of them. */
function oneOffline(cards: readonly (readonly [string, Folder])[]): (readonly [string, Folder])[] {
  let offline = false;
  return cards.filter(([, folder]) => {
    if (!folder.offline) return true;
    if (offline) return false;
    offline = true;
    return true;
  });
}

export interface Row {
  readonly path: string;
  readonly entry: FsEntryView;
  readonly depth: number;
  readonly open: boolean;
  readonly emptyLabel?: "Empty folder" | "No listed children match";
  readonly count: number;
  readonly mark?: string;
}
export const join = (parent: string, name: string): string => (parent ? `${parent}/${name}` : name);
export const parentOf = (path: string): string => path.slice(0, Math.max(0, path.lastIndexOf("/")));

/** Files use raw names as keys; sanitized display names are never used as paths. */
export function sorted(entries: readonly FsEntryView[]): FsEntryView[] {
  return entries.toSorted(
    (a, b) =>
      Number(b.kind === "dir") - Number(a.kind === "dir") ||
      a.name.toLowerCase().localeCompare(b.name.toLowerCase()) ||
      a.rawName.localeCompare(b.rawName),
  );
}

interface Candidate {
  readonly name: string;
  readonly hidden: boolean;
  readonly entry: FsEntryView;
  readonly ordinal: number;
}
/** Index of one listing; immutable because it is keyed by that listing's `entries` array. */
interface FolderIndex {
  readonly names: readonly Candidate[];
  readonly visibleEntries: readonly FsEntryView[];
  /** Postings of entries whose raw name does not start with a dot. */
  readonly grams: ReadonlyMap<Gram, readonly number[]>;
  /** Postings of dot-prefixed entries; only consulted when hidden files are shown. */
  readonly hiddenGrams: ReadonlyMap<Gram, readonly number[]>;
  readonly dirs: ReadonlyMap<string, number>;
}
interface IndexedFolder {
  readonly hidden: boolean;
  readonly index: FolderIndex;
}
type Gram = number | string;
type FolderSets = Map<Gram, Set<string>>;
export interface TreeIndex {
  readonly marks: ReadonlyMap<string, string>;
  readonly counts: ReadonlyMap<string, number>;
  readonly folders: ReadonlyMap<string, IndexedFolder>;
  /** gram -> folders with a visible entry containing it (folder itself not hidden). Owned by the tree. */
  readonly visible: FolderSets;
  /** gram -> folders with a hidden entry, or hidden folders with any entry, containing it. */
  readonly rest: FolderSets;
  /** The folder the tree starts at: it is indexed like the root, links and all. */
  readonly start: string;
}
interface Composed {
  readonly folders: Map<string, IndexedFolder>;
  readonly visible: FolderSets;
  readonly rest: FolderSets;
}
const GRAM_MAX = 4;
/** Work done by the most recent queries; tests reset and read it. */
export const queryWork = { folders: 0 };
const gitIndices = new WeakMap<readonly Change[], Pick<TreeIndex, "marks" | "counts">>();
const composedFolders = new WeakMap<ReadonlyMap<string, Folder>, Map<string, Composed>>();
const folderIndices = new WeakMap<readonly FsEntryView[], FolderIndex>();
const queryIndices = new WeakMap<TreeIndex["folders"], Map<string, Matched>>();

/** Pack up to four ASCII characters into 29 bits, with a leading 1 to distinguish lengths. */
function gramAt(name: string, start: number, length: number): Gram {
  let key = 1;
  for (let i = start; i < start + length; i++) {
    const code = name.charCodeAt(i);
    if (code >= 128) return name.slice(start, start + length);
    key = key * 128 + code;
  }
  return key;
}

function addGrams(grams: Map<Gram, number[]>, name: string, ordinal: number): void {
  for (let length = 1; length <= GRAM_MAX; length++)
    for (let start = 0; start + length <= name.length; start++) {
      const gram = gramAt(name, start, length);
      let postings = grams.get(gram);
      if (!postings) {
        postings = [];
        grams.set(gram, postings);
      }
      if (postings[postings.length - 1] !== ordinal) postings.push(ordinal);
    }
}

function indexFolder(entries: readonly FsEntryView[]): FolderIndex {
  let index = folderIndices.get(entries);
  if (index) return index;
  const names: Candidate[] = [];
  const visibleEntries: FsEntryView[] = [];
  const grams = new Map<Gram, number[]>();
  const hiddenGrams = new Map<Gram, number[]>();
  const dirs = new Map<string, number>();
  for (const [ordinal, entry] of entries.entries()) {
    const raw = entry.rawName;
    const name = entry.name.toLowerCase();
    const hidden = raw.startsWith(".");
    if (!hidden) visibleEntries.push(entry);
    names.push({ name, entry, ordinal, hidden });
    if (entry.kind === "dir") dirs.set(raw, ordinal);
    addGrams(hidden ? hiddenGrams : grams, name, ordinal);
  }
  index = { names, visibleEntries, grams, hiddenGrams, dirs };
  folderIndices.set(entries, index);
  return index;
}

/** Adds (or removes) one folder's grams in the tree-owned inverted maps. */
function updateSets(
  composed: Pick<Composed, "visible" | "rest">,
  path: string,
  folder: IndexedFolder,
  add: boolean,
): void {
  const place = (sets: FolderSets, grams: ReadonlyMap<Gram, unknown>) => {
    for (const gram of grams.keys()) {
      let set = sets.get(gram);
      if (add) {
        if (!set) {
          set = new Set();
          sets.set(gram, set);
        }
        set.add(path);
      } else if (set) {
        set.delete(path);
        if (set.size === 0) sets.delete(gram);
      }
    }
  };
  place(folder.hidden ? composed.rest : composed.visible, folder.index.grams);
  place(composed.rest, folder.index.hiddenGrams);
}

/**
 * Built only when listings or Git metadata change; a new listing indexes only its own folder.
 * When `previous` is given, its gram->folder maps are updated in place for the folders whose
 * listing changed (O(#folders) per listing, never per query); the tree discards old snapshots.
 */
export function createTreeIndex(
  folders: ReadonlyMap<string, Folder>,
  changes: readonly Change[],
  previous?: TreeIndex,
  /**
   * The folder the tree starts at. It counts as a root: its parents need not
   * list it as a directory (it may be a link, or newer than their listing),
   * and dot names are hidden below it, not above.
   */
  start = "",
): TreeIndex {
  let git = gitIndices.get(changes);
  if (!git) {
    const marks = new Map<string, string>();
    const counts = new Map<string, number>();
    for (const c of changes) {
      marks.set(c.path, c.status.trim());
      let parent = parentOf(c.path);
      while (parent) {
        counts.set(parent, (counts.get(parent) ?? 0) + 1);
        parent = parentOf(parent);
      }
    }
    git = { marks, counts };
    gitIndices.set(changes, git);
  }
  let byStart = composedFolders.get(folders);
  if (!byStart) {
    byStart = new Map();
    composedFolders.set(folders, byStart);
  }
  let composed = byStart.get(start);
  if (!composed) {
    const reuse =
      previous?.start === start
        ? {
            folders: new Map(previous.folders),
            visible: previous.visible,
            rest: previous.rest,
          }
        : { folders: new Map<string, IndexedFolder>(), visible: new Map(), rest: new Map() };
    const eligible = new Map<string, boolean>();
    const canTraverse = (path: string): boolean => {
      const known = eligible.get(path);
      if (known !== undefined) return known;
      const folder = folders.get(path);
      const parent = parentOf(path);
      const valid =
        traversable(folder) &&
        (!path ||
          path === start ||
          (canTraverse(parent) &&
            !!folders.get(parent) &&
            indexFolder(folders.get(parent)!.entries).dirs.has(
              path.slice(parent ? parent.length + 1 : 0),
            )));
      eligible.set(path, valid);
      return valid;
    };
    for (const [path, old] of reuse.folders)
      if (!canTraverse(path)) {
        updateSets(reuse, path, old, false);
        reuse.folders.delete(path);
      }
    for (const [path, folder] of folders) {
      if (!canTraverse(path)) continue;
      const index = indexFolder(folder.entries);
      const old = reuse.folders.get(path);
      if (old?.index === index) continue;
      if (old) updateSets(reuse, path, old, false);
      const below = start && path.startsWith(`${start}/`) ? path.slice(start.length + 1) : path;
      const next = {
        hidden: path !== start && below.split("/").some((part) => part.startsWith(".")),
        index,
      };
      reuse.folders.set(path, next);
      updateSets(reuse, path, next, true);
    }
    composed = reuse;
    byStart.set(start, composed);
  }
  return { ...git, ...composed, start };
}

/** Most names one query may examine across all folders; beyond it the filter is "limited". */
export const CANDIDATE_LIMIT = 20_000;
interface Matched {
  readonly children: ReadonlyMap<string, readonly Candidate[]>;
  readonly limited: boolean;
}
const size = (pair: readonly (ReadonlySet<string> | undefined)[]) =>
  (pair[0]?.size ?? 0) + (pair[1]?.size ?? 0);
function match(index: TreeIndex, q: string, hidden: boolean): Matched {
  let queries = queryIndices.get(index.folders);
  if (!queries) {
    queries = new Map();
    queryIndices.set(index.folders, queries);
  }
  const key = JSON.stringify([q, hidden]);
  const cached = queries.get(key);
  if (cached) return cached;
  const length = Math.min(q.length, GRAM_MAX);
  const matched = new Map<string, Candidate>();
  let examined = 0;
  let limited = false;
  const add = (parent: string, candidate: Candidate) => {
    matched.set(join(parent, candidate.entry.rawName), candidate);
    // Ancestors are directories listed by their own parent folder.
    let ancestor = parent;
    while (ancestor && !matched.has(ancestor)) {
      const up = parentOf(ancestor);
      const ordinal = index.folders.get(up)?.index.dirs.get(ancestor.slice(up ? up.length + 1 : 0));
      const entry = ordinal === undefined ? undefined : index.folders.get(up)?.index.names[ordinal];
      if (entry) matched.set(ancestor, entry);
      ancestor = up;
    }
  };
  const grams = new Set<Gram>();
  for (let start = 0; start + length <= q.length; start++) grams.add(gramAt(q, start, length));
  // Folder candidates come from the inverted maps; hidden folders/entries are only consulted
  // when hidden files are shown, so they never spend the budget otherwise.
  const lookups = [...grams].map((gram) => [
    index.visible.get(gram),
    hidden ? index.rest.get(gram) : undefined,
  ]);
  let smallest = lookups[0] ?? [];
  let absent = lookups.length === 0;
  for (const pair of lookups) {
    if (size(pair) === 0) absent = true;
    if (size(pair) < size(smallest)) smallest = pair;
  }
  const seen = new Set<string>();
  const sources = (folder: IndexedFolder) =>
    hidden ? [folder.index.grams, folder.index.hiddenGrams] : [folder.index.grams];
  scan: for (const set of absent ? [] : smallest) {
    for (const parent of set ?? []) {
      if (seen.has(parent)) continue;
      seen.add(parent);
      if (examined >= CANDIDATE_LIMIT) {
        limited = true;
        break scan;
      }
      examined++;
      queryWork.folders++;
      const folder = index.folders.get(parent);
      if (!folder) continue;
      for (const source of sources(folder)) {
        let candidates: readonly number[] | undefined;
        for (const gram of grams) {
          const postings = source.get(gram);
          if (!postings) {
            candidates = undefined;
            break;
          }
          if (!candidates || postings.length < candidates.length) candidates = postings;
        }
        for (const ordinal of candidates ?? []) {
          if (examined >= CANDIDATE_LIMIT) {
            limited = true;
            break scan;
          }
          examined++;
          const candidate = folder.index.names[ordinal];
          if (
            candidate &&
            (hidden || !(folder.hidden || candidate.hidden)) &&
            candidate.name.includes(q)
          )
            add(parent, candidate);
        }
      }
    }
  }
  const grouped = new Map<string, Candidate[]>();
  for (const [path, candidate] of matched) {
    const parent = parentOf(path);
    let children = grouped.get(parent);
    if (!children) {
      children = [];
      grouped.set(parent, children);
    }
    children.push(candidate);
  }
  const result: Matched = {
    children: new Map(
      [...grouped].map(([parent, children]) => [
        parent,
        children.toSorted((a, b) => a.ordinal - b.ordinal),
      ]),
    ),
    limited,
  };
  if (queries.size >= 16) queries.clear();
  queries.set(key, result);
  return result;
}

/** True when the query hit CANDIDATE_LIMIT before examining every candidate, so results may be partial. */
export function filterLimited(index: TreeIndex, query: string, hidden: boolean): boolean {
  return query ? match(index, query.toLowerCase(), hidden).limited : false;
}

/** Loaded children only. Each query examines a bounded number of indexed candidates. */
export function flatten(
  folders: ReadonlyMap<string, Folder>,
  open: ReadonlySet<string>,
  hidden: boolean,
  query: string,
  source: readonly Change[] | TreeIndex,
  /** The folder the rows start below, relative to the project; "" for its root. */
  start = "",
): Row[] {
  const index = "marks" in source ? source : createTreeIndex(folders, source, undefined, start);
  const q = query.toLowerCase();
  const matches = q ? match(index, q, hidden) : undefined;
  const matchedChildren = matches?.children;
  const rows: Row[] = [];
  const visit = (parent: string, depth: number) => {
    const entries = q
      ? (matchedChildren?.get(parent) ?? []).map((candidate) => candidate.entry)
      : hidden
        ? (folders.get(parent)?.entries ?? [])
        : (index.folders.get(parent)?.index.visibleEntries ?? []);
    for (const entry of entries) {
      const path = join(parent, entry.rawName);
      const folder = folders.get(path);
      const matchingChildren = matchedChildren?.has(path);
      const expanded =
        entry.kind === "dir" &&
        traversable(folder) &&
        (q ? matchingChildren || (open.has(path) && folder?.state === "ready") : open.has(path));
      let emptyLabel: Row["emptyLabel"];
      if (expanded && folder?.state === "ready") {
        if (folder.entries.length === 0) emptyLabel = "Empty folder";
        else if (matches && !matches.limited && !matchingChildren)
          emptyLabel = "No listed children match";
      }
      const mark = index.marks.get(path);
      rows.push({
        path,
        entry,
        depth,
        open: expanded,
        ...(emptyLabel ? { emptyLabel } : {}),
        count: index.counts.get(path) ?? 0,
        ...(mark ? { mark } : {}),
      });
      if (expanded) visit(path, depth + 1);
    }
  };
  visit(start, 0);
  return rows;
}
