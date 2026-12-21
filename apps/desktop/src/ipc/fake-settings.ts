// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Settings in memory for tests and the `e2e` build. It follows the backend's
// rules: a host overrides only a setting with the host flag, a write in Host
// scope leaves the App value alone, a reset touches one group in one scope,
// and the old webview keys import once. Given a storage it keeps its state
// under `e2e.tauminus.settings`, so a page reload in a browser test finds
// the values again, as the backend's files would.

import { typographyStep } from "./typography.ts";
import type { LegacyEntryInput, LegacyReportView, SettingView } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";
import { normalisePath } from "./fake-projects.ts";
import { parseAgentArguments } from "./agent-arguments.ts";
import { LEGACY_KEYS, type SettingValue, type SettingsClient, toSpec } from "./settings.ts";

type Kind = SettingView["kind"];

/** What the fake needs to know about a setting. */
export interface FakeDefinition {
  readonly id: string;
  readonly group: string;
  readonly kind: Kind;
  readonly default: SettingValue;
  readonly apply: SettingView["apply"];
  readonly host: boolean;
  readonly device: boolean;
  /** What else a text value must satisfy; the backend's `TextCheck`. */
  readonly check?:
    | "proxyJump"
    | "identity"
    | "agentArgs"
    | "agentExecutable"
    | "hostTag"
    | "fontFamily";
}

const MAX_SAFE = Number.MAX_SAFE_INTEGER;

/** The settings of the backend's registry. */
const notice = (id: string, value: boolean, host: boolean, device = false): FakeDefinition => ({
  id,
  group: "notifications",
  kind: { type: "bool" },
  default: value,
  apply: "now",
  host,
  device,
});

const terminalNumber = (id: string, min: number, max: number, value: number): FakeDefinition => ({
  id,
  group: "terminal",
  kind: { type: "int", min, max },
  default: value,
  apply: "now",
  host: false,
  device: false,
});

