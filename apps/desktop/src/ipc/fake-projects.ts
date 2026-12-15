// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Projects in memory for tests and the `e2e` build. It follows the backend's
// rules: paths normalised per OS family, one project per folder on a host,
// 2 000 in all and 512 per host, order kept per host, Home first and fixed.
// Folders and repositories are declared up front; the real backend asks the
// host. Remove runs nothing, as in the backend (`commandsRun` stays 0).

import {
  BROWSE_LIMIT,
  MAX_PATH_BYTES,
  MAX_PROJECTS,
  MAX_PROJECTS_PER_HOST,
  type AddedProjectView,
  type ForgeView,
  type BrowseView,
  type CheckFor,
  type FolderView,
  type GitView,
  type PathCheckView,
  type ProblemKind,
  type ProjectAddInput,
  type ProjectCheck,
  type ProjectMoveTarget,
  type ProjectForge,
  type ProjectMarkView,
  type ProjectView,
  type ProjectsClient,
} from "./projects.ts";
import type { PromptKind } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

type OsFamily = "posix" | "windows";

/** A folder on a host: `null` for This computer, else a saved host's id. */
export interface FakeFolder {
  host: string | null;
  path: string;
  /** Absent: it exists and can be listed. */
  problem?: Exclude<ProblemKind, "unreachable"> | undefined;
  /** Its listing carries a mode-bit hint of no access although the check allows it (an ACL). */
  modeHint?: boolean | undefined;
}

export interface FakeRepo {
  host: string | null;
  root: string;
  /** `null` is a detached HEAD. */
  branch: string | null;
  /** The forge of its `origin` remote; absent: no remote or another forge. */
  forge?: ForgeView;
  /** The GitHub owner, for a `github` forge. */
  owner?: string;
}

export interface FakeProjectsOptions {
  /** Folders that exist; a path not listed is missing. */
  folders?: readonly FakeFolder[];
  repos?: readonly FakeRepo[];
  /** Saved hosts that exist; a project on another one is kept, flagged. */
  hosts?: () => readonly string[];
  /** Saved hosts that write Windows paths. */
  windowsHosts?: readonly string[];
  /** This computer's home folder. Absent: no Home project. */
  home?: string;
  /** Whether This computer writes Windows paths. */
  localWindows?: boolean;
  /** E2E-only project records and order, standing in for projects.json across reloads. */
  storage?: Storage;
  /**
   * What the forge would send for an owner: a `data:` URL, or `null` for a
   * failed fetch. An owner not listed fails too.
   */
  avatars?: Readonly<Record<string, string | null>>;
  /** Show repository avatars; absent: on. Off, nothing is fetched. */
  avatarsEnabled?: () => boolean;
  /** Each saved host's home folder; absent: its root. */
  homes?: Readonly<Record<string, string>>;
  /** Saved hosts that are not connected: nothing on them can be asked. */
  unreachable?: readonly string[];
  /** Saved hosts whose account is unknown (no commands): their listings mark no folder. */
  blindHosts?: readonly string[];
  /**
   * Saved hosts whose login asks for a password: a browse or check fails
   * `unavailable` until `connect` gets one.
   */
  needsPassword?: readonly string[];
}

