// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What the project dialog knows about the connection of each saved host. It
// is the host's state, so it lives here and not in a component: a folder
// browser is mounted and unmounted as the dialog moves between hosts, and a
// login started from one instance finishes for whichever instance is mounted.
//
//   epoch    counts the logins that succeeded for the host. A browser lists
//            under the epoch it saw; when the host's epoch is newer than the
//            one a mounted browser listed under, it lists again.
//   attempt  the Reconnect in progress, if any. A newer one replaces it; a
//            result for a replaced attempt is ignored.
//   failure  how the last attempt ended, when it did not succeed.
//
// M4 (status honesty): rows shown are the result of a successful listing
// under the host's current epoch. A listing that fails under a newer epoch
// replaces the rows with the failure; it never falls back to rows of an older
// epoch. Every row set therefore carries the epoch it was listed under.
//
// Complexity: every operation is O(1) in the number of hosts (a Map lookup);
// a change notifies each subscriber once, so a login costs O(subscribers),
// which is the mounted browser and the dialog.

export interface HostLink {
  readonly epoch: number;
  readonly attempt: number | undefined;
  readonly failure: string | undefined;
}

export const NO_LINK: HostLink = { epoch: 0, attempt: undefined, failure: undefined };

/** Whether a browser that listed under `listedUnder` must list again for `epoch`. */
export function relistFor(listedUnder: number, epoch: number): boolean {
  return epoch > listedUnder;
}

/** What a listing that failed leaves on show. */
export type FailedListing = "offline" | "parent" | "keep" | "failed";

/**
 * The failure of a listing, as the browser shows it. Rows stay only for a
 * navigation whose folder refused to open, and only rows (`keepable`) that
 * were listed under the host's current epoch; a refresh and everything else
 * shows the failure with its reason (the panel `panelOf` gives it).
 */
export function failedListing(failure: {
  readonly unavailable: boolean;
  readonly timedOut: boolean;
  readonly fallback: boolean;
  readonly refresh: boolean;
  readonly keepable: boolean;
}): FailedListing {
  if (failure.unavailable) return "offline";
  if (failure.timedOut) return "failed";
  if (failure.fallback) return "parent";
  if (failure.refresh) return "failed";
  return failure.keepable ? "keep" : "failed";
}

export class HostLinks {
  readonly #links = new Map<string, HostLink>();
  readonly #listeners = new Set<() => void>();
  #attempts = 0;

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  /** The record of `host`; the same object until it changes. */
  link(host: string): HostLink {
    return this.#links.get(host) ?? NO_LINK;
  }

  /** A new Reconnect of `host`: its id, and the id of the attempt it replaced. */
  begin(host: string): { readonly id: number; readonly replaced: number | undefined } {
    this.#attempts += 1;
    const id = this.#attempts;
    const before = this.link(host);
    this.#set(host, { ...before, attempt: id, failure: undefined });
    return { id, replaced: before.attempt };
  }

  /** Whether `attempt` is still the one in progress for `host`. */
  isCurrent(host: string, attempt: number): boolean {
    return this.link(host).attempt === attempt;
  }

  /** The login of `attempt` succeeded. Ignored when it was replaced. */
  succeed(host: string, attempt: number): boolean {
    if (!this.isCurrent(host, attempt)) return false;
    const before = this.link(host);
    this.#set(host, { epoch: before.epoch + 1, attempt: undefined, failure: undefined });
    return true;
  }

  /** The login of `attempt` ended without success. Ignored when it was replaced. */
  fail(host: string, attempt: number, failure: string): void {
    if (!this.isCurrent(host, attempt)) return;
    this.#set(host, { ...this.link(host), attempt: undefined, failure });
  }

  #set(host: string, next: HostLink): void {
    this.#links.set(host, next);
    for (const listener of this.#listeners) listener();
  }
}
