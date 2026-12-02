// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What an e2e scenario puts in the in-memory hosts and projects before the
// app boots (see e2e/fixtures). Only the `e2e` build loads this module. A
// test sets `window.tauminusSeed` from an init script; no seed means the
// empty start every spec had before.

import type { HostInput, GroupInput } from "./hosts.ts";
import type { ProjectsClient } from "./projects.ts";

export interface SeedProject {
  /** A seeded host's id, or `null` for This computer. */
  host: string | null;
  path: string;
  name: string;
}

export interface Seed {
  groups: readonly (GroupInput & { id: string })[];
  hosts: readonly (HostInput & { id: string })[];
  projects: readonly SeedProject[];
  /** This computer's home folder; it writes Windows paths. */
  home?: string;
}

declare global {
  /** Set by a test's init script before the app loads. */
  var tauminusSeed: Seed | undefined;
}

/** The seed a test asked for, if any. */
export function readSeed(): Seed | undefined {
  return globalThis.tauminusSeed;
}

/**
 * Projects for the e2e build: This computer's home and, with a seed, its
 * projects. Each seeded folder is declared to exist; `add` runs the same
 * checks as a user's. O(P) for P seeded projects.
 */
export async function fakeSeededProjects(): Promise<ProjectsClient> {
  const { fakeProjects } = await import("./fake-projects.ts");
  const seed = readSeed();
  if (!seed) return fakeProjects({ home: "/home/me" });
  const hostIds = seed.hosts.map((h) => h.id);
  const client = fakeProjects({
    ...(seed.home === undefined ? { home: "/home/me" } : { home: seed.home, localWindows: true }),
    folders: seed.projects.map((p) => ({ host: p.host, path: p.path })),
    hosts: () => hostIds,
  });
  for (const project of seed.projects) {
    // oxlint-disable-next-line no-await-in-loop -- the fake orders projects as they are added
    await client.add({ host: project.host, path: project.path, name: project.name });
  }
  return client;
}
