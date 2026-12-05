// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Every order of up to five events over one host and three sessions: a rescan,
// an Attach from the row as it shows, the host ending a session, a tab
// closing, and Show more of the Unassigned group. The inventory store,
// `indexSessions` and `lostSessions` are the real ones. The host, its
// verified-key attach and the tabs are a model of a few lines, written apart
// from them, and every step is checked against it:
//
//   1. a key has at most one tab, and an open key has no row;
//   2. a row is one of the sessions the last scan listed, once, in its own
//      place ($0 in its project, $1 and $2 waiting), and never one the scan
//      did not list. Each list shows its pages in scan order (a page is one
//      row here) and counts the rest, the group counts every session that
//      waits, and with pages enough every session shows;
//   3. a row's Attach asks for its own key and creation time, and a session
//      the host no longer has fails to attach, so a stale row opens a tab
//      that says failed and never another session;
//   4. a tab is lost exactly when a scan listed its session once and the
//      last scan does not, with a history of one key, since a tab's key is
//      pinned in the store as the panel does.
//
// The Attach here is the contract of `attachRuntimeSession` (the key is
// checked on the host, an open key is selected), not its code: the real path
// is tested through the shell in HostsPanel.sessions.test.tsx.

import { describe, expect, it } from "vitest";

import type { ProjectView, SessionInventoryClient, SessionInventoryView } from "@/ipc/index.ts";

import { InventoryStore, lostSessions, sessionKey } from "./inventory-store.ts";
import { indexSessions } from "./session-rows.ts";

type Listed = SessionInventoryView["sessions"][number];

const HOST = "dev";
const INSTANCE = "tmux:1:2";
const IDS = ["$0", "$1", "$2"] as const;
const WITNESS: Record<string, number> = { $0: 100, $1: 101, $2: 102 };
/** A page of a list is one row, so a second session of a list is on its next page. */
const PAGE = 1;
const PROJECT: ProjectView = {
  id: "api",
  host: HOST,
  hostKnown: true,
  path: "/srv/api",
  name: "api",
  origin: { kind: "manual" },
  order: 0,
  home: false,
};

function listed(id: string): Listed {
  return {
    runtime: "tmux",
    instance: INSTANCE,
    id,
    witness: WITNESS[id] ?? null,
    name: `session ${id}`,
    attached: 0,
    space: null,
    metadataUnavailable: false,
    windows: [],
    paneDirectories: [],
    // `$0` is in a project; `$1` and `$2` wait.
    placement:
      id === "$0"
        ? { kind: "project", projectId: "api", confirmed: false }
        : { kind: "unassigned", reason: "Window 0 is outside every project" },
  };
}

type Event = "rescan" | "attach$0" | "attach$1" | "attach$2" | "end$0" | "close" | "more";
const EVENTS: readonly Event[] = [
  "rescan",
  "attach$0",
  "attach$1",
  "attach$2",
  "end$0",
  "close",
  "more",
];

type Tab = { state: "running" | "failed" };

/** What the model says, and the real parts it is compared with. */
class World {
  /** The sessions the host has. */
  host = new Set<string>(IDS);
  /** The sessions the last scan listed, and every one a scan ever listed. */
  last: Set<string> | undefined;
  everListed = new Set<string>();
  /** Pages of the Unassigned list shown. */
  pages = 1;
  /** The tabs by session key, in the order they opened. */
  tabs = new Map<string, Tab>();
  /** The keys a click was made on and what the host answered. */
  asked: { key: string; ok: boolean }[] = [];
  readonly store: InventoryStore;

  constructor() {
    const client: SessionInventoryClient = {
      get: () => Promise.resolve(this.#answer()),
      scan: () => {
        const answer = this.#answer();
        this.last = new Set(this.host);
        for (const id of this.host) this.everListed.add(id);
        return Promise.resolve(answer);
      },
    };
    // A history of one key: only what a scan lists and what a tab holds is kept.
    this.store = new InventoryStore(client, undefined, undefined, { seenMax: 1 });
  }

  #answer(): SessionInventoryView {
    return {
      scanning: false,
      scannedMs: 1,
      runtimes: [],
      sessions: IDS.filter((id) => this.host.has(id)).map(listed),
      skipped: 0,
      unassigned: null,
      new: 0,
      spaces: [],
      failure: null,
    };
  }

  /** The rows the tree shows now, from the real code. */
  rows() {
    const open = new Set(this.tabs.keys());
    const pages = new Map([[HOST, { proposed: 1, unassigned: this.pages }]]);
    const index = indexSessions(this.store.getSnapshot(), [PROJECT], open, true, pages, PAGE);
    return index.get(HOST);
  }

  async apply(event: Event): Promise<void> {
    await this.#step(event);
    // The panel tells the store the open keys after each change.
    this.store.pin(new Set(this.tabs.keys()));
  }

