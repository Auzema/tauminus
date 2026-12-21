// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type LegacyEntryInput,
  type LegacyReportView,
  type SettingValueSpec,
  type SettingView,
  type SettledView,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { LegacyReportView, SettingView };

/** A setting's value as the view handles it. Whole numbers only. */
export type SettingValue = boolean | number | string;

/**
 * Settings in two scopes (spec 22.2). The App scope holds shared values and
 * this device's own; a host may override a setting that allows it. Each
 * change returns the whole list for the scope it changed.
 */
export interface SettingsClient {
  setZoom?(factor: number): Promise<void>;
  fonts?(): Promise<string[]>;
  /** Every setting with its value for the App scope, or for one host. */
  list(host?: string): Promise<SettingView[]>;
  /** Sets a value in the App scope. */
  set(id: string, value: SettingValue): Promise<SettingView[]>;
  /**
   * Compare-and-set in the App scope: sets `value`, or removes the App value
   * when `value` is `undefined`, only when the App value is `expected` now
   * (the value `list` showed). Rejects with code `stale` and saves nothing
   * when another change landed since that read.
   */
  setIf(
    id: string,
    expected: SettingValue,
    value: SettingValue | undefined,
  ): Promise<SettingView[]>;
  /** Removes the App value of one setting so it reads its default again. */
  reset(id: string): Promise<SettingView[]>;
  /** Overrides a setting for a host; refused when the setting is not per host. */
  override(host: string, id: string, value: SettingValue): Promise<SettingView[]>;
  /** The host inherits the App value again. */
  clearOverride(host: string, id: string): Promise<SettingView[]>;
  /** Resets one group in the App scope, or in one host's overrides. */
  resetGroup(group: string, host?: string): Promise<SettingView[]>;
  /**
   * Waits (the backend bounds one call at about 30 s) for the change that
   * was still being saved when a command answered Busy. `pending` stays true
   * while it is; the settings are the App scope as they are now.
   */
  settled(): Promise<SettledView>;
  /** Moves the old webview keys in; the answer says which keys to delete. */
  importLegacy(entries: LegacyEntryInput[]): Promise<LegacyReportView>;
  /**
   * Every host override that reads back, in one call, for the code that
   * resolves a value per host. A host with none is absent.
   */
  overrides(): Promise<HostOverrides[]>;
}

/** The overrides one host holds. */
export interface HostOverrides {
  host: string;
  values: { id: string; value: SettingValue }[];
}

/**
 * The webview keys that held the first settings, and the setting each
 * became (ADR 0042). After the import the webview keeps none of them.
 */
export const LEGACY_KEYS: Readonly<Record<string, string>> = {
  "tauminus.theme": "appearance.theme",
  "tauminus.keymap": "input.keymap",
  "tauminus.sidebar": "layout.sidebarOpen",
  "tauminus.updates.auto": "updates.auto",
  "tauminus.updates.last": "updates.lastCheck",
  "tauminus.vault.idleMinutes": "vault.idleMinutes",
};

export function toSpec(value: SettingValue): SettingValueSpec {
  if (typeof value === "boolean") return { bool: value };
  if (typeof value === "number") return { int: value };
  return { text: value };
}

export function fromSpec(spec: SettingValueSpec): SettingValue {
  if ("bool" in spec) return spec.bool;
  if ("int" in spec) return spec.int;
  return spec.text;
}

type Outcome<T> =
  | { status: "ok"; data: T }
  | { status: "error"; error: { code: SessionCommandError["code"]; message: string } };

async function unwrap<T>(result: Promise<Outcome<T>>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export const tauriSettings: SettingsClient = {
  async setZoom(factor) {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview");
    await getCurrentWebview().setZoom(factor);
  },
  fonts: () => commands.settingsFonts(),
  list: (host) => unwrap(commands.settingsList(host ?? null)),
  set: (id, value) => unwrap(commands.settingsSet(id, toSpec(value))),
  setIf: (id, expected, value) =>
    unwrap(
      commands.settingsSetIf(id, toSpec(expected), value === undefined ? null : toSpec(value)),
    ),
  reset: (id) => unwrap(commands.settingsReset(id)),
  override: (host, id, value) => unwrap(commands.settingsOverride(host, id, toSpec(value))),
  clearOverride: (host, id) => unwrap(commands.settingsClearOverride(host, id)),
  resetGroup: (group, host) => unwrap(commands.settingsResetGroup(host ?? null, group)),
  settled: () => unwrap(commands.settingsSettled()),
  importLegacy: (entries) => unwrap(commands.settingsImportLegacy(entries)),
  overrides: async () =>
    (await unwrap(commands.settingsOverrides())).map((held) => ({
      host: held.host,
      values: held.values.map((v) => ({ id: v.id, value: fromSpec(v.value) })),
    })),
};
