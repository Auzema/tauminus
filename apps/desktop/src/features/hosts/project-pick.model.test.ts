// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The reducer of project-pick.ts against a REFERENCE MODEL, on every
// sequence of up to seven events.
//
// The model is a fold over the ordered log of what happened: what the user
// did, when each request was issued, and what each one answered, each with a
// timestamp. It is written apart from the reducer: it does not use its
// counters, its tokens or its path comparison, and it states the rules as
// they read in the header of project-pick.ts:
//
//   currentness  a reply counts only if nothing the user did, and no login,
//                has happened since its request was issued;
//   I8           a denial or a down host, once observed, stands until a
//                check issued AFTER the observation answers ok;
//   I9           an answer applies to the field only if its path is the
//                field's path, where a relative and an absolute path differ.
//
// From the log it computes what the dialog should show: the selected text,
// the verdict, and whether Add is enabled. Every state the reducer reaches
// is compared with it, and the first difference is printed with the shortest
// sequence of events that leads to it.

import { describe, expect, it } from "vitest";

import {
  type Answer,
  type Effect,
  type ListingResult,
  type PickEvent,
  type PickState,
  canSave,
  initialPick,
  reducePick,
} from "./project-pick.ts";

type Kind = "ok" | "denied" | "down" | "missing" | "invalid";
type Listed = "listed" | "denied" | "offline" | "failed";

/** What a backend answers, as the dialog shows it. */
type Shown = Kind | "pending" | "none";

const TEXT: Record<Shown, string> = {
  ok: "Folder found",
  denied: "the folder cannot be read",
  down: "not connected",
  missing: "the folder does not exist",
  invalid: "Use a full path",
  pending: "Checking the folder",
  none: "",
};

// ---- the reference model --------------------------------------------------

type Entry =
  | { t: number; e: "edit"; text: string }
  | { t: number; e: "pick" | "navigate"; path: string }
  | { t: number; e: "drop" | "reconnect" }
  | {
      t: number;
      e: "issue";
      id: number;
      source: "field" | "row" | "listing";
      path: string;
      open: boolean;
    }
  | { t: number; e: "reply"; id: number; kind: Kind }
  | { t: number; e: "reply"; id: number; listed: Listed };

interface Request {
  source: "field" | "row" | "listing";
  path: string;
  open: boolean;
  t: number;
  edits: number;
  actions: number;
  rounds: number;
  answered: boolean;
}

interface Cand {
  kind: Kind;
  /** When the request that gave it was issued. */
  at: number;
}

interface Model {
  text: string;
  edits: number;
  actions: number;
  rounds: number;
  requests: Map<number, Request>;
  /** For a path (or "*" for the host): when its newest denial or down answer was observed. */
  bad: Map<string, number>;
  /** When each request that the host answered (anything but a down host) was issued. */
  reach: number[];
  /** For a path, when each request that answered ok about it was issued. */
  oks: Map<string, number[]>;
  /** The answers about the field's own path since it last changed. */
  cands: Cand[];
  nav: { path: string; kind: Kind } | undefined;
  navAt: number;
}

/** The folder a path names: absolute paths drop empty segments, relative ones stay relative. */
function same(path: string): string {
  const body = path.split("/").filter(Boolean).join("/");
  return path.startsWith("/") ? `/${body}` : body;
}

function fold(log: readonly Entry[]): Model {
  const m: Model = {
    text: "",
    edits: 0,
    actions: 0,
    rounds: 0,
    requests: new Map(),
    bad: new Map(),
    reach: [],
    oks: new Map(),
    cands: [],
    nav: undefined,
    navAt: 0,
  };
  for (const entry of log) {
    switch (entry.e) {
      case "edit":
        m.text = entry.text;
        m.edits += 1;
        m.actions += 1;
        m.cands = [];
        m.nav = undefined;
        break;
      case "pick":
      case "navigate":
        m.actions += 1;
        m.nav = undefined;
        break;
      case "drop":
        m.actions += 1;
        m.bad.set("*", entry.t);
        m.nav = undefined;
        m.cands = [{ kind: "down", at: entry.t }];
        break;
      case "reconnect":
        m.rounds += 1;
        m.actions += 1;
        m.edits += 1;
        m.bad.clear();
        m.reach = [];
        m.oks.clear();
        m.cands = [];
        m.nav = undefined;
        break;
      case "issue":
        m.requests.set(entry.id, {
          source: entry.source,
          path: entry.path,
          open: entry.open,
          t: entry.t,
          edits: m.edits,
          actions: m.actions,
          rounds: m.rounds,
          answered: false,
        });
        break;
      case "reply":
        answer(m, entry);
        break;
    }
  }
  return m;
}