export const BUILTIN_DEFINITIONS: readonly FakeDefinition[] = [
  notice("notify.input", true, true),
  notice("notify.completed", false, true),
  notice("notify.failed", true, true),
  notice("notify.interrupted", true, true),
  notice("notify.transfer", !/Windows/u.test(globalThis.navigator?.userAgent ?? ""), false),
  notice("notify.connection", true, true),
  notice("notify.install", true, true),
  notice("notify.sound", false, false),
  notice("notify.os", false, false, true),
  notice("notify.quiet", false, false),
  notice("notify.mute", false, true),
  {
    id: "agents.defaultRuntime",
    group: "agents",
    kind: { type: "choice", options: ["plain", "tmux"] },
    default: "plain",
    apply: "newSessions",
    host: true,
    device: false,
  },
  {
    id: "agents.customExecutable",
    check: "agentExecutable",
    group: "agents",
    kind: { type: "text", max: 16384 },
    default: "",
    apply: "newSessions",
    host: true,
    device: false,
  },
  {
    id: "agents.sleepAfter",
    group: "agents",
    kind: { type: "choice", options: ["off", "15", "30", "60"] },
    default: "off",
    apply: "now",
    host: false,
    device: true,
  },
  ...["claude", "codex", "opencode", "gemini", "custom"].map((cli): FakeDefinition => ({
    id: `agents.${cli}Args`,
    group: "agents",
    kind: { type: "text", max: 16384 },
    default: "",
    apply: "newSessions",
    host: true,
    device: false,
    check: "agentArgs",
  })),
  {
    id: "appearance.theme",
    group: "appearance",
    kind: { type: "choice", options: ["system", "light", "dark"] },
    default: "system",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "appearance.language",
    group: "appearance",
    kind: { type: "choice", options: ["en", "vi"] },
    default: "en",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "appearance.zoom",
    group: "appearance",
    kind: { type: "int", min: 50, max: 200 },
    default: 100,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "appearance.uiFont",
    group: "appearance",
    kind: {
      type: "choice",
      options: ["Geist", "IBM Plex Sans", "Segoe UI", "system-ui", "Atkinson Hyperlegible"],
    },
    default: "Geist",
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "appearance.uiSize",
    group: "appearance",
    kind: { type: "int", min: 11, max: 18 },
    default: 13,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "appearance.density",
    group: "appearance",
    kind: { type: "choice", options: ["compact", "default", "comfortable"] },
    default: "default",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "appearance.motion",
    group: "appearance",
    kind: { type: "choice", options: ["system", "reduce", "full"] },
    default: "system",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "appearance.avatars",
    group: "appearance",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "workspace.onLaunch",
    group: "workspace",
    kind: { type: "choice", options: ["restore", "terminal"] },
    default: "restore",
    apply: "restart",
    host: false,
    device: true,
  },
  {
    id: "workspace.railLabels",
    group: "workspace",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "workspace.agentsRegion",
    group: "workspace",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "workspace.closeButton",
    group: "workspace",
    kind: { type: "choice", options: ["quit", "tray"] },
    default: "tray",
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "workspace.minimizeButton",
    group: "workspace",
    kind: { type: "choice", options: ["taskbar", "tray"] },
    default: "taskbar",
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "input.keymap",
    group: "input",
    kind: { type: "text", max: 16384 },
    default: "{}",
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "files.hidden",
    group: "files",
    kind: { type: "bool" },
    default: false,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "files.open",
    group: "files",
    kind: { type: "choice", options: ["single", "double"] },
    default: "single",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "files.preview",
    group: "files",
    kind: { type: "choice", options: ["editor", "preview"] },
    default: "editor",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "files.wrap",
    group: "files",
    kind: { type: "bool" },
    default: false,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "files.tabSize",
    group: "files",
    kind: { type: "choice", options: ["detect", "2", "4"] },
    default: "detect",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "files.confirmDuplicate",
    group: "files",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "files.destination",
    group: "files",
    kind: { type: "text", max: 4096 },
    default: "",
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "files.concurrent",
    group: "files",
    kind: { type: "int", min: 1, max: 8 },
    default: 3,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "history.enabled",
    group: "history",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "history.retentionDays",
    group: "history",
    kind: { type: "int", min: 0, max: 3650 },
    default: 365,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "history.keepFullOutput",
    group: "history",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "history.fullOutputDays",
    group: "history",
    kind: { type: "int", min: 1, max: 3650 },
    default: 30,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "history.fullOutputMiB",
    group: "history",
    kind: { type: "int", min: 64, max: 65536 },
    default: 2048,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "files.historyKeep",
    group: "files",
    kind: { type: "int", min: 0, max: 200 },
    default: 200,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "files.autoSave",
    group: "files",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "layout.sidebarOpen",
    group: "layout",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "start.hintShown",
    group: "start",
    kind: { type: "bool" },
    default: false,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "updates.auto",
    group: "updates",
    kind: { type: "bool" },
    default: true,
    apply: "restart",
    host: false,
    device: true,
  },
  {
    id: "updates.lastCheck",
    group: "updates",
    kind: { type: "int", min: 0, max: MAX_SAFE },
    default: 0,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "vault.idleMinutes",
    group: "security",
    kind: { type: "int", min: 1, max: 1440 },
    default: 15,
    apply: "now",
    host: false,
    device: true,
  },
  {
    id: "terminal.font",
    group: "terminal",
    kind: { type: "text", max: 128 },
    default: "JetBrains Mono",
    apply: "now",
    host: false,
    device: true,
    check: "fontFamily",
  },
  terminalNumber("terminal.size", 10, 20, 13),
  terminalNumber("terminal.weight", 100, 900, 400),
  terminalNumber("terminal.boldWeight", 100, 900, 700),
  terminalNumber("terminal.lineHeight", 100, 200, 100),
  terminalNumber("terminal.spacing", 0, 6, 0),
  terminalNumber("terminal.scrollSpeed", 25, 300, 100),
  {
    id: "terminal.ligatures",
    group: "terminal",
    kind: { type: "bool" },
    default: false,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "terminal.scheme",
    group: "terminal",
    kind: { type: "choice", options: ["follow", "contrast"] },
    default: "follow",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "terminal.cursor",
    group: "terminal",
    kind: { type: "choice", options: ["block", "bar", "underline"] },
    default: "block",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "terminal.cursorBlink",
    group: "terminal",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "terminal.scrollback",
    group: "terminal",
    kind: { type: "int", min: 1000, max: 100000 },
    default: 10000,
    apply: "apply",
    host: true,
    device: false,
  },
  {
    id: "terminal.copyOnSelect",
    group: "terminal",
    kind: { type: "bool" },
    default: false,
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "terminal.paste",
    group: "terminal",
    kind: { type: "choice", options: ["ask", "always"] },
    default: "ask",
    apply: "now",
    host: false,
    device: false,
  },
  {
    id: "terminal.clipboard",
    group: "terminal",
    kind: { type: "choice", options: ["deny", "write", "both"] },
    default: "deny",
    apply: "now",
    host: true,
    device: false,
  },
  {
    id: "terminal.bell",
    group: "terminal",
    kind: { type: "choice", options: ["visual", "sound", "off"] },
    default: "visual",
    apply: "now",
    host: true,
    device: false,
  },
  {
    id: "terminal.historySuggestions",
    group: "terminal",
    kind: { type: "bool" },
    default: true,
    apply: "now",
    host: true,
    device: false,
  },
  {
    id: "terminal.shellIntegration",
    group: "terminal",
    kind: { type: "bool" },
    default: true,
    apply: "newSessions",
    host: true,
    device: false,
  },
  {
    id: "connections.autoReconnect",
    group: "connections",
    kind: { type: "bool" },
    default: true,
    apply: "reconnect",
    host: true,
    device: false,
  },
  {
    id: "connections.timeout",
    group: "connections",
    kind: { type: "int", min: 5, max: 120 },
    default: 15,
    apply: "reconnect",
    host: true,
    device: false,
  },
  {
    id: "connections.keepalive",
    group: "connections",
    kind: { type: "int", min: 0, max: 300 },
    default: 15,
    apply: "reconnect",
    host: true,
    device: false,
  },
  {
    id: "connections.jump",
    group: "connections",
    kind: { type: "text", max: 1024 },
    default: "",
    apply: "reconnect",
    host: true,
    device: false,
    check: "proxyJump",
  },
  {
    id: "connections.identity",
    group: "connections",
    kind: { type: "text", max: 128 },
    default: "",
    apply: "reconnect",
    host: true,
    device: false,
    check: "identity",
  },
  {
    id: "connections.tag",
    group: "connections",
    kind: { type: "text", max: 48 },
    default: "",
    apply: "now",
    host: true,
    device: false,
    check: "hostTag",
  },
  {
    id: "connections.tagColor",
    group: "connections",
    kind: { type: "choice", options: ["neutral", "red", "amber", "green", "blue", "purple"] },
    default: "neutral",
    apply: "now",
    host: true,
    device: false,
  },
];

