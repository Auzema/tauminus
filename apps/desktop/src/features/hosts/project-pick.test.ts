// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import {
  type Answer,
  type Effect,
  type ListingResult,
  type PickEvent,
  type PickState,
  type Token,
  canSave,
  deniedFor,
  evidenceOf,
  initialPick,
  pathKey,
  isCurrent,
  reducePick,
} from "./project-pick.ts";

const OK = (path: string): Answer => ({ view: { kind: "ok", path } });
const DENIED: Answer = {
  view: { kind: "problem", problem: { kind: "unreadable", message: "no" } },
};
const DOWN: Answer = {
  view: { kind: "problem", problem: { kind: "unreachable", message: "not connected" } },
};
const LISTED: ListingResult = { listing: "listed" };

/** A state and the requests it asked for that nobody answered yet. */
interface Run {
  state: PickState;
  waiting: Effect[];
}

function start(host: string | null, text: string): Run {
  const { state, effects } = initialPick(host, text);
  return { state, waiting: [...effects] };
}

function send(run: Run, event: PickEvent): Run {
  const { state, effects } = reducePick(run.state, event);
  return { state, waiting: [...run.waiting, ...effects] };
}

function deliver(run: Run, index: number, result: Answer | ListingResult): Run {
  const effect = run.waiting[index];
  if (!effect) throw new Error("no such request");
  return send(run, { kind: "reply", token: effect.token, result });
}

describe("the reducer, for the three races found in review", () => {
  it("keeps a later row selection when an earlier navigation lists late", () => {
    let run = start(null, "");
    run = send(run, { kind: "navigate", path: "/a" });
    run = deliver(run, 0, OK("/a")); // the row check allows opening it
    expect(run.waiting[1]?.kind).toBe("list");
    run = send(run, { kind: "pick", path: "/b" }); // the user clicks B meanwhile
    run = deliver(run, 2, OK("/b"));
    expect(run.state.text).toBe("/b");
    // A's listing lands afterwards and does not replace B.
    run = deliver(run, 1, LISTED);
    expect(run.state.text).toBe("/b");
    expect(canSave(run.state)).toBe(true);
  });

  it("does not accept the answer of an earlier edit after returning to the same text", () => {
    let run = start(null, "");
    run = send(run, { kind: "edit", text: "/a" }); // request 1 (field)
    run = send(run, { kind: "edit", text: "/b" });
    run = send(run, { kind: "edit", text: "/a" }); // request 3, same text as 1
    run = deliver(run, 0, OK("/a"));
    expect(canSave(run.state)).toBe(false);
    expect(run.state.checking).toBe(true);
    run = deliver(run, 2, OK("/a"));
    expect(canSave(run.state)).toBe(true);
  });

  it("applies a listing denial to the field when it describes the selection", () => {
    let run = start(null, "");
    run = send(run, { kind: "pick", path: "/a" });
    run = deliver(run, 0, OK("/a"));
    expect(canSave(run.state)).toBe(true);
    run = send(run, { kind: "navigate", path: "/a" });
    run = deliver(run, 1, OK("/a"));
    // Access is revoked after the check passed, before the listing opens.
    run = deliver(run, 2, { listing: "denied", message: "no" });
    expect(canSave(run.state)).toBe(false);
    expect(run.state.denied.get("/a")).toBe("no");
    expect(run.state.verdict).toEqual(DENIED);
  });
});

