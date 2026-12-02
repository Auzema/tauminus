// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  LEGACY_KEYS,
  type LegacyReportView,
  SessionCommandError,
  type SettingValue,
  type SettingView,
  type SettingsClient,
  settingFromSpec,
  settingToSpec,
} from "@/ipc/index.ts";

/** How long the shell waits for the settings store at start before it renders with defaults. */
export const SETTINGS_WAIT_MS = 3000;

/** The most the shim waits for a pending write in all, across `settled` calls of about 30 s each. */
export const SETTLE_TOTAL_MS = 5 * 60 * 1000;
/** Wait before asking again when the `settled` call itself failed. */
const SETTLE_RETRY_MS = 2000;

/** What the old code stored under a legacy key for `value`. */
function encode(value: SettingValue): string {
  if (typeof value === "boolean") return value ? "1" : "0";
  return String(value);
}

const WHOLE_NUMBER = /^\s*[+-]?\d+\s*$/u;

/**
 * Reads the text of a legacy key as the setting's type, by the rules the
 * backend applies (`parse_legacy` in the domain crate, which wins): a flag is
 * `1` or `0`; a number is decimal digits with an optional sign and the
 * setting's range, so `1e3` and `0x10` do not count; a choice is one of its
 * options; text fits its size. `undefined` when it does not fit.
 */
export function decodeLegacy(kind: SettingView["kind"], raw: string): SettingValue | undefined {
  if (kind.type === "bool") {
    if (raw === "1") return true;
    return raw === "0" ? false : undefined;
  }
  if (kind.type === "int") {
    if (!WHOLE_NUMBER.test(raw)) return undefined;
    const n = Number(raw.trim());
    return Number.isSafeInteger(n) && n >= kind.min && n <= kind.max ? n : undefined;
  }
  if (kind.type === "choice") return kind.options.includes(raw) ? raw : undefined;
  return new TextEncoder().encode(raw).length <= kind.max ? raw : undefined;
}

/** Stops a migration that the shell stopped waiting for from deleting keys later. */
export interface Abandon {
  abandoned: boolean;
}

/**
 * Moves the old webview keys into the settings store, once. The backend
 * answers with the keys whose value it committed and read back. The settings
 * are listed next, and only then are those keys deleted, each only if it still
 * holds the text that was imported (a key that changed meanwhile is kept and
 * reported), so a failure of the
 * list leaves every key where it was. A key that changed after the import
 * stays and is reported, never overwritten.
 */
export async function migrateLegacyKeys(
  storage: Pick<Storage, "getItem" | "removeItem">,
  client: SettingsClient,
  abandon: Abandon = { abandoned: false },
): Promise<{ report: LegacyReportView; views: SettingView[] }> {
  const entries = Object.keys(LEGACY_KEYS).flatMap((key) => {
    const value = storage.getItem(key);
    return value === null ? [] : [{ key, value }];
  });
  const sent = new Map(entries.map((e) => [e.key, e.value]));
  const answer: LegacyReportView =
    entries.length === 0 ? { delete: [], kept: [] } : await client.importLegacy(entries);
  const views = await client.list();
  const report: LegacyReportView = { delete: [], kept: [...answer.kept] };
  for (const key of answer.delete) {
    const now = storage.getItem(key);
    if (abandon.abandoned) {
      // The shell started without the store; the keys stay for the next start.
    } else if (now === null) {
      // Removed meanwhile: nothing left to delete.
      report.delete.push(key);
    } else if (now === sent.get(key)) {
      storage.removeItem(key);
      report.delete.push(key);
    } else {
      // The value changed after the snapshot, so the one imported is stale.
      report.kept.push({ key, why: "changed after the snapshot was taken; kept as it is" });
    }
  }
  for (const kept of report.kept) console.warn(`kept ${kept.key}: ${kept.why}`);
  return { report, views };
}

/**
 * A `Storage` for the code that still reads and writes the old keys. The
 * keys in `LEGACY_KEYS` are served from the settings store (a read is a map
 * lookup, a write goes to the backend); every other key goes to `base`.
 * A setting that still holds its default reads as absent, so the caller's own
 * default applies as before.
 *
 * A write shows at once and the backend confirms behind it. When the backend
 * refuses, the latest write of that key re-reads the store, so an earlier
 * failure never undoes a later success.
 */
export class SettingsStorage implements Storage {
  [name: string]: unknown;
  readonly #base: Storage | undefined;
  readonly #client: SettingsClient;
  readonly #views = new Map<string, SettingView>();
  /** The newest write of each key; only it may roll back. */
  readonly #latest = new Map<string, number>();
  #counter = 0;

  constructor(base: Storage | undefined, client: SettingsClient, views: readonly SettingView[]) {
    this.#base = base;
    this.#client = client;
    const byId = new Map(views.map((v) => [v.id, v]));
    for (const [key, id] of Object.entries(LEGACY_KEYS)) {
      const view = byId.get(id);
      if (view) this.#views.set(key, view);
    }
  }