const STORAGE_KEY = "e2e.tauminus.settings";

/** The backend's `STORED_ON_HOST`: a host's own value lives on that host. */
const STORED_ON_HOST: ReadonlySet<string> = new Set(["agents.defaultRuntime"]);

interface FakeSettingsOptions {
  /** Whether no connection to `host` is open, so a setting stored on it cannot change. */
  readonly offline?: (host: string) => boolean;
}

interface State {
  app: Record<string, SettingValue>;
  /** Overrides by host, then setting id. */
  hosts: Record<string, Record<string, SettingValue>>;
  /** The text of each imported legacy key. */
  imported: Record<string, string>;
}

/** The backend's `TextCheck` for a text setting, by the name a definition gives. */
const TEXT_CHECKS: Record<NonNullable<FakeDefinition["check"]>, (text: string) => boolean> = {
  agentExecutable: (text) => {
    if (text === "") return true;
    try {
      const family = text.startsWith("/") ? "posix" : "windows";
      const path = normalisePath(family, text);
      return family === "posix"
        ? path !== "/" && !path.includes("=")
        : path.split("\\").filter(Boolean).length > (path.startsWith("\\\\") ? 2 : 1);
    } catch {
      return false;
    }
  },
  agentArgs: (text) => parseAgentArguments(text) !== undefined,
  // At most eight hops, each `[user@]host[:port]` with no space or control character.
  proxyJump: (text) =>
    text === "" ||
    (text.split(",").length <= 8 &&
      text
        .split(",")
        .every((hop) =>
          /^(?:[A-Za-z0-9._-]+@)?(?:[A-Za-z0-9.-]+|\[[0-9A-Fa-f:.]+\])(?::[1-9][0-9]{0,4})?$/u.test(
            hop.trim(),
          ),
        )),
  identity: (text) => text === "" || /^[A-Za-z0-9_-]{1,128}$/u.test(text),
  // At most 12 letters, digits, dots, dashes and underscores; empty removes the tag.
  fontFamily: (text) => text.trim() === text && /^[\p{Alphabetic}\p{N} ._+()-]+$/u.test(text),
  hostTag: (text) => /^[\p{L}\p{N}._-]{0,12}$/u.test(text),
};

