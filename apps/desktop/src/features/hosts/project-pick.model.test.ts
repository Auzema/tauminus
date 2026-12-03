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
//   I1           Add is enabled only when no check for the current edit is
//                scheduled or in flight: a debounce counts from the moment of
//                the edit, and a check is stamped when it is SENT (the timer
//                firing), not when it was scheduled;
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

import { LISTING_KINDS, panelOf } from "./project-browser.ts";
import {
  type Answer,
  type Effect,
  type ListingResult,
  type PickEvent,
  type PickState,
  canSave,
  deniedFor,
  initialPick,
  reducePick,
  rowsOf,
  shownOf,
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
      e: "schedule";
      id: number;
      source: "field";
      path: string;
      open: boolean;
    }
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
  /** A field check whose debounce has not run out yet. */
  scheduled: boolean;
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
        m.cands.push({ kind: "down", at: entry.t });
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
      case "schedule":
        m.requests.set(entry.id, {
          source: entry.source,
          path: entry.path,
          open: entry.open,
          t: -1,
          edits: m.edits,
          actions: m.actions,
          rounds: m.rounds,
          answered: false,
          scheduled: true,
        });
        break;
      case "issue": {
        const known = m.requests.get(entry.id);
        if (known) {
          // The debounce ran out: the check is sent now, and stamped now.
          known.t = entry.t;
          known.scheduled = false;
        } else {
          m.requests.set(entry.id, {
            source: entry.source,
            path: entry.path,
            open: entry.open,
            t: entry.t,
            edits: m.edits,
            actions: m.actions,
            rounds: m.rounds,
            answered: false,
            scheduled: false,
          });
        }
        break;
      }
      case "reply": {
        answer(m, entry);
        // The host is not known down while the field still says "not
        // connected" with no check on its way: the field is checked again,
        // which starts a new edit for the check (it is logged right after).
        const here = same(m.text);
        if (
          !standing(m, "*") &&
          m.text.trim() !== "" &&
          !standing(m, here) &&
          !outstanding(m) &&
          newest(m.cands)?.kind === "down"
        ) {
          m.edits += 1;
        }
        break;
      }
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
  // Whatever it was about, an answer from the host says the host is up. A
  // refusal before any host call (a relative path) says nothing (I11).
  const reached =
    "kind" in entry
      ? entry.kind !== "down" && entry.kind !== "invalid"
      : entry.listed === "denied" || entry.listed === "listed";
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
    m.nav = undefined;
    if (same(m.text) === about) {
      // Choosing what the field already holds: evidence beside its own answers.
      m.cands.push({ kind: k, at: req.t });
      return;
    }
    m.text = req.path;
    m.edits += 1;
    m.cands = [{ kind: k, at: req.t }];
    return;
  }
  // The listing of a navigation.
  if (!m.nav || m.nav.path !== req.path || !("listed" in entry)) return;
  const nav = m.nav;
  m.nav = undefined;
  const l = entry.listed;
  if (l === "listed") {
    if (nav.kind !== "down" && same(m.text) === about) {
      m.cands.push({ kind: nav.kind, at: m.navAt });
      return;
    }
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

/** A check for the current edit is scheduled or in flight. */
function outstanding(m: Model): boolean {
  return [...m.requests.values()].some(
    (r) => r.source === "field" && !r.answered && r.rounds === m.rounds && r.edits === m.edits,
  );
}

/** A denial is lifted by an ok about it issued after; a down host by any answer from the host. */
function standing(m: Model, key: string): boolean {
  const seen = m.bad.get(key);
  if (seen === undefined) return false;
  if (key === "*") return !m.reach.some((at) => at > seen);
  return !(m.oks.get(key) ?? []).some((at) => at > seen);
}

function expected(m: Model): Expected {
  const here = same(m.text);
  // With nothing in the field there is no verdict to show.
  if (m.text.trim() === "") return { text: m.text, shown: "none", add: false };
  let shown: Shown;
  if (standing(m, "*")) shown = "down";
  else if (standing(m, here)) shown = "denied";
  else if (outstanding(m)) shown = "pending";
  else shown = newest(m.cands)?.kind ?? "none";
  return { text: m.text, shown, add: shown === "ok" };
}

// ---- the harness ----------------------------------------------------------

const APP = "/srv/app";
const SLASH = "/srv/app/";
const REL = "srv/app";

const HERE = "/srv";
/** The rows of the browser: This folder and the child. */
const ROWS: readonly string[] = [HERE, "/srv/app"];
/** The listing's mode-bit hint on the child row: it must never block activation. */
const HINTS: ReadonlyMap<string, string> = new Map([["/srv/app", "the mode bits hint no access"]]);

type Move =
  | { name: string; user: PickEvent; entry: "edit" | "pick" | "navigate" | "drop" | "reconnect" }
  | { name: string; fire: true }
  | { name: string; reply: number; with: Kind };

const RESULTS: readonly Kind[] = ["ok", "denied", "down", "missing"];

/**
 * The moves over a set of paths. Every event that carries a path (a field
 * edit, a row pick, a navigation) is generic over the set, so each way of
 * writing the folder meets each other way.
 */
function movesOver(paths: readonly string[]): Move[] {
  return [
    ...paths.map((path): Move => ({
      name: `edit ${path}`,
      user: { kind: "edit", text: path },
      entry: "edit",
    })),
    ...paths.map((path): Move => ({
      name: `pick ${path}`,
      user: { kind: "pick", path },
      entry: "pick",
    })),
    ...paths.map((path): Move => ({
      name: `navigate ${path}`,
      user: { kind: "navigate", path },
      entry: "navigate",
    })),
    { name: "pick here", user: { kind: "pick", path: HERE }, entry: "pick" },
    { name: "timer fires", fire: true },
    { name: "drop", user: { kind: "host", change: { kind: "dropped" } }, entry: "drop" },
    {
      name: "reconnect",
      user: { kind: "host", change: { kind: "reconnected" } },
      entry: "reconnect",
    },
    ...[0, 1, 2].flatMap((index) =>
      RESULTS.map((result) => ({
        name: `answer #${index} ${result}`,
        reply: index,
        with: result,
      })),
    ),
  ];
}

/** The folder written two ways, searched deeply. */
const TWO_WAYS = movesOver([APP, SLASH]);
/** All three ways, including the relative one, searched less deeply. */
const THREE_WAYS = movesOver([APP, SLASH, REL]);
const MOVES: Move[] = THREE_WAYS;

interface Waiting {
  id: number;
  effect: Effect;
  /** False for a field check whose debounce has not run out: it cannot be answered yet. */
  fired: boolean;
}

const models = new WeakMap<object, Model>();

/** The model's reading of a node's log, computed once. */
function modelOf(node: Node): Model {
  const known = models.get(node);
  if (known) return known;
  const made = fold(node.log);
  models.set(node, made);
  return made;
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
  const seen = shownOf(state);
  if (seen === "checking") return "pending";
  if (!seen || "failed" in seen) return "none";
  const { view } = seen;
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
  let fired: Waiting | undefined;
  if ("user" in move) {
    event = move.user;
    entry =
      move.user.kind === "edit"
        ? { t, e: "edit", text: move.user.text }
        : move.user.kind === "pick" || move.user.kind === "navigate"
          ? { t, e: move.user.kind, path: move.user.path }
          : { t, e: move.entry === "drop" ? "drop" : "reconnect" };
  } else if ("fire" in move) {
    // The timer of a field check that is still wanted runs out: it is sent.
    const m = modelOf(node);
    fired = node.waiting.find((w) => {
      const r = m.requests.get(w.id);
      return (
        !w.fired &&
        r !== undefined &&
        w.effect.token.source === "field" &&
        r.rounds === m.rounds &&
        r.edits === m.edits
      );
    });
    if (!fired) return undefined;
    event = { kind: "fire", token: fired.effect.token };
    entry = {
      t,
      e: "issue",
      id: fired.id,
      source: "field",
      path: fired.effect.token.path,
      open: false,
    };
  } else {
    const answerable = node.waiting.filter((w) => w.fired);
    const target = answerable[move.reply];
    if (!target) return undefined;
    waiting = node.waiting.filter((w) => w !== target);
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
  if (fired) waiting = node.waiting.map((w) => (w === fired ? { ...w, fired: true } : w));
  let nextId = node.nextId;
  const issued: Waiting[] = [];
  const log: Entry[] = [...node.log, entry];
  for (const effect of out.effects) {
    const id = nextId;
    nextId += 1;
    // A debounced field check is only scheduled; anything else is sent at once.
    const debounced = effect.kind === "check" && effect.debounce;
    issued.push({ id, effect, fired: !debounced });
    log.push(
      debounced
        ? {
            t: log.length + 1,
            e: "schedule",
            id,
            source: "field",
            path: effect.token.path,
            open: false,
          }
        : {
            t: log.length + 1,
            e: "issue",
            id,
            source: effect.token.source,
            path: effect.token.path,
            open: effect.token.open,
          },
    );
  }
  return {
    state: out.state,
    waiting: [...waiting, ...issued],
    log,
    nextId,
    trail: [...node.trail, move.name],
  };
}

/** I10: what the browser's flags say against what the field holds, when no check is out. */
function contradicts(state: PickState): string | undefined {
  if (state.text.trim() === "" || state.checking) return undefined;
  const { verdict } = state;
  const down =
    verdict &&
    "view" in verdict &&
    verdict.view.kind === "problem" &&
    verdict.view.problem.kind === "unreachable";
  const ok = verdict && "view" in verdict && verdict.view.kind === "ok";
  if (down && !state.dropped) return "the browser says connected, the field says not connected";
  if (ok && state.dropped) return "the browser says disconnected, the field says ok";
  if (ok && deniedFor(state, state.text) !== undefined) return "a row is denied, the field says ok";
  return undefined;
}

/** What differs between the reducer and the model at a node, or nothing. */
function difference(node: Node): string | undefined {
  const m = modelOf(node);
  const model = expected(m);
  const shown = shownBy(node.state);
  const actual = { text: node.state.text, shown, add: canSave(node.state) };
  // What the dialog renders for each row: from the one function it uses.
  const rows = rowsOf(node.state, ROWS, HINTS);
  const wrongRows = rows.filter((row) => {
    const refused = standing(m, same(row.path));
    const hintKept = HINTS.get(row.path) === row.hint;
    return row.disabled !== refused || (row.disabled && !row.reason) || !hintKept;
  });
  // I1 as Vinh reads it: Add is never enabled while a check for the edit is out.
  const enabledWhileOut = actual.add && outstanding(m);
  // I10: the browser's flags and the field's verdict do not contradict each
  // other when no check is scheduled or in flight.
  const contradiction = contradicts(node.state);
  // The browser: a host known to be disconnected gives Reconnect in every
  // listing state, never one whose only action is Try again.
  const trapped = LISTING_KINDS.filter(
    (kind) => node.state.dropped && panelOf(kind, true) !== "reconnect",
  );
  if (
    model.text === actual.text &&
    model.shown === actual.shown &&
    model.add === actual.add &&
    wrongRows.length === 0 &&
    !enabledWhileOut &&
    contradiction === undefined &&
    trapped.length === 0
  ) {
    return undefined;
  }
  return [
    `after: ${node.trail.join(" > ")}`,
    `  selected text   model ${JSON.stringify(model.text)}   reducer ${JSON.stringify(actual.text)}`,
    `  shown           model ${model.shown} (${TEXT[model.shown]})   reducer ${actual.shown} (${TEXT[actual.shown]})`,
    `  Add enabled     model ${model.add}   reducer ${actual.add}${enabledWhileOut ? "   (a check for this edit is scheduled or in flight)" : ""}`,
    ...(contradiction ? [`  I10             ${contradiction}`] : []),
    ...trapped.map((kind) => `  browser         listing state ${kind} does not offer Reconnect`),
    ...wrongRows.map(
      (row) =>
        `  row ${row.path}   model refused ${standing(m, same(row.path))}   rendered disabled ${row.disabled} reason ${JSON.stringify(row.reason)}`,
    ),
  ].join("\n");
}

/** The abstract state: what decides every later difference, with times as comparisons. */
function abstractKey(node: Node): string {
  const m = modelOf(node);
  const here = same(m.text);
  const exp = expected(m);
  const newer = (reqT: number, folder: string): boolean => reqT > (m.bad.get(folder) ?? -1);
  const pending = node.waiting.map(({ id, effect, fired }) => {
    const r = m.requests.get(id);
    if (!r) return "?";
    const live =
      r.rounds === m.rounds &&
      (r.source === "field" ? r.edits === m.edits : r.actions === m.actions);
    return live
      ? `${r.source}:${r.open}:${same(r.path)}:${fired}:${newer(r.t, same(r.path))}:${newer(r.t, "*")}:${effect.kind}`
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
    [m.bad.has(here), m.bad.has("*"), ROWS.map((row) => standing(m, same(row)))],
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
      "timer fires",
      `navigate ${APP}`,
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
    const end = replay([
      `edit ${REL}`,
      "timer fires",
      "answer #0 ok",
      `pick ${APP}`,
      "answer #0 denied",
    ]);
    expect(difference(end) ?? "same as the model").toBe("same as the model");
    expect(shownBy(end.state)).toBe("invalid");
    expect(end.state.text).toBe(REL);
  });
});

describe("a row answer is evidence, not the verdict of the field", () => {
  it("keeps Add disabled while the field check is scheduled, answered and the listing held", () => {
    // Type /srv/app and press Enter before the debounce runs out.
    const early = replay([`edit ${APP}`, `navigate ${APP}`, "answer #0 ok"]);
    expect(difference(early) ?? "same as the model").toBe("same as the model");
    // The row check passed and the listing is held, but the field check is still scheduled.
    expect(shownBy(early.state)).toBe("pending");
    expect(canSave(early.state)).toBe(false);
    // The timer fires: sent after the row check, so its answer is the newer one.
    const sent = replay([`edit ${APP}`, `navigate ${APP}`, "answer #0 ok", "timer fires"]);
    expect(canSave(sent.state)).toBe(false);
    // It reports the folder was removed.
    const gone = replay([
      `edit ${APP}`,
      `navigate ${APP}`,
      "answer #0 ok",
      "timer fires",
      "answer #0 missing",
    ]);
    expect(difference(gone) ?? "same as the model").toBe("same as the model");
    expect(shownBy(gone.state)).toBe("missing");
    expect(canSave(gone.state)).toBe(false);
    // The delayed listing lands with the saved row success and does not replace it.
    const landed = replay([
      `edit ${APP}`,
      `navigate ${APP}`,
      "answer #0 ok",
      "timer fires",
      "answer #0 missing",
      "answer #0 ok",
    ]);
    expect(difference(landed) ?? "same as the model").toBe("same as the model");
    expect(shownBy(landed.state)).toBe("missing");
    expect(canSave(landed.state)).toBe(false);
  });

  it("keeps This folder refused, with its reason, once its check is denied", () => {
    const end = replay(["pick here", "answer #0 denied"]);
    expect(difference(end) ?? "same as the model").toBe("same as the model");
    const [here] = rowsOf(end.state, [HERE]);
    expect(here?.disabled).toBe(true);
    expect(here?.reason).toBe(TEXT.denied);
  });
});

/** Every state reachable by up to `depth` moves, compared with the model; the first difference. */
function explore(
  moves: readonly Move[],
  depth: number,
): { found: string | undefined; states: number } {
  const root: Node = {
    state: initialPick(null, "").state,
    waiting: [],
    log: [],
    nextId: 1,
    trail: [],
  };
  const seen = new Set<string>([abstractKey(root)]);
  let frontier: Node[] = [root];
  let states = 1;
  let found: string | undefined;
  for (let level = 0; level < depth && found === undefined; level += 1) {
    const next: Node[] = [];
    for (const node of frontier) {
      for (const move of moves) {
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
  return { found, states };
}

describe("the same folder written two ways, and the browser against the field", () => {
  it("keeps the field check and its answer when the listing lands after the debounce", () => {
    // /srv/app/ in the field, Enter on the row /srv/app, the field check reports the folder gone.
    const gone = replay([
      `edit ${SLASH}`,
      `navigate ${APP}`,
      "answer #0 ok",
      "timer fires",
      "answer #0 missing",
    ]);
    expect(shownBy(gone.state)).toBe("missing");
    const landed = replay([
      `edit ${SLASH}`,
      `navigate ${APP}`,
      "answer #0 ok",
      "timer fires",
      "answer #0 missing",
      "answer #0 ok",
    ]);
    expect(difference(landed) ?? "same as the model").toBe("same as the model");
    expect(shownBy(landed.state)).toBe("missing");
    expect(canSave(landed.state)).toBe(false);
  });

  it("keeps the scheduled field check when the listing lands before the debounce", () => {
    const early = replay([`edit ${SLASH}`, `navigate ${APP}`, "answer #0 ok", "answer #0 ok"]);
    expect(difference(early) ?? "same as the model").toBe("same as the model");
    // The listing landed, and the field's own check is still scheduled.
    expect(shownBy(early.state)).toBe("pending");
    expect(canSave(early.state)).toBe(false);
    const end = replay([
      `edit ${SLASH}`,
      `navigate ${APP}`,
      "answer #0 ok",
      "answer #0 ok",
      "timer fires",
      "answer #0 missing",
    ]);
    expect(difference(end) ?? "same as the model").toBe("same as the model");
    expect(shownBy(end.state)).toBe("missing");
    expect(canSave(end.state)).toBe(false);
  });

  it("checks the field again when a listing opens after the field was told the host is down", () => {
    // The later field request reports not connected before the earlier row success arrives.
    const opened = replay([
      `edit ${APP}`,
      `navigate ${APP}`,
      "timer fires",
      "answer #0 down",
      "answer #0 ok",
      "answer #0 ok",
    ]);
    expect(difference(opened) ?? "same as the model").toBe("same as the model");
    // The browser is connected again, so the field must not keep saying otherwise.
    expect(opened.state.dropped).toBe(false);
    expect(shownBy(opened.state)).toBe("pending");
    expect(canSave(opened.state)).toBe(false);
    // The fresh result updates the field and Add.
    const checked = replay([
      `edit ${APP}`,
      `navigate ${APP}`,
      "timer fires",
      "answer #0 down",
      "answer #0 ok",
      "answer #0 ok",
      "answer #0 ok",
    ]);
    expect(difference(checked) ?? "same as the model").toBe("same as the model");
    expect(shownBy(checked.state)).toBe("ok");
    expect(canSave(checked.state)).toBe(true);
  });
});

describe("the reducer against the reference model", () => {
  it("shows what the model shows with the folder written two ways, up to seven events", () => {
    const started = Date.now();
    const { found, states } = explore(TWO_WAYS, 7);
    expect(found ?? "no difference").toBe("no difference");
    expect(states).toBeGreaterThan(1000);
    expect(Date.now() - started).toBeLessThan(8000);
  });

  it("shows what the model shows with all three ways, up to five events", () => {
    const started = Date.now();
    const { found, states } = explore(THREE_WAYS, 5);
    expect(found ?? "no difference").toBe("no difference");
    expect(states).toBeGreaterThan(1000);
    expect(Date.now() - started).toBeLessThan(8000);
  });
});
