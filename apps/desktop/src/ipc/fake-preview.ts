// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The preview in memory for end-to-end tests. Only the `e2e` build loads it.
// It keeps the rules of the backend that a tab can see: a rule that is not
// Active has no preview, a local rule only, up to 8 views and one per
// project, a prod host asks first, and an address outside the preview is
// blocked and reported.

import type {
  PreviewBounds,
  PreviewClient,
  PreviewEventSpec,
  PreviewFailureClass,
  PreviewOpenInput,
  PreviewOpenedSpec,
} from "./preview.ts";
import { SessionCommandError } from "./sessions.ts";

/** Previews open at once. */
const MAX_PREVIEWS = 8;
/** Longest path the view is asked to load, in bytes. */
export const MAX_PATH = 2048;

/** What the fake knows of a saved rule, as the backend reads it. */
export interface FakeRule {
  /** The project the rule belongs to. */
  project: string | null;
  /** The tunnel is Active. */
  running: boolean;
  /** A local rule, the only kind with a preview. */
  local: boolean;
  /** The host carries the `prod` tag. */
  prod: boolean;
  /** The destination, as `host:port`. */
  destination: string;
}

interface FakePreviewView {
  id: string;
  rule: string;
  project: string;
  origin: string;
  /** The path the view shows. */
  path: string;
  reloads: number;
  bounds: PreviewBounds;
  /** Reads only: a prod host without Allow writes. */
  readOnly: boolean;
}

/** The fake, with what a test needs to see and to cause. */
interface FakePreview extends PreviewClient {
  views(): readonly FakePreviewView[];
  /** Makes the view report a failed load of `failure`'s class. */
  fail(id: string, failure: PreviewFailureClass, message?: string): void;
}

declare global {
  interface Window {
    tauminusPreviewViews?: FakePreview["views"];
  }
}

const message: Record<PreviewFailureClass, string> = {
  tunnelNotRunning: "Tunnel not running",
  dnsError: "The name of the service did not resolve",
  tlsError: "The service answers TLS to a plain request",
  serviceNotResponding: "connection refused",
  remoteUnknown:
    "The remote host did not answer; the cause is not known over SSH, so a DNS failure cannot be told from a stopped service.",
};

const fail = (code: SessionCommandError["code"], text: string) =>
  Promise.reject(new SessionCommandError({ code, message: text }));

/** The most code units of a URL looked at. A longer one is not shown at all. */
const MAX_SCAN = 8 * 1024;
/** Shown instead of a URL that cannot be shown without risking credentials. */
const OMITTED = "[omitted]";

const encoder = new TextEncoder();

/** The first `limit` UTF-8 bytes of `text`, cut at a character. */
function cutBytes(text: string, limit: number): string {
  let out = "";
  let bytes = 0;
  for (const ch of text) {
    bytes += encoder.encode(ch).length;
    if (bytes > limit) break;
    out += ch;
  }
  return out;
}

/**
 * What the backend shows of a blocked URL, by the same rule as `report_url`
 * in the domain crate: `[omitted]`, or the text up to its first `?` or `#`,
 * cut to `limit` bytes of UTF-8, without control or invisible characters.
 *
 * The invariant, and the whole of the rule: a URL cannot carry userinfo
 * without an `@`, so a text with no `@` has no credentials in its
 * authority; a text with one is not shown at all; the query and the
 * fragment, which can carry tokens, are never shown. Nothing here parses a
 * scheme, an authority, a backslash or a host.
 *
 * The text is prepared as the engine's URL parser prepares it: leading and
 * trailing C0 control characters and spaces go, and every tab, carriage
 * return and newline is removed. A text longer than `MAX_SCAN` code units
 * is omitted without a look at the rest.
 */