function fits({ id, kind, check }: FakeDefinition, value: SettingValue): boolean {
  if (kind.type === "bool") return typeof value === "boolean";
  if (kind.type === "int") {
    return (
      typeof value === "number" &&
      Number.isInteger(value) &&
      value >= kind.min &&
      value <= kind.max &&
      value % (typographyStep(id) ?? 1) === 0
    );
  }
  if (typeof value !== "string") return false;
  if (kind.type === "choice") return kind.options.includes(value);
  if (new TextEncoder().encode(value).length > kind.max) return false;
  return check === undefined || TEXT_CHECKS[check](value);
}

/** Reads a legacy key's text as the old code did; `undefined` when it does not fit. */
function parseLegacy(def: FakeDefinition, raw: string): SettingValue | undefined {
  let value: SettingValue;
  switch (def.kind.type) {
    case "bool":
      if (raw !== "1" && raw !== "0") return undefined;
      value = raw === "1";
      break;
    case "int":
      value = /^\s*\d+\s*$/u.test(raw) ? Number(raw) : Number.NaN;
      break;
    default:
      value = raw;
  }
  return fits(def, value) ? value : undefined;
}

function load(storage: Storage | undefined): State {
  try {
    const raw = storage?.getItem(STORAGE_KEY);
    const saved: Partial<State> | null = raw ? JSON.parse(raw) : null;
    return { app: saved?.app ?? {}, hosts: saved?.hosts ?? {}, imported: saved?.imported ?? {} };
  } catch {
    // An unreadable copy starts empty; this is a test fake.
    return { app: {}, hosts: {}, imported: {} };
  }
}

export function fakeHistoryEnabled(storage: Storage): boolean {
  return load(storage).app["history.enabled"] !== false;
}

/** Full output is kept with the history, and only while both are on. */
export function fakeFullOutputEnabled(storage: Storage): boolean {
  const app = load(storage).app;
  return app["history.enabled"] !== false && app["history.keepFullOutput"] !== false;
}

/** A promise for the outcome of `work`, rejected when it throws. */
function run<T>(work: () => T): Promise<T> {
  try {
    return Promise.resolve(work());
  } catch (error) {
    return Promise.reject(error instanceof Error ? error : new Error(String(error)));
  }
}

