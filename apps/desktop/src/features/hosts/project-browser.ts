// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What the folder browser shows, as a function of its listing state and of
// whether the host is confirmed disconnected. A disconnect can be confirmed
// by any source (a path check, a row check, a listing, a drop), in any
// listing state, so the rule is defined for every state:
//
//   listing state   host connected         host disconnected
//   loading         the listing, loading   Reconnect
//   ready           the folders            Reconnect
//   denied          the folders and a note Reconnect
//   timed out       Try again              Reconnect
//   failed          Try again              Reconnect
//   offline         Reconnect              Reconnect
//
// A state whose only action is Try again is never shown while the host is
// known to be disconnected: trying again cannot work until it is connected.

export type ListingKind = "loading" | "ready" | "denied" | "timedOut" | "failed" | "offline";

export type Panel = "loading" | "list" | "retry" | "reconnect";

export const LISTING_KINDS: readonly ListingKind[] = [
  "loading",
  "ready",
  "denied",
  "timedOut",
  "failed",
  "offline",
];

export function panelOf(kind: ListingKind, disconnected: boolean): Panel {
  if (disconnected) return "reconnect";
  switch (kind) {
    case "loading":
      return "loading";
    case "ready":
    case "denied":
      return "list";
    case "timedOut":
    case "failed":
      return "retry";
    default:
      return "reconnect";
  }
}
