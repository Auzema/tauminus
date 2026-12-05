// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The path of the project dialog and everything that can change it, as one
// pure reducer: (state, event) -> (state, effects). The component only
// dispatches events and renders the state; the backend calls an effect asks
// for come back as `reply` events carrying the token they were started with.
//
// STATE
//   text      the Folder field.
//   edit      counts every change of the field's subject: each edit (also one
//             that returns to the same text), each selection, each verdict
//             applied from another source, each host change.
//   action    counts every user action (edit, pick, navigate, host change)
//             and every drop of the host. Only the newest action may select.
//   round     counts logins made with Reconnect.
//   answers   the answers about the field's folder since it last changed,
//             each with the clock its request was issued at.
//   verdict   what the field shows: a mark that still stands (a host down
//             before a denial), else the answer issued last.
//   checking  a check for the current edit is out and not answered.
//   denied    folders a check or listing refused, with the reason (the rows).
//   dropped   the host is known to be disconnected: Reconnect is offered.
//   fired     the clock when the field's check for the current edit was sent
//             (the `fire` event), which is the stamp of its answer: a check
//             is stamped when it is issued, not when it was scheduled.
//   clock     counts requests issued and observations made, so that "issued
//             after" is a comparison of numbers.
//   seen      by path key (and "*" for the host), the clock at the newest
//             denial or unreachable answer observed.
//
// EVENTS
//   edit(text)            the user types in the field.
//   pick(path)            click, Space or This folder on a row.
//   navigate(path)        Enter, double click, Backspace, Up, a breadcrumb.
//   host(changed|dropped|reconnected)
//   fire(token)           the debounce of a field check ran out: it is sent.
//   reply(token, result)  an answer to a check or a listing.
//   unmount
//
// TOKENS. Every request carries the counters it started under. A reply is
// ignored, and leaves the state untouched, unless its token is current for
// its source:
//   field    token.edit == edit and token.round == round
//   row      token.action == action and token.round == round
//   listing  as a row, and the navigation it belongs to is still pending
//
// INVARIANTS (asserted over every sequence of up to 6 events in
// project-pick.test.ts, and checked against an independent reference model
// over every sequence of up to 7 events in project-pick.model.test.ts)
//   I1  `canSave` holds only when no check for the current edit is outstanding
//       (a debounce scheduled but not yet fired counts as outstanding, from
//       the moment of the edit), the verdict for the current edit, host and
//       text is ok, no denial is recorded for the text, and the host is not
//       known to be down. A row answer is evidence, not a verdict for the
//       field: it never clears `checking` and never replaces the field's own
//       answers.
//   I2  The selected path changes only for the newest user action. A reply
//       from an older action, edit or round changes nothing.
//   I3  A denial or unreachable answer that describes the current selection
//       is applied to the field (its verdict) and to the row (`denied`).
//   I4  After the host drops, the field offers Reconnect (`dropped`) and
//       cannot be saved.
//   I5  Liveness: no state is `checking` unless a check that would be
//       accepted is in flight or scheduled; every answer or listing that
//       leaves the verdict unknown asks again.
//   I6  Path identity: paths are compared only through `pathKey`, so
//       `/srv/app/`, `/srv/app` and the form the backend validated are one
//       folder, and a denial for any of them describes the field.
//   I7  `dirty` (unsaved input) changes only with the user's input: an
//       edit, a selection, or a host change that resets it; never with an
//       answer, a drop or a reconnect.
//   I8  Monotone restriction: once a denial or an unreachable answer has
//       been observed for a path (or for the host), no reply that was
//       issued earlier (a saved row answer, a listing landing, an older
//       field check) can lift it. Only a check issued after the observation
//       and answering ok can. Every request carries the `clock` it was
//       issued at and every observation is stamped in `seen`.
//   I9  A reply applies to the field only if its path key equals the
//       field's path key. A relative path and an absolute one are different
//       keys, and an answer about a different key never replaces the
//       field's own verdict or error (a full-path error, not found, ...).
//   I10 Consistency: when no check is scheduled or in flight, the browser's
//       flags and the field's verdict never contradict each other. A host
//       not known to be down never goes with a "not connected" verdict (the
//       field is checked again), a host known to be down never with an ok,
//       and a folder marked denied never with an ok.

