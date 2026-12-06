// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { UpdateView, UpdatesClient } from "@/ipc/index.ts";

/** Whether the app looks for a new version when it starts. */
const AUTO_KEY = "tauminus.updates.auto";
/** When it last looked, in milliseconds since the epoch. */
const LAST_KEY = "tauminus.updates.last";
/** At most one look a day at start. */
const DAY = 24 * 60 * 60 * 1000;

export type UpdatePhase =
  | "idle"
  | "checking"
  | "up-to-date"
  | "available"
  | "downloading"
  | "ready"
  | "offline"
  | "failed";

export interface UpdatesState {
  readonly phase: UpdatePhase;
  /** Installed version of Tauminus on this device, once loaded from the running app. */
  readonly current?: string | undefined;
  readonly update?: UpdateView | undefined;
  readonly error?: string | undefined;
  /** How much of the download has arrived (0..100), while downloading. */
  readonly progress: number;
  /** What failed when `phase === "failed"`. */
  readonly failed?: "check" | "install" | undefined;
  /** True after the user clicked Later on a Ready to restart update. */
  readonly postponed: boolean;
  /** True while `restart()` is in flight, preventing overlapping restart requests. */
  readonly restarting: boolean;
  /** Whether to look when the app starts. */
  readonly auto: boolean;
  /** The user asked; a quiet check at start says nothing unless it finds a version. */
  readonly asked: boolean;
}

/**
 * Two-step app updates, outside React (spec 22.3, ADR 0033).
 *
 * A check at start runs at most once a day while `auto` is on. Downloading
 * verifies and prepares the bundle and stops at `ready` without restarting;
 * `restart()` restarts only after the user confirms the restart impact list.
 */
export class UpdatesStore {
  readonly #client: UpdatesClient;
  readonly #storage: Storage | undefined;
  readonly #now: () => number;
  readonly #listeners = new Set<() => void>();
  #versionLoaded = false;
  #startupBlocked = false;
  #startupErrorSeq = 0;
  #versionLoading: Promise<void> | undefined;
  #state: UpdatesState;

  constructor(
    client: UpdatesClient,
    storage: Storage | undefined,
    now: () => number = Date.now,
    currentVersion?: string,
  ) {
    this.#client = client;
    this.#storage = storage;
    this.#now = now;
    this.#state = {
      phase: "idle",
      current: currentVersion,
      progress: 0,
      postponed: false,
      restarting: false,
      auto: read(storage, AUTO_KEY) !== "0",
      asked: false,
    };
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  getSnapshot = (): UpdatesState => this.#state;