describe("the reducer, for the findings of the seventh round", () => {
  it("asks again when a listing lands after an unreachable row check", () => {
    let run = start(null, "");
    run = send(run, { kind: "navigate", path: "/a" });
    run = deliver(run, 0, DOWN); // the row check says not connected
    expect(run.waiting[1]?.kind).toBe("list");
    run = deliver(run, 1, LISTED); // and yet the folder lists
    expect(run.state.checking).toBe(true);
    // The selection is not left checking: a check for it is on its way.
    expect(run.waiting[2]?.token.source).toBe("field");
    run = deliver(run, 2, OK("/a"));
    expect(run.state.checking).toBe(false);
    expect(canSave(run.state)).toBe(true);
  });

  it("applies a listing denial to the folder the backend validated, not only the typed text", () => {
    let run = start(null, "");
    run = send(run, { kind: "edit", text: "/srv/app/" });
    run = deliver(run, 0, OK("/srv/app")); // the backend wrote it without the slash
    expect(canSave(run.state)).toBe(true);
    run = send(run, { kind: "navigate", path: "/srv/app" });
    run = deliver(run, 1, OK("/srv/app"));
    run = deliver(run, 2, { listing: "denied", message: "no" });
    expect(canSave(run.state)).toBe(false);
    expect(run.state.verdict).toEqual(DENIED);
    expect(deniedFor(run.state, "/srv/app/")).toBe("no");
  });

  it("compares paths as the backend does", () => {
    expect(pathKey("/srv//app/./x/")).toBe(pathKey("/srv/app/x"));
    expect(pathKey("/")).toBe(pathKey("//"));
    expect(pathKey("/Srv")).not.toBe(pathKey("/srv"));
    expect(pathKey("C:\\Work\\App\\")).toBe(pathKey("c:/work/app"));
    expect(pathKey("C:\\")).toBe(pathKey("c:"));
    expect(pathKey("\\\\Srv\\Share\\a")).toBe(pathKey("\\\\srv\\share\\A"));
    expect(pathKey("C:\\a")).not.toBe(pathKey("D:\\a"));
  });

  it("marks the form dirty only for the user's input", () => {
    let run = start(null, "");
    expect(run.state.dirty).toBe(false);
    run = send(run, { kind: "host", change: { kind: "dropped" } });
    run = send(run, { kind: "host", change: { kind: "reconnected" } });
    run = send(run, { kind: "pick", path: "/a" });
    run = deliver(run, 0, DENIED); // a refusal selects nothing
    expect(run.state.dirty).toBe(false);
    run = send(run, { kind: "pick", path: "/b" });
    run = deliver(run, 1, OK("/b"));
    expect(run.state.dirty).toBe(true);
    run = send(run, { kind: "host", change: { kind: "changed", host: "web" } });
    expect(run.state.dirty).toBe(false);
  });
});

// The invariants of the header of project-pick.ts, on every state reachable
// by up to six events: edits (also back to the same text and with a trailing
// slash, answered with the form the backend validated), picks, a
// navigation, a drop and a reconnect, and each outstanding request answered
// early (the oldest) or late (the newest) with ok, a denial or unreachable.

/** The folder as the backend writes it: no trailing separator. The oracle's own rule, apart from the reducer's. */
const canon = (path: string): string => (path.length > 1 ? path.replace(/\/+$/u, "") : path);

const A = "/a";
const A_SLASH = "/a/";
const B = "/b";
const ROW1 = "/a";
const ROW2 = "/c";
const DEPTH = 6;

type Move =
  | { name: string; event: PickEvent }
  | { name: string; reply: "oldest" | "newest"; with: "ok" | "denied" | "down" };

const MOVES: Move[] = [
  { name: "edit A", event: { kind: "edit", text: A } },
  { name: "edit A/", event: { kind: "edit", text: A_SLASH } },
  { name: "edit B", event: { kind: "edit", text: B } },
  { name: "pick 1", event: { kind: "pick", path: ROW1 } },
  { name: "pick 2", event: { kind: "pick", path: ROW2 } },
  { name: "navigate 1", event: { kind: "navigate", path: ROW1 } },
  { name: "drop", event: { kind: "host", change: { kind: "dropped" } } },
  { name: "reconnect", event: { kind: "host", change: { kind: "reconnected" } } },
  ...(["oldest", "newest"] as const).flatMap((reply) =>
    (["ok", "denied", "down"] as const).map((result) => ({
      name: `reply ${reply} ${result}`,
      reply,
      with: result,
    })),
  ),
];

function resultFor(effect: Effect, kind: "ok" | "denied" | "down"): Answer | ListingResult {
  if (effect.kind === "list") {
    return kind === "ok"
      ? LISTED
      : kind === "denied"
        ? { listing: "denied", message: "no" }
        : { listing: "offline", message: "not connected" };
  }
  return kind === "ok" ? OK(canon(effect.token.path)) : kind === "denied" ? DENIED : DOWN;
}