import type { PathCheckView } from "@/ipc/index.ts";

export type Answer = { readonly view: PathCheckView } | { readonly failed: string };

export type Source = "field" | "row" | "listing";

export interface Token {
  readonly source: Source;
  readonly path: string;
  readonly edit: number;
  readonly action: number;
  readonly round: number;
  /** The clock when it was issued: only a request issued after an observation can lift it. */
  readonly at: number;
  /** A row check or listing for a navigation, not for a pick. */
  readonly open: boolean;
}

/** How a listing that a navigation asked for ended. */
export type ListingResult =
  | { readonly listing: "listed" }
  | { readonly listing: "denied"; readonly message: string }
  | { readonly listing: "offline"; readonly message: string }
  | { readonly listing: "failed" };

export type Result = Answer | ListingResult;

/**
 * Whether the host took part in a reply. A relative path, an empty one or bad
 * syntax is refused before any host call (the backend parses the text first),
 * and a failed call says nothing about the host: neither may change what is
 * known about the connection or a folder. Everything else came from the host,
 * including "not found", "denied", "taken" (which probes first) and a listing.
 */
export type Evidence = "host" | "local";

export function evidenceOf(result: Result): Evidence {
  if ("failed" in result) return "local";
  if ("view" in result) return result.view.kind === "invalid" ? "local" : "host";
  return "host";
}

export type HostChange =
  | { readonly kind: "changed"; readonly host: string | null }
  | { readonly kind: "dropped" }
  | { readonly kind: "reconnected" };

export type PickEvent =
  | { readonly kind: "edit"; readonly text: string }
  | { readonly kind: "pick"; readonly path: string }
  | { readonly kind: "navigate"; readonly path: string }
  | { readonly kind: "host"; readonly change: HostChange }
  | { readonly kind: "fire"; readonly token: Token }
  | { readonly kind: "reply"; readonly token: Token; readonly result: Result }
  | { readonly kind: "unmount" };

/** A backend call the component runs; its answer returns as a `reply`. */
export type Effect =
  | { readonly kind: "check"; readonly token: Token; readonly debounce: boolean }
  | { readonly kind: "list"; readonly token: Token };

/** An answer about the field's folder, and when the request that gave it was issued. */
export interface Given {
  readonly answer: Answer;
  readonly at: number;
}

export interface Navigation {
  readonly path: string;
  readonly action: number;
  /** The row check that allowed it, applied when the listing lands. */
  readonly answer: Answer;
  /** When that row check was issued. */
  readonly at: number;
}

export interface PickState {
  readonly host: string | null;
  readonly text: string;
  readonly edit: number;
  readonly action: number;
  readonly round: number;
  /** The user typed or selected something since the host was chosen. */
  readonly dirty: boolean;
  readonly verdict: Answer | undefined;
  /** The answers about the field's folder since it last changed, with when each request was issued. */
  readonly answers: readonly Given[];
  readonly checking: boolean;
  /** The clock when the current edit's field check was sent, or -1 while it is only scheduled. */
  readonly fired: number;
  readonly denied: ReadonlyMap<string, string>;
  /** The last refusal of a row or a listing, shown as a note until the next action. */
  readonly refusal: { readonly path: string; readonly message: string } | undefined;
  readonly navigating: Navigation | undefined;
  readonly dropped: boolean;
  readonly clock: number;
  readonly seen: ReadonlyMap<string, number>;
  readonly alive: boolean;
}

export interface Step {
  readonly state: PickState;
  readonly effects: readonly Effect[];
}

const NO_EFFECTS: readonly Effect[] = [];

/** What the dialog says of a host that is down. */
export const NOT_CONNECTED = "not connected";

const problem = (kind: "unreadable" | "unreachable", message: string): Answer => ({
  view: { kind: "problem", problem: { kind, message } },
});

const problemOf = (answer: Answer, kind: "unreadable" | "unreachable"): string | undefined =>
  "view" in answer && answer.view.kind === "problem" && answer.view.problem.kind === kind
    ? answer.view.problem.message
    : undefined;

const isListing = (result: Result): result is ListingResult => "listing" in result;