  /** Loads the running application's installed version and any recovered staged update. */
  async loadVersion(force = false): Promise<void> {
    if (this.#versionLoaded && !force) return;
    if (this.#versionLoading) {
      await this.#versionLoading;
      if (!force) return;
    }
    this.#versionLoading = this.#client
      .version()
      .then((status) => {
        this.#versionLoaded = true;
        const current = status.current || this.#state.current;
        if (status.ready && this.#state.phase !== "downloading") {
          this.#startupBlocked = false;
          this.#set({
            ...this.#state,
            phase: "ready",
            current,
            update: {
              version: status.ready.version,
              current: status.ready.current,
              date: null,
              notes: "",
            },
            progress: 100,
            postponed: status.ready.postponed,
            error: status.ready.error ?? undefined,
          });
        } else if (status.startupError && this.#state.phase !== "downloading") {
          this.#startupBlocked = status.startupUnresolved;
          this.#startupErrorSeq += 1;
          this.#set({
            ...this.#state,
            phase: "failed",
            current,
            failed: "check",
            asked: true,
            error: status.startupError,
          });
        } else {
          const clearedStartupError = this.#startupBlocked && this.#state.phase === "failed";
          this.#startupBlocked = false;
          if (clearedStartupError) {
            this.#set({
              ...this.#state,
              phase: "idle",
              current,
              error: undefined,
              failed: undefined,
            });
          } else if (current && !this.#state.current) {
            this.#set({ ...this.#state, current });
          }
        }
      })
      .catch(() => {
        // Keep unloaded until a later call succeeds.
      })
      .finally(() => {
        this.#versionLoading = undefined;
      });
    await this.#versionLoading;
  }

  /** Looks once at start, when on and the last look is a day old. */
  async startup(): Promise<void> {
    await this.loadVersion();
    // Do not let an automatic daily check overwrite a recovered local update
    // or a startup rejection error; keep it visible until the user acts.
    if (this.#state.phase === "ready" || this.#state.phase === "failed") return;
    if (!this.#state.auto) return;
    const last = Number(read(this.#storage, LAST_KEY) ?? 0);
    const now = this.#now();
    // A clock set back counts as a day gone.
    if (Number.isFinite(last) && now >= last && now - last < DAY) return;
    await this.check(false);
  }

  /** Looks for a new version; `asked` when the user did, so the answer shows either way. */
  async check(asked = true): Promise<void> {
    const wasBlocked = this.#startupBlocked;
    const startupErrorSeqBefore = this.#startupErrorSeq;
    await this.loadVersion(wasBlocked);
    // If local staging is still unreadable, or if `loadVersion()` just surfaced
    // a startup/local rejection (either from the initial version load or from
    // rechecking an unreadable manifest), keep that rejection visible; a
    // subsequent Retry can check the release server.
    if (this.#startupBlocked || this.#startupErrorSeq !== startupErrorSeqBefore) return;
    if (this.#state.phase === "checking") {
      // The check running answers the user too.
      if (asked && !this.#state.asked) this.#set({ ...this.#state, asked: true });
      return;
    }
    if (this.#state.phase === "downloading" || this.#state.phase === "ready") return;
    this.#set({
      ...this.#state,
      phase: "checking",
      asked,
      error: undefined,
      failed: undefined,
    });
    try {
      const result = await this.#client.check();
      const current = result.current || result.update?.current || this.#state.current;
      write(this.#storage, LAST_KEY, String(this.#now()));
      if (result.update) {
        this.#set({
          ...this.#state,
          phase: "available",
          current,
          update: result.update,
          progress: 0,
          postponed: false,
        });
      } else {
        this.#set({
          ...this.#state,
          phase: "up-to-date",
          current,
          update: undefined,
          progress: 0,
          postponed: false,
        });
      }
    } catch (error) {
      const offline = isOfflineError(error);
      this.#set({
        ...this.#state,
        phase: offline ? "offline" : "failed",
        failed: "check",
        error: messageOf(error),
      });
    }
  }

  /**
   * Downloads, verifies, and installs the update last found, then stops at
   * `ready`. Nothing restarts until `restart()` is called.
   */
  async download(): Promise<void> {
    const canDownload =
      this.#state.phase === "available" ||
      ((this.#state.phase === "failed" || this.#state.phase === "offline") &&
        this.#state.failed === "install" &&
        this.#state.update !== undefined);
    if (!canDownload) return;
    this.#set({
      ...this.#state,
      phase: "downloading",
      progress: 0,
      error: undefined,
      failed: undefined,
    });
    try {
      await this.#client.install((percent) => {
        if (this.#state.phase === "downloading") {
          this.#set({ ...this.#state, progress: Math.max(0, Math.min(100, percent)) });
        }
      });
      this.#set({
        ...this.#state,
        phase: "ready",
        progress: 100,
        postponed: false,
        error: undefined,
        failed: undefined,
      });
    } catch (error) {
      const offline = isOfflineError(error);
      this.#set({
        ...this.#state,
        phase: offline ? "offline" : "failed",
        failed: "install",
        asked: true,
        error: messageOf(error),
      });
    }
  }

  /** Keeps the prepared update for the next start without restarting now. */
  async postpone(): Promise<boolean> {
    if (this.#state.phase !== "ready" || this.#state.restarting) return false;
    try {
      await this.#client.postpone();
      this.#set({ ...this.#state, postponed: true, error: undefined });
      return true;
    } catch (error) {
      this.#set({ ...this.#state, error: messageOf(error) });
      return false;
    }
  }

  /** Restarts the app into the installed update. Serialized so concurrent clicks cannot race. */
  async restart(): Promise<void> {
    if (this.#state.phase !== "ready" || this.#state.restarting) return;
    this.#set({ ...this.#state, restarting: true, error: undefined });
    try {
      await this.#client.restart();
      this.#set({ ...this.#state, restarting: false });
    } catch (error) {
      // Only clear `postponed` when the backend error proves disarming succeeded
      // and a subsequent launch/install step failed. Preserve `postponed` on
      // `store_failed` (disarm failed), `not_found`, or unclassified errors.
      const code = errorCodeOf(error);
      const disarmedBeforeFailure =
        code === "launch_failed" ||
        code === "protocol_error" ||
        code === "connect_failed" ||
        code === "internal";
      const stillPostponed = this.#state.postponed && !disarmedBeforeFailure;
      this.#set({
        ...this.#state,
        restarting: false,
        postponed: stillPostponed,
        error: messageOf(error),
      });
    }
  }

  setAuto(auto: boolean): void {
    write(this.#storage, AUTO_KEY, auto ? "1" : "0");
    this.#set({ ...this.#state, auto });
  }

  #set(state: UpdatesState): void {
    this.#state = state;
    for (const listener of this.#listeners) listener();
  }
}

/** Label for the status bar mark when an update is available, downloading, or ready. */
export function updateStatusLabel(state: UpdatesState): string | undefined {
  switch (state.phase) {
    case "available":
      return state.update ? `Update ${state.update.version} available` : undefined;
    case "downloading":
      return state.update
        ? `Downloading ${state.update.version} (${state.progress}%)`
        : `Downloading update (${state.progress}%)`;
    case "ready":
      return state.update
        ? `Update ${state.update.version} ready to restart`
        : "Update ready to restart";
    default:
      return undefined;
  }
}

function errorCodeOf(error: unknown): string | undefined {
  if (typeof error === "object" && error !== null && "code" in error) {
    const code = (error as { code?: unknown }).code;
    return typeof code === "string" ? code : undefined;
  }
  return undefined;
}

function isOfflineError(error: unknown): boolean {
  const code = errorCodeOf(error);
  // Prefer an explicit backend error code over browser connectivity so a local
  // installer/verification failure while offline is still reported as Failed.
  if (code !== undefined) {
    return code === "connect_failed";
  }
  if (
    typeof navigator !== "undefined" &&
    typeof navigator.onLine === "boolean" &&
    !navigator.onLine
  ) {
    return true;
  }
  return false;
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function read(storage: Storage | undefined, key: string): string | null {
  try {
    return storage?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

function write(storage: Storage | undefined, key: string, value: string): void {
  try {
    storage?.setItem(key, value);
  } catch {
    // Private mode: the choice lasts until the app closes.
  }
}