  async #step(event: Event): Promise<void> {
    switch (event) {
      case "rescan":
        await this.store.scan(HOST);
        return;
      case "end$0":
        this.host.delete("$0");
        return;
      case "more":
        this.pages += 1;
        return;
      case "close": {
        const first = this.tabs.keys().next();
        if (!first.done) this.tabs.delete(first.value);
        return;
      }
      default: {
        const id = event.slice("attach".length);
        const rows = this.rows();
        const row = [...(rows?.proposed.get("api") ?? []), ...(rows?.unassigned ?? [])].find(
          (r) => r.id === id,
        );
        // No row shown, nothing to click.
        if (!row) return;
        // The host checks the key and the creation time the row carries.
        const ok = this.host.has(row.id) && row.witness === WITNESS[row.id];
        this.asked.push({ key: row.key, ok });
        if (this.tabs.has(row.key)) return;
        this.tabs.set(row.key, { state: ok ? "running" : "failed" });
      }
    }
  }

  /** What is wrong with the rows, tabs and lost marks now, as sentences; none when all is right. */
  problems(): string[] {
    const wrong: string[] = [];
    const that = (ok: boolean, what: string) => {
      if (!ok) wrong.push(what);
    };
    const keys = new Set(IDS.map((id) => sessionKey(HOST, INSTANCE, id)));
    const rows = this.rows();
    const proposed = rows?.proposed.get("api") ?? [];
    const shown = [...proposed, ...(rows?.unassigned ?? [])];
    // 1. one tab per key, and an open key has no row.
    for (const row of shown) that(!this.tabs.has(row.key), `open ${row.id} has a row`);
    // 2. rows are what the last scan listed and no tab holds, once, in their
    // place, and each list shows its pages in scan order and counts the rest.
    const eligible = IDS.filter(
      (id) => this.last?.has(id) && !this.tabs.has(sessionKey(HOST, INSTANCE, id)),
    );
    const placed = eligible.filter((id) => id === "$0");
    const waiting = eligible.filter((id) => id !== "$0");
    const expected = [...placed.slice(0, PAGE), ...waiting.slice(0, PAGE * this.pages)];
    that(
      JSON.stringify(shown.map((r) => r.id)) === JSON.stringify(expected),
      `rows ${shown.map((r) => r.id).join(",")} but the scan left ${expected.join(",")}`,
    );
    that(
      (rows?.moreUnassigned ?? 0) === Math.max(0, waiting.length - PAGE * this.pages),
      `the count of the rest of the waiting list is ${rows?.moreUnassigned}`,
    );
    that((rows?.waiting ?? 0) === waiting.length, `the group counts ${rows?.waiting}`);
    // Every session is reachable: with pages enough each one shows.
    if (this.pages >= IDS.length)
      that(shown.length === eligible.length, "a session is out of reach");
    for (const row of shown)
      that(proposed.includes(row) === (row.id === "$0"), `place of ${row.id}`);
    // 3. every click carried a key of the universe; a session the host lacked failed.
    for (const ask of this.asked) that(keys.has(ask.key), "a click asked for a stranger");
    for (const [key, tab] of this.tabs) {
      // The tab opened by the last click on its key, which the host answered.
      const asked = this.asked.findLast((a) => a.key === key);
      that(asked !== undefined, "a tab without a click");
      that(tab.state === (asked?.ok ? "running" : "failed"), `tab state of ${key}`);
    }
    // 4. a tab is lost exactly when a scan listed its session once and the
    // last scan does not, however small the history is: the tabs' keys are pinned.
    const lost = lostSessions(this.store.state(HOST));
    for (const id of IDS) {
      const key = sessionKey(HOST, INSTANCE, id);
      if (!this.tabs.has(key)) continue;
      const model = this.everListed.has(id) && this.last !== undefined && !this.last.has(id);
      that(lost.has(key) === model, `lost ${id}: system ${lost.has(key)}, model ${model}`);
    }
    return wrong;
  }
}

describe("every order of rescans, attaches, ended sessions and closed tabs", () => {
  it("keeps one tab per key, rows that are the last scan's and lost marks that match", async () => {
    let frontier: Event[][] = [[]];
    let runs = 0;
    for (let length = 1; length <= 5; length++) {
      const next: Event[][] = [];
      for (const prefix of frontier) {
        for (const event of EVENTS) {
          const trail = [...prefix, event];
          next.push(trail);
          const world = new World();
          // oxlint-disable-next-line no-await-in-loop -- each order runs alone
          for (const step of trail) await world.apply(step);
          // Checked at the end of the order, which also holds each step before it:
          // every prefix is an order of its own.
          expect({ trail: trail.join(" > "), wrong: world.problems() }).toEqual({
            trail: trail.join(" > "),
            wrong: [],
          });
          runs += 1;
        }
      }
      frontier = next;
    }
    expect(runs).toBe([1, 2, 3, 4, 5].reduce((sum, n) => sum + EVENTS.length ** n, 0));
  });
});
