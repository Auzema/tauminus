// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The device layout in memory for tests and the `e2e` build. It keeps the
// backend's bounds (at most 512 flipped nodes, none twice, ids as the
// backend parses them). The `e2e` build
// keeps it in session storage, so a reload finds the open branches, the
// sidebar and the Inspector as a restart does. A sidebar or Inspector width
// is checked and clamped as the backend does.

import {
  MAX_FLIPPED,
  type InspectorSpec,
  type LayoutClient,
  type LayoutClass,
  type ClassRatios,
  type OpenBranchesSpec,
  type SidebarSpec,
} from "./layout.ts";
import { SessionCommandError } from "./sessions.ts";

const KEY = "e2e.tauminus.layout";
const SIDEBAR_KEY = "e2e.tauminus.sidebar";
const INSPECTOR_KEY = "e2e.tauminus.inspector";
/** The backend's bounds for the tree's width (`tauminus_domain::sidebar`). */
const MIN_WIDTH = 184;
const MAX_WIDTH = 420;
const DEFAULT_WIDTH = 232;
/** The backend's bounds for the Inspector's width (`tauminus_domain::inspector`). */
const INSPECTOR_MIN = 200;
const INSPECTOR_MAX = 460;
const INSPECTOR_DEFAULT = 248;
const DEFAULT: OpenBranchesSpec = { hostsOpen: true, projectsOpen: false, flipped: [] };

export interface FakeLayout extends LayoutClient {
  /** How many saves the client took, for tests. */
  readonly saves: number;
  /** Makes the next calls fail, as a store that cannot be opened would. */
  fail(failing: boolean): void;
}

/** Ids as `HostId::parse` and `ProjectId::parse` take them. */
const ID = /^[A-Za-z0-9_-]{1,64}$/u;

function check(branches: OpenBranchesSpec): void {
  for (const node of branches.flipped) {
    if (node.id !== null && !ID.test(node.id)) {
      throw new SessionCommandError({
        code: "invalid_argument",
        message: `id ${JSON.stringify(node.id)} must be 1 to 64 letters, digits, '-' or '_'`,
      });
    }
  }
  if (branches.flipped.length > MAX_FLIPPED) {
    throw new SessionCommandError({
      code: "invalid_argument",
      message: `at most ${MAX_FLIPPED} branches can differ from their default`,
    });
  }
  const seen = new Set<string>();
  for (const node of branches.flipped) {
    const key = `${node.kind}:${node.id ?? ""}`;
    if (seen.has(key)) {
      throw new SessionCommandError({
        code: "invalid_argument",
        message: "a branch is listed twice",
      });
    }
    seen.add(key);
  }
}

function isBranches(value: unknown): value is OpenBranchesSpec {
  if (typeof value !== "object" || value === null) return false;
  const v: { hostsOpen?: unknown; projectsOpen?: unknown; flipped?: unknown } = value;
  return (
    typeof v.hostsOpen === "boolean" &&
    typeof v.projectsOpen === "boolean" &&
    Array.isArray(v.flipped)
  );
}

function read(storage: Storage | undefined, key = KEY): OpenBranchesSpec | undefined {
  try {
    const text = storage?.getItem(key);
    const value: unknown = text ? JSON.parse(text) : undefined;
    return isBranches(value) ? value : undefined;
  } catch {
    return undefined;
  }
}

/** The width as `Sidebar::new` and `Inspector::new` keep it: clamped, and the default when it is not a number. */
function clampWidth(
  width: number,
  min: number = MIN_WIDTH,
  max: number = MAX_WIDTH,
  fallback: number = DEFAULT_WIDTH,
): number {
  if (!Number.isFinite(width)) return fallback;
  return Math.min(max, Math.max(min, Math.round(width)));
}

function clampInspector(width: number): number {
  return clampWidth(width, INSPECTOR_MIN, INSPECTOR_MAX, INSPECTOR_DEFAULT);
}

/** The command takes a whole number of px, as its `u32` parses it. */
function checkWidth(width: number): void {
  if (!Number.isInteger(width) || width < 0 || width > 0xffff_ffff) {
    throw new SessionCommandError({
      code: "invalid_argument",
      message: `width ${width} must be a whole number of px`,
    });
  }
}

function isSidebar(value: unknown): value is SidebarSpec {
  if (typeof value !== "object" || value === null) return false;
  const v: { form?: unknown; width?: unknown } = value;
  return (v.form === "tree" || v.form === "rail") && typeof v.width === "number";
}