  get length(): number {
    return this.#base?.length ?? 0;
  }

  key(index: number): string | null {
    return this.#base?.key(index) ?? null;
  }

  getItem(key: string): string | null {
    const view = this.#views.get(key);
    if (!view) return this.#base?.getItem(key) ?? null;
    return view.source === "default" ? null : encode(settingFromSpec(view.value));
  }

  setItem(key: string, value: string): void {
    const view = this.#views.get(key);
    if (!view) {
      this.#base?.setItem(key, value);
      return;
    }
    const parsed = decodeLegacy(view.kind, value);
    if (parsed === undefined) {
      console.warn(`ignoring a value ${key} does not accept`);
      return;
    }
    this.#change(
      key,
      { ...view, value: settingToSpec(parsed), source: view.device ? "device" : "app" },
      () => this.#client.set(view.id, parsed),
    );
  }

  /** The setting reads its default again; nothing is written to the synced file. */
  removeItem(key: string): void {
    const view = this.#views.get(key);
    if (!view) {
      this.#base?.removeItem(key);
      return;
    }
    this.#change(key, { ...view, value: view.default, source: "default" }, () =>
      this.#client.reset(view.id),
    );
  }

  clear(): void {
    this.#base?.clear();
    for (const key of this.#views.keys()) this.removeItem(key);
  }

  /** Takes the store's value for `id` into the view, unless a newer write of the key came. */
  #show(key: string, mine: number, id: string, views: readonly SettingView[]): void {
    const stored = views.find((v) => v.id === id);
    if (stored && this.#latest.get(key) === mine) this.#views.set(key, stored);
  }

  /**
   * After a Busy answer, one path: list once, then the backend's completion
   * signal, asked again while a change is still pending, up to
   * `SETTLE_TOTAL_MS`. Every answer replaces the view of the key, so the
   * view ends on the settled value, which is the old one when the change
   * failed. A newer write of the key stops the wait. No early answer ends it:
   * a read taken while the change is pending shows the old value whatever
   * the change will do.
   */
  async #settle(key: string, mine: number, id: string): Promise<void> {
    const started = Date.now();
    // The waits are sequential on purpose: each follows the last answer.
    /* oxlint-disable no-await-in-loop */
    try {
      this.#show(key, mine, id, await this.#client.list());
    } catch (error) {
      console.warn(`could not re-read ${id}`, error);
    }
    while (Date.now() - started < SETTLE_TOTAL_MS) {
      if (this.#latest.get(key) !== mine) return;
      try {
        const answer = await this.#client.settled();
        this.#show(key, mine, id, answer.settings);
        if (!answer.pending) return;
      } catch (error) {
        console.warn(`could not wait for ${id}`, error);
        await new Promise((resolve) => setTimeout(resolve, SETTLE_RETRY_MS));
      }
    }
    console.warn(`gave up waiting for ${id}`);
    /* oxlint-enable no-await-in-loop */
  }

  #change(key: string, next: SettingView, send: () => Promise<unknown>): void {
    this.#counter += 1;
    const mine = this.#counter;
    this.#latest.set(key, mine);
    this.#views.set(key, next);
    send().catch((error: unknown) => {
      console.warn(`could not save ${next.id}`, error);
      if (this.#latest.get(key) !== mine) return;
      // A write the backend still had pending (Busy) may commit later, while
      // reads keep answering with the old value: one path waits for it.
      if (error instanceof SessionCommandError && error.code === "busy") {
        void this.#settle(key, mine, next.id);
        return;
      }
      // Ask the store what it holds; the view stays as it was if that fails too.
      this.#client
        .list()
        .then((views) => this.#show(key, mine, next.id, views))
        .catch((e: unknown) => console.warn(`could not re-read ${next.id}`, e));
    });
  }
}

function within<T>(work: Promise<T>, ms: number, abandon: Abandon): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => {
      abandon.abandoned = true;
      reject(new Error("the settings store did not answer in time"));
    }, ms);
    work.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(timer);
        reject(error instanceof Error ? error : new Error(String(error)));
      },
    );
  });
}

/**
 * The storage the app reads its old keys from. The old keys are imported
 * and deleted first. When the settings store fails, or does not answer within
 * `waitMs`, the shell starts on the browser's own storage as before and
 * nothing is deleted: the values stay in `base` for the next start.
 */
export async function openSettingsStorage(
  base: Storage | undefined,
  client: SettingsClient,
  waitMs: number = SETTINGS_WAIT_MS,
): Promise<Storage | undefined> {
  const abandon: Abandon = { abandoned: false };
  try {
    const work = base
      ? migrateLegacyKeys(base, client, abandon).then(({ views }) => views)
      : client.list();
    return new SettingsStorage(base, client, await within(work, waitMs, abandon));
  } catch (error) {
    console.warn("settings unavailable; using the browser's storage", error);
    return base;
  }
}