export function fakeSettings(
  storage?: Storage,
  definitions: readonly FakeDefinition[] = BUILTIN_DEFINITIONS,
  options: FakeSettingsOptions = {},
): SettingsClient {
  const state = load(storage);
  const appSetting = (id: string) => {
    const saved = state.app[id];
    if (typeof saved !== "string") return saved;
    if (id === "appearance.uiSize") {
      if (saved === "small") return 12;
      if (saved === "default") return 13;
      if (saved === "large") return 14;
    }
    if (id === "terminal.lineHeight" && ["1.0", "1.2", "1.4", "1.6", "1.75", "2.0"].includes(saved))
      return Number(saved) * 100;
    return saved;
  };
  /** Refuses a change of `ids` on `host` while it is offline, as the backend does. */
  const reachable = (host: string, ids: readonly string[]) => {
    if (ids.some((id) => STORED_ON_HOST.has(id)) && options.offline?.(host)) {
      throw new SessionCommandError({
        code: "host_offline",
        message: "the host is not connected. Connect to it to change a setting stored on the host",
      });
    }
  };
  const byId = new Map(definitions.map((d) => [d.id, d]));
  const save = () => {
    try {
      storage?.setItem(STORAGE_KEY, JSON.stringify(state));
    } catch {
      // Not persisting is acceptable in a test fake.
    }
  };
  const definition = (id: string): FakeDefinition => {
    const def = byId.get(id);
    if (!def) throw new Error(`no setting ${id}`);
    return def;
  };
  const checked = (def: FakeDefinition, value: SettingValue) => {
    // The refusal never repeats the value: it may hold control characters or a secret.
    if (!fits(def, value)) throw new Error(`${def.id} does not accept this value`);
  };
  /** The App value of `def` as `list` shows it: the saved value, else the default. */
  const appValue = (def: FakeDefinition): SettingValue => {
    const app = appSetting(def.id);
    return app !== undefined && fits(def, app) ? app : def.default;
  };
  const view = (host: string | undefined): SettingView[] =>
    definitions.map((def) => {
      // A stored value that no longer fits reads as absent, as in the backend.
      const held = (value: SettingValue | undefined) =>
        value !== undefined && fits(def, value) ? value : undefined;
      const own = def.host && host !== undefined ? held(state.hosts[host]?.[def.id]) : undefined;
      const app = held(appSetting(def.id));
      const [value, source] =
        own !== undefined
          ? ([own, "host"] as const)
          : app !== undefined
            ? ([app, def.device ? "device" : "app"] as const)
            : ([def.default, "default"] as const);
      return {
        id: def.id,
        group: def.group,
        kind: def.kind,
        apply: def.apply,
        host: def.host,
        device: def.device,
        localOnly: def.device || def.id.startsWith("agents."),
        ...(STORED_ON_HOST.has(def.id) && { storedOnHost: true }),
        default: toSpec(def.default),
        value: toSpec(value),
        source,
      };
    });
  return {
    list: (host) => run(() => view(host)),
    overrides: () =>
      run(() =>
        Object.entries(state.hosts).flatMap(([host, record]) => {
          const values = Object.entries(record).flatMap(([id, value]) => {
            const def = byId.get(id);
            return def?.host && fits(def, value) ? [{ id, value }] : [];
          });
          return values.length > 0 ? [{ host, values }] : [];
        }),
      ),
    set: (id, value) =>
      run(() => {
        checked(definition(id), value);
        state.app[id] = value;
        save();
        return view(undefined);
      }),
    setIf: (id, expected, value) =>
      run(() => {
        const def = definition(id);
        if (value !== undefined) checked(def, value);
        // The comparison and the write run in one step, as under the backend's writer lock.
        if (appValue(def) !== expected) {
          throw new SessionCommandError({
            code: "stale",
            message: `${id} changed since it was read; nothing was saved`,
          });
        }
        if (value === undefined) delete state.app[id];
        else state.app[id] = value;
        save();
        return view(undefined);
      }),
    reset: (id) =>
      run(() => {
        definition(id);
        delete state.app[id];
        save();
        return view(undefined);
      }),
    override: (host, id, value) =>
      run(() => {
        const def = definition(id);
        if (!def.host) throw new Error(`${id} is not overridable per host`);
        checked(def, value);
        reachable(host, [id]);
        (state.hosts[host] ??= {})[id] = value;
        save();
        return view(host);
      }),
    clearOverride: (host, id) =>
      run(() => {
        if (!definition(id).host) throw new Error(`${id} is not overridable per host`);
        reachable(host, [id]);
        const record = state.hosts[host];
        if (record) {
          delete record[id];
          if (Object.keys(record).length === 0) delete state.hosts[host];
        }
        save();
        return view(host);
      }),
    resetGroup: (group, host) =>
      run(() => {
        const members = definitions.filter((d) => d.group === group);
        if (members.length === 0) throw new Error(`no group ${group}`);
        if (host !== undefined)
          reachable(
            host,
            members.map((def) => def.id),
          );
        for (const def of members) {
          if (host === undefined) delete state.app[def.id];
          else if (def.host) delete state.hosts[host]?.[def.id];
        }
        if (
          host !== undefined &&
          state.hosts[host] &&
          Object.keys(state.hosts[host]).length === 0
        ) {
          delete state.hosts[host];
        }
        save();
        return view(host);
      }),
    // Every change here finishes before it answers, so nothing is ever pending.
    settled: () => run(() => ({ pending: false, settings: view(undefined) })),
    importLegacy: (entries: LegacyEntryInput[]): Promise<LegacyReportView> =>
      run(() => {
        const report: LegacyReportView = { delete: [], kept: [] };
        const seen = new Set<string>();
        if (entries.length > Object.keys(LEGACY_KEYS).length) {
          throw new Error("legacy entries is over its limit");
        }
        for (const { key, value } of entries) {
          // Only the legacy keys count; the others are ignored, not reported.
          if (!(key in LEGACY_KEYS) || seen.has(key)) continue;
          seen.add(key);
          const done = state.imported[key];
          if (done !== undefined) {
            if (done === value) report.delete.push(key);
            else {
              report.kept.push({
                key,
                why: "changed after it was imported; the saved value was left as it is",
              });
            }
            continue;
          }
          const id = LEGACY_KEYS[key];
          const def = id === undefined ? undefined : byId.get(id);
          const parsed = def ? parseLegacy(def, value) : undefined;
          if (!def || parsed === undefined) {
            report.kept.push({ key, why: `${key} holds a value this version cannot read` });
            continue;
          }
          const held = state.app[def.id];
          if (held !== undefined && held !== parsed) {
            report.kept.push({ key, why: `${def.id} already holds a different value` });
            continue;
          }
          state.app[def.id] = parsed;
          state.imported[key] = value;
          report.delete.push(key);
        }
        save();
        report.delete.sort();
        return report;
      }),
  };
}
