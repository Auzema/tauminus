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
//   verdict   the backend's answer for the current edit, if any.
//   checking  a check for the current edit is out and not answered.
//   denied    folders a check or listing refused, with the reason (the rows).
//   dropped   the host is known to be disconnected: Reconnect is offered.
//
// EVENTS
//   edit(text)            the user types in the field.
//   pick(path)            click, Space or This folder on a row.
//   navigate(path)        Enter, double click, Backspace, Up, a breadcrumb.
//   host(changed|dropped|reconnected)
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
// INVARIANTS (asserted over every sequence of up to 6 events in the tests)
//   I1  `canSave` holds only when the verdict for the current edit, host and
//       text is ok, no denial is recorded for the text, no check for it is
//       pending, and the host is not known to be down.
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

import type { PathCheckView } from "@/ipc/index.ts";

export type Answer = { readonly view: PathCheckView } | { readonly failed: string };

export type Source = "field" | "row" | "listing";

export interface Token {
  readonly source: Source;
  readonly path: string;
  readonly edit: number;
  readonly action: number;
  readonly round: number;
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

export type HostChange =
  | { readonly kind: "changed"; readonly host: string | null }
  | { readonly kind: "dropped" }
  | { readonly kind: "reconnected" };

export type PickEvent =
  | { readonly kind: "edit"; readonly text: string }
  | { readonly kind: "pick"; readonly path: string }
  | { readonly kind: "navigate"; readonly path: string }
  | { readonly kind: "host"; readonly change: HostChange }
  | { readonly kind: "reply"; readonly token: Token; readonly result: Result }
  | { readonly kind: "unmount" };

/** A backend call the component runs; its answer returns as a `reply`. */
export type Effect =
  | { readonly kind: "check"; readonly token: Token; readonly debounce: boolean }
  | { readonly kind: "list"; readonly token: Token };

export interface Navigation {
  readonly path: string;
  readonly action: number;
  /** The row check that allowed it, applied when the listing lands. */
  readonly answer: Answer;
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
  readonly checking: boolean;
  readonly denied: ReadonlyMap<string, string>;
  /** The last refusal of a row or a listing, shown as a note until the next action. */
  readonly refusal: { readonly path: string; readonly message: string } | undefined;
  readonly navigating: Navigation | undefined;
  readonly dropped: boolean;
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
      open: false,
    },
  };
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
    checking: text.trim() !== "",
    denied: new Map(),
    refusal: undefined,
    navigating: undefined,
    dropped: false,
    alive: true,
  };
  return { state, effects: state.checking ? [fieldCheck(state, true)] : NO_EFFECTS };
}