/** A request the harness is holding, with what the oracle needs to judge its reply. */
interface Pending {
  readonly effect: Effect;
  /** When it started, in moves. */
  readonly start: number;
  readonly edits: number;
  readonly actions: number;
  readonly rounds: number;
}

interface Node {
  run: Run;
  waiting: readonly Pending[];
  /** The edit under which an ok answer was last applied for the current text, if no other event followed. */
  okEdit: number | undefined;
  trail: string[];
  /** The oracle's own counters, kept apart from the reducer's. */
  moves: number;
  edits: number;
  actions: number;
  rounds: number;
  /** For a path (or "*" for the host), when the newest request that came back denied or down started. */
  bad: ReadonlyMap<string, number>;
}

const staleByOracle = (node: Node, req: Pending): boolean =>
  req.rounds !== node.rounds ||
  (req.effect.token.source === "field" ? req.edits !== node.edits : req.actions !== node.actions);

const olderThanBad = (node: Node, req: Pending): boolean =>
  req.start < Math.max(node.bad.get(canon(req.effect.token.path)) ?? -1, node.bad.get("*") ?? -1);

const summary = (answer: Answer | undefined): string =>
  answer === undefined
    ? "none"
    : "failed" in answer
      ? "failed"
      : answer.view.kind === "problem"
        ? answer.view.problem.kind
        : answer.view.kind;

function key(node: Node): string {
  const { state } = node.run;
  // A request that can no longer change anything only has to be told apart
  // by its place in the queue, which decides what "oldest" and "newest" are.
  const flags = node.waiting.map((req) =>
    staleByOracle(node, req) && !isCurrent(state, req.effect.token)
      ? "stale"
      : `${req.effect.kind}:${req.effect.token.source}:${req.effect.token.path}:${req.effect.token.open}:${isCurrent(state, req.effect.token)}:${olderThanBad(node, req)}`,
  );
  const nav = state.navigating
    ? `${state.navigating.path}/${summary(state.navigating.answer)}`
    : "-";
  return JSON.stringify([
    state.text,
    summary(state.verdict),
    state.checking,
    [...state.denied.keys()].toSorted(),
    nav,
    state.dropped,
    state.refusal?.path ?? "-",
    node.okEdit === state.edit,
    state.dirty,
    flags,
  ]);
}

/** Whether `result` is an answer that applies to the field and the row as a denial or unreachable. */
const describes = (result: Answer | ListingResult): "denied" | "down" | undefined => {
  if ("listing" in result) {
    return result.listing === "denied"
      ? "denied"
      : result.listing === "offline"
        ? "down"
        : undefined;
  }
  const kind = summary(result);
  return kind === "unreadable" ? "denied" : kind === "unreachable" ? "down" : undefined;
};

