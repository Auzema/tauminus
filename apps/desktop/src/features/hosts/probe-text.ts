// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { InventoryView } from "@/ipc/preflight.ts";

type Fact = InventoryView["probes"][number]["data"][number];

/**
 * A program by name and version, as the reference lists them: "bash 5.2.15",
 * not "5.2.15". A version that already starts with the name ("zsh 5.9", as
 * `zsh --version` says it) is kept as it is.
 */
export function factText(fact: Pick<Fact, "name" | "version">): string {
  const name = fact.name.replace(/\.exe$/iu, "");
  if (!fact.version) return name;
  return fact.version.toLowerCase().startsWith(name.toLowerCase())
    ? fact.version
    : `${name} ${fact.version}`;
}