function fieldCheck(state: PickState, debounce: boolean): Effect {
  return {
    kind: "check",
    debounce,
    token: {
      source: "field",
      path: state.text,
      edit: state.edit,
      action: state.action,
      round: state.round,
      at: state.clock,
      open: false,
    },
  };
}

/** A state that issues a request: the request is stamped with the new clock. */
const tick = (state: PickState): PickState => ({ ...state, clock: state.clock + 1 });

/** Records a denial (a path key) or a down host ("*") as seen now. */
function observe(state: PickState, key: string): PickState {
  const clock = state.clock + 1;
  return { ...state, clock, seen: new Map(state.seen).set(key, clock) };
}

export function initialPick(host: string | null, text: string): Step {
  const state: PickState = {
    host,
    text,
    edit: 0,
    action: 0,
    round: 0,
    dirty: false,
    verdict: undefined,
    answers: [],
    checking: text.trim() !== "",
    fired: -1,
    denied: new Map(),
    refusal: undefined,
    navigating: undefined,
    dropped: false,
    clock: 0,
    seen: new Map(),
    alive: true,
  };
  if (!state.checking) return { state, effects: NO_EFFECTS };
  const asked = tick(state);
  return { state: asked, effects: [fieldCheck(asked, true)] };
}

/** A denial is recorded for the folder in the field, in any of its forms. */
function isDenied(state: PickState): boolean {
  const checked = validated(state);
  return (
    deniedFor(state, state.text) !== undefined ||
    (checked !== undefined && deniedFor(state, checked) !== undefined)
  );
}

/**
 * What the field shows: a mark that still stands first (a denial or a host
 * down is shown at once), then "checking" while its check is outstanding,
 * otherwise its verdict.
 */
export function shownOf(state: PickState): Answer | "checking" | undefined {
  if (state.text.trim() === "") return undefined;
  const stands = standing(state, state.text);
  if (stands) return stands;
  return state.checking ? "checking" : state.verdict;
}

/** A row of the folder browser as the dialog renders it. */
export interface RowState {
  readonly path: string;
  readonly disabled: boolean;
  /** Why it is disabled: shown on the row and given to assistive technology. */
  readonly reason: string | undefined;
  /** The listing's mode-bit hint, if any. A hint never disables a row. */
  readonly hint: string | undefined;
}

/** The rows for these folders (This folder and the children): disabled with the reason when refused. */
export function rowsOf(
  state: PickState,
  paths: readonly string[],
  hints: ReadonlyMap<string, string> = new Map(),
): readonly RowState[] {
  return paths.map((path) => {
    const reason = deniedFor(state, path);
    // Only a refusal recorded by a live check disables a row; a hint does not.
    return { path, disabled: reason !== undefined, reason, hint: hints.get(path) };
  });
}

/** I1: the field may be saved. */
export function canSave(state: PickState): boolean {
  const { verdict } = state;
  return (
    state.alive &&
    verdict !== undefined &&
    "view" in verdict &&
    verdict.view.kind === "ok" &&
    !state.checking &&
    !isDenied(state) &&
    !state.dropped
  );
}

/** Whether a reply is current for its source, by the rules in the header. */
export function isCurrent(state: PickState, token: Token): boolean {
  if (!state.alive || token.round !== state.round) return false;
  if (token.source === "field") return token.edit === state.edit;
  if (token.source === "row") return token.action === state.action;
  return (
    token.action === state.action &&
    state.navigating?.action === token.action &&
    state.navigating.path === token.path
  );
}

/**
 * The one way two paths are compared: what the backend would call the same
 * folder. Repeated and trailing separators and `.` segments do not count;
 * on a Windows path (a drive or a share) neither do case and the kind of
 * separator. `..` is not resolved: the backend refuses it. A path without a
 * leading separator, drive or share is relative, and never equals an
 * absolute one.
 */
export function pathKey(path: string): string {
  return reportedPathKey(path.trim());
}

/** Compare paths reported by a host without editing literal filename characters. */
export function reportedPathKey(text: string): string {
  const windows = /^[A-Za-z]:(?:[\\/]|$)/u.test(text) || text.startsWith("\\\\");
  if (windows) {
    const share = text.startsWith("\\\\") ? "\\\\" : "";
    const parts = text
      .slice(share.length)
      .split(/[\\/]+/u)
      .filter((part) => part !== "" && part !== ".");
    return (share + parts.join("\\")).toLowerCase();
  }
  const parts = text.split("/").filter((part) => part !== "" && part !== ".");
  // A relative path is not the absolute path with the same names.
  return text.startsWith("/") ? `/${parts.join("/")}` : `rel:${parts.join("/")}`;
}