function answer(m: Model, entry: Extract<Entry, { e: "reply" }>): void {
  const req = m.requests.get(entry.id);
  if (!req || req.answered) return;
  req.answered = true;
  const live =
    req.rounds === m.rounds &&
    (req.source === "field" ? req.edits === m.edits : req.actions === m.actions);
  if (!live) return;
  const here = same(m.text);
  const about = same(req.path);
  // Whatever it was about, an answer from the host says the host is up.
  const reached = "kind" in entry ? entry.kind !== "down" : entry.listed === "denied";
  if (reached) m.reach.push(req.t);
  if ("kind" in entry && entry.kind === "ok") {
    const key = req.source === "field" ? here : about;
    m.oks.set(key, [...(m.oks.get(key) ?? []), req.t]);
  }
  if (req.source === "field" && "kind" in entry) {
    const k = entry.kind;
    m.cands.push({ kind: k, at: req.t });
    if (k === "denied") m.bad.set(here, entry.t);
    if (k === "down") m.bad.set("*", entry.t);
    return;
  }
  if (req.source === "row" && "kind" in entry) {
    const k = entry.kind;
    if (k === "denied") {
      m.bad.set(about, entry.t);
      if (about === here) m.cands.push({ kind: "denied", at: req.t });
      m.nav = undefined;
      return;
    }
    if (k === "down") {
      m.bad.set("*", entry.t);
      m.cands.push({ kind: "down", at: req.t });
    }
    if (req.open) {
      // The check of the field's own folder is an answer about it, apart from the listing.
      if (about === here && k !== "down") m.cands.push({ kind: k, at: req.t });
      m.nav = { path: req.path, kind: k };
      m.navAt = req.t;
      return;
    }
    m.text = req.path;
    m.edits += 1;
    m.cands = [{ kind: k, at: req.t }];
    m.nav = undefined;
    return;
  }
  // The listing of a navigation.
  if (!m.nav || m.nav.path !== req.path || !("listed" in entry)) return;
  const nav = m.nav;
  m.nav = undefined;
  const l = entry.listed;
  if (l === "listed") {
    m.text = nav.path;
    m.edits += 1;
    m.cands = nav.kind === "down" ? [] : [{ kind: nav.kind, at: m.navAt }];
  } else if (l === "denied") {
    m.bad.set(about, entry.t);
    if (about === here) m.cands.push({ kind: "denied", at: req.t });
  } else if (l === "offline") {
    m.bad.set("*", entry.t);
    m.cands.push({ kind: "down", at: req.t });
  }
}

interface Expected {
  text: string;
  shown: Shown;
  add: boolean;
}

/** The answer whose request was issued last: the newest request wins, whatever the order they came back in. */
function newest(cands: readonly Cand[]): Cand | undefined {
  return cands.reduce<Cand | undefined>(
    (best, c) => (!best || c.at > best.at ? c : best),
    undefined,
  );
}

function expected(m: Model): Expected {
  const here = same(m.text);
  // With nothing in the field there is no verdict to show.
  if (m.text.trim() === "") return { text: m.text, shown: "none", add: false };
  // A denial is lifted by an ok about it issued after; a down host by any answer from the host.
  const standing = (key: string): boolean => {
    const seen = m.bad.get(key);
    if (seen === undefined) return false;
    if (key === "*") return !m.reach.some((at) => at > seen);
    return !(m.oks.get(key) ?? []).some((at) => at > seen);
  };
  let shown: Shown;
  if (m.cands.length === 0) {
    const waiting = [...m.requests.values()].some(
      (r) => r.source === "field" && !r.answered && r.rounds === m.rounds && r.edits === m.edits,
    );
    shown = waiting ? "pending" : "none";
  } else if (standing("*")) shown = "down";
  else if (standing(here)) shown = "denied";
  else shown = newest(m.cands)?.kind ?? "none";
  return { text: m.text, shown, add: shown === "ok" && !standing(here) && !standing("*") };
}

// ---- the harness ----------------------------------------------------------

const APP = "/srv/app";
const SLASH = "/srv/app/";
const REL = "srv/app";

type Move =
  | { name: string; user: PickEvent; entry: "edit" | "pick" | "navigate" | "drop" | "reconnect" }
  | { name: string; reply: number; with: Kind };

const RESULTS: readonly Kind[] = ["ok", "denied", "down", "missing"];

