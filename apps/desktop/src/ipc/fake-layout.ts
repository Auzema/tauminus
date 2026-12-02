// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The device layout in memory for tests and the `e2e` build. It keeps the
// backend's bounds (at most 512 flipped nodes, none twice). The `e2e` build
// keeps it in session storage, so a reload finds the open branches as a
// restart does.

import { MAX_FLIPPED, type LayoutClient, type OpenBranchesSpec } from "./layout.ts";
import { SessionCommandError } from "./sessions.ts";

const KEY = "tauminus.e2e.layout";
const DEFAULT: OpenBranchesSpec = { hostsOpen: true, projectsOpen: false, flipped: [] };

export interface FakeLayout extends LayoutClient {
  /** How many saves the client took, for tests. */
  readonly saves: number;
  /** Makes the next calls fail, as a store that cannot be opened would. */
  fail(failing: boolean): void;
}

function check(branches: OpenBranchesSpec): void {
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

function read(storage: Storage | undefined): OpenBranchesSpec | undefined {
  try {
    const text = storage?.getItem(KEY);
    const value: unknown = text ? JSON.parse(text) : undefined;
    return isBranches(value) ? value : undefined;
  } catch {
    return undefined;
  }
}

function unavailable(): SessionCommandError {
  return new SessionCommandError({ code: "store_failed", message: "state.db could not be opened" });
}

export function fakeLayout(options: { storage?: Storage } = {}): FakeLayout {
  let saved = read(options.storage);
  let saves = 0;
  let failing = false;
  return {
    get saves() {
      return saves;
    },
    fail(value) {
      failing = value;
    },
    async openBranches() {
      if (failing) throw unavailable();
      return structuredClone(saved ?? DEFAULT);
    },
    async saveOpenBranches(branches) {
      if (failing) throw unavailable();
      check(branches);
      saves += 1;
      saved = structuredClone(branches);
      try {
        options.storage?.setItem(KEY, JSON.stringify(saved));
      } catch {
        // A full or blocked storage keeps the value in memory only.
      }
    },
  };
}