/** The path the backend validated for the current verdict, if it did. */
function validated(state: PickState): string | undefined {
  const { verdict } = state;
  return verdict && "view" in verdict && verdict.view.kind === "ok" ? verdict.view.path : undefined;
}

/** Whether `path` is the folder in the field: as typed, or as the backend validated it. */
function isField(state: PickState, path: string): boolean {
  const key = pathKey(path);
  const checked = validated(state);
  return pathKey(state.text) === key || (checked !== undefined && pathKey(checked) === key);
}

/** The reason a folder was refused, whichever way its path is written. */
export function deniedFor(state: PickState, path: string): string | undefined {
  return state.denied.get(pathKey(path));
}

function withDenied(state: PickState, path: string, message: string | undefined): PickState {
  const denied = new Map(state.denied);
  if (message === undefined) denied.delete(pathKey(path));
  else denied.set(pathKey(path), message);
  return { ...state, denied };
}

/**
 * What an accepted answer about `path`, issued at `at`, does to the marks. A
 * denial or a down host is observed now. A reachable answer lifts a mark
 * only if it was issued after the mark was seen (I8): a denial only by an
 * ok, a down mark by any answer from the host. The verdict is `give`n apart.
 */
function learnt(state: PickState, path: string, answer: Answer, at: number): PickState {
  return settle(learning(state, path, answer, at));
}

function learning(state: PickState, path: string, answer: Answer, at: number): PickState {
  // A reply the host had no part in changes nothing about the host or a folder.
  if (evidenceOf(answer) === "local") return state;
  const key = pathKey(path);
  const downAt = state.seen.get("*") ?? -1;
  const denial = problemOf(answer, "unreadable");
  if (denial !== undefined) {
    // The host answered, so a down mark seen before this was issued is stale.
    const next = observe(withDenied(state, path, denial), key);
    return at > downAt ? { ...next, dropped: false } : next;
  }
  if (problemOf(answer, "unreachable") !== undefined) {
    return observe({ ...state, dropped: true }, "*");
  }
  let next = state;
  // Only an ok lifts a denial; any answer from the host lifts a down mark.
  const ok = "view" in answer && answer.view.kind === "ok";
  if (ok && at > (state.seen.get(key) ?? -1)) next = withDenied(next, path, undefined);
  if (at > downAt) next = { ...next, dropped: false };
  return next;
}

/** The denial or down mark still standing for `path`, as an answer. */
function standing(state: PickState, path: string): Answer | undefined {
  // A host seen down is down for every path, and it is the first thing to say.
  if (state.dropped) return problem("unreachable", NOT_CONNECTED);
  const reason = deniedFor(state, path);
  return reason === undefined ? undefined : problem("unreadable", reason);
}

/**
 * What the field shows, from the answers about its folder and the marks:
 * a mark that still stands first (a host down before a denial), otherwise the
 * answer whose request was issued last, whatever order they came back in.
 */
function settle(state: PickState): PickState {
  if (state.answers.length === 0 || state.text.trim() === "") return state;
  const stands = standing(state, state.text);
  const newest = state.answers.reduce((best, given) => (given.at > best.at ? given : best));
  const verdict = stands ?? newest.answer;
  return verdict === state.verdict ? state : { ...state, verdict };
}

/**
 * Gives the field an accepted answer about its folder, after `learnt`. Only
 * the field's own check ends `checking` (`ends`): a row or a listing is
 * evidence, and a check still scheduled or out is still to be answered.
 */
function give(state: PickState, answer: Answer, at: number, ends = false): PickState {
  const next = { ...state, answers: [...state.answers, { answer, at }] };
  return settle(ends ? { ...next, checking: false } : next);
}

