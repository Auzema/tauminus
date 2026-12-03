// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { HostLinks, failedListing, relistFor } from "./host-links.ts";
import { panelOf } from "./project-browser.ts";

// The dialog moves between two saved hosts whose logins ask a question, and
// a folder browser is mounted for the host on show. The model drives the real
// HostLinks and the rule a browser follows (`relistFor`) through every order
// of: Reconnect, switching away and back (a remount: the old instance's
// callbacks are dropped), the login's question arriving, being answered or
// declined, and a listing coming back. The checks are stated against the
// server, apart from the code under test:
//
//   M1 After the login of host H succeeded and the answers settled, H's
//      browser, if mounted, shows folders, never Reconnect.
//   M2 A browser mounted for H lists under H's current epoch, however many
//      logins finished while it was away or mounted.
//   M3 An attempt that was replaced never logs in.
//   M4 Rows on show were listed under the host's current epoch, by a listing
//      that succeeded. A listing that fails (denied, timed out) under a newer
//      epoch replaces them with the failure; it never falls back to the rows
//      of an older epoch. A navigation whose folder refuses to open keeps
//      only rows of the current epoch.

type HostName = "A" | "B";
const HOSTS: readonly HostName[] = ["A", "B"];
type Answer = "ok" | "offline" | "denied" | "timedOut";

interface Login {
  readonly id: number;
  readonly host: HostName;
  readonly asked: boolean;
}

interface Request {
  readonly mount: number;
  readonly ask: number;
  /** What the server said when the listing was asked. */
  readonly answer: Answer;
  /** A navigation to another folder, not a refresh of the same one. */
  readonly nav: boolean;
  /** The host's epoch when it was asked. */
  readonly under: number;
}

interface Browser {
  readonly host: HostName;
  readonly mount: number;
  readonly listedUnder: number;
  readonly asked: number;
  readonly kind: "loading" | "ready" | "offline" | "failed";
  /** The epoch the rows on show were listed under; none without rows. */
  readonly rowsEpoch: number | undefined;
}

interface World {
  readonly shown: HostName;
  /** The server accepts the connection. */
  readonly loggedIn: Readonly<Record<HostName, boolean>>;
  /** What listing the server gives once the host accepts: folders, a refusal or silence. */
  readonly mode: Readonly<Record<HostName, "ok" | "denied" | "slow">>;
  /** A check found the shown host disconnected. */
  readonly dropped: boolean;
  readonly logins: readonly Login[];
  readonly requests: readonly Request[];
  readonly browser: Browser;
  readonly mounts: number;
  readonly moves: readonly string[];
}

interface Run {
  world: World;
  links: HostLinks;
}

const MOVES = [
  "click",
  "toA",
  "toB",
  "ask",
  "answer",
  "decline",
  "deliver",
  "deliverLast",
  "drop",
  "revoke",
  "slow",
  "heal",
  "navigate",
] as const;
type Move = (typeof MOVES)[number];

function serverSays(world: World, host: HostName): Answer {
  if (!world.loggedIn[host]) return "offline";
  const mode = world.mode[host];
  return mode === "ok" ? "ok" : mode === "denied" ? "denied" : "timedOut";
}

function mount(links: HostLinks, world: World, host: HostName): World {
  const mounts = world.mounts + 1;
  const under = links.link(host).epoch;
  const browser: Browser = {
    host,
    mount: mounts,
    listedUnder: under,
    asked: 1,
    kind: "loading",
    rowsEpoch: undefined,
  };
  return {
    ...world,
    shown: host,
    dropped: false,
    mounts,
    browser,
    requests: [
      ...world.requests,
      { mount: mounts, ask: 1, answer: serverSays(world, host), nav: false, under },
    ],
  };
}

/** The effect of the browser: it lists again when its host moved on since it listed. */
function settle(links: HostLinks, world: World): World {
  const { browser } = world;
  const epoch = links.link(browser.host).epoch;
  if (!relistFor(browser.listedUnder, epoch)) return world;
  const asked = browser.asked + 1;
  return {
    ...world,
    // A refresh: the rows of the earlier epoch go, whatever the answer will be.
    browser: { ...browser, listedUnder: epoch, asked, kind: "loading", rowsEpoch: undefined },
    requests: [
      ...world.requests,
      {
        mount: browser.mount,
        ask: asked,
        answer: serverSays(world, browser.host),
        nav: false,
        under: epoch,
      },
    ],
  };
}

