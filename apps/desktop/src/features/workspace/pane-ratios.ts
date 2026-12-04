// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ClassRatios, LayoutClass, LayoutClient, TabRatios } from "@/ipc/layout.ts";
import { type LayoutNode, paneIds } from "./layout.ts";
import type { Tab } from "./workspace.ts";

type Split = Extract<LayoutNode, { kind: "split" }>;
type KeyedSplit = { node: Split; key: string };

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

function valid(sizes: (number | null)[] | undefined, node: Split): sizes is number[] {
  return (
    Array.isArray(sizes) &&
    sizes.length === node.children.length &&
    sizes.every((n): n is number => n !== null && Number.isFinite(n) && n > 0 && n <= 100) &&
    Math.abs(sizes.reduce((sum, n) => sum + n, 0) - 100) < 0.001
  );
}

interface ClassState {
  tabs: ClassRatios;
  loaded?: Promise<void>;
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

  #load(device: LayoutClass, state: ClassState): Promise<void> {
    if (state.loaded) return state.loaded;
    state.loaded = this.#client
      .paneRatios(device)
      .then((stored) => {
        state.tabs = stored;
        for (const apply of state.pending ?? []) apply(state.tabs);
        delete state.pending;
        if (this.device === device) this.#changed();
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

  project(tab: Tab): Tab {
    if (tab.root.kind === "pane") return tab;
    const ratios = this.#state(this.device).tabs[tab.id];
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

  reconcile(before: Tab, after: Tab | undefined): void {
    if (before.root.kind === "pane" || before.root === after?.root) return;
    const oldSplits = splits(before.root);
    const newSplits = after ? splits(after.root) : new Map<string, KeyedSplit>();
    for (const device of ["desktop", "phone"] as const) {
      void this.#edit(device, before.id, (records) => {
        const kept: TabRatios = {};
        for (const [id, previous] of oldSplits) {
          const current = newSplits.get(id);
          const sizes = records[previous.key];
          if (
            current &&
            valid(sizes, current.node) &&
            previous.node.children.every((child, i) => {
              const next = current.node.children[i];
              return next && paneIds(child).some((pane) => paneIds(next).includes(pane));
            })
          ) {
            kept[current.key] = sizes;
          }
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