const MOVES: Move[] = [
  { name: `edit ${APP}`, user: { kind: "edit", text: APP }, entry: "edit" },
  { name: `edit ${SLASH}`, user: { kind: "edit", text: SLASH }, entry: "edit" },
  { name: `edit ${REL}`, user: { kind: "edit", text: REL }, entry: "edit" },
  { name: "pick app", user: { kind: "pick", path: APP }, entry: "pick" },
  { name: "navigate app", user: { kind: "navigate", path: APP }, entry: "navigate" },
  { name: "drop", user: { kind: "host", change: { kind: "dropped" } }, entry: "drop" },
  {
    name: "reconnect",
    user: { kind: "host", change: { kind: "reconnected" } },
    entry: "reconnect",
  },
  ...[0, 1, 2, 3].flatMap((index) =>
    RESULTS.map((result) => ({
      name: `answer #${index} ${result}`,
      reply: index,
      with: result,
    })),
  ),
];

const DEPTH = 7;

interface Waiting {
  id: number;
  effect: Effect;
}

interface Node {
  state: PickState;
  waiting: readonly Waiting[];
  log: readonly Entry[];
  nextId: number;
  trail: readonly string[];
}

const relative = (path: string): boolean => !path.startsWith("/");

/** What the backend would say, for a path and a kind of answer. */
function backend(path: string, kind: Kind): { shown: Kind; reply: Answer } {
  if (kind === "ok" && relative(path)) {
    return {
      shown: "invalid",
      reply: { view: { kind: "invalid", reason: "notAbsolute", message: TEXT.invalid } },
    };
  }
  switch (kind) {
    case "ok":
      return { shown: "ok", reply: { view: { kind: "ok", path: path.replace(/\/+$/u, "") } } };
    case "denied":
      return {
        shown: "denied",
        reply: { view: { kind: "problem", problem: { kind: "unreadable", message: TEXT.denied } } },
      };
    case "down":
      return {
        shown: "down",
        reply: { view: { kind: "problem", problem: { kind: "unreachable", message: TEXT.down } } },
      };
    default:
      return {
        shown: "missing",
        reply: { view: { kind: "problem", problem: { kind: "missing", message: TEXT.missing } } },
      };
  }
}

function listing(kind: Kind): { shown: Listed; reply: ListingResult } {
  switch (kind) {
    case "ok":
      return { shown: "listed", reply: { listing: "listed" } };
    case "denied":
      return { shown: "denied", reply: { listing: "denied", message: TEXT.denied } };
    case "down":
      return { shown: "offline", reply: { listing: "offline", message: TEXT.down } };
    default:
      return { shown: "failed", reply: { listing: "failed" } };
  }
}

/** What the reducer's state shows, in the model's terms. */
function shownBy(state: PickState): Shown {
  if (state.text.trim() === "") return "none";
  if (state.checking) return "pending";
  const { verdict } = state;
  if (!verdict || "failed" in verdict) return "none";
  const { view } = verdict;
  if (view.kind === "ok") return "ok";
  if (view.kind === "invalid") return "invalid";
  if (view.kind === "problem") {
    const kind = view.problem.kind;
    return kind === "unreadable" ? "denied" : kind === "unreachable" ? "down" : "missing";
  }
  return "none";
}

function step(node: Node, move: Move): Node | undefined {
  const t = node.log.length + 1;
  let event: PickEvent;
  let entry: Entry;
  let waiting = node.waiting;
  if ("user" in move) {
    event = move.user;
    entry =
      move.entry === "edit" && move.user.kind === "edit"
        ? { t, e: "edit", text: move.user.text }
        : move.entry === "pick" || move.entry === "navigate"
          ? { t, e: move.entry, path: APP }
          : { t, e: move.entry === "drop" ? "drop" : "reconnect" };
  } else {
    const target = node.waiting[move.reply];
    if (!target) return undefined;
    waiting = node.waiting.filter((_, i) => i !== move.reply);
    const { token } = target.effect;
    if (target.effect.kind === "list") {
      const out = listing(move.with);
      event = { kind: "reply", token, result: out.reply };
      entry = { t, e: "reply", id: target.id, listed: out.shown };
    } else {
      const out = backend(token.path, move.with);
      event = { kind: "reply", token, result: out.reply };
      entry = { t, e: "reply", id: target.id, kind: out.shown };
    }
  }
  const out = reducePick(node.state, event);
  let nextId = node.nextId;
  const issued: Waiting[] = [];
  const log: Entry[] = [...node.log, entry];
  for (const effect of out.effects) {
    const id = nextId;
    nextId += 1;
    issued.push({ id, effect });
    const issuedAt = log.length + 1;
    log.push({
      t: issuedAt,
      e: "issue",
      id,
      source: effect.token.source,
      path: effect.token.path,
      open: effect.token.open,
    });
  }
  return {
    state: out.state,
    waiting: [...waiting, ...issued],
    log,
    nextId,
    trail: [...node.trail, move.name],
  };
}