/** Selects `path`: it becomes the field's text under a new edit, with its answer as the verdict (when it is another folder). */
function selected(state: PickState, path: string, answer: Answer, at: number): PickState {
  const next = learnt(state, path, answer, at);
  // Choosing the folder the field already holds (the same folder, however
  // either is written) changes nothing about it: the answer is evidence beside
  // its own, and its own check goes on.
  if (pathKey(state.text) === pathKey(path)) {
    return give({ ...next, dirty: true, refusal: undefined, navigating: undefined }, answer, at);
  }
  return give(
    {
      ...next,
      text: path,
      edit: state.edit + 1,
      dirty: true,
      verdict: undefined,
      answers: [],
      checking: false,
      fired: -1,
      refusal: undefined,
      navigating: undefined,
    },
    answer,
    at,
  );
}

/**
 * One event, and then I10: the browser and the field must not contradict each
 * other. When the host is not known to be down and the field still holds a
 * "not connected" verdict with no check on its way (a listing opened, or any
 * answer from the host, took the flag away), the field is checked again at
 * once: it must not keep a verdict that the browser's state contradicts.
 */
export function reducePick(state: PickState, event: PickEvent): Step {
  const step = reduceCore(state, event);
  const after = step.state;
  const contradicted =
    !after.dropped &&
    after.alive &&
    !after.checking &&
    after.text.trim() !== "" &&
    after.verdict !== undefined &&
    problemOf(after.verdict, "unreachable") !== undefined;
  if (!contradicted) return step;
  const again: PickState = { ...tick(after), edit: after.edit + 1, fired: -1, checking: true };
  return { state: again, effects: [...step.effects, fieldCheck(again, false)] };
}

function reduceCore(state: PickState, event: PickEvent): Step {
  if (!state.alive) return { state, effects: NO_EFFECTS };
  switch (event.kind) {
    case "unmount":
      return { state: { ...state, alive: false }, effects: NO_EFFECTS };
    case "edit": {
      const next: PickState = {
        ...tick(state),
        text: event.text,
        edit: state.edit + 1,
        action: state.action + 1,
        dirty: true,
        verdict: undefined,
        answers: [],
        fired: -1,
        checking: event.text.trim() !== "",
        refusal: undefined,
        navigating: undefined,
      };
      return { state: next, effects: next.checking ? [fieldCheck(next, true)] : NO_EFFECTS };
    }
    case "pick":
    case "navigate": {
      const next: PickState = {
        ...tick(state),
        action: state.action + 1,
        refusal: undefined,
        navigating: undefined,
      };
      const token: Token = {
        source: "row",
        path: event.path,
        edit: next.edit,
        action: next.action,
        round: next.round,
        at: next.clock,
        open: event.kind === "navigate",
      };
      return { state: next, effects: [{ kind: "check", token, debounce: false }] };
    }
    case "fire": {
      // Only the field check of the current edit, and once.
      if (event.token.source !== "field" || !isCurrent(state, event.token) || state.fired >= 0) {
        return { state, effects: NO_EFFECTS };
      }
      const sent = tick(state);
      return { state: { ...sent, fired: sent.clock }, effects: NO_EFFECTS };
    }
    case "host":
      return hostChange(state, event.change);
    default:
      return reply(state, event.token, event.result);
  }
}

function hostChange(state: PickState, change: HostChange): Step {
  switch (change.kind) {
    case "changed": {
      const edit = state.edit + 1;
      return {
        state: {
          ...state,
          host: change.host,
          text: "",
          edit,
          seen: new Map(),
          dirty: false,
          action: state.action + 1,
          verdict: undefined,
          answers: [],
          fired: -1,
          checking: false,
          denied: new Map(),
          refusal: undefined,
          navigating: undefined,
          dropped: false,
        },
        effects: NO_EFFECTS,
      };
    }
    case "dropped": {
      const ended: PickState = observe(
        { ...state, action: state.action + 1, navigating: undefined, dropped: true },
        "*",
      );
      const next =
        ended.text.trim() === ""
          ? ended
          : give(ended, problem("unreachable", NOT_CONNECTED), ended.clock);
      return { state: next, effects: NO_EFFECTS };
    }
    default: {
      const next: PickState = {
        ...tick(state),
        seen: new Map(),
        round: state.round + 1,
        edit: state.edit + 1,
        action: state.action + 1,
        verdict: undefined,
        answers: [],
        fired: -1,
        checking: state.text.trim() !== "",
        denied: new Map(),
        refusal: undefined,
        navigating: undefined,
        dropped: false,
      };
      return { state: next, effects: next.checking ? [fieldCheck(next, true)] : NO_EFFECTS };
    }
  }
}

