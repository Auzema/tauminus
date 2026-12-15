// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ForwardSpec, ForwardState } from "@/ipc/index.ts";
import type { Tab } from "@/features/workspace/workspace.ts";

import { opensToNetwork } from "./rules.ts";

const isLocal = (host: string) => ["localhost", "loopback", "127.0.0.1", "::1"].includes(host);
/** A listener on every address, spelled as the word or as an unspecified IP. */
const isWildcard = (bind: string) => ["any", "0.0.0.0", "::"].includes(bind);
export const endpoint = (name: string, port: number) =>
  (name.includes(":") ? "[" + name + "]" : name) + ":" + port;

/** Show the active route while a saved edit is awaiting Apply. */
export function tunnelRoute(rule: ForwardSpec, host: string, state?: ForwardState) {
  const shape = state?.running ?? rule;
  const port = state?.port ?? shape.port;
  const listener = endpoint(
    isLocal(shape.bind) ? "localhost" : shape.bind === "any" ? "*" : shape.bind,
    port,
  );
  if (shape.kind === "dynamic") return "SOCKS " + listener + " via " + host;
  const target = shape.toHost ?? "localhost";
  const destination = endpoint(target, shape.toPort ?? 0);
  if (shape.kind === "remote") return endpoint(host, port) + " → " + destination;
  return (
    listener +
    " → " +
    (isLocal(target) ? endpoint(host, shape.toPort ?? 0) : host + " → " + destination)
  );
}

export function tunnelUrl(rule: ForwardSpec, state?: ForwardState) {
  if (state?.port == null) return undefined;
  const shape = state.running ?? rule;
  if (shape.kind === "dynamic" || (shape.kind === "remote" && !opensToNetwork(shape.bind)))
    return undefined;
  if (shape.kind === "remote" && isWildcard(shape.bind)) return undefined;
  // `0.0.0.0` and `::` each bind one address family, and another rule may
  // hold the same port in the other family, so name that family's loopback.
  if (["0.0.0.0", "::"].includes(shape.bind)) return deviceAddress(shape.bind, state.port);
  // `any` listens on both families, which include loopback.
  const host = isLocal(shape.bind) || shape.bind === "any" ? "localhost" : shape.bind;
  return "http://" + endpoint(host, state.port);
}

/** The reachable address on this device when its native preview is unavailable. */
export function deviceAddress(bind: string, port: number) {
  const ip = ["loopback", "localhost", "any", "0.0.0.0"].includes(bind)
    ? "127.0.0.1"
    : bind === "::"
      ? "::1"
      : bind;
  return "http://" + endpoint(ip, port);
}

/** Tabs sharing the same host, project and saved rule use this tunnel. */
export function previewTabIds(tabs: readonly Tab[], host: string, rule: ForwardSpec) {
  return tabs
    .filter(
      (tab) =>
        tab.kind === "preview" &&
        tab.host === host &&
        tab.project === rule.project &&
        tab.previewRule === rule.id,
    )
    .map((tab) => tab.id);
}

export function pendingChanges(rule: ForwardSpec, state?: ForwardState): boolean {
  const active = state?.running;
  return (
    !!active &&
    (active.kind !== rule.kind ||
      active.bind !== rule.bind ||
      active.port !== rule.port ||
      active.toHost !== (rule.toHost ?? null) ||
      active.toPort !== (rule.toPort ?? null))
  );
}

export function validPort(value: string) {
  return /^\d{1,5}$/.test(value) && Number(value) >= 1 && Number(value) <= 65535;
}
