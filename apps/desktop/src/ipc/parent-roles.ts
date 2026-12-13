// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands } from "./bindings.ts";
import { hasNativeWindow } from "./lifecycle.ts";
import { readPreferences } from "@/features/orchestration/plan.ts";

export function rulesFromStorage(storage: Storage | undefined) {
  return Array.from(readPreferences(storage)).flatMap(([key, choice]) => {
    try {
      const fields: unknown = JSON.parse(key);
      if (!Array.isArray(fields) || fields.length !== 2) return [];
      const [hostId, command] = fields as unknown[];
      if (
        (hostId !== null && typeof hostId !== "string") ||
        typeof command !== "string" ||
        !/^[a-z0-9_-]+$/iu.test(command)
      )
        return [];
      return [{ hostId, command, enabled: choice.enabled, role: choice.role }];
    } catch {
      return [];
    }
  });
}

/** Sync device-local role choices before opening an interactive parent. */
export function watchParentRoles(storage: Storage | undefined) {
  if (!hasNativeWindow()) return () => undefined;
  let last = Promise.resolve();
  const publish = () => {
    const rules = rulesFromStorage(storage);
    last = last
      .then(async () => {
        const response = await commands.orchestra(JSON.stringify({ action: "roles", rules }));
        if (response.status === "error") throw new Error("Could not update the CLI roles.");
      })
      .catch(() => {
        window.dispatchEvent(new Event("tauminus-roles-error"));
      });
  };
  publish();
  window.addEventListener("tauminus-roles-changed", publish);
  window.addEventListener("storage", publish);
  return () => {
    window.removeEventListener("tauminus-roles-changed", publish);
    window.removeEventListener("storage", publish);
  };
}