/** What went wrong in one transition, by invariant; empty when nothing did. */
function violations(
  before: Node,
  move: Move,
  after: Node,
  event: PickEvent,
  current: boolean,
  req: Pending | undefined,
): string[] {
  const was = before.run.state;
  const now = after.run.state;
  const at = [...before.trail, move.name].join(" > ");
  const wrong: string[] = [];
  const need = (holds: boolean, what: string) => {
    if (!holds) wrong.push(`${at}: ${what}`);
  };
  // The reducer must not accept what the oracle calls stale, nor let an older
  // ok replace a newer denial or disconnection.
  need(!current || !req || !staleByOracle(before, req), "a stale reply was accepted");
  // I1
  need(
    !canSave(now) ||
      (summary(now.verdict) === "ok" &&
        !now.checking &&
        !now.denied.has(canon(now.text)) &&
        !now.dropped &&
        after.okEdit === now.edit),
    "I1 saved without an ok answer for this edit, or with a denial, a pending check or a down host",
  );
  // I2
  need(!(event.kind === "reply" && !current) || now === was, "I2 a stale reply changed the state");
  need(
    !(event.kind === "pick" || event.kind === "navigate" || event.kind === "unmount") ||
      now.text === was.text,
    "I2 a request changed the selection before its answer",
  );
  const selects =
    event.kind === "reply" &&
    ((event.token.source === "row" && !event.token.open) || event.token.source === "listing") &&
    event.token.action === was.action;
  need(
    !(event.kind === "reply" && current && now.text !== was.text) || selects,
    "I2 a reply that may not select did",
  );
  // I3
  if (event.kind === "reply" && current) {
    const how = describes(event.result);
    const forField = event.token.source === "field" || canon(was.text) === canon(event.token.path);
    const marksRow = how === "denied" && event.token.source !== "field";
    need(how === undefined || !forField || !canSave(now), "I3 a denial left the field saveable");
    need(
      how === undefined ||
        !forField ||
        summary(now.verdict) === (how === "denied" ? "unreadable" : "unreachable") ||
        (now.dropped && summary(now.verdict) === "unreachable"),
      "I3 the verdict of the field is not the answer that describes it",
    );
    need(!marksRow || now.denied.has(canon(event.token.path)), "I3 the row was not marked");
    need(how !== "down" || now.dropped, "I3 an unreachable answer did not mark the host down");
  }
  // I5: a state that is checking has a check that would be accepted on its way.
  need(
    !now.checking ||
      after.waiting.some(
        (waiting) =>
          waiting.effect.kind === "check" &&
          waiting.effect.token.source === "field" &&
          isCurrent(now, waiting.effect.token) &&
          !staleByOracle(after, waiting),
      ),
    "I5 checking with no check in flight or scheduled",
  );
  // I7: unsaved input changes only with the user's input.
  const input =
    event.kind === "edit" ||
    (event.kind === "host" && event.change.kind === "changed") ||
    (event.kind === "reply" && now.text !== was.text);
  need(now.dirty === was.dirty || input, "I7 dirty changed without user input");
  need(event.kind !== "edit" || now.dirty, "I7 an edit left the form clean");
  // I4
  const dropEvent = event.kind === "host" && event.change.kind === "dropped";
  need(!dropEvent || (now.dropped && !canSave(now)), "I4 after a drop Reconnect is not offered");
  need(
    !dropEvent || now.text.trim() === "" || summary(now.verdict) === "unreachable",
    "I4 after a drop the field does not say not connected",
  );
  return wrong;
}

const isOkResult = (result: Answer | ListingResult): boolean =>
  "listing" in result ? result.listing === "listed" : summary(result) === "ok";

function step(
  node: Node,
  move: Move,
): { next: Node; event: PickEvent; current: boolean; req: Pending | undefined } | undefined {
  const { state } = node.run;
  let event: PickEvent;
  let req: Pending | undefined;
  let remaining = node.waiting;
  if ("event" in move) {
    event = move.event;
  } else {
    if (node.waiting.length === 0) return undefined;
    const index = move.reply === "oldest" ? 0 : node.waiting.length - 1;
    req = node.waiting[index];
    if (!req) return undefined;
    remaining = node.waiting.filter((_, i) => i !== index);
    event = { kind: "reply", token: req.effect.token, result: resultFor(req.effect, move.with) };
  }
  const current = event.kind === "reply" && isCurrent(state, event.token);
  const out = reducePick(state, event);
  // The ok answer the new state rests on, if it still does.
  const okNow = summary(out.state.verdict) === "ok" && !out.state.checking;
  const rests = event.kind === "reply" && current && okNow && isOkResult(event.result);
  const okEdit = rests ? out.state.edit : out.state.edit === state.edit ? node.okEdit : undefined;
  // The oracle's counters.
  const moves = node.moves + 1;
  let { edits, actions, rounds } = node;
  const bad = new Map(node.bad);
  if (event.kind === "edit") {
    edits += 1;
    actions += 1;
  } else if (event.kind === "pick" || event.kind === "navigate") {
    actions += 1;
  } else if (event.kind === "host" && event.change.kind === "dropped") {
    actions += 1;
    bad.set("*", moves);
  } else if (event.kind === "host" && event.change.kind === "reconnected") {
    actions += 1;
    rounds += 1;
    bad.clear();
  } else if (event.kind === "reply" && current && req) {
    const how = describes(event.result);
    if (how === "denied") {
      const at = canon(event.token.path);
      bad.set(at, Math.max(bad.get(at) ?? -1, req.start));
    }
    if (how === "down") bad.set("*", Math.max(bad.get("*") ?? -1, req.start));
  }
  const issued = out.effects.map((effect): Pending => ({
    effect,
    start: moves,
    edits,
    actions,
    rounds,
  }));
  return {
    next: {
      run: { state: out.state, waiting: [] },
      waiting: [...remaining, ...issued],
      okEdit,
      trail: [...node.trail, move.name],
      moves,
      edits,
      actions,
      rounds,
      bad,
    },
    event,
    current,
    req,
  };
}

