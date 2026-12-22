// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ClassRatios, LayoutClass, LayoutClient, TabRatios } from "@/ipc/layout.ts";
import type { PaneTreeSpec, SavedTabSpec } from "@/ipc/workspaces.ts";
import { type LayoutNode, type Template, fromTemplate, paneIds } from "./layout.ts";
import type { Tab } from "./workspace.ts";

type Split = Extract<LayoutNode, { kind: "split" }>;
/** Each live split with its copy in the named tree. */
export type NamedSplits = Map<Split, Extract<PaneTreeSpec, { kind: "split" }>>;
type KeyedSplit = { node: Split; key: string };
const classes = ["desktop", "phone"] as const;

// Paths locate a split after hydration (its node IDs are remapped). Its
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

function keptSizes(
  previous: Split,
  current: Split,
  sizes: (number | null)[] | undefined,
): number[] | undefined {
  if (!valid(sizes, previous)) return undefined;
  if (current.children.length !== previous.children.length) return undefined;
  return previous.children.every((child, i) =>
    paneIds(child).some((pane) => paneIds(current.children[i]!).includes(pane)),
  )
    ? sizes
    : undefined;
}

// Apply the class shares before openTemplate folds them into one split, using its exact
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

export class PaneRatios {
  device: LayoutClass = "desktop";
  readonly #classes = new Map<LayoutClass, ClassState>();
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
  async captureNamed(tabs: readonly Tab[], saved: NamedSplits): Promise<void> {
    if (!saved.size) return;
    await Promise.all(
      classes.map(async (device) => {
        const state = this.#state(device);
        // A class may still be loading. Replay only edits made before Save
        // over the original read, even if the live layout changes meanwhile.
        const pending = state.pending?.slice();
        const captured = pending ? { ...(await this.#load(device, state)) } : state.tabs;
        for (const apply of pending ?? []) apply(captured);
        const field = device === "desktop" ? "desktopSizes" : "phoneSizes";
        for (const tab of tabs) {
          for (const { node, key } of splits(tab.root).values()) {
            const tree = saved.get(node);
            const sizes = captured[tab.id]?.[key];
            if (tree && valid(sizes, node)) tree[field] = [...sizes];
          }
        }
      }),
    );
  }

  /** Seed the newly opened tab IDs before their first projection. */
  restoreNamed(tabs: readonly SavedTabSpec[]): void {
    for (const tab of tabs) {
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

  reconcile(before: Tab, after: Tab | undefined): void {
    if (before.root === after?.root || before.root.kind === "pane") return;
    const oldSplits = splits(before.root);
    const newSplits = after ? splits(after.root) : new Map<string, KeyedSplit>();
    for (const device of classes) {
      void this.#edit(device, before.id, (records) => {
        const kept: TabRatios = {};
        for (const [id, previous] of oldSplits) {
          const current = newSplits.get(id);
          if (!current) continue;
          const sizes = keptSizes(previous.node, current.node, records[previous.key]);
          if (sizes) kept[current.key] = sizes;
        }
        return kept;
      }).catch(() => {});
    }
  }

  set(tab: Tab, overrides: Map<string, readonly number[]>): Promise<void> {
    const known = splits(tab.root);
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