function deliver(links: HostLinks, world: World, request: Request): World {
  const rest = world.requests.filter((r) => r !== request);
  const { browser } = world;
  // A listing for an unmounted browser or a superseded ask lands nowhere.
  if (request.mount !== browser.mount || request.ask !== browser.asked) {
    return { ...world, requests: rest };
  }
  if (request.answer === "ok") {
    return {
      ...world,
      requests: rest,
      browser: { ...browser, kind: "ready", rowsEpoch: request.under },
    };
  }
  const epoch = links.link(browser.host).epoch;
  const outcome = failedListing({
    unavailable: request.answer === "offline",
    timedOut: request.answer === "timedOut",
    fallback: false,
    refresh: !request.nav,
    keepable: browser.rowsEpoch !== undefined && browser.rowsEpoch === epoch,
  });
  const next: Browser =
    outcome === "keep"
      ? { ...browser, kind: "ready" }
      : {
          ...browser,
          kind: outcome === "offline" ? "offline" : "failed",
          rowsEpoch: undefined,
        };
  return { ...world, requests: rest, browser: next };
}

function step(run: Run, move: Move): Run | undefined {
  const { links } = run;
  let world = run.world;
  const log = [...world.moves, move];
  const here = world.browser.host;
  switch (move) {
    case "toA":
    case "toB": {
      const to: HostName = move === "toA" ? "A" : "B";
      if (to === here) return undefined;
      world = mount(links, world, to);
      break;
    }
    case "click": {
      // Reconnect is offered by a browser that shows offline, or when a check found the host disconnected.
      if (world.browser.kind !== "offline" && !world.dropped) return undefined;
      const { id, replaced } = links.begin(here);
      let logins = world.logins;
      if (replaced !== undefined) logins = logins.filter((l) => l.id !== replaced);
      world = { ...world, logins: [...logins, { id, host: here, asked: false }] };
      break;
    }
    case "ask": {
      // The question of an attempt that is still the current one arrives.
      const target = world.logins.find((l) => !l.asked);
      if (!target) return undefined;
      world = {
        ...world,
        logins: world.logins.map((l) => (l === target ? { ...l, asked: true } : l)),
      };
      break;
    }
    case "answer":
    case "decline": {
      const target = world.logins.find((l) => l.asked);
      if (!target) return undefined;
      world = { ...world, logins: world.logins.filter((l) => l !== target) };
      if (move === "answer") {
        // The server logs in; the dialog applies it by host and attempt.
        world = { ...world, loggedIn: { ...world.loggedIn, [target.host]: true } };
        const applied = links.succeed(target.host, target.id);
        if (!applied) throw new Error("M3 a replaced attempt logged in");
        if (target.host === here) world = { ...world, dropped: false };
      } else {
        links.fail(target.host, target.id, "the login was cancelled");
      }
      break;
    }
    case "deliver":
    case "deliverLast": {
      const request = move === "deliver" ? world.requests[0] : world.requests.at(-1);
      if (!request) return undefined;
      world = deliver(links, world, request);
      break;
    }
    case "drop":
      // A check of another path finds the host disconnected.
      if (world.dropped || !world.loggedIn[here]) return undefined;
      world = { ...world, dropped: true, loggedIn: { ...world.loggedIn, [here]: false } };
      break;
    case "revoke":
    case "slow":
    case "heal": {
      const mode = move === "revoke" ? "denied" : move === "slow" ? "slow" : "ok";
      if (world.mode[here] === mode) return undefined;
      world = { ...world, mode: { ...world.mode, [here]: mode } };
      break;
    }
    case "navigate": {
      // Opening another folder: its rows stay on show only while they are current.
      if (world.browser.kind !== "ready") return undefined;
      const { browser } = world;
      const asked = browser.asked + 1;
      const current = browser.rowsEpoch === links.link(here).epoch;
      world = {
        ...world,
        browser: {
          ...browser,
          asked,
          kind: "loading",
          rowsEpoch: current ? browser.rowsEpoch : undefined,
        },
        requests: [
          ...world.requests,
          {
            mount: browser.mount,
            ask: asked,
            answer: serverSays(world, here),
            nav: true,
            under: links.link(here).epoch,
          },
        ],
      };
      break;
    }
  }
  world = settle(links, world);
  return { world: { ...world, moves: log }, links };
}

