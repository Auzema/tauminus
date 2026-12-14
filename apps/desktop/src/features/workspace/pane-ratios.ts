// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ClassRatios, LayoutClass, LayoutClient, TabRatios } from "@/ipc/layout.ts";
import type { PaneTreeSpec, SavedTabSpec } from "@/ipc/workspaces.ts";
import {
  type Direction,
  type LayoutNode,
  type Template,
  flipSplit,
  fromTemplate,
  paneIds,
  splitPane,
} from "./layout.ts";
import type { Tab } from "./workspace.ts";

type Split = Extract<LayoutNode, { kind: "split" }>;
type SavedSplit = Extract<PaneTreeSpec, { kind: "split" }>;
/** A named copy can omit extra windows of the same session. Keep the live
 * split and the child indices that survived until both classes have loaded. */
export type NamedSplits = Map<Split, { tree: SavedSplit; indices: number[] }>;
type KeyedSplit = { node: Split; key: string };
const classes = ["desktop", "phone"] as const;

export type WindowKey = (pane: string) => string | undefined;

// Rebuilding a moved or stacked split assigns fresh split IDs. Its existing
// terminal panes still identify an intervening resize on the same device.
function editKey(device: LayoutClass, node: Split): string {
  return groupKey(device, paneIds(node));
}

function groupKey(device: LayoutClass, panes: string[]): string {
  return JSON.stringify([device, panes.toSorted((a, b) => a.localeCompare(b))]);
}

type Resize = { device: LayoutClass; groups: string[][]; sizes: number[]; fallback: boolean };

// A resize belongs to the groups the user saw. A returning window joins
// its launch's group, even when the host adds it under a new nested split.
// Defer division until we know the actual children of the restored split.
function expandedGroups(groups: string[][], later: Expansion[]) {
  const expanded = groups.map((group) => [...group]);
  for (const { from, to } of later) expanded.find((group) => group.includes(from))?.push(to);
  return expanded;
}

function resizedShares(edit: Resize | undefined, node: Split): number[] | undefined {
  if (!edit || !valid(edit.sizes, { children: edit.groups })) return undefined;
  const children = new Map<string, number>();
  for (const [i, child] of node.children.entries()) {
    for (const id of paneIds(child)) children.set(id, i);
  }
  const shares = node.children.map(() => 0);
  for (const [i, panes] of edit.groups.entries()) {
    const destinations = new Set(panes.map((id) => children.get(id)));
    for (const index of destinations) {
      if (index === undefined) return undefined;
      shares[index] = shares[index]! + edit.sizes[i]! / destinations.size;
    }
  }
  return valid(shares, node) ? shares : undefined;
}