/** What differs between the reducer and the model at a node, or nothing. */
function difference(node: Node): string | undefined {
  const model = expected(fold(node.log));
  const shown = shownBy(node.state);
  const actual = { text: node.state.text, shown, add: canSave(node.state) };
  if (model.text === actual.text && model.shown === actual.shown && model.add === actual.add) {
    return undefined;
  }
  return [
    `after: ${node.trail.join(" > ")}`,
    `  selected text   model ${JSON.stringify(model.text)}   reducer ${JSON.stringify(actual.text)}`,
    `  shown           model ${model.shown} (${TEXT[model.shown]})   reducer ${actual.shown} (${TEXT[actual.shown]})`,
    `  Add enabled     model ${model.add}   reducer ${actual.add}`,
  ].join("\n");
}

/** The abstract state: what decides every later difference, with times as comparisons. */
function abstractKey(node: Node): string {
  const m = fold(node.log);
  const here = same(m.text);
  const exp = expected(m);
  const newer = (reqT: number, folder: string): boolean => reqT > (m.bad.get(folder) ?? -1);
  const pending = node.waiting.map(({ id, effect }) => {
    const r = m.requests.get(id);
    if (!r) return "?";
    const live =
      r.rounds === m.rounds &&
      (r.source === "field" ? r.edits === m.edits : r.actions === m.actions);
    return live
      ? `${r.source}:${r.open}:${same(r.path)}:${newer(r.t, same(r.path))}:${newer(r.t, "*")}:${effect.kind}`
      : "stale";
  });
  return JSON.stringify([
    exp,
    node.state.dropped,
    node.state.dirty,
    [...node.state.denied.keys()].toSorted(),
    node.state.navigating?.path ?? "-",
    m.nav ? [m.nav.path, m.nav.kind, newer(m.navAt, here), newer(m.navAt, "*")] : "-",
    m.cands.map((c) => `${c.kind}:${newer(c.at, here)}:${newer(c.at, "*")}`),
    [m.bad.has(here), m.bad.has("*")],
    pending,
  ]);
}

/** Plays the moves with these names, in order, and gives the node they end on. */
function replay(names: readonly string[]): Node {
  let node: Node = {
    state: initialPick(null, "").state,
    waiting: [],
    log: [],
    nextId: 1,
    trail: [],
  };
  for (const name of names) {
    const move = MOVES.find((candidate) => candidate.name === name);
    const next = move && step(node, move);
    if (!next) throw new Error(`no such move: ${name}`);
    node = next;
  }
  return node;
}

describe("the two findings of the eighth review, as sequences", () => {
  it("keeps a denial the field check reported before the listing landed", () => {
    // Enter on app after typing it: the row check passes, the field check
    // is denied, then the listing lands with the saved row answer.
    const end = replay([
      `edit ${APP}`,
      "navigate app",
      "answer #1 ok",
      "answer #0 denied",
      "answer #0 ok",
    ]);
    expect(difference(end) ?? "same as the model").toBe("same as the model");
    expect(canSave(end.state)).toBe(false);
    expect(shownBy(end.state)).toBe("denied");
  });

  it("leaves the full-path error when a row for another folder is refused", () => {
    // srv/app is relative; the row /srv/app is a different folder.
    const end = replay([`edit ${REL}`, "answer #0 ok", "pick app", "answer #0 denied"]);
    expect(difference(end) ?? "same as the model").toBe("same as the model");
    expect(shownBy(end.state)).toBe("invalid");
    expect(end.state.text).toBe(REL);
  });
});

describe("the reducer against the reference model", () => {
  it("shows what the model shows in every state reachable by up to seven events", () => {
    const started = Date.now();
    const first = initialPick(null, "");
    const root: Node = {
      state: first.state,
      waiting: [],
      log: [],
      nextId: 1,
      trail: [],
    };
    const seen = new Set<string>([abstractKey(root)]);
    let frontier: Node[] = [root];
    let states = 1;
    let found: string | undefined;
    for (let depth = 0; depth < DEPTH && found === undefined; depth += 1) {
      const next: Node[] = [];
      for (const node of frontier) {
        for (const move of MOVES) {
          const out = step(node, move);
          if (!out) continue;
          found ??= difference(out);
          if (found !== undefined) break;
          const id = abstractKey(out);
          if (seen.has(id)) continue;
          seen.add(id);
          states += 1;
          next.push(out);
        }
        if (found !== undefined) break;
      }
      frontier = next;
    }
    expect(found ?? "no difference").toBe("no difference");
    expect(states).toBeGreaterThan(1000);
    expect(Date.now() - started).toBeLessThan(3000);
  });
});