export function reportUrl(raw: string, limit = 200): string {
  if (raw.length > MAX_SCAN) return OMITTED;
  // eslint-disable-next-line no-control-regex
  const text = raw.replace(/^[\u0000-\u0020]+|[\u0000-\u0020]+$/g, "").replace(/[\t\n\r]/g, "");
  if (text.includes("@")) return OMITTED;
  const query = text.search(/[?#]/);
  return clean(cutBytes(query >= 0 ? text.slice(0, query) : text, limit), limit);
}

function clean(text: string, limit: number): string {
  // eslint-disable-next-line no-control-regex
  const kept = text.replace(/[\u0000-\u001f\u007f-\u009f​-‏‪-‮⁦-⁩]/g, "");
  return cutBytes(kept, limit);
}

/**
 * The path of an address typed in the tab: a path passes, an `http` address
 * passes when its origin is the preview's or the destination's. `null` for
 * anything else.
 */
export function addressPath(origin: string, destination: string, text: string): string | null {
  const typed = text.trim();
  let path: string | null = null;
  if (typed.startsWith("/") && !typed.startsWith("//")) {
    path = typed;
  } else {
    const origins = [origin, `http://${destination}`];
    if (destination.endsWith(":80")) origins.push(`http://${destination.slice(0, -3)}`);
    for (const o of origins) {
      if (typed.slice(0, o.length).toLowerCase() !== o.toLowerCase()) continue;
      const rest = typed.slice(o.length);
      if (rest === "") path = "/";
      else if (rest.startsWith("/")) path = rest;
      else if (rest.startsWith("?") || rest.startsWith("#")) path = `/${rest}`;
      else continue;
      break;
    }
  }
  if (path === null) return null;
  // eslint-disable-next-line no-control-regex
  const bad = /[\u0000- \u007f- \\]/.test(path);
  return bad || path.length > MAX_PATH ? null : path;
}

export function fakePreview(
  rules: (rule: string, project: string) => FakeRule | undefined,
  /** A reason to make the preview unavailable, as an unchecked platform is. */
  unavailable?: string,
): FakePreview {
  const open = new Map<string, FakePreviewView & { destination: string }>();
  const sinks = new Map<string, (event: PreviewEventSpec) => void>();

  const view = (id: string) => {
    const found = open.get(id);
    if (found === undefined)
      throw new SessionCommandError({ code: "not_found", message: `no preview ${id}` });
    return found;
  };
  // Ids only grow, so a closed preview's id is never its successor's.
  let last = 0;

  const views = () => [...open.values()];
  if (typeof window !== "undefined") window.tauminusPreviewViews = views;
  return {
    views,
    availability: async () => ({
      available: unavailable === undefined,
      reason: unavailable ?? null,
    }),
    async open(input: PreviewOpenInput, onEvent): Promise<PreviewOpenedSpec> {
      if (unavailable !== undefined) return fail("unsupported_platform", unavailable);
      const rule = rules(input.rule, input.project);
      if (rule === undefined || !rule.running) return fail("not_allowed", "Tunnel not running");
      if (rule.project !== input.project) {
        return fail("not_allowed", "this rule belongs to another project");
      }
      if (!rule.local) return fail("unsupported", "only a local rule has a preview");
      if (rule.prod && !input.confirmProd) {
        return fail(
          "needs_confirmation",
          "a prod host asks first: this page can send requests to its service",
        );
      }
      if ([...open.values()].some((v) => v.project === input.project)) {
        return fail("limit_reached", "this project already has a preview open");
      }
      if (open.size >= MAX_PREVIEWS) {
        return fail("limit_reached", `at most ${MAX_PREVIEWS} previews can be open`);
      }
      last += 1;
      const id = String(last);
      const port = 41_000 + last;
      const origin = `http://127.0.0.1:${port}`;
      open.set(id, {
        id,
        rule: input.rule,
        project: input.project,
        origin,
        path: "/",
        reloads: 0,
        bounds: input.bounds,
        readOnly: rule.prod && !input.allowWrites,
        destination: rule.destination,
      });
      sinks.set(id, onEvent);
      return { id, origin };
    },
    async navigate(id, address) {
      const found = view(id);
      const path = addressPath(found.origin, found.destination, address);
      if (path === null) {
        sinks.get(id)?.({ kind: "blocked", url: reportUrl(address), suppressed: 0 });
        return fail("invalid_argument", "outside this preview");
      }
      found.path = path;
      sinks.get(id)?.({ kind: "page", address: found.origin + path, loading: false });
      return undefined;
    },
    async pickElement(id) {
      view(id);
      return null;
    },
    async reload(id) {
      const found = view(id);
      found.reloads += 1;
      sinks.get(id)?.({ kind: "page", address: found.origin + found.path, loading: false });
    },
    async place(id, bounds) {
      view(id).bounds = bounds;
    },
    async close(id) {
      sinks.delete(id);
      return open.delete(id);
    },
    fail(id, failure, text) {
      view(id);
      sinks.get(id)?.({ kind: "failed", class: failure, message: text ?? message[failure] });
    },
  };
}