// The host supplies the windows again (ADR 0044). Match their verified keys
// independent of display order. Other panes stay in saved reading order.
async function ranked(paneList: string[], windowKey: WindowKey) {
  const panes = paneList.map((id) => ({ id, key: windowKey(id) ?? "" }));
  panes.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
  const ids = panes.map(({ id }) => id);
  const encoded = new TextEncoder().encode(JSON.stringify(panes.map(({ key }) => key)));
  const digest = await crypto.subtle.digest("SHA-256", encoded);
  const hash = Array.from(new Uint8Array(digest), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
  return { ids, hash };
}

function shapeOf(node: LayoutNode, ids: string[]): unknown {
  return node.kind === "pane"
    ? ids.indexOf(node.id)
    : [node.direction, ...node.children.map((child) => shapeOf(child, ids))];
}

async function projectionOf(tab: Tab, windowKey: WindowKey) {
  const { ids, hash } = await ranked(paneIds(tab.root), windowKey);
  const layout = JSON.stringify([ids.indexOf(tab.focused), shapeOf(tab.root, ids)]);
  return { ids, hash, layout };
}

// A saved arrangement must permute exactly the panes already attached.
// Check this before considering its focus in either Save As or Open.
function arrangement(tree: unknown, ids: string[]) {
  const used = new Set<string>();
  const visit = (value: unknown): Template<string> | undefined => {
    if (typeof value === "number") {
      const id = ids[value];
      if (!id || used.has(id)) return undefined;
      used.add(id);
      return { kind: "pane", spec: id };
    }
    if (!Array.isArray(value) || value.length < 3) return undefined;
    const [direction, ...rest] = value;
    if (direction !== "row" && direction !== "column") return undefined;
    const children: Template<string>[] = [];
    for (const item of rest) {
      const child = visit(item);
      if (!child || (child.kind === "split" && child.direction === direction)) return undefined;
      children.push(child);
    }
    return { kind: "split", direction, children, sizes: children.map(() => 1) };
  };
  const template = visit(tree);
  return template && used.size === ids.length ? { template, panes: [...used] } : undefined;
}

function arranged(
  layout: string,
  ids: string[],
  makeId: () => string,
): { root: LayoutNode; focused: string } | undefined {
  if (layout.length > 256) return undefined;
  let data: unknown;
  try {
    data = JSON.parse(layout);
  } catch {
    return undefined;
  }
  if (!Array.isArray(data) || data.length !== 2 || !Number.isInteger(data[0])) return undefined;
  const focused = ids[data[0]];
  const layoutTree = arrangement(data[1], ids);
  if (!layoutTree || !focused) return undefined;
  const root = fromTemplate(layoutTree.template, (id) => id, makeId);
  return root ? { root, focused } : undefined;
}

function leafCount(tree: PaneTreeSpec): number {
  return tree.kind === "pane" ? 1 : tree.children.reduce((n, child) => n + leafCount(child), 0);
}

// Paths locate a split after hydration (runtime node IDs are remapped). Its
// subtree signature prevents an obsolete override from changing a different shape.
function splits(root: LayoutNode): Map<string, KeyedSplit> {
  const found = new Map<string, KeyedSplit>();
  const visit = (node: LayoutNode, path: string): string => {
    if (node.kind === "pane") return "p";
    const children = node.children.map((child, i) => visit(child, `${path}.${i}`));
    const shape = `${node.direction}(${children.join(",")})`;
    found.set(node.id, { node, key: `${path}:${shape}` });
    return shape;
  };
  visit(root, "root");
  return found;
}

// A Move exchanges slots and a flip changes direction. Both preserve the
// slot sizes, but an unrelated split of the same arity must never inherit
// them. Compare the panes in each child, independent of reading order.
function slots(node: Split): string {
  const groups = node.children.map((child) => JSON.stringify(paneIds(child).toSorted()));
  return JSON.stringify(groups.toSorted());
}

function valid(
  sizes: (number | null)[] | undefined,
  node: { children: readonly unknown[] },
): sizes is number[] {
  return (
    Array.isArray(sizes) &&
    sizes.length === node.children.length &&
    sizes.every((n): n is number => n !== null && Number.isFinite(n) && n > 0 && n <= 100) &&
    Math.abs(sizes.reduce((sum, n) => sum + n, 0) - 100) < 0.001
  );
}

// Both stored overrides and a resize made while waiting for a host follow
// the surviving split. A new window takes half of its session's own share.
function keptSizes(
  previous: Split,
  current: Split,
  sizes: (number | null)[] | undefined,
  expandedPane?: string,
  rearranged = false,
): number[] | undefined {
  if (!valid(sizes, previous)) return undefined;
  if (expandedPane && current.children.length === previous.children.length + 1) {
    const i = previous.children.findIndex((child) => child.id === expandedPane);
    if (i >= 0) {
      const half = sizes[i]! / 2;
      return sizes.toSpliced(i, 1, half, half);
    }
  }
  if (current.children.length !== previous.children.length) return undefined;
  if (rearranged) return sizes;
  return previous.children.every((child, i) =>
    paneIds(child).some((pane) => paneIds(current.children[i]!).includes(pane)),
  )
    ? sizes
    : undefined;
}

// Dropping a duplicate window can leave adjacent rows or columns. Apply the
// class shares before openTemplate folds them into one split, using its exact
// normalization and the same resulting paths for the ratio records.
function namedSizes(tree: PaneTreeSpec, device?: LayoutClass): TabRatios {
  const template = (node: PaneTreeSpec): Template<null> => {
    if (node.kind === "pane") return { kind: "pane", spec: null };
    const sizes = device && (device === "desktop" ? node.desktopSizes : node.phoneSizes);
    return {
      kind: "split",
      direction: node.direction,
      sizes: valid(sizes, node) ? sizes : node.sizes.map((size) => size ?? 1),
      children: node.children.map(template),
    };
  };
  let id = 0;
  const next = () => String(id++);
  const root = fromTemplate(template(tree), next, next);
  const ratios: TabRatios = {};
  if (root) {
    for (const { node, key } of splits(root).values()) ratios[key] = [...node.sizes];
  }
  return ratios;
}

interface ClassState {
  tabs: ClassRatios;
  loaded?: Promise<ClassRatios>;
  queued: Promise<void>;
  pending?: ((tabs: ClassRatios) => void)[];
}

// A named save while another client is opening must finish before that
// client replies. Keep the full projection. Bind edits to a second digest
// of just the panes visible at Save, including a blank for each placeholder.
// Both digests must match on reopen. Only ranks go into the saved keys.
type Expansion = { from: string; to: string; direction: Direction };

function launches(tab: Tab, expansions: Expansion[]) {
  const all = paneIds(tab.root);
  const origins = new Map<string, string>();
  for (const { from, to } of expansions) origins.set(to, origins.get(from) ?? from);
  // The named tree keeps the first occurrence of each session, even if
  // Move put a secondary window ahead of its original attachment.
  const primary = [...new Set(all.map((id) => origins.get(id) ?? id))];
  return { all, origins, primary, expansions };
}

function visiblePanes(
  { all, origins, primary, expansions }: ReturnType<typeof launches>,
  windowKey: WindowKey,
  mask?: number[],
) {
  const hidden = mask ?? primary.flatMap((id, i) => (windowKey(id) ? [] : [i]));
  const pending = new Set(hidden.map((i) => primary[i]));
  // A secondary may now precede its primary. Blanks follow the launch
  // order of the named copy even when the original pane moved behind it.
  const visible = [
    ...primary.filter((id) => pending.has(id)),
    ...all.filter((id) => !pending.has(origins.get(id) ?? id)),
  ];
  return {
    hidden,
    primary,
    projection: ranked(visible, (id) => (pending.has(id) ? undefined : windowKey(id))),
    later: expansions.filter(({ to }) => !visible.includes(to)),
  };
}

// The full projection still gates the restore. Extra ratio keys carry
// [placeholder ranks, chosen rank or [], resized child groups, save order].
// A fifth field holds the visible tree, or 0 for a folded size vector
// that only applies if the original split's groups don't return.
// Their digest covers only the verified windows and blanks visible at Save.
// The store sorts keys, so a later Save As cannot rely on insertion order.
const rank = (v: unknown): v is number =>
  typeof v === "number" && Number.isInteger(v) && v >= 0 && v < 16;
const ranks = (v: unknown): v is number[] => Array.isArray(v) && v.every(rank);

function pendingEdits(ratios: TabRatios) {
  // Apply a save's tree last. It cannot redefine which window an earlier
  // placeholder click meant, even when the store sorts the records by key.
  return Object.entries(ratios)
    .flatMap(([key, sizes]) => {
      const [hash, shape, device, index, extra] = key.split(":");
      if (
        extra !== undefined ||
        !index ||
        !/^(?:[0-9]|1[0-4])$/u.test(index) ||
        !shape?.startsWith("[[") ||
        shape.length > 256 ||
        (device !== "desktop" && device !== "phone")
      )
        return [];
      let data: unknown;
      try {
        data = JSON.parse(shape);
      } catch {
        return [];
      }
      if (!Array.isArray(data) || (data.length !== 4 && data.length !== 5)) return [];
      const [mask, focus, groups, order, tree]: unknown[] = data;
      const fallback =
        tree === 0 && Array.isArray(focus) && Array.isArray(groups) && groups.length > 0;
      if (
        !ranks(mask) ||
        mask.some((i, n) => n > 0 && i <= mask[n - 1]!) ||
        !(rank(focus) || (Array.isArray(focus) && !focus.length)) ||
        !Array.isArray(groups) ||
        (tree !== undefined && !fallback && (!Array.isArray(tree) || groups.length)) ||
        !groups.every(ranks) ||
        groups.some((group) => !group.length) ||
        typeof order !== "number" ||
        !Number.isSafeInteger(order) ||
        order < 1 ||
        !Array.isArray(sizes) ||
        sizes.length < 2 ||
        sizes.length > 16 ||
        !valid(sizes, { children: groups.length ? groups : sizes })
      )
        return [];
      const indices = groups.flat();
      if (new Set(indices).size !== indices.length) return [];
      return [
        {
          key,
          hash,
          device,
          mask,
          focus,
          groups,
          order,
          sizes,
          indices,
          tree,
          fallback,
        } as const,
      ];
    })
    .toSorted((a, b) => a.order - b.order || Number(Boolean(a.tree)) - Number(Boolean(b.tree)));
}

function matchProjection(record: ReturnType<typeof pendingEdits>[number], ids: string[]) {
  if (typeof record.focus === "number" && !ids[record.focus]) return undefined;
  if (!record.indices.every((i) => ids[i])) return undefined;
  const layout = record.tree ? arrangement(record.tree, ids) : undefined;
  if (record.tree && !layout) return undefined;
  return { record, template: layout?.template, panes: layout?.panes, ids };
}

// The mask indexes the launches of the copy that supplied it. Rebase it
// through the live primary IDs before interpreting prior records, both
// for the live attach and for Save As. Only blanks change rank: verified
// windows sort by key after the blanks, regardless of arrival order.
function projectedRatios(waiting: PendingLayout, primary: string[]) {
  const ratios = structuredClone(waiting.sizes);
  const positions = (waiting.launches ?? primary).map((id) => primary.indexOf(id));
  let prior = pendingEdits(ratios);
  // An otherwise valid old record may already use MAX_SAFE_INTEGER. Rank
  // the distinct saves densely before assigning this save its own order.
  const compact = prior.at(-1)?.order === Number.MAX_SAFE_INTEGER;
  if (compact || positions.some((position, i) => position !== i)) {
    const orders = [...new Set(prior.map(({ order }) => order))];
    for (const record of prior) delete ratios[record.key];
    for (const record of prior) {
      if (!record.mask.every((i) => rank(positions[i]))) continue;
      const moved = record.mask.map((i) => positions[i]!);
      const mask = moved.toSorted((a, b) => a - b);
      const translate = (i: number) => (i < moved.length ? mask.indexOf(moved[i]!) : i);
      const tree = (value: unknown): unknown =>
        Array.isArray(value) ? value.map(tree) : rank(value) ? translate(value) : value;
      const fields = record.key.split(":");
      const data: unknown[] = [
        mask,
        typeof record.focus === "number" ? translate(record.focus) : [],
        record.groups.map((group) => group.map(translate)),
        compact ? orders.indexOf(record.order) + 1 : record.order,
      ];
      if (record.tree !== undefined) data.push(record.fallback ? 0 : tree(record.tree));
      fields[1] = JSON.stringify(data);
      ratios[fields.join(":")] = record.sizes;
    }
    prior = pendingEdits(ratios);
  }
  return { ratios, prior };
}

async function captureEdits(
  tab: Tab,
  waiting: PendingLayout,
  windowKey: WindowKey,
  opening: (id: string) => boolean,
) {
  const choice = waiting.choice?.pane;
  const launch =
    waiting.choice?.launch || (choice && !windowKey(choice) && opening(choice))
      ? choice
      : undefined;
  let selected = launch ? undefined : choice;
  const rearranged = waiting.rearranged;
  const edited = new Map(waiting.edited);
  const panes = launches(tab, waiting.expansions);
  const { ratios, prior } = projectedRatios(waiting, panes.primary);
  const { hidden, projection } = visiblePanes(panes, windowKey);
  // A layout command acts on the panes present at that instant. Record
  // it against those launches, even if more windows arrived before Save.
  // Open then expands the same tree in verified order on either device.
  const later = rearranged && panes.expansions.slice(rearranged.expansionCount);
  const command = later?.length
    ? visiblePanes(panes, (id) =>
        later.some(({ from }) => from === id) ? undefined : windowKey(id),
      )
    : undefined;
  const [{ ids, hash }, earlier] = await Promise.all([projection, command?.projection]);
  const order = (prior.at(-1)?.order ?? 0) + 1;
  const layout = [...splits(tab.root).values()];
  const mask = JSON.stringify(hidden);
  const trees = new Map<string, string[]>();
  const matching = prior.filter((old) => {
    if (old.hash !== hash || JSON.stringify(old.mask) !== mask) return false;
    const match = matchProjection(old, ids);
    if (match?.panes) trees.set(old.key, match.panes);
    return !!match;
  });
  let lastChoice = matching.findLast((old) => typeof old.focus === "number");
  // A focus-only record has no groups to resize. Reuse a stored vector to
  // satisfy the native bounds even if the only visible pane is a placeholder.
  const saveChoice = (
    focus: number | [],
    chosenAt: number,
    tree?: unknown,
    scope = { hidden, hash },
  ) => {
    const data: unknown[] = [scope.hidden, focus, [], chosenAt];
    if (tree) data.push(tree);
    const shape = JSON.stringify(data);
    if (shape.length > 256)
      throw new Error(
        "The pending layout is too large. Save again after the sessions finish opening.",
      );
    ratios[`${scope.hash}:${shape}:desktop:0`] = [...Object.values(waiting.sizes)[0]!];
  };
  // A launch means the first window in its last saved order at the time
  // of the click. Resolve it before replacing that tree. If a different
  // set of peers was visible then, Open must verify that projection first.
  const windowAt = (primary: string, at: number) => {
    const index = panes.primary.indexOf(primary);
    for (const old of prior.toReversed()) {
      if (!old.tree || old.order >= at || old.mask.includes(index)) continue;
      if (JSON.stringify(old.mask) !== mask) return undefined;
      const before = trees.get(old.key);
      if (before) return before.find((id) => (panes.origins.get(id) ?? id) === primary);
    }
    return undefined;
  };
  if (launch || (!choice && rearranged && trees.size)) {
    // Pending clicks use one rank among launches, independent of which
    // other sessions have replied. Keep their original activation order.
    const all = visiblePanes(panes, () => undefined);
    const blanks = await all.projection;
    const clicks = prior.filter(
      (old) =>
        old.hash === blanks.hash &&
        JSON.stringify(old.mask) === JSON.stringify(all.hidden) &&
        !old.tree &&
        !old.groups.length &&
        rank(old.focus) &&
        blanks.ids[old.focus],
    );
    const saved = clicks.at(-1);
    if (launch) {
      for (const old of clicks) delete ratios[old.key];
      selected = windowAt(launch, order);
      if (!selected)
        saveChoice(blanks.ids.indexOf(launch), order, undefined, {
          hidden: all.hidden,
          hash: blanks.hash,
        });
    } else if (saved && rank(saved.focus)) {
      const bound = windowAt(blanks.ids[saved.focus]!, saved.order);
      if (bound) {
        delete ratios[saved.key];
        if (!lastChoice || saved.order > lastChoice.order)
          lastChoice = { ...saved, focus: ids.indexOf(bound) };
      }
    }
  }
  if (selected || rearranged) {
    for (const old of matching) {
      if (!old.tree && !old.groups.length) delete ratios[old.key];
    }
    if (selected && (earlier || (!rearranged && !edited.size)))
      saveChoice(ids.indexOf(selected), order);
  }
  for (const device of classes) {
    for (const [i, { node }] of layout.entries()) {
      const edit = edited.get(editKey(device, node));
      if (!edit) continue;
      const groups = edit.groups.map((group) => group.map((id) => ids.indexOf(id)));
      // Replay keeps one resize per device and pane set. A new ordering
      // of its children supersedes the old vector just as a drag does.
      const members = new Set(groups.flat());
      for (const old of matching) {
        if (
          old.device === device &&
          (!edit.fallback || old.fallback) &&
          old.indices.length === members.size &&
          old.indices.every((index) => members.has(index))
        )
          delete ratios[old.key];
      }
      const focus = selected ? ids.indexOf(selected) : [];
      const shape = JSON.stringify(
        edit.fallback ? [hidden, [], groups, order, 0] : [hidden, focus, groups, order],
      );
      ratios[`${hash}:${shape}:${device}:${i}`] = [...edit.sizes];
    }
  }
  if (rearranged) {
    const scope =
      earlier && command ? { ...earlier, hidden: command.hidden } : { ids, hash, hidden };
    // Keep the most recent tree that actually showed each launch. In
    // particular, replacing a collapsed tree cannot erase its earlier Move.
    const previous = prior.filter(
      (old) =>
        old.tree &&
        old.hash === scope.hash &&
        JSON.stringify(old.mask) === JSON.stringify(scope.hidden) &&
        matchProjection(old, scope.ids),
    );
    // A drag after expansion needs both the command that created the
    // split and the last layout that showed its windows. Retire those
    // projections together when the corresponding drag is replaced.
    const needed = new Set<number>();
    for (const edit of prior) {
      if (!edit.groups.length || edit.fallback || !ratios[edit.key]) continue;
      const tree = prior.find((old) => old.order === edit.order && old.tree);
      if (!tree || tree.hash === edit.hash) continue;
      needed.add(tree.order);
      for (const index of tree.mask) {
        if (edit.mask.includes(index)) continue;
        const source = prior.findLast(
          (old) => old.tree && old.order < tree.order && !old.mask.includes(index),
        );
        if (source) needed.add(source.order);
      }
    }
    const replaced = previous.filter((old) => !needed.has(old.order));
    for (const old of replaced) delete ratios[old.key];
    const chosen = replaced.findLast((old) => rank(old.focus));
    if (earlier && !choice && chosen && rank(chosen.focus))
      saveChoice(chosen.focus, chosen.order, undefined, scope);
    saveChoice(
      !earlier && selected ? ids.indexOf(selected) : [],
      order,
      shapeOf(rearranged.root, scope.ids),
      scope,
    );
  }
  // Replacing a resize or tree carrying a choice must neither erase that
  // choice nor promote it past a newer choice from another projection.
  if (!choice && typeof lastChoice?.focus === "number" && !ratios[lastChoice.key])
    saveChoice(lastChoice.focus, lastChoice.order);
  // The native workspace validator discards *all* records above this bound.
  if (Object.keys(ratios).length > 30)
    throw new Error("Too many pending window sizes. Save again after the sessions finish opening.");
  return ratios;
}

async function matchingEdits(tab: Tab, waiting: PendingLayout, windowKey: WindowKey) {
  const panes = launches(tab, waiting.expansions);
  const { prior: records } = projectedRatios(waiting, panes.primary);
  return Promise.all(
    records.map(async (record) => {
      const { projection, later, primary } = visiblePanes(panes, windowKey, record.mask);
      const { ids, hash } = await projection;
      if (hash !== record.hash || !record.mask.every((i) => primary[i])) return undefined;
      const match = matchProjection(record, ids);
      return match && { record, ids, template: match.template, later };
    }),
  );
}

function expansionGroups(later: Expansion[]) {
  const groups = new Map<string, string[]>();
  for (const { from, to } of later) {
    const group = groups.get(from) ?? [from];
    group.push(to);
    groups.set(from, group);
    groups.set(to, group);
  }
  return new Set(groups.values());
}

// An unresolved launch occupies one slot. When it expands, bind that slot
// and its new siblings in the last verified reading order of this session.
// Other panes were visible at the time of the edit and keep their own IDs.
function windowOrder(saved: LayoutNode, later: Expansion[]) {
  const order = paneIds(saved);
  const binding = new Map<string, string>();
  for (const group of expansionGroups(later)) {
    const members = order.filter((id) => group.includes(id));
    for (const [i, id] of group.entries()) binding.set(id, members[i]!);
  }
  return (id: string) => binding.get(id) ?? id;
}

// Apply the same rule to a live command and a saved one. Prefer the
// exact panes, even when their order changed. A nested split created
// during expansion can have different members once its launch is put in
// verified order. Only carry its slots to a unique matching split within
// that launch. A sibling session's split can never be a candidate.
function recordResizes(
  edits: Map<string, Resize>,
  changes: Iterable<Resize>,
  root?: LayoutNode,
  later: Expansion[] = [],
) {
  const branches = [...expansionGroups(later)];
  const layout =
    branches.length && root
      ? [...splits(root).values()].map(({ node }) => node.children.map(paneIds))
      : [];
  for (const edit of changes) {
    const panes = edit.groups.flat();
    const branch = branches.find(
      (ids) => panes.length < ids.length && panes.every((id) => ids.includes(id)),
    );
    let groups = edit.groups;
    if (branch) {
      const matches = layout.filter(
        (children) =>
          children.length === groups.length &&
          children.every(
            (child, i) =>
              child.length === groups[i]!.length && child.every((id) => branch.includes(id)),
          ),
      );
      const [only] = matches;
      if (matches.length === 1 && only && !only.flat().every((id) => panes.includes(id)))
        groups = only;
    }
    const key = groupKey(edit.device, groups.flat());
    if (!edit.fallback || edits.get(key)?.fallback !== false) edits.set(key, { ...edit, groups });
  }
}

function verifiedEdits(
  matches: Awaited<ReturnType<typeof matchingEdits>>,
  saved: LayoutNode,
  makeId: () => string,
) {
  const edits = new Map<string, Resize>();
  let focused: string | undefined;
  let root: LayoutNode | undefined;
  // All vectors from a Save precede its tree, regardless of store order.
  let batch: Resize[] = [];
  let order: number | undefined;
  for (const match of matches) {
    if (!match) continue;
    const { record, template } = match;
    if (order !== record.order) {
      recordResizes(edits, batch);
      batch = [];
      order = record.order;
    }
    const bind = windowOrder(root ?? saved, match.later);
    const ids = match.ids.map(bind);
    const later = match.later.map(({ from, to, direction }) => ({
      from: bind(from),
      to: bind(to),
      direction,
    }));
    const { focus, groups, device } = record;
    if (template) {
      const visible = fromTemplate(template, bind, makeId);
      if (!visible) continue;
      // Expand each placeholder using only the windows that actually
      // arrived for that session. Never infer its keys from adjacent ranks.
      root = visible;
      for (const { from, to, direction } of later)
        root = splitPane(root, from, direction, to, makeId());
      recordResizes(edits, batch, root, later);
      batch = [];
    }
    if (typeof focus === "number" && ids[focus]) focused = ids[focus];
    if (!groups.length) continue;
    const children = expandedGroups(
      groups.map((group) => group.map((i) => ids[i]!)),
      later,
    );
    batch.push({ device, groups: children, sizes: record.sizes, fallback: record.fallback });
  }
  recordResizes(edits, batch);
  return { focused, edits, root };
}

interface PendingLayout {
  launches?: string[];
  expansions: Expansion[];
  sizes: TabRatios;
  edited: Map<string, Resize>;
  rearranged?: { expansionCount: number; root: LayoutNode };
  choice?: { pane: string; launch: boolean };
  opening?: Set<string>;
  releaseFocus?: () => void;
}

export class PaneRatios {
  device: LayoutClass = "desktop";
  readonly #classes = new Map<LayoutClass, ClassState>();
  readonly #waiting = new Map<string, PendingLayout>();
  readonly #client: LayoutClient;
  readonly #changed: () => void;
  readonly #failed: (message: string) => void;
  constructor(client: LayoutClient, changed: () => void, failed: (message: string) => void) {
    this.#client = client;
    this.#changed = changed;
    this.#failed = failed;
  }

  #state(device: LayoutClass): ClassState {
    const known = this.#classes.get(device);
    if (known) return known;
    const state: ClassState = { tabs: {}, queued: Promise.resolve(), pending: [] };
    this.#classes.set(device, state);
    void this.#load(device, state).catch((error: unknown) => this.#failed(String(error)));
    return state;
  }

  #load(device: LayoutClass, state: ClassState): Promise<ClassRatios> {
    if (state.loaded) return state.loaded;
    state.loaded = this.#client
      .paneRatios(device)
      .then((stored) => {
        state.tabs = { ...stored };
        for (const apply of state.pending ?? []) apply(state.tabs);
        delete state.pending;
        if (this.device === device) this.#changed();
        return stored;
      })
      .catch((error: unknown) => {
        // Keep the pending edits: the next write retries the read before merging.
        delete state.loaded;
        throw error;
      });
    return state.loaded;
  }

  select(device: LayoutClass): void {
    this.device = device;
    this.#changed();
  }

  project(tab: Tab, device = this.device): Tab {
    if (tab.root.kind === "pane") return tab;
    const ratios = this.#state(device).tabs[tab.id];
    if (!ratios) return tab;
    const keys = splits(tab.root);
    const visit = (node: LayoutNode): LayoutNode => {
      if (node.kind === "pane") return node;
      const key = keys.get(node.id);
      const sizes = key && ratios[key.key];
      return {
        ...node,
        sizes: valid(sizes, node) ? sizes : node.sizes,
        children: node.children.map(visit),
      };
    };
    return { ...tab, root: visit(tab.root) };
  }

  #edit(device: LayoutClass, tab: string, edit: (before: TabRatios) => TabRatios): Promise<void> {
    const state = this.#state(device);
    const apply = (tabs: ClassRatios) => {
      tabs[tab] = edit(tabs[tab] ?? {});
    };
    apply(state.tabs);
    state.pending?.push(apply);
    const save = state.queued.then(async () => {
      // An edit may arrive during the initial read. If that read failed,
      // retry once for this save before touching the persisted tab.
      await state.loaded?.catch(() => {});
      await this.#load(device, state);
      await this.#client.savePaneRatios(device, tab, state.tabs[tab] ?? {});
    });
    state.queued = save.catch((error: unknown) => this.#failed(String(error)));
    return save;
  }

  drain(): Promise<unknown> {
    return Promise.all([...this.#classes.values()].map((state) => state.queued));
  }

  /** Freeze both classes at Save, before the backend assigns the copy fresh tab IDs. */
  async captureNamed(
    tabs: readonly Tab[],
    saved: NamedSplits,
    copies: readonly SavedTabSpec[],
    windowKey: WindowKey,
    opening: (id: string) => boolean,
  ): Promise<void> {
    // If a structural change invalidated the saved projection, a new
    // digest mixing verified windows with a still-opening session would
    // never match the real keys. Check before starting any async captures.
    for (const [i, tab] of tabs.entries()) {
      const copy = copies[i];
      if (!copy || this.#waiting.has(tab.id)) continue;
      const panes = paneIds(tab.root);
      if (
        panes.length > leafCount(copy.tree) &&
        panes.some(windowKey) &&
        panes.some((id) => opening(id) && !windowKey(id))
      )
        throw new Error("The pane layout changed. Save again after the sessions finish opening.");
    }
    const partial: Promise<void>[] = [];
    const expanded = new Map<
      string,
      { copy: SavedTabSpec; projection: ReturnType<typeof projectionOf>; ratios: TabRatios }
    >();
    for (const [i, tab] of tabs.entries()) {
      const copy = copies[i];
      if (!copy) continue;
      // A tab may still be unopened or waiting for another session. Its
      // provisional panes cannot describe the full window set or its focus.
      // The next attach still verifies the keys before applying this copy.
      const waiting = this.#waiting.get(tab.id);
      if (waiting) {
        if (waiting.choice || waiting.rearranged || waiting.edited.size) {
          partial.push(
            captureEdits(tab, waiting, windowKey, opening).then((ratios) => {
              copy.windowRatios = ratios;
            }),
          );
        } else copy.windowRatios = structuredClone(waiting.sizes);
      } else if (paneIds(tab.root).length > leafCount(copy.tree)) {
        expanded.set(tab.id, { copy, projection: projectionOf(tab, windowKey), ratios: {} });
      }
    }
    await Promise.all([
      ...partial,
      ...classes.map(async (device) => {
        if (!saved.size && !expanded.size) return;
        const state = this.#state(device);
        // A class may still be loading. Replay only edits made before Save
        // over the original read, even if the live layout changes meanwhile.
        const pending = state.pending?.slice();
        const captured = pending ? { ...(await this.#load(device, state)) } : state.tabs;
        for (const apply of pending ?? []) apply(captured);
        const field = device === "desktop" ? "desktopSizes" : "phoneSizes";
        for (const tab of tabs) {
          const ratios = captured[tab.id];
          const projection = expanded.get(tab.id);
          if (!ratios && !projection) continue;
          let index = 0;
          for (const { node, key } of splits(tab.root).values()) {
            const kept = saved.get(node);
            const sizes = ratios?.[key];
            if (projection) {
              projection.ratios[`${device}:${index++}`] = [
                ...(valid(sizes, node) ? sizes : node.sizes),
              ];
            }
            if (!kept || !valid(sizes, node)) continue;
            const shares = kept.indices.map((i) => sizes[i]!);
            const sum = shares.reduce((a, b) => a + b, 0);
            kept.tree[field] =
              shares.length === sizes.length ? shares : shares.map((size) => (size * 100) / sum);
          }
        }
      }),
    ]);
    await Promise.all(
      [...expanded.values()].map(async ({ copy, projection, ratios }) => {
        const { hash, layout } = await projection;
        copy.windowRatios = Object.fromEntries(
          Object.entries(ratios).map(([key, sizes]) => [`${hash}:${layout}:${key}`, sizes]),
        );
      }),
    );
  }

  /** Seed the newly opened tab IDs before their first projection. */
  restoreNamed(tabs: readonly SavedTabSpec[]): void {
    this.cancelRestores();
    for (const tab of tabs) {
      if (tab.windowRatios && Object.keys(tab.windowRatios).length)
        this.#waiting.set(tab.id, { sizes: tab.windowRatios, edited: new Map(), expansions: [] });
      if (tab.tree.kind === "pane") continue;
      const shared = namedSizes(tab.tree);
      for (const device of classes) {
        const ratios = namedSizes(tab.tree, device);
        for (const [key, sizes] of Object.entries(ratios)) {
          if (sizes.every((size, i) => size === shared[key]?.[i])) delete ratios[key];
        }
        if (Object.keys(ratios).length) {
          void this.#edit(device, tab.id, () => ratios).catch(() => {});
        }
      }
    }
  }

  /** A choice since Open wins even if the user returns to the initial pane. */
  noteFocus(tabId: string, paneId: string): void {
    const waiting = this.#waiting.get(tabId);
    if (!waiting) return;
    waiting.choice = { pane: paneId, launch: false };
    waiting.releaseFocus?.();
  }

  #finish(tabId: string): void {
    this.#waiting.get(tabId)?.releaseFocus?.();
    this.#waiting.delete(tabId);
  }

  cancelRestores(): void {
    for (const id of this.#waiting.keys()) this.#finish(id);
  }

  /** An open that failed before attachment supplies no window list. Keep the
   * fallback focus even if that session is retried after typing starts. */
  settled(paneId: string): void {
    for (const [id, waiting] of this.#waiting) {
      if (waiting.opening?.has(paneId)) this.#finish(id);
    }
  }

  /** Only a newly attached session can consume its pending window sizes. */
  async attached(
    tab: Tab,
    paneId: string,
    windowKey: WindowKey,
    opening: (id: string) => boolean,
    current: () => Tab | undefined,
    makeId: () => string,
    apply: (root: LayoutNode, focused: string) => void,
  ): Promise<void> {
    const waiting = this.#waiting.get(tab.id);
    if (!waiting) return;
    // The saved focus indexes the sorted keys of the entire tab. Until
    // every session has reported, only the focused placeholder must wait.
    // Count each primary once. A PTY can still be starting when the next
    // attachment reports, and secondary windows already have keys.
    waiting.opening ??= new Set(paneIds(tab.root).filter((id) => opening(id) && !windowKey(id)));
    waiting.opening.delete(paneId);
    if (waiting.opening.size) {
      if (tab.focused === paneId && (!waiting.choice || waiting.choice.launch)) {
        await new Promise<void>((resolve) => {
          waiting.releaseFocus = resolve;
        });
      }
      return;
    }
    const keys = new Map(paneIds(tab.root).map((id) => [id, windowKey(id)]));
    const [{ hash, ids, layout: live }, matches] = await Promise.all([
      projectionOf(tab, (id) => keys.get(id)),
      matchingEdits(tab, waiting, (id) => keys.get(id)),
    ]).catch((error: unknown) => {
      if (this.#waiting.get(tab.id) === waiting) this.#finish(tab.id);
      throw error;
    });
    if (this.#waiting.get(tab.id) !== waiting) return;
    this.#finish(tab.id);
    const latest = current();
    if (!latest) return;
    // A move during the digest can replace the root while preserving the
    // verified windows. Never carry the result over to a replacement pane.
    const panes = paneIds(latest.root);
    if (
      panes.length !== keys.size ||
      panes.some((id) => !keys.has(id) || keys.get(id) !== windowKey(id))
    )
      return;
    const saved = Object.keys(waiting.sizes)
      .find((key) => key.startsWith(`${hash}:`) && !key.includes(":[["))
      ?.split(":")[1];
    if (!saved) return;
    const restored = saved === live ? tab : arranged(saved, ids, makeId);
    if (!restored) return;
    const changes = verifiedEdits(matches, restored.root, makeId);
    const verified = changes.root ?? restored.root;
    // A focus-only difference must not replace split IDs or a resize made
    // while the digest was being checked.
    const sameTree = saved.slice(saved.indexOf(",")) === live.slice(live.indexOf(","));
    let root = changes.root ?? (sameTree ? tab.root : restored.root);
    const liveEdits = new Map<string, Resize>();
    if (waiting.rearranged) {
      const later = waiting.expansions.slice(waiting.rearranged.expansionCount);
      const bind = windowOrder(verified, later);
      const align = (node: LayoutNode): LayoutNode =>
        node.kind === "pane"
          ? { ...node, id: bind(node.id) }
          : { ...node, children: node.children.map(align) };
      root = later.length ? align(latest.root) : latest.root;
      recordResizes(liveEdits, waiting.edited.values(), root, later);
    } else recordResizes(liveEdits, waiting.edited.values());
    // A pane without a window key survived the named save in its own right.
    // Its live ID still identifies the selected terminal after a swap, while
    // the rank among unkeyed panes now describes a different reading order.
    // Only resolve a collapsed session's choice once its windows are known.
    const selected = waiting.choice?.launch
      ? windowOrder(verified, waiting.expansions)(waiting.choice.pane)
      : waiting.choice?.pane;
    const focused =
      selected ??
      (keys.get(latest.focused) ? (changes.focused ?? restored.focused) : latest.focused);
    // Applying a rebuilt tree retires the provisional split IDs. Keep both
    // device projections until the new keys have been assigned.
    const original = new Map(
      [...splits(restored.root).values()].map(({ node }, i) => [slots(node), i]),
    );
    const provisional = new Map(
      [...splits(latest.root).values()].map((split) => [slots(split.node), split]),
    );
    const layout = [...splits(root).values()].map(({ key, node }) => ({
      key,
      node,
      group: slots(node),
    }));
    const carried = new Map<LayoutClass, TabRatios>();
    for (const device of classes) {
      const ratios: TabRatios = {};
      const overrides = this.#state(device).tabs[tab.id];
      for (const { key, node, group } of layout) {
        const index = original.get(group);
        const source = provisional.get(group);
        const savedSizes =
          index === undefined ? undefined : waiting.sizes[`${hash}:${saved}:${device}:${index}`];
        const edit = editKey(device, node);
        const liveEdit = liveEdits.get(edit);
        const savedEdit = changes.edits.get(edit);
        // A drag on either copy wins. The complete saved split takes
        // precedence over an unedited fold only if its child groups match.
        const override = liveEdit?.fallback === false ? liveEdit : savedEdit;
        const sizes =
          (override?.fallback === false ? resizedShares(override, node) : undefined) ??
          (valid(savedSizes, node) ? savedSizes : undefined) ??
          resizedShares(liveEdit ?? savedEdit, node) ??
          (source && (overrides?.[source.key] ?? [...source.node.sizes]));
        if (valid(sizes, node)) ratios[key] = [...sizes];
      }
      carried.set(device, ratios);
    }
    if (root !== latest.root || focused !== latest.focused) apply(root, focused);
    for (const [device, ratios] of carried) {
      if (Object.keys(ratios).length) {
        void this.#edit(device, tab.id, (before) => ({ ...before, ...ratios })).catch(() => {});
      }
    }
    this.#changed();
  }

  reconcile(before: Tab, after: Tab | undefined, expandedPane?: string): void {
    if (before.root === after?.root) return;
    const oldSplits = splits(before.root);
    const newSplits = after ? splits(after.root) : new Map<string, KeyedSplit>();
    const pending = this.#waiting.get(before.id);
    if (pending && after) {
      const beforeIds = paneIds(before.root);
      pending.launches ??= beforeIds;
      const previous = new Set(beforeIds);
      const next = paneIds(after.root);
      const added = next.find((id) => !previous.has(id));
      if (expandedPane && added) {
        if (pending.choice?.pane === expandedPane) pending.choice.launch = true;
        const parent = [...newSplits.values()].find(({ node }) =>
          node.children.some((child) => child.id === added),
        );
        if (parent)
          pending.expansions.push({
            from: expandedPane,
            to: added,
            direction: parent.node.direction,
          });
      } else if (!added && next.length === previous.size) {
        pending.rearranged = { expansionCount: pending.expansions.length, root: after.root };
      } else this.#finish(before.id);
    } else if (pending) this.#finish(before.id);
    if (before.root.kind === "pane") return;
    const waiting = this.#waiting.get(before.id);
    const rearranged = waiting?.rearranged && !expandedPane;
    const previousEdits = waiting?.edited;
    if (waiting) waiting.edited = new Map();
    for (const device of classes) {
      const folded = new Map<string, number[]>();
      if (waiting) {
        // A layout preset replaces splits and supplies new defaults. A
        // move keeps the old slots, including the other device's shares.
        for (const [id, { node: split }] of newSplits) {
          const prior = oldSplits.get(id);
          const previous = prior?.node;
          const edit = previous && previousEdits?.get(editKey(device, previous));
          let sizes: number[] | undefined;
          let fallback = false;
          if (rearranged && !previous) sizes = [...split.sizes];
          else if (rearranged && previous && previous.children.length !== split.children.length) {
            // Flipping a nested split can flatten it into its parent. Fold
            // each device's own shares. Only a drag or preset on this device
            // supersedes the saved shares when the full group returns.
            const flipped = flipSplit(this.project(before, device).root, before.focused);
            const merged = splits(flipped).get(id)?.node;
            if (!merged || slots(merged) !== slots(split)) continue;
            folded.set(id, [...merged.sizes]);
            const childEdited = previous.children.some(
              (child) =>
                child.kind === "split" &&
                !newSplits.has(child.id) &&
                previousEdits?.get(editKey(device, child))?.fallback === false,
            );
            sizes = folded.get(id);
            fallback = edit?.fallback !== false && !childEdited;
          } else if (rearranged && prior) {
            // Even if only the direction changes, a returning launch can
            // expand into a group instead of siblings. Preserve the slots
            // on both devices. An unedited vector is only a fallback when
            // the complete saved groups no longer match.
            const stored = this.#state(device).tabs[before.id]?.[prior.key];
            sizes = [...(valid(stored, prior.node) ? stored : prior.node.sizes)];
            fallback = edit?.fallback !== false && slots(prior.node) === slots(split);
          } else if (edit && expandedPane) {
            const groups = expandedGroups(edit.groups, waiting.expansions.slice(-1));
            const expanded = { ...edit, groups };
            const shares = resizedShares(expanded, split);
            if (shares) {
              folded.set(id, shares);
              waiting.edited.set(editKey(device, split), expanded);
            }
          }
          if (sizes)
            waiting.edited.set(editKey(device, split), {
              device,
              groups: split.children.map(paneIds),
              sizes,
              fallback,
            });
        }
      }
      void this.#edit(device, before.id, (records) => {
        const kept: TabRatios = {};
        for (const [id, previous] of oldSplits) {
          const current = newSplits.get(id);
          if (!current) continue;
          const sizes =
            folded.get(id) ??
            keptSizes(previous.node, current.node, records[previous.key], expandedPane, rearranged);
          if (sizes) kept[current.key] = sizes;
        }
        return kept;
      }).catch(() => {});
    }
  }

  set(tab: Tab, overrides: Map<string, readonly number[]>): Promise<void> {
    const waiting = this.#waiting.get(tab.id);
    const known = splits(tab.root);
    if (waiting) {
      for (const [id, sizes] of overrides) {
        const split = known.get(id);
        if (split)
          waiting.edited.set(editKey(this.device, split.node), {
            device: this.device,
            groups: split.node.children.map(paneIds),
            sizes: [...sizes],
            fallback: false,
          });
      }
    }
    const save = this.#edit(this.device, tab.id, (before) => {
      const records: TabRatios = {};
      for (const [id, { key, node }] of known) {
        const newSize = overrides.get(id);
        if (newSize) records[key] = [...newSize];
        else if (valid(before[key], node)) records[key] = before[key];
      }
      return records;
    });
    this.#changed();
    return save;
  }
}