function reply(state: PickState, token: Token, result: Result): Step {
  if (!isCurrent(state, token)) return { state, effects: NO_EFFECTS };
  if (isListing(result)) {
    return token.source === "listing"
      ? listed(state, token, result)
      : { state, effects: NO_EFFECTS };
  }
  switch (token.source) {
    case "field": {
      // Stamped when it was sent, not when it was scheduled.
      const at = state.fired >= 0 ? state.fired : token.at;
      const known = learnt(state, state.text, result, at);
      return { state: give(known, result, at, true), effects: NO_EFFECTS };
    }
    case "row":
      return answeredRow(state, token, result);
    default:
      return { state, effects: NO_EFFECTS };
  }
}

function listed(state: PickState, token: Token, result: ListingResult): Step {
  const nav = state.navigating;
  if (!nav) return { state, effects: NO_EFFECTS };
  const path = token.path;
  switch (result.listing) {
    case "listed": {
      // The folder opened, so the host answered: a "not connected" seen
      // before this listing was asked is stale.
      const up = token.at > (state.seen.get("*") ?? -1);
      const opened = settle(up ? { ...state, dropped: false } : state);
      // An answer of "not connected" from before the listing says nothing of
      // the folder: the selection has no verdict until it is checked.
      if (problemOf(nav.answer, "unreachable") !== undefined) {
        const next: PickState = {
          ...tick(opened),
          text: path,
          edit: state.edit + 1,
          dirty: true,
          verdict: undefined,
          answers: [],
          fired: -1,
          checking: true,
          refusal: undefined,
          navigating: undefined,
        };
        return { state: next, effects: [fieldCheck(next, true)] };
      }
      // The saved row answer cannot lift a denial seen after it was issued.
      return { state: selected(opened, path, nav.answer, nav.at), effects: NO_EFFECTS };
    }
    case "denied": {
      const answer = problem("unreadable", result.message);
      const marked: PickState = {
        ...learnt(state, path, answer, token.at),
        navigating: undefined,
        refusal: { path, message: result.message },
      };
      return {
        state: isField(state, path) ? give(marked, answer, token.at) : marked,
        effects: NO_EFFECTS,
      };
    }
    case "offline": {
      const answer = problem("unreachable", result.message);
      const marked: PickState = {
        ...learnt(state, path, answer, token.at),
        navigating: undefined,
      };
      // A host that cannot be asked is down for the field whatever its path.
      return {
        state: marked.text.trim() === "" ? marked : give(marked, answer, token.at),
        effects: NO_EFFECTS,
      };
    }
    default:
      return { state: { ...state, navigating: undefined }, effects: NO_EFFECTS };
  }
}

/** A row check answered: a denial marks the row, anything else selects or opens it. */
function answeredRow(state: PickState, token: Token, answer: Answer): Step {
  const path = token.path;
  const denial = problemOf(answer, "unreadable");
  const down = problemOf(answer, "unreachable") !== undefined;
  // What the answer says about the field's own folder, or about the host.
  const forField = isField(state, path) || down;
  if (denial !== undefined) {
    const marked: PickState = {
      ...learnt(state, path, answer, token.at),
      navigating: undefined,
      refusal: { path, message: denial },
    };
    return {
      state: forField ? give(marked, answer, token.at) : marked,
      effects: NO_EFFECTS,
    };
  }
  if (!token.open) return { state: selected(state, path, answer, token.at), effects: NO_EFFECTS };
  // A navigation selects only when its listing lands. A host that cannot be
  // asked is still listed, which shows it offline.
  const known = tick(learnt(state, path, answer, token.at));
  const told = forField && known.text.trim() !== "" ? give(known, answer, token.at) : known;
  const next: PickState = {
    ...told,
    navigating: { path, action: state.action, answer, at: token.at },
  };
  const listToken: Token = {
    source: "listing",
    path,
    edit: next.edit,
    action: next.action,
    round: next.round,
    at: next.clock,
    open: true,
  };
  return { state: next, effects: [{ kind: "list", token: listToken }] };
}
