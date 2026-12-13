// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { rulesFromStorage } from "./parent-roles.ts";
import { rolesKey } from "@/features/orchestration/plan.ts";

class MapStorage extends Map<string, string> implements Storage {
  get length() {
    return this.size;
  }
  key(i: number) {
    return Array.from(this.keys())[i] ?? null;
  }
  getItem(key: string) {
    return this.get(key) ?? null;
  }
  setItem(key: string, value: string) {
    this.set(key, value);
  }
  removeItem(key: string) {
    this.delete(key);
  }
}

it("keeps per-host opt-outs and ignores invalid stored commands", () => {
  const sessionStorage = new MapStorage();
  const previous = sessionStorage.getItem(rolesKey);
  try {
    const entries = {
      [JSON.stringify([null, "claude"])]: { enabled: false, role: "both" },
      [JSON.stringify(["ssh", "agy"])]: { enabled: true, role: "worker" },
      [JSON.stringify([null, "x bad"])]: { enabled: true, role: "parent" },
      broken: { enabled: true, role: "both" },
    };
    sessionStorage.setItem(rolesKey, JSON.stringify(entries));
    expect(rulesFromStorage(sessionStorage)).toEqual([
      { hostId: null, command: "claude", enabled: false, role: "both" },
      { hostId: "ssh", command: "agy", enabled: true, role: "worker" },
    ]);
  } finally {
    if (previous === null) sessionStorage.removeItem(rolesKey);
    else sessionStorage.setItem(rolesKey, previous);
  }
});