function readSidebar(storage: Storage | undefined): SidebarSpec | null {
  try {
    const text = storage?.getItem(SIDEBAR_KEY);
    const value: unknown = text ? JSON.parse(text) : null;
    return isSidebar(value) ? { form: value.form, width: clampWidth(value.width) } : null;
  } catch {
    return null;
  }
}

function readInspector(storage: Storage | undefined): InspectorSpec | null {
  try {
    const text = storage?.getItem(INSPECTOR_KEY);
    const value: unknown = text ? JSON.parse(text) : null;
    if (typeof value !== "object" || value === null) return null;
    const v: { width?: unknown } = value;
    return typeof v.width === "number" ? { width: clampInspector(v.width) } : null;
  } catch {
    return null;
  }
}

function unavailable(): SessionCommandError {
  return new SessionCommandError({ code: "store_failed", message: "state.db could not be opened" });
}

export function fakeLayout(options: { storage?: Storage } = {}): FakeLayout {
  const byClass = new Map<LayoutClass, ClassRatios>();
  const ratiosFor = (device: LayoutClass): ClassRatios => {
    let result = byClass.get(device);
    if (result) return result;
    const text = options.storage?.getItem(`e2e.tauminus.paneRatios.${device}`);
    try {
      const stored: unknown = text ? JSON.parse(text) : {};
      result = {};
      if (stored && typeof stored === "object") {
        for (const [tab, records] of Object.entries(stored)) {
          if (!records || typeof records !== "object") continue;
          result[tab] = Object.fromEntries(
            Object.entries(records).filter(
              (pair): pair is [string, number[]] =>
                Array.isArray(pair[1]) && pair[1].every((n: unknown) => typeof n === "number"),
            ),
          );
        }
      }
    } catch {
      result = {};
    }
    byClass.set(device, result);
    return result;
  };
  const saved = new Map<LayoutClass, OpenBranchesSpec>();
  let sidebar: SidebarSpec | null | undefined;
  let inspector: InspectorSpec | null | undefined;
  let saves = 0;
  let failing = false;
  return {
    async paneRatios(device) {
      if (failing) throw unavailable();
      return structuredClone(ratiosFor(device));
    },
    async savePaneRatios(device, tab, ratios) {
      if (failing) throw unavailable();
      const current = ratiosFor(device);
      if (Object.keys(ratios).length) current[tab] = structuredClone(ratios);
      else delete current[tab];
      options.storage?.setItem(`e2e.tauminus.paneRatios.${device}`, JSON.stringify(current));
    },
    get saves() {
      return saves;
    },
    fail(value) {
      failing = value;
    },
    async openBranches(device = "desktop") {
      if (failing) throw unavailable();
      const branches =
        saved.get(device) ??
        read(options.storage, device === "desktop" ? KEY : KEY + ".phone") ??
        DEFAULT;
      saved.set(device, branches);
      return structuredClone(branches);
    },
    async saveOpenBranches(branches, device = "desktop") {
      if (failing) throw unavailable();
      check(branches);
      saves += 1;
      saved.set(device, structuredClone(branches));
      try {
        options.storage?.setItem(
          device === "desktop" ? KEY : KEY + ".phone",
          JSON.stringify(branches),
        );
      } catch {
        // A full or blocked storage keeps the value in memory only.
      }
    },
    async sidebar() {
      if (failing) throw unavailable();
      if (sidebar === undefined) sidebar = readSidebar(options.storage) ?? null;
      return sidebar && { ...sidebar };
    },
    async saveSidebar(spec) {
      if (failing) throw unavailable();
      if (spec.form !== "tree" && spec.form !== "rail") {
        throw new SessionCommandError({
          code: "invalid_argument",
          message: `unknown sidebar form ${JSON.stringify(spec.form)}`,
        });
      }
      checkWidth(spec.width);
      saves += 1;
      sidebar = { form: spec.form, width: clampWidth(spec.width) };
      try {
        options.storage?.setItem(SIDEBAR_KEY, JSON.stringify(sidebar));
      } catch {
        // A full or blocked storage keeps the value in memory only.
      }
    },
    async inspector() {
      if (failing) throw unavailable();
      if (inspector === undefined) inspector = readInspector(options.storage) ?? null;
      return inspector && { ...inspector };
    },
    async saveInspector(spec) {
      if (failing) throw unavailable();
      checkWidth(spec.width);
      saves += 1;
      inspector = { width: clampInspector(spec.width) };
      try {
        options.storage?.setItem(INSPECTOR_KEY, JSON.stringify(inspector));
      } catch {
        // A full or blocked storage keeps the value in memory only.
      }
    },
  };
}