describe("the reducer, over every sequence of up to six events", () => {
  it("keeps invariants I1 to I7 in every reachable state", () => {
    const started = Date.now();
    const first = start(null, "");
    const root: Node = {
      run: { state: first.state, waiting: [] },
      waiting: first.waiting.map((effect): Pending => ({
        effect,
        start: 0,
        edits: 0,
        actions: 0,
        rounds: 0,
      })),
      okEdit: undefined,
      trail: [],
      moves: 0,
      edits: 0,
      actions: 0,
      rounds: 0,
      bad: new Map(),
    };
    const seen = new Set<string>([key(root)]);
    let frontier: Node[] = [root];
    let states = 1;
    const wrong: string[] = [];
    for (let depth = 0; depth < DEPTH; depth += 1) {
      const next: Node[] = [];
      for (const node of frontier) {
        for (const move of MOVES) {
          const out = step(node, move);
          if (!out) continue;
          wrong.push(...violations(node, move, out.next, out.event, out.current, out.req));
          const id = key(out.next);
          if (seen.has(id)) continue;
          seen.add(id);
          states += 1;
          next.push(out.next);
        }
      }
      frontier = next;
    }
    expect(wrong.slice(0, 5)).toEqual([]);
    expect(states).toBeGreaterThan(100);
    expect(Date.now() - started).toBeLessThan(1000);
  });

  it("ignores every event after unmount", () => {
    let run = start(null, "/a");
    run = send(run, { kind: "unmount" });
    const before = run.state;
    for (const event of [
      { kind: "edit", text: "/b" },
      { kind: "pick", path: "/a" },
      { kind: "host", change: { kind: "dropped" } },
    ] as const) {
      run = send(run, event);
      expect(run.state).toBe(before);
    }
    const token: Token = {
      source: "field",
      path: "/a",
      edit: 0,
      action: 0,
      round: 0,
      at: 0,
      open: false,
    };
    run = send(run, { kind: "reply", token, result: OK("/a") });
    expect(run.state).toBe(before);
  });
});

const INVALID: Answer = {
  view: { kind: "invalid", reason: "notAbsolute", message: "Use a full path" },
};

describe("a reply the host had no part in (I11)", () => {
  it("classifies each kind of reply", () => {
    expect(evidenceOf(INVALID)).toBe("local");
    expect(evidenceOf({ failed: "boom" })).toBe("local");
    expect(evidenceOf(OK("/a"))).toBe("host");
    expect(evidenceOf(DENIED)).toBe("host");
    expect(evidenceOf(DOWN)).toBe("host");
    expect(
      evidenceOf({ view: { kind: "problem", problem: { kind: "missing", message: "" } } }),
    ).toBe("host");
    expect(evidenceOf(LISTED)).toBe("host");
    expect(evidenceOf({ listing: "offline", message: "" })).toBe("host");
  });

  it("keeps the disconnect when a relative path is refused", () => {
    let run = start("web", "/a");
    run = send(run, { kind: "host", change: { kind: "dropped" } });
    expect(run.state.dropped).toBe(true);
    run = send(run, { kind: "edit", text: "srv/app" });
    const check = run.waiting.at(-1);
    if (check?.kind !== "check") throw new Error("the edit asked for no check");
    run = send(run, { kind: "fire", token: check.token });
    run = send(run, { kind: "reply", token: check.token, result: INVALID });
    expect(run.state.dropped).toBe(true);
    expect(canSave(run.state)).toBe(false);
    run = send(run, { kind: "host", change: { kind: "reconnected" } });
    expect(run.state.dropped).toBe(false);
  });
});