const reserved = /[<>:"|?*]/u;

function fail(code: SessionCommandError["code"], message: string): never {
  throw new SessionCommandError({ code, message });
}

function bytes(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** Control characters, and those that change how text reads or breaks lines. */
function hasControl(text: string): boolean {
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    if (
      code <= 0x1f ||
      (code >= 0x7f && code <= 0x9f) ||
      code === 0x61c ||
      code === 0x200e ||
      code === 0x200f ||
      (code >= 0x2028 && code <= 0x202e) ||
      (code >= 0x2066 && code <= 0x2069)
    ) {
      return true;
    }
  }
  return false;
}

const DEVICES = new Set(["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]);

/** A device name, with or without an extension: `NUL`, `com1.txt`. */
function isDevice(name: string): boolean {
  const stem = (name.split(".")[0] ?? name).replace(/ +$/u, "").toUpperCase();
  return DEVICES.has(stem) || /^(COM|LPT)[1-9]$/u.test(stem);
}

/** Drops `.` and empty segments. */
function resolve(parts: readonly string[]): string[] {
  const out: string[] = [];
  for (const part of parts) {
    if (part === "" || part === ".") continue;
    out.push(part);
  }
  return out;
}

/**
 * The backend's `HostPath::parse`: absolute, no control characters, at most
 * 4 KiB, trailing separators removed, `.` and `..` resolved lexically.
 * Throws a `path:` error.
 */
function refuse(why: string): never {
  return fail("invalid_argument", `path: ${why}`);
}

export function normalisePath(family: OsFamily, text: string): string {
  if (text === "") refuse("the path is empty");
  if (bytes(text) > MAX_PATH_BYTES) refuse(`a path is at most ${MAX_PATH_BYTES} bytes`);
  if (hasControl(text)) refuse("a path holds no NUL or control characters");
  // A link in the path would make `..` mean another folder: type the folder itself.
  if (text.split(family === "posix" ? "/" : /[/\\]/u).includes("..")) {
    refuse("a path has no `..`: type the folder itself");
  }
  const absolute = "the path must be absolute";
  if (family === "posix") {
    if (!text.startsWith("/")) refuse(absolute);
    const parts = resolve(text.split("/"));
    return parts.length === 0 ? "/" : parts.map((p) => `/${p}`).join("");
  }
  const unified = text.replaceAll("/", "\\");
  const check = (name: string) => {
    if (reserved.test(name) || /[. ]$/u.test(name) || isDevice(name)) {
      refuse(`the path has a name Windows does not allow: ${name}`);
    }
  };
  let prefix: string;
  let rest: string;
  let unc = false;
  if (unified.startsWith("\\\\")) {
    const [server = "", share = "", ...tail] = unified.slice(2).split("\\");
    if (server === "" || share === "") refuse(absolute);
    for (const name of [server, share]) {
      check(name);
      if (name === "." || name === "..")
        refuse(`the path has a name Windows does not allow: ${name}`);
    }
    prefix = `\\\\${server}\\${share}`;
    rest = tail.join("\\");
    unc = true;
  } else if (/^[A-Za-z]:\\/u.test(unified)) {
    prefix = `${unified.slice(0, 1).toUpperCase()}:`;
    rest = unified.slice(3);
  } else {
    return refuse(absolute);
  }
  const parts = resolve(rest.split("\\"));
  parts.forEach(check);
  if (parts.length === 0) return unc ? prefix : `${prefix}\\`;
  return prefix + parts.map((p) => `\\${p}`).join("");
}

/** What two paths compare as: Windows ignores case. */
function key(family: OsFamily, path: string): string {
  if (family === "posix") return path;
  // Simple case pairs, but never a non-ASCII letter into ASCII: the Kelvin
  // sign stays apart from `k`, as on NTFS.
  return Array.from(path, (char) => {
    const lower = char.toLowerCase();
    return Array.from(lower).length === 1 && (char < "\u0080" || lower >= "\u0080") ? lower : char;
  }).join("");
}

function within(family: OsFamily, path: string, root: string): boolean {
  const [p, r] = [key(family, path), key(family, root)];
  const sep = family === "posix" ? "/" : "\\";
  return p.startsWith(r) && (r.endsWith(sep) || p.length === r.length || p[r.length] === sep);
}

function lastName(family: OsFamily, path: string): string {
  const sep = family === "posix" ? "/" : "\\";
  const last = path.split(sep).at(-1) ?? "";
  const isRoot =
    family === "posix" ? path === "/" : /^([A-Za-z]:\\|\\\\[^\\]+\\[^\\]+)$/u.test(path);
  return isRoot || last === "" ? path : last;
}

const sepOf = (family: OsFamily) => (family === "posix" ? "/" : "\\");
const isRoot = (family: OsFamily, path: string) => lastName(family, path) === path;
const unreachable = (host: string | null) =>
  `the host could not be asked: ${host ?? "This computer"} is not connected`;
const join = (family: OsFamily, dir: string, name: string) =>
  dir.endsWith(sepOf(family)) ? dir + name : dir + sepOf(family) + name;
/** The folder above `path`, or `null` at a root. */
const parentOf = (family: OsFamily, path: string): string | null => {
  if (isRoot(family, path)) return null;
  const cut = path.lastIndexOf(sepOf(family));
  const up = path.slice(0, cut);
  if (family === "posix") return up === "" ? "/" : up;
  return /^[A-Za-z]:$/u.test(up) ? `${up}\\` : up;
};

/** A folder problem as the backend reports it from add and set path. */
const refuseFolder = (host: string | null, problem: ProblemKind): never =>
  problem === "unreachable"
    ? fail("unavailable", unreachable(host))
    : problem === "timedOut"
      ? fail("timed_out", `path: ${problemMessage(problem)}`)
      : fail("invalid_argument", `path: ${problemMessage(problem)}`);

interface Stored {
  id: string;
  host: string | null;
  path: string;
  name: string;
  origin: ProjectView["origin"];
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function validStoredProject(row: unknown): row is Stored {
  if (!isRecord(row)) return false;
  const value = row;
  const origin = value["origin"];
  return (
    typeof value["id"] === "string" &&
    /^project-\d+$/u.test(value["id"]) &&
    (value["host"] === null || typeof value["host"] === "string") &&
    typeof value["path"] === "string" &&
    typeof value["name"] === "string" &&
    typeof origin === "object" &&
    origin !== null &&
    "kind" in origin &&
    (origin.kind === "manual" ||
      origin.kind === "assignSession" ||
      (origin.kind === "herdr" && "space" in origin && typeof origin.space === "string"))
  );
}

/** Only the e2e adapter reads this record; production uses projects.json. */
function readStoredProjects(storage?: Storage): { projects: Stored[]; next: number } | undefined {
  try {
    const text = storage?.getItem("e2e.tauminus.projects");
    if (!text) return undefined;
    const saved: unknown = JSON.parse(text);
    if (
      typeof saved !== "object" ||
      saved === null ||
      !("projects" in saved) ||
      !("next" in saved) ||
      typeof saved.next !== "number" ||
      !Number.isSafeInteger(saved.next) ||
      saved.next < 1
    )
      return undefined;
    const next = saved.next;
    const rows: unknown = saved.projects;
    if (!Array.isArray(rows) || rows.length > MAX_PROJECTS) return undefined;
    if (!rows.every(validStoredProject) || new Set(rows.map((row) => row.id)).size !== rows.length)
      return undefined;
    if (rows.some((row) => Number(row.id.slice(8)) >= next)) return undefined;
    return { projects: rows, next };
  } catch {
    return undefined;
  }
}

function duplicate(name: string): never {
  return fail("invalid_argument", `path: this folder is already the project "${name}"`);
}

function chars(text: string): string[] {
  return Array.from(text);
}

function hostSort(a: string | null, b: string | null): number {
  if (a === b) return 0;
  if (a === null) return -1;
  if (b === null) return 1;
  return a < b ? -1 : 1;
}

function problemMessage(kind: ProblemKind): string {
  return {
    missing: "the folder does not exist",
    notADirectory: "the path is not a folder",
    unreadable: "the folder cannot be read",
    unreachable: "the host could not be asked",
    timedOut: "the host did not answer in time",
  }[kind];
}

function checkName(name: string): string {
  const trimmed = name.trim();
  if (trimmed === "" || chars(trimmed).length > 128 || hasControl(trimmed)) {
    fail("invalid_argument", "name: name must be 1 to 128 characters with no control characters");
  }
  return trimmed;
}

export interface FakeProjects extends ProjectsClient {
  readonly restored: boolean;
  /** Commands the fake ran on a host: only `add` and `check` ask it. */
  readonly commandsRun: () => number;
  /** Avatar requests sent to the forge, by owner, as the backend caches them. */
  readonly avatarRequests: () => readonly string[];
  /** The folder is gone from the host (moved, deleted). */
  readonly removeFolder: (host: string | null, path: string) => void;
  /** The folder exists, or has `problem` (lost its permissions). */
  readonly setFolder: (folder: FakeFolder) => void;
  /**
   * The backend's choice of folder for a local shell of project `id`: its
   * path, checked now, or `null` for the default shell when Home is asked
   * for and no home folder is known. Throws as the backend refuses: no
   * such project, a project of a saved host, or a folder with a problem.
   */
  readonly shellFolder: (id: string) => string | null;
  /** The saved host answers again, or stops answering. */
  readonly setReachable: (host: string, reachable: boolean) => void;
  /** Listings asked for, in order: `host:path`. */
  readonly browsed: () => readonly string[];
  /**
   * What the system folder dialog answers next: a folder, `null` for closed, or
   * a promise the test settles, to answer late or fail.
   */
  readonly setLocalChoice: (path: string | null | Promise<string | null>) => void;
  /** Where each system folder dialog opened, in order. */
  readonly localChoices: () => readonly (string | null)[];
  /** The saved host takes longer than the deadline to answer, or not. */
  readonly setSlow: (host: string, slow: boolean) => void;
  /** Links in `path` that a listing leaves unfollowed. */
  readonly setLinksSkipped: (host: string | null, path: string, count: number) => void;
  /** Questions `connect` asked, in order. */
  readonly prompts: () => readonly PromptKind[];
  /** The saved host's login asks for a password from now on. */
  readonly requirePassword: (host: string) => void;
}

const worktreeKey = (p: Pick<ProjectView, "host" | "path">) => JSON.stringify([p.host, p.path]);

export function fakeProjects(options: FakeProjectsOptions = {}): FakeProjects {
  const folders = [...(options.folders ?? [])];
  const worktrees = new Map<string, { branch: string; path: string; identity: string }[]>();
  const taskBranches = new Map<string, Set<string>>();
  const restored = readStoredProjects(options.storage);
  let stored: Stored[] = restored?.projects ?? [];
  let next = restored?.next ?? 1;
  const persist = () => {
    try {
      options.storage?.setItem("e2e.tauminus.projects", JSON.stringify({ projects: stored, next }));
    } catch {
      /* The in-memory fake remains usable when browser storage is unavailable. */
    }
  };
  let run = 0;
  // The backend's cache: one fetch per owner, its result kept.
  const fetched = new Map<string, string | null>();
  const requests: string[] = [];
  const down = new Set(options.unreachable ?? []);
  const blind = new Set(options.blindHosts ?? []);
  const locked = new Set(options.needsPassword ?? []);
  const slow = new Set<string>();
  const skipped = new Map<string, number>();
  const questions: PromptKind[] = [];
  const opened: (string | null)[] = [];
  let localChoice: string | null | Promise<string | null> = null;
  /** A host that cannot be asked now, as the backend says it. */
  const unusable = (host: string | null): ["unavailable" | "timed_out", string] | null => {
    if (host === null) return null;
    if (down.has(host) || locked.has(host)) return ["unavailable", unreachable(host)];
    if (slow.has(host)) return ["timed_out", "path: the host did not answer in time"];
    return null;
  };
  const listings: string[] = [];
  const hostsNow = () => options.hosts?.() ?? [];
  const familyOf = (host: string | null): OsFamily =>
    host === null
      ? options.localWindows
        ? "windows"
        : "posix"
      : options.windowsHosts?.includes(host)
        ? "windows"
        : "posix";
  const homeView = (): ProjectView[] =>
    options.home === undefined
      ? []
      : [
          {
            id: "home",
            host: null,
            hostKnown: true,
            path: normalisePath(familyOf(null), options.home),
            name: "Home",
            origin: { kind: "manual" },
            order: 0,
            home: true,
          },
        ];

  const orderOf = (host: string | null) => stored.filter((p) => p.host === host);
  const view = (p: Stored, order: number): ProjectView => ({
    id: p.id,
    host: p.host,
    hostKnown: p.host === null || hostsNow().includes(p.host),
    path: p.path,
    name: p.name,
    origin: p.origin,
    order,
    home: false,
  });
  /** One pass: the stored list is by host, then order, so order counts up per host. */
  const list = (): ProjectView[] => {
    const counts = new Map<string | null, number>();
    const rest = stored
      .toSorted((a, b) => hostSort(a.host, b.host))
      .map((p) => {
        const order = counts.get(p.host) ?? 0;
        counts.set(p.host, order + 1);
        return view(p, order);
      });
    return [...homeView(), ...rest];
  };
  const find = (id: string): Stored => {
    if (id === "home") {
      return fail("not_allowed", "the Home project cannot be renamed, moved or reordered");
    }
    return stored.find((p) => p.id === id) ?? fail("not_found", `no project ${id}`);
  };
  /** The refusals that come before the host is asked. */
  const checkFolder = (host: string | null, path: string, except?: string): void => {
    if (host === null && familyOf(null) === "windows" && path.startsWith("\\\\")) {
      fail(
        "invalid_argument",
        "path: a network share (\\\\server\\share) cannot be a project on This computer",
      );
    }
    const home = homeView()[0];
    if (home && host === null && key(familyOf(null), home.path) === key(familyOf(null), path)) {
      return duplicate(home.name);
    }
    const family = familyOf(host);
    const other = stored.find(
      (p) => p.host === host && p.id !== except && key(family, p.path) === key(family, path),
    );
    if (other) duplicate(other.name);
  };
  /** A declared folder's state; a folder above a declared one exists too. */
  const stateOf = (host: string | null, path: string): ProblemKind | null => {
    if (host !== null && (down.has(host) || locked.has(host))) return "unreachable";
    if (host !== null && slow.has(host)) return "timedOut";
    const family = familyOf(host);
    const found = folders.find((f) => f.host === host && key(family, f.path) === key(family, path));
    if (found !== undefined) return found.problem ?? null;
    const above =
      isRoot(family, path) ||
      folders.some((f) => f.host === host && f.path !== path && within(family, f.path, path));
    return above ? null : "missing";
  };
  const probe = (host: string | null, path: string): ProblemKind | null => {
    run += 1;
    return stateOf(host, path);
  };
  /** Every project of `host`, Home included, by comparison key. */
  const marks = (host: string | null): Map<string, ProjectMarkView> => {
    const family = familyOf(host);
    const all = [...homeView(), ...stored].filter((p) => p.host === host);
    return new Map(all.map((p) => [key(family, p.path), { id: p.id, name: p.name }]));
  };
  const knownHost = (host: string | null) => {
    if (host !== null && !hostsNow().includes(host)) fail("not_found", `no saved host ${host}`);
  };
  const browse = (host: string | null, asked: string | null): BrowseView => {
    knownHost(host);
    const cannot = unusable(host);
    if (cannot !== null) fail(...cannot);
    const family = familyOf(host);
    const home = host === null ? options.home : options.homes?.[host];
    const path = normalisePath(family, asked ?? home ?? (family === "posix" ? "/" : "C:\\"));
    if (host === null && path.startsWith("\\\\")) {
      fail("invalid_argument", "path: a network share cannot be a project on This computer");
    }
    run += 1;
    listings.push(`${host ?? ""}:${path}`);
    const problem = stateOf(host, path);
    if (problem !== null) fail("invalid_argument", `path: ${problemMessage(problem)}`);
    const projects = marks(host);
    const found = new Map<string, FolderView>();
    for (const f of folders) {
      if (f.host !== host || key(family, f.path) === key(family, path)) continue;
      if (!within(family, f.path, path)) continue;
      const rest = f.path.slice(path.length).replace(/^[\\/]/u, "");
      const name = rest.split(sepOf(family))[0] ?? "";
      const child = join(family, path, name);
      const own = key(family, child) === key(family, f.path);
      if (own && f.problem === "notADirectory") continue;
      const entry: FolderView = {
        name,
        path: child,
        link: false,
        // As the backend: This computer's operating system says who may open
        // a folder, so a refused one is shown denied. A saved host's mode bits
        // are only a hint (`likelyDenied`), given when its account is known;
        // a hint can also be set on a folder that opens (`modeHint`), as an
        // ACL grants what the bits do not. Windows leaves rows unmarked.
        denied:
          own && f.problem === "unreadable" && family === "posix" && host === null
            ? "permission denied"
            : null,
        likelyDenied:
          own &&
          family === "posix" &&
          host !== null &&
          !blind.has(host) &&
          (f.problem === "unreadable" || f.modeHint === true)
            ? "the mode bits hint no access"
            : null,
        project: projects.get(key(family, child)) ?? null,
      };
      const known = found.get(key(family, child));
      if (known === undefined || entry.denied !== null || entry.likelyDenied !== null) {
        found.set(key(family, child), entry);
      }
    }
    const sorted = [...found.values()].toSorted((a, b) => {
      const [x, y] = [a.name.toLowerCase(), b.name.toLowerCase()];
      return x < y ? -1 : x > y ? 1 : a.name < b.name ? -1 : 1;
    });
    const crumbs = [];
    for (let at: string | null = path; at !== null; at = parentOf(family, at)) {
      crumbs.unshift({ name: lastName(family, at), path: at });
    }
    return {
      family,
      path,
      parent: parentOf(family, path),
      crumbs,
      project: projects.get(key(family, path)) ?? null,
      folders: sorted.slice(0, BROWSE_LIMIT),
      more: Math.max(0, sorted.length - BROWSE_LIMIT),
      complete: true,
      linksSkipped: skipped.get(`${host ?? ""}:${path}`) ?? 0,
    };
  };
  const checkPath = (target: CheckFor, text: string): PathCheckView => {
    let host: string | null;
    let except: string | undefined;
    if (target.kind === "project") {
      const project = find(target.id);
      host = project.host;
      except = project.id;
      if (host !== null && !hostsNow().includes(host)) {
        fail("unavailable", `the saved host ${host} was deleted, so its folders cannot be reached`);
      }
    } else {
      host = target.host ?? null;
      knownHost(host);
    }
    const family = familyOf(host);
    // As the backend: a new folder for a project knows its family already,
    // so the text is parsed before the host is asked. A new project of a host
    // asks the host for its family first.
    const parse = (): { path: string } | PathCheckView => {
      try {
        return { path: normalisePath(family, text) };
      } catch (error) {
        const message = (error instanceof Error ? error.message : String(error)).replace(
          /^path: /u,
          "",
        );
        const reason =
          text === "" ? "empty" : message.includes("absolute") ? "notAbsolute" : "other";
        return { kind: "invalid", reason, message };
      }
    };
    const early = target.kind === "project" ? parse() : undefined;
    if (early !== undefined && "kind" in early) return early;
    const cannot = unusable(host);
    if (cannot !== null) {
      const kind = cannot[0] === "timed_out" ? "timedOut" : "unreachable";
      return { kind: "problem", problem: { kind, message: problemMessage(kind) } };
    }
    const parsed = early ?? parse();
    if ("kind" in parsed) return parsed;
    const { path } = parsed;
    if (host === null && path.startsWith("\\\\")) {
      return {
        kind: "invalid",
        reason: "other",
        message: "a network share (\\\\server\\share) cannot be a project on This computer",
      };
    }
    const taken = marks(host).get(key(family, path));
    const problem = probe(host, path);
    // As the backend: access is asked apart from ownership. A taken folder
    // that cannot be read says so; any other answer leaves its owner.
    if (taken !== undefined && taken.id !== except && problem !== "unreadable") {
      return { kind: "taken", project: taken };
    }
    if (problem !== null) {
      return { kind: "problem", problem: { kind: problem, message: problemMessage(problem) } };
    }
    return { kind: "ok", path };
  };
  const gitOf = (host: string | null, path: string): GitView | null => {
    run += 1;
    const family = familyOf(host);
    const repo = options.repos?.find((r) => r.host === host && within(family, path, r.root));
    return repo === undefined
      ? null
      : { root: repo.root, branch: repo.branch, confirmed: within(family, path, repo.root) };
  };

  const avatarOf = (owner: string): string | null => {
    if (!(options.avatarsEnabled?.() ?? true)) return null;
    if (!fetched.has(owner)) {
      requests.push(owner);
      fetched.set(owner, options.avatars?.[owner] ?? null);
    }
    return fetched.get(owner) ?? null;
  };

  const shellFolder = (id: string) => {
    const home = id === "home" ? homeView()[0] : undefined;
    if (id === "home" && home === undefined) return null;
    const project =
      home ?? stored.find((p) => p.id === id) ?? fail("not_found", `no project ${id}`);
    if (project.host !== null) fail("not_allowed", `project ${id} is not on This computer`);
    const problem = probe(null, project.path);
    if (problem !== null) fail("invalid_argument", `path: ${problemMessage(problem)}`);
    return project.path;
  };

  return {
    restored: restored !== undefined,
    commandsRun: () => run,
    avatarRequests: () => [...requests],
    setReachable: (host, reachable) => {
      if (reachable) down.delete(host);
      else down.add(host);
    },
    browsed: () => listings,
    setSlow: (host, isSlow) => {
      if (isSlow) slow.add(host);
      else slow.delete(host);
    },
    setLinksSkipped: (host, path, count) => {
      skipped.set(`${host ?? ""}:${path}`, count);
    },
    prompts: () => questions,
    requirePassword: (host) => {
      locked.add(host);
    },
    connect: async (host, onPrompt) => {
      knownHost(host);
      if (down.has(host)) fail("connect_failed", `could not reach ${host}`);
      if (!locked.has(host)) return;
      const prompt: PromptKind = { kind: "password", endpoint: `ops@${host}` };
      questions.push(prompt);
      const answer = await onPrompt(prompt);
      if (answer.kind !== "secret") fail("cancelled", "the login was cancelled");
      locked.delete(host);
    },
    browse: async (host, path) => browse(host, path),
    chooseLocalFolder: async (start) => {
      opened.push(start);
      return await localChoice;
    },
    setLocalChoice: (path) => {
      localChoice = path;
    },
    localChoices: () => opened,
    checkPath: async (target, path) => checkPath(target, path),
    removeFolder: (host, path) => {
      const family = familyOf(host);
      const at = folders.findIndex(
        (f) => f.host === host && key(family, f.path) === key(family, path),
      );
      if (at >= 0) folders.splice(at, 1);
    },
    setFolder: (folder) => {
      const family = familyOf(folder.host);
      const at = folders.findIndex(
        (f) => f.host === folder.host && key(family, f.path) === key(family, folder.path),
      );
      if (at >= 0) folders.splice(at, 1);
      folders.push(folder);
    },
    shellFolder,
    openFolder: async (id) => {
      if (shellFolder(id) === null) fail("not_found", "The project folder is unavailable");
    },
    taskWorktrees: async (id) => worktrees.get(worktreeKey(find(id))) ?? [],
    worktreeSetup: async (id, expectedPath, expectedHost) => {
      const project = find(id);
      if (project.path !== expectedPath || project.host !== (expectedHost ?? null))
        return fail(
          "invalid_argument",
          "The project folder changed. Reopen Task worktrees to review the new location.",
        );
      return [project.host === null ? "" : worktreeKey(project), []];
    },
    createWorktreeWithSetup: async () =>
      fail("unavailable", "Local worktree setup is unavailable in this build."),
    taskPortInUse: async () => fail("unavailable", "Local ports are unavailable in this build."),
    taskStatus: async (selection) => {
      const project = find(selection.projectId);
      if (
        project.path !== selection.projectPath ||
        !worktrees
          .get(worktreeKey(project))
          ?.some(
            (tree) =>
              tree.path === selection.path &&
              tree.branch === selection.branch &&
              tree.identity === selection.identity,
          )
      )
        return fail("invalid_argument", "The selected task worktree changed.");
      return {
        reviewId: "fixture",
        repoRoot: selection.path,
        branch: {
          name: selection.branch,
          oid: null,
          detached: false,
          upstream: null,
          ahead: 0,
          behind: 0,
        },
        entries: [],
        stale: false,
        truncated: false,
      };
    },
    taskCommittedDiff: async () => ({
      mergeBase: "base",
      head: "head",
      files: [],
      totalFiles: 0,
      totalKnown: true,
      truncated: false,
    }),
    taskCommittedFile: async () => fail("invalid_argument", "This file has no committed change."),
    taskBranchAction: async () => {
      throw new Error("No Git repository");
    },
    taskConflictResolution: async () => {
      throw new Error("No conflicted task file");
    },
    taskPullRequestText: async () =>
      fail("invalid_argument", "This task has no committed changes relative to the base."),
    taskDiff: async () => fail("git_file_absent", "The Git file is no longer present."),
    createWorktree: async (id, expectedPath, name, origin, expectedHost) => {
      const project = find(id);
      if (
        project.path !== expectedPath ||
        project.host !== (expectedHost ?? null) ||
        (project.host !== null && origin !== worktreeKey(project))
      )
        return fail(
          "invalid_argument",
          "The project folder changed. Reopen Task worktrees to review the new location.",
        );
      const existing = worktrees.get(worktreeKey(project)) ?? [];
      const branch = `task/${name}`;
      const branches = taskBranches.get(worktreeKey(project)) ?? new Set<string>();
      if (branches.has(branch)) return fail("invalid_argument", "The task branch already exists");
      const created = {
        branch,
        identity: crypto.randomUUID(),
        path: `${project.path}-task-${name}`,
      };
      branches.add(branch);
      taskBranches.set(worktreeKey(project), branches);
      worktrees.set(worktreeKey(project), [...existing, created]);
      return created;
    },
    removeWorktree: async (id, expectedPath, branch, path) => {
      const project = find(id);
      if (project.host !== null || project.path !== expectedPath)
        fail(
          "invalid_argument",
          "The project folder changed. Reopen Task worktrees to review the new location.",
        );
      const existing = worktrees.get(worktreeKey(project)) ?? [];
      const selected = existing.find((entry) => entry.branch === branch && entry.path === path);
      if (!selected)
        fail(
          "invalid_argument",
          "The selected task worktree changed. Reopen Task worktrees and select it again.",
        );
      worktrees.set(
        worktreeKey(project),
        existing.filter((entry) => entry !== selected),
      );
      return `${path}-recovery`;
    },
    list: () => Promise.resolve(list()),
    localTerminalProjectIds: () =>
      Promise.resolve(
        stored.filter((project) => project.host === null).map((project) => project.id),
      ),
    add: async (input: ProjectAddInput): Promise<AddedProjectView> => {
      const host = input.host ?? null;
      if (host !== null && !hostsNow().includes(host)) {
        return fail("not_found", `no saved host ${host}`);
      }
      const path = normalisePath(familyOf(host), input.path);
      const given = input.name?.trim();
      const name = checkName(
        given
          ? given
          : chars(lastName(familyOf(host), path))
              .slice(0, 128)
              .join(""),
      );
      checkFolder(host, path);
      const problem = probe(host, path);
      if (problem !== null) refuseFolder(host, problem);
      if (stored.length >= MAX_PROJECTS) fail("limit_reached", `at most ${MAX_PROJECTS} projects`);
      if (orderOf(host).length >= MAX_PROJECTS_PER_HOST) {
        fail("limit_reached", `at most ${MAX_PROJECTS_PER_HOST} projects on one host`);
      }
      const project: Stored = {
        id: `project-${next++}`,
        host,
        path,
        name,
        origin:
          input.origin === "assignSession"
            ? { kind: "assignSession" }
            : input.origin === "herdr"
              ? { kind: "herdr", space: input.space ?? fail("invalid_argument", "space: missing") }
              : { kind: "manual" },
      };
      stored = [...stored, project];
      persist();
      return {
        projects: list(),
        added: list().find((p) => p.id === project.id) ?? view(project, 0),
        git: gitOf(host, path),
      };
    },
    rename: async (id, name) => {
      const project = find(id);
      project.name = checkName(name);
      persist();
      return list();
    },
    setPath: async (id, path) => {
      const project = find(id);
      const normal = normalisePath(familyOf(project.host), path);
      // A twin keeps the folder it has, whoever shares it.
      if (key(familyOf(project.host), normal) !== key(familyOf(project.host), project.path)) {
        if (project.host !== null && !hostsNow().includes(project.host)) {
          fail(
            "unavailable",
            `the saved host ${project.host} was deleted, so its folders cannot be reached`,
          );
        }
        checkFolder(project.host, normal, id);
        const problem = probe(project.host, normal);
        if (problem !== null) refuseFolder(project.host, problem);
        project.path = normal;
        persist();
      }
      return list();
    },
    remove: async (id) => {
      if (id === "home") fail("not_allowed", "Home holds This computer's shells");
      const project = find(id);
      stored = stored.filter((p) => p !== project);
      persist();
      return list();
    },
    move: async (id, position) => {
      const project = find(id);
      const same = orderOf(project.host);
      if (!Number.isInteger(position) || position < 0 || position >= same.length) {
        fail(
          "invalid_argument",
          `position ${position} is past the ${same.length} projects on the host`,
        );
      }
      const others = same.filter((p) => p !== project);
      others.splice(position, 0, project);
      stored = [...stored.filter((p) => p.host !== project.host), ...others];
      persist();
      return list();
    },
    moveRelative: async (id, target: ProjectMoveTarget) => {
      const project = find(id);
      const same = orderOf(project.host);
      const from = same.indexOf(project);
      if (from < 0) return { moved: false, projects: list() };
      let to: number;
      if (target.kind === "afterHome") {
        if (project.host !== null) return { moved: false, projects: list() };
        to = 0;
      } else if (target.kind === "stepUp") {
        if (from === 0) return { moved: false, projects: list() };
        to = from - 1;
      } else if (target.kind === "stepDown") {
        if (from + 1 >= same.length) return { moved: false, projects: list() };
        to = from + 1;
      } else if (target.id === "home") {
        if (project.host !== null) return { moved: false, projects: list() };
        to = 0;
      } else {
        const at = same.findIndex((p) => p.id === target.id);
        if (at < 0 || at === from) return { moved: false, projects: list() };
        to = at - (from < at ? 1 : 0) + (target.kind === "after" ? 1 : 0);
      }
      if (to === from) return { moved: false, projects: list() };
      const others = same.filter((p) => p !== project);
      others.splice(to, 0, project);
      stored = [...stored.filter((p) => p.host !== project.host), ...others];
      persist();
      return { moved: true, projects: list() };
    },
    check: async (id): Promise<ProjectCheck> => {
      const home = id === "home" ? homeView()[0] : undefined;
      const project = home === undefined ? find(id) : { host: null, path: home.path };
      if (project.host !== null && !hostsNow().includes(project.host)) {
        return {
          problem: {
            kind: "unreachable",
            message: `the saved host ${project.host} was deleted`,
          },
          git: null,
        };
      }
      const problem = probe(project.host, project.path);
      if (problem !== null) {
        return { problem: { kind: problem, message: problemMessage(problem) }, git: null };
      }
      return { problem: null, git: gitOf(project.host, project.path) };
    },
    forge: async (id): Promise<ProjectForge> => {
      const home = id === "home" ? homeView()[0] : undefined;
      const project = home === undefined ? find(id) : { host: null, path: home.path };
      const family = familyOf(project.host);
      const repo = options.repos?.find(
        (r) => r.host === project.host && within(family, project.path, r.root),
      );
      // Every saved host here counts as connected.
      const forge = repo?.forge ?? null;
      const owner = forge === "github" ? (repo?.owner ?? null) : null;
      return { forge, owner, reachable: true };
    },
    ownerAvatar: async (owner) => avatarOf(owner),
  };
}
