// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The split-pane layout of one tab, as an immutable tree.
 *
 * Invariants, checked by `assertValid` in tests after every operation:
 * 1. A split has at least two children.
 * 2. `sizes` has one entry per child, each positive, summing to 100.
 * 3. No split has a child split with the same direction; such children are
 *    flattened into their parent, so every layout has one canonical shape.
 * 4. Node ids are unique within a tree.
 *
 * Every operation walks the tree once: O(n) time for n nodes, rebuilding only
 * the path to the changed node. A tab holds at most 16 panes, so n <= 31.
 */

export type PaneId = string;

/** `row` places children left to right, `column` top to bottom. */
export type Direction = "row" | "column";

export type LayoutNode =
  | { readonly kind: "pane"; readonly id: PaneId }
  | {
      readonly kind: "split";
      readonly id: string;
      readonly direction: Direction;
      readonly children: readonly LayoutNode[];
      readonly sizes: readonly number[];
    };

export type Side = "left" | "right" | "up" | "down";

interface Rect {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

const TOTAL = 100;

export function pane(id: PaneId): LayoutNode {
  return { kind: "pane", id };
}

/** Pane ids in reading order: left to right, top to bottom. O(n). */
export function paneIds(root: LayoutNode): PaneId[] {
  const ids: PaneId[] = [];
  const visit = (node: LayoutNode) => {
    if (node.kind === "pane") {
      ids.push(node.id);
    } else {
      node.children.forEach(visit);
    }
  };
  visit(root);
  return ids;
}

export function countPanes(root: LayoutNode): number {
  return paneIds(root).length;
}

/**
 * Splits `target` and places pane `created` after it, along `direction`.
 * The target's space is shared equally with the new pane; siblings keep
 * their sizes. Returns the tree unchanged when `target` is not in it.
 */
export function splitPane(
  root: LayoutNode,
  target: PaneId,
  direction: Direction,
  created: PaneId,
  splitId: string,
): LayoutNode {
  const replaced = mapPane(root, target, (leaf, parent) => {
    if (parent?.direction === direction) {
      return [leaf, pane(created)];
    }
    return [
      {
        kind: "split",
        id: splitId,
        direction,
        children: [leaf, pane(created)],
        sizes: [TOTAL / 2, TOTAL / 2],
      },
    ];
  });
  return replaced ?? root;
}

/**
 * The tree with the pane `from` named `to`, nothing else changed: the same
 * shape and sizes. Unchanged when `from` is not in it. O(n).
 */
export function renamePane(root: LayoutNode, from: PaneId, to: PaneId): LayoutNode {
  if (root.kind === "pane") return root.id === from ? pane(to) : root;
  return { ...root, children: root.children.map((child) => renamePane(child, from, to)) };
}

/**
 * Removes pane `target`. Its space goes to the previous sibling, or to the
 * next one when it was first. Returns `null` when the last pane is removed,
 * and the tree unchanged when `target` is not in it.
 */
export function closePane(root: LayoutNode, target: PaneId): LayoutNode | null {
  if (root.kind === "pane") {
    return root.id === target ? null : root;
  }
  const replaced = mapPane(root, target, () => []);
  return replaced ?? root;
}

/**
 * Removes pane `target` and keeps the others' shares in proportion to each
 * other: the space it held is shared out by them, not handed to one
 * neighbour. A split left with one child is that child. Returns `null` when
 * the last pane is removed. For a pane that never showed anything, as one a
 * restore refused, where an ordinary close would move the layout. O(n).
 */
export function dropPane(root: LayoutNode, target: PaneId): LayoutNode | null {
  if (root.kind === "pane") return root.id === target ? null : root;
  const kept = root.children.flatMap((child, index) => {
    const node = dropPane(child, target);
    return node ? [{ node, size: root.sizes[index] ?? 0 }] : [];
  });
  const [only] = kept;
  if (!only) return null;
  if (kept.length === 1) return only.node;
  if (kept.length === root.children.length && kept.every((k, i) => k.node === root.children[i])) {
    return root;
  }
  return { ...root, children: kept.map((k) => k.node), sizes: normalize(kept.map((k) => k.size)) };
}

/**
 * The tree with panes `a` and `b` in each other's place: the same shape and
 * sizes. Unchanged when either is missing or they are the same pane. O(n).
 */
export function swapPanes(root: LayoutNode, a: PaneId, b: PaneId): LayoutNode {
  const ids = paneIds(root);
  if (a === b || !ids.includes(a) || !ids.includes(b)) return root;
  const visit = (node: LayoutNode): LayoutNode => {
    if (node.kind === "split") return { ...node, children: node.children.map(visit) };
    if (node.id === a) return pane(b);
    return node.id === b ? pane(a) : node;
  };
  return visit(root);
}

/**
 * Turns the split that holds pane `target` the other way, side by side to
 * stacked and back, as the reference's Change split layout does. Its
 * children keep their order and shares; a split that now runs the way of
 * its parent joins it (invariant 3). Unchanged without a split. O(n).
 */
export function flipSplit(root: LayoutNode, target: PaneId): LayoutNode {
  if (root.kind === "pane") return root;
  const visit = (node: SplitNode): LayoutNode => {
    const holds = node.children.some((child) => child.kind === "pane" && child.id === target);
    const children = holds
      ? node.children
      : node.children.map((child) => (child.kind === "split" ? visit(child) : child));
    const direction: Direction = holds
      ? node.direction === "row"
        ? "column"
        : "row"
      : node.direction;
    return canonical({ ...node, direction, children }) ?? node;
  };
  return paneIds(root).includes(target) ? visit(root) : root;
}

/**
 * A choice of the pane layout menu: Single shows the focused pane alone
 * (the others keep running), the rest arrange every pane of the tab.
 */
export type LayoutChoice = "single" | "cols" | "rows" | "grid" | "main";

/** The layout menu's choices, in its order, with the words it shows. */
export const LAYOUT_CHOICES: readonly { readonly id: LayoutChoice; readonly label: string }[] = [
  { id: "single", label: "Single" },
  { id: "cols", label: "Side by Side" },
  { id: "rows", label: "Stacked" },
  { id: "grid", label: "Grid" },
  { id: "main", label: "Main and Side" },
];

export const MIN_PANES: Record<LayoutChoice, number> = {
  single: 1,
  cols: 2,
  rows: 2,
  grid: 3,
  main: 3,
};
/** The order the next-layout shortcut steps through. */
const CYCLE: readonly Exclude<LayoutChoice, "single">[] = ["cols", "rows", "grid", "main"];
/** The main pane's share in Main and Side. */
export const MAIN_SHARE = 60;

/** Why `choice` does not fit a tab of `n` panes; undefined when it does. O(1). */
export function layoutReason(choice: LayoutChoice, n: number): string | undefined {
  const min = MIN_PANES[choice];
  return n >= min ? undefined : `Needs ${String(min)} or more panes`;
}

/**
 * The tab's panes, in reading order, arranged as `choice`: one row (Side by
 * Side), one column (Stacked), rows of up to ⌈√n⌉ panes (Grid: 2×2 for
 * four, a third pane fills the bottom row), or the first pane at 60% on the
 * left with the rest stacked on the right (Main and Side). Splits take new
 * ids from `makeId`; sizes are equal but for the main pane. A layout that
 * does not fit leaves the tree as it is. O(n).
 */
export function arrange(
  root: LayoutNode,
  choice: Exclude<LayoutChoice, "single">,
  makeId: () => string,
): LayoutNode {
  const ids = paneIds(root);
  if (layoutReason(choice, ids.length) !== undefined) return root;
  const group = (direction: Direction, kids: LayoutNode[], sizes?: number[]): LayoutNode => {
    if (kids.length === 1 && kids[0]) return kids[0];
    return {
      kind: "split",
      id: makeId(),
      direction,
      children: kids,
      sizes: sizes ?? kids.map(() => TOTAL / kids.length),
    };
  };
  const leaves = ids.map(pane);
  if (choice === "cols") return group("row", leaves);
  if (choice === "rows") return group("column", leaves);
  if (choice === "main") {
    const [first, ...rest] = leaves;
    if (!first) return root;
    return group("row", [first, group("column", rest)], [MAIN_SHARE, TOTAL - MAIN_SHARE]);
  }
  const across = Math.ceil(Math.sqrt(leaves.length));
  const rows: LayoutNode[] = [];
  for (let at = 0; at < leaves.length; at += across) {
    rows.push(group("row", leaves.slice(at, at + across)));
  }
  return group("column", rows);
}

/** The shape of a tree without ids or sizes, to compare layouts. O(n). */
function shapeOf(node: LayoutNode): string {
  return node.kind === "pane" ? "p" : `${node.direction}(${node.children.map(shapeOf).join(",")})`;
}

/**
 * The layout menu's choice the tree shows: Single for one pane or while
 * `maximized`, else the arrangement whose shape it has; undefined for a
 * shape no choice makes, as nested splits make. O(n).
 */
export function layoutChoiceOf(root: LayoutNode, maximized = false): LayoutChoice | undefined {
  if (root.kind === "pane" || maximized) return "single";
  const shape = shapeOf(root);
  let next = 0;
  const makeId = () => `s${String(next++)}`;
  return CYCLE.find(
    (choice) =>
      layoutReason(choice, countPanes(root)) === undefined &&
      shapeOf(arrange(root, choice, makeId)) === shape,
  );
}

/**
 * The layout after `root`'s in the shortcut's cycle (Side by Side, Stacked,
 * Grid, Main and Side, then around), among those that fit. A shape outside
 * the cycle starts it. Undefined for a single pane. O(n).
 */
export function nextLayout(root: LayoutNode): Exclude<LayoutChoice, "single"> | undefined {
  const n = countPanes(root);
  const fits = CYCLE.filter((choice) => layoutReason(choice, n) === undefined);
  if (fits.length === 0) return undefined;
  const current = layoutChoiceOf(root);
  const at = current === undefined || current === "single" ? -1 : fits.indexOf(current);
  return fits[(at + 1) % fits.length];
}

/** Every split's children the same size, as a grid opened at once wants. O(n). */
export function balanced(root: LayoutNode): LayoutNode {
  if (root.kind === "pane") return root;
  return {
    ...root,
    children: root.children.map(balanced),
    sizes: root.children.map(() => TOTAL / root.children.length),
  };
}

/** Sets a split's sizes, normalized to sum to 100. Unknown ids leave the tree as is. */
export function resizeSplit(
  root: LayoutNode,
  splitId: string,
  sizes: readonly number[],
): LayoutNode {
  if (root.kind === "pane") {
    return root;
  }
  if (root.id === splitId) {
    if (
      sizes.length !== root.children.length ||
      sizes.some((s) => !(Number.isFinite(s) && s > 0))
    ) {
      return root;
    }
    return { ...root, sizes: normalize(sizes) };
  }
  let changed = false;
  const children = root.children.map((child) => {
    const next = resizeSplit(child, splitId, sizes);
    changed ||= next !== child;
    return next;
  });
  return changed ? { ...root, children } : root;
}

/**
 * The pane that receives the space when `target` closes: the previous
 * sibling's nearest pane, or the next sibling's when `target` was first.
 * Returns undefined when `target` is the root or absent. O(n).
 */
export function paneReceivingSpace(root: LayoutNode, target: PaneId): PaneId | undefined {
  if (root.kind === "pane") return undefined;
  const index = root.children.findIndex((child) => child.kind === "pane" && child.id === target);
  if (index >= 0) {
    const receiver = index > 0 ? root.children[index - 1] : root.children[index + 1];
    if (!receiver) return undefined;
    const ids = paneIds(receiver);
    // The side of the receiver that touches the closed pane.
    return index > 0 ? ids.at(-1) : ids[0];
  }
  for (const child of root.children) {
    const found = paneReceivingSpace(child, target);
    if (found) return found;
  }
  return undefined;
}

/** The narrowest a pane gets beside another, in CSS px. */
export const MIN_PANE_WIDTH = 260;
/** The lowest a pane gets above or below another, in CSS px. */
export const MIN_PANE_HEIGHT = 120;
/** The space between two pane cards, in CSS px. */
const SEPARATOR_PX = 4;

/**
 * The least space `node` needs along `direction` (`row` measures width,
 * `column` height): a pane needs its minimum, a split along the same
 * direction the sum of its children and their lines, a split across it its
 * largest child. A split nested in another keeps every pane in it at or
 * above the minimum. O(n).
 */
export function minSpan(node: LayoutNode, direction: Direction): number {
  if (node.kind === "pane") return direction === "row" ? MIN_PANE_WIDTH : MIN_PANE_HEIGHT;
  const spans = node.children.map((child) => minSpan(child, direction));
  if (node.direction !== direction) return Math.max(...spans);
  return spans.reduce((a, b) => a + b, 0) + SEPARATOR_PX * (node.children.length - 1);
}

/** Each pane's rectangle in unit coordinates: the root covers [0,1] x [0,1]. O(n). */
export function paneRects(root: LayoutNode): Map<PaneId, Rect> {
  const rects = new Map<PaneId, Rect>();
  const visit = (node: LayoutNode, rect: Rect) => {
    if (node.kind === "pane") {
      rects.set(node.id, rect);
      return;
    }
    let offset = 0;
    node.children.forEach((child, index) => {
      const share = (node.sizes[index] ?? 0) / TOTAL;
      const childRect: Rect =
        node.direction === "row"
          ? {
              x: rect.x + offset * rect.width,
              y: rect.y,
              width: share * rect.width,
              height: rect.height,
            }
          : {
              x: rect.x,
              y: rect.y + offset * rect.height,
              width: rect.width,
              height: share * rect.height,
            };
      offset += share;
      visit(child, childRect);
    });
  };
  visit(root, { x: 0, y: 0, width: 1, height: 1 });
  return rects;
}

/**
 * The pane next to `from` on `side`, as the user sees it on screen.
 *
 * Candidates lie entirely beyond `from`'s edge on that side. Among them the
 * closest edge wins; ties go to the largest overlap along the other axis,
 * then to the candidate nearest `from`'s centre. O(n).
 */
export function neighbor(root: LayoutNode, from: PaneId, side: Side): PaneId | undefined {
  const rects = paneRects(root);
  const origin = rects.get(from);
  if (!origin) {
    return undefined;
  }
  const eps = 1e-9;
  let best: { id: PaneId; gap: number; overlap: number; offset: number } | undefined;
  for (const [id, rect] of rects) {
    if (id === from) continue;
    const gap = edgeGap(origin, rect, side);
    if (gap < -eps) continue;
    const overlap = perpendicularOverlap(origin, rect, side);
    if (overlap <= eps) continue;
    const offset = centreOffset(origin, rect, side);
    const better =
      !best ||
      gap < best.gap - eps ||
      (Math.abs(gap - best.gap) <= eps &&
        (overlap > best.overlap + eps ||
          (Math.abs(overlap - best.overlap) <= eps && offset < best.offset)));
    if (better) {
      best = { id, gap, overlap, offset };
    }
  }
  return best?.id;
}

/** Throws when an invariant is broken. For tests and debug assertions. */
export function assertValid(root: LayoutNode): void {
  const seen = new Set<string>();
  const visit = (node: LayoutNode, parentDirection: Direction | undefined) => {
    if (seen.has(node.id)) throw new Error(`duplicate node id ${node.id}`);
    seen.add(node.id);
    if (node.kind === "pane") return;
    if (node.children.length < 2) throw new Error(`split ${node.id} has fewer than two children`);
    if (node.sizes.length !== node.children.length)
      throw new Error(`split ${node.id} sizes mismatch`);
    if (node.sizes.some((s) => !(s > 0)))
      throw new Error(`split ${node.id} has a non-positive size`);
    const sum = node.sizes.reduce((a, b) => a + b, 0);
    if (Math.abs(sum - TOTAL) > 1e-6) throw new Error(`split ${node.id} sizes sum to ${sum}`);
    if (node.direction === parentDirection)
      throw new Error(`split ${node.id} repeats its parent's direction`);
    for (const child of node.children) visit(child, node.direction);
  };
  visit(root, undefined);
}

type SplitNode = Extract<LayoutNode, { kind: "split" }>;

/** What to put in place of the target pane: nothing (remove) or new nodes. */
type Replace = (leaf: LayoutNode, parent: SplitNode | undefined) => LayoutNode[];

/**
 * Replaces pane `target` with what `replace` returns, then restores the
 * invariants on the way back up. Returns `undefined` when `target` is absent,
 * so callers keep the original tree, and `null` when nothing is left.
 */
function mapPane(
  root: LayoutNode,
  target: PaneId,
  replace: Replace,
): LayoutNode | null | undefined {
  if (root.kind === "pane") {
    if (root.id !== target) return undefined;
    const [first, ...rest] = replace(root, undefined);
    if (!first) return null;
    if (rest.length > 0) throw new Error("a root pane can only be replaced by one node");
    return first;
  }
  const result = rebuild(root, target, replace);
  return result === NOT_FOUND ? undefined : result;
}

const NOT_FOUND = Symbol("not found");

function rebuild(
  node: SplitNode,
  target: PaneId,
  replace: Replace,
): LayoutNode | null | typeof NOT_FOUND {
  const children: LayoutNode[] = [];
  const sizes: number[] = [];
  // Space of a removed child: `receiver` is its previous sibling's index, or
  // -1 to hand it to whichever child ends up first.
  let freed: { receiver: number; size: number } | undefined;
  let found = false;

  node.children.forEach((child, index) => {
    const size = node.sizes[index] ?? 0;
    if (!found) {
      const replacement =
        child.kind === "pane"
          ? child.id === target
            ? replace(child, node)
            : undefined
          : wrap(rebuild(child, target, replace));
      if (replacement) {
        found = true;
        if (replacement.length === 0) {
          freed = { receiver: children.length - 1, size };
        } else {
          for (const created of replacement) {
            children.push(created);
            sizes.push(size / replacement.length);
          }
        }
        return;
      }
    }
    children.push(child);
    sizes.push(size);
  });

  if (!found) return NOT_FOUND;
  if (freed && sizes.length > 0) {
    const index = Math.max(freed.receiver, 0);
    sizes[index] = (sizes[index] ?? 0) + freed.size;
  }
  return canonical({ ...node, children, sizes });
}

/** Adapts a nested rebuild result to the replacement list of its parent. */
function wrap(result: LayoutNode | null | typeof NOT_FOUND): LayoutNode[] | undefined {
  if (result === NOT_FOUND) return undefined;
  return result === null ? [] : [result];
}

/** Collapses single-child splits and flattens same-direction children. */
function canonical(node: SplitNode): LayoutNode | null {
  if (node.children.length === 0) return null;
  if (node.children.length === 1) return node.children[0] ?? null;
  const children: LayoutNode[] = [];
  const sizes: number[] = [];
  node.children.forEach((child, index) => {
    const size = node.sizes[index] ?? 0;
    if (child.kind === "split" && child.direction === node.direction) {
      child.children.forEach((grandchild, j) => {
        children.push(grandchild);
        sizes.push((size * (child.sizes[j] ?? 0)) / TOTAL);
      });
    } else {
      children.push(child);
      sizes.push(size);
    }
  });
  return { ...node, children, sizes: normalize(sizes) };
}

/**
 * Scales sizes to sum to 100. When the plain sum would overflow (sizes near
 * `Number.MAX_VALUE`), sizes are first divided by the largest one; the common
 * path keeps the exact formula so ordinary sizes do not lose precision.
 */
function normalize(sizes: readonly number[]): number[] {
  const sum = sizes.reduce((a, b) => a + b, 0);
  if (Number.isFinite(sum) && sum > 0) {
    return sizes.map((s) => (s * TOTAL) / sum);
  }
  const largest = Math.max(...sizes);
  if (!(largest > 0) || !Number.isFinite(largest)) {
    return sizes.map(() => TOTAL / sizes.length);
  }
  const scaled = sizes.map((s) => s / largest);
  const scaledSum = scaled.reduce((a, b) => a + b, 0);
  return scaled.map((s) => (s * TOTAL) / scaledSum);
}

function edgeGap(from: Rect, to: Rect, side: Side): number {
  const gaps: Record<Side, number> = {
    left: from.x - (to.x + to.width),
    right: to.x - (from.x + from.width),
    up: from.y - (to.y + to.height),
    down: to.y - (from.y + from.height),
  };
  return gaps[side];
}

function perpendicularOverlap(from: Rect, to: Rect, side: Side): number {
  const horizontal = side === "left" || side === "right";
  const [a0, a1, b0, b1] = horizontal
    ? [from.y, from.y + from.height, to.y, to.y + to.height]
    : [from.x, from.x + from.width, to.x, to.x + to.width];
  return Math.min(a1, b1) - Math.max(a0, b0);
}

function centreOffset(from: Rect, to: Rect, side: Side): number {
  const horizontal = side === "left" || side === "right";
  return horizontal
    ? Math.abs(from.y + from.height / 2 - (to.y + to.height / 2))
    : Math.abs(from.x + from.width / 2 - (to.x + to.width / 2));
}

/** A layout to open again: what each pane opens, and each split's shares. */
export type Template<S> =
  | { readonly kind: "pane"; readonly spec: S; readonly name?: string }
  | {
      readonly kind: "split";
      readonly direction: Direction;
      readonly sizes: readonly number[];
      readonly children: readonly Template<S>[];
    };

/** Panes in a template. O(n). */
export function templatePanes<S>(template: Template<S>): number {
  return template.kind === "pane"
    ? 1
    : template.children.reduce((sum, child) => sum + templatePanes(child), 0);
}

/**
 * A layout from a template, as valid as any other: a split of one child
 * becomes that child, a child split in its parent's direction is folded
 * into it, and sizes that do not fit are shared equally. A template read
 * from storage may break any of these. O(n).
 */
export function fromTemplate<S>(
  template: Template<S>,
  makePane: (spec: S, name?: string) => PaneId,
  makeId: () => string,
): LayoutNode | null {
  if (template.kind === "pane") return pane(makePane(template.spec, template.name));
  const built = template.children.map((child) => fromTemplate(child, makePane, makeId));
  // Shares far apart would round to zero or overflow; such sizes are
  // shared equally instead.
  const fits =
    template.sizes.length === template.children.length &&
    template.sizes.every((s) => s >= 1e-3 && s <= 1e6);
  const children: LayoutNode[] = [];
  const shares: number[] = [];
  built.forEach((node, index) => {
    if (!node) return;
    const share = fits ? (template.sizes[index] ?? 1) : 1;
    if (node.kind === "split" && node.direction === template.direction) {
      node.children.forEach((child, j) => {
        children.push(child);
        shares.push((share * (node.sizes[j] ?? 0)) / TOTAL);
      });
    } else {
      children.push(node);
      shares.push(share);
    }
  });
  const [only] = children;
  if (children.length <= 1) return only ?? null;
  return {
    kind: "split",
    id: makeId(),
    direction: template.direction,
    children,
    sizes: normalize(shares),
  };
}

/** The template of a layout, with what each pane was opened with. O(n). */
export function toTemplate<S>(root: LayoutNode, specOf: (pane: PaneId) => S): Template<S> {
  if (root.kind === "pane") return { kind: "pane", spec: specOf(root.id) };
  return {
    kind: "split",
    direction: root.direction,
    sizes: root.sizes,
    children: root.children.map((child) => toTemplate(child, specOf)),
  };
}