function replay(moves: readonly Move[]): Run {
  const links = new HostLinks();
  const world = mount(
    links,
    {
      shown: "A",
      loggedIn: { A: true, B: true },
      mode: { A: "ok", B: "ok" },
      dropped: false,
      logins: [],
      requests: [],
      browser: {
        host: "A",
        mount: 0,
        listedUnder: 0,
        asked: 0,
        kind: "loading",
        rowsEpoch: undefined,
      },
      mounts: 0,
      moves: [],
    },
    "A",
  );
  let run: Run = { world, links };
  for (const move of moves) {
    const next = step(run, move);
    if (!next) throw new Error(`${move} is not possible`);
    run = next;
  }
  return run;
}

/** Every listing is answered: the state the user ends up seeing. */
function drained(run: Run): World {
  let world = run.world;
  for (const request of world.requests) world = deliver(run.links, world, request);
  return world;
}

function violation(run: Run): string | undefined {
  const { links } = run;
  const epoch = (host: HostName) => links.link(host).epoch;
  // M4 holds at every step, not only once the listings settle.
  const now = run.world.browser;
  if (now.rowsEpoch !== undefined && now.rowsEpoch !== epoch(now.host)) {
    return "M4 rows of an older epoch are on show";
  }
  const world = drained(run);
  const { browser } = world;
  if (browser.listedUnder !== epoch(browser.host)) {
    return "M2 the browser listed under an older epoch";
  }
  if (browser.kind === "ready" && browser.rowsEpoch !== epoch(browser.host)) {
    return "M4 rows of an older epoch are on show once the listings settled";
  }
  const kind = browser.kind === "failed" ? "failed" : browser.kind;
  if (world.loggedIn[browser.host] && panelOf(kind, world.dropped) === "reconnect") {
    return "M1 logged in, and the browser still offers Reconnect";
  }
  return undefined;
}

function key(world: World, links: HostLinks): string {
  return JSON.stringify([
    world.shown,
    world.loggedIn,
    world.mode,
    world.dropped,
    world.logins.map((l) => [l.id, l.host, l.asked]),
    world.requests,
    world.browser,
    HOSTS.map((h) => links.link(h)),
  ]);
}

describe("host connection state against the model", () => {
  it("never leaves a mounted browser offline after its host logged in", () => {
    const started = Date.now();
    const seen = new Set<string>();
    let frontier: Move[][] = [[]];
    const wrong: string[] = [];
    let states = 0;
    for (let depth = 0; depth < 9 && wrong.length === 0; depth += 1) {
      const next: Move[][] = [];
      for (const path of frontier) {
        for (const move of MOVES) {
          const run = (() => {
            const base = replay(path);
            return step(base, move);
          })();
          if (!run) continue;
          const id = key(run.world, run.links);
          if (seen.has(id)) continue;
          seen.add(id);
          states += 1;
          const bad = violation(run);
          if (bad) wrong.push(`${bad}: ${[...path, move].join(" > ")}`);
          next.push([...path, move]);
        }
      }
      frontier = next;
    }
    expect(wrong.slice(0, 3)).toEqual([]);
    expect(states).toBeGreaterThan(200);
    expect(Date.now() - started).toBeLessThan(8000);
  });

  it("ignores the result of a replaced attempt", () => {
    const links = new HostLinks();
    const first = links.begin("A");
    const second = links.begin("A");
    expect(second.replaced).toBe(first.id);
    expect(links.succeed("A", first.id)).toBe(false);
    expect(links.link("A").epoch).toBe(0);
    expect(links.succeed("A", second.id)).toBe(true);
    expect(links.link("A").epoch).toBe(1);
    expect(links.link("B").epoch).toBe(0);
  });

  it("keeps a host's attempt when another host's ends", () => {
    const links = new HostLinks();
    const a = links.begin("A");
    const b = links.begin("B");
    links.fail("B", b.id, "no");
    expect(links.isCurrent("A", a.id)).toBe(true);
    expect(links.link("B").failure).toBe("no");
  });
});