/** A denial is recorded for the folder in the field, in any of its forms. */
function isDenied(state: PickState): boolean {
  const checked = validated(state);
  return (
    deniedFor(state, state.text) !== undefined ||
    (checked !== undefined && deniedFor(state, checked) !== undefined)
  );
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

/** Puts `answer` in the field as the verdict of a new edit, which also ends any older check. */
function applied(state: PickState, answer: Answer): PickState {
  return { ...state, edit: state.edit + 1, verdict: answer, checking: false };
}

/**
 * The one way two paths are compared: what the backend would call the same
 * folder. Repeated and trailing separators and `.` segments do not count;
 * on a Windows path (a drive or a share) neither do case and the kind of
 * separator. `..` is not resolved: the backend refuses it.
 */
export function pathKey(path: string): string {
  const text = path.trim();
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
  return `/${parts.join("/")}`;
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
 * What an answer about `path` teaches: the denial of the folder, and whether
 * the host is down. A host that cannot be asked is down for every path, so
 * such an answer replaces the field's verdict whatever path it was about,
 * and ends any older check that is still out.
 */
function learnt(state: PickState, path: string, answer: Answer): PickState {
  const next = withDenied(state, path, problemOf(answer, "unreadable"));
  if (problemOf(answer, "unreachable") !== undefined) {
    const down: PickState = { ...next, dropped: true };
    return down.text.trim() === "" ? { ...down, edit: down.edit + 1 } : applied(down, answer);
  }
  return "failed" in answer ? next : { ...next, dropped: false };
}

/** Selects `path`: it becomes the field's text under a new edit, with `answer` as its verdict. */
function selected(state: PickState, path: string, answer: Answer): PickState {
  const next = learnt(state, path, answer);
  return {
    ...next,
    text: path,
    edit: state.edit + 1,
    dirty: true,
    verdict: answer,
    checking: false,
    refusal: undefined,
    navigating: undefined,
  };
}

export function reducePick(state: PickState, event: PickEvent): Step {
  if (!state.alive) return { state, effects: NO_EFFECTS };
  switch (event.kind) {
    case "unmount":
      return { state: { ...state, alive: false }, effects: NO_EFFECTS };
    case "edit": {
      const next: PickState = {
        ...state,
        text: event.text,
        edit: state.edit + 1,
        action: state.action + 1,
        dirty: true,
        verdict: undefined,
        checking: event.text.trim() !== "",
        refusal: undefined,
        navigating: undefined,
      };
      return { state: next, effects: next.checking ? [fieldCheck(next, true)] : NO_EFFECTS };
    }
    case "pick":
    case "navigate": {
      const next: PickState = {
        ...state,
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
        open: event.kind === "navigate",
      };
      return { state: next, effects: [{ kind: "check", token, debounce: false }] };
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
          dirty: false,
          action: state.action + 1,
          verdict: undefined,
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
      const ended: PickState = {
        ...state,
        action: state.action + 1,
        navigating: undefined,
        dropped: true,
      };
      const next =
        ended.text.trim() === ""
          ? { ...ended, edit: ended.edit + 1 }
          : applied(ended, problem("unreachable", NOT_CONNECTED));
      return { state: next, effects: NO_EFFECTS };
    }
    default: {
      const next: PickState = {
        ...state,
        round: state.round + 1,
        edit: state.edit + 1,
        action: state.action + 1,
        verdict: undefined,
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
    case "field":
      return {
        state: learnt({ ...state, verdict: result, checking: false }, state.text, result),
        effects: NO_EFFECTS,
      };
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
      // The folder opened, so an answer of "not connected" from before the
      // listing is stale: the selection has no verdict until it is checked.
      if (problemOf(nav.answer, "unreachable") !== undefined) {
        const next: PickState = {
          ...state,
          text: path,
          edit: state.edit + 1,
          dirty: true,
          verdict: undefined,
          checking: true,
          refusal: undefined,
          navigating: undefined,
          dropped: false,
        };
        return { state: next, effects: [fieldCheck(next, true)] };
      }
      return { state: selected(state, path, nav.answer), effects: NO_EFFECTS };
    }
    case "denied": {
      const marked = withDenied(
        { ...state, navigating: undefined, refusal: { path, message: result.message } },
        path,
        result.message,
      );
      const next = isField(state, path)
        ? applied(marked, problem("unreadable", result.message))
        : marked;
      return { state: next, effects: NO_EFFECTS };
    }
    case "offline":
      return {
        state: learnt(
          { ...state, navigating: undefined },
          path,
          problem("unreachable", result.message),
        ),
        effects: NO_EFFECTS,
      };
    default:
      return { state: { ...state, navigating: undefined }, effects: NO_EFFECTS };
  }
}

/** A row check answered: a denial marks the row, anything else selects or opens it. */
function answeredRow(state: PickState, token: Token, answer: Answer): Step {
  const path = token.path;
  const denial = problemOf(answer, "unreadable");
  if (denial !== undefined) {
    const marked = withDenied(
      { ...state, navigating: undefined, refusal: { path, message: denial } },
      path,
      denial,
    );
    return { state: isField(state, path) ? applied(marked, answer) : marked, effects: NO_EFFECTS };
  }
  if (!token.open) return { state: selected(state, path, answer), effects: NO_EFFECTS };
  // A navigation selects only when its listing lands. A host that cannot be
  // asked is still listed, which shows it offline.
  const known = learnt(state, path, answer);
  const next: PickState = { ...known, navigating: { path, action: state.action, answer } };
  const listToken: Token = {
    source: "listing",
    path,
    edit: next.edit,
    action: next.action,
    round: next.round,
    open: true,
  };
  return { state: next, effects: [{ kind: "list", token: listToken }] };
}
