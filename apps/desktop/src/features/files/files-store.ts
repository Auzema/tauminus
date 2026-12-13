// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { withFileAccess } from "@/ipc/files.ts";
import type { PendingPrompt } from "@/features/forwards/forwards-store.ts";
import { transferDestination } from "./transfer-text.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import {
  type AnswerSpec,
  type ChangeSpec,
  type EntryView,
  type FilesClient,
  type PromptKind,
  SessionCommandError,
  type TransferView,
} from "@/ipc/index.ts";

/** One side of the view: a folder here or on the server. */
interface Side {
  readonly path: string;
  readonly parent: string | null;
  readonly entries: readonly EntryView[];
  readonly loading: boolean;
  readonly error: string | undefined;
  /** Names of the selected entries. */
  readonly selected: ReadonlySet<string>;
}

type FilePrompt = PendingPrompt & { readonly instance: number };
let promptInstance = 0;

export interface FilesState {
  readonly status: "opening" | "open" | "failed" | "closed";
  readonly error: string | undefined;
  readonly local: Side;
  readonly remote: Side;
  /** Every transfer in the queue, oldest first. It lives in the backend, so it outlives this view. */
  readonly transfers: readonly TransferView[];
  /** Last successful queue read, or the reason its current state is unknown. */
  readonly queueRead: "loading" | "ready" | { error: string };
  /** Replace a file of the same name at the destination. */
  readonly overwrite: boolean;
  /** Why files could not be queued, until the next copy or dismissal. */
  readonly notice: string | undefined;
  readonly prompt: FilePrompt | undefined;
}

const EMPTY_SIDE: Side = {
  path: "",
  parent: null,
  entries: [],
  loading: false,
  error: undefined,
  selected: new Set(),
};

const CANCEL: AnswerSpec = { kind: "cancel" };

/** Folders first, then by name, as file managers list them. O(n log n). */
export function sorted(entries: readonly EntryView[]): EntryView[] {
  return entries.toSorted((a, b) => {
    const dirs = Number(b.kind === "dir") - Number(a.kind === "dir");
    return dirs !== 0 ? dirs : a.name.localeCompare(b.name);
  });
}

/** `dir` and `name` as one path, with the separator the side uses. */
export function joinPath(dir: string, name: string): string {
  const separator = dir.includes("\\") && !dir.includes("/") ? "\\" : "/";
  return dir.endsWith(separator) ? `${dir}${name}` : `${dir}${separator}${name}`;
}

/** A mode as `chmod` writes it, `0644`; `undefined` when it is not one. */
export function parseMode(text: string): number | undefined {
  const trimmed = text.trim();
  if (!/^0?[0-7]{3,4}$/.test(trimmed)) return undefined;
  return Number.parseInt(trimmed, 8);
}

/** `rwxr-xr-x` for 0o755. */
export function modeText(mode: number | null | undefined): string {
  if (mode == null) return "";
  const bits = "rwxrwxrwx";
  let text = "";
  for (let i = 0; i < 9; i += 1) text += mode & (1 << (8 - i)) ? bits[i] : "-";
  return text;
}

/** Longest the store reads on for a cleanup alone. The backend ends one in seconds. */
const CLEANING_LIMIT_MS = 120_000;
/** Discover work started outside Host tools without listing idle history every second. */
const IDLE_POLL_MS = 10_000;

/**
 * One file session with a host, outside React: both folders, what is
 * selected in each, and the transfers in the queue, read once a second
 * while any run. A finished transfer refreshes the side it landed on.
 */
export class FilesStore {
  readonly #client: FilesClient;
  readonly #host: string;
  readonly #onResolution: ((row: TransferView) => void) | undefined;
  readonly #unlock: (retry: () => void) => void;
  readonly #listeners = new Set<() => void>();
  readonly #groupCancellations = new Map<string, Promise<void>>();
  #session: { id: number; owners: number } | undefined;
  #timer: { id: ReturnType<typeof setInterval>; interval: number } | undefined;
  /** A status read is under way; a tick meanwhile is skipped. */
  #reading = false;
  #queueObservers = 0;
  #followsQueue = false;
  readonly #completions = new Set<(rows: readonly TransferView[], settled: boolean) => void>();
  readonly #lastProgress = new WeakMap<TransferView, number>();
  #queueDetails = 0;
  /** A read was asked for while one ran; it runs again after. */
  #readAgain = false;
  /** Counts calls to watch, so a read that began before one never stops the timer. */
  #watched = 0;
  /** The latest revision acknowledged for each transfer in the snapshot. */
  readonly #acked = new Map<number, number>();
  /** When reading began only for a cleanup, in ms; `undefined` while none runs. */
  #cleaningSince: number | undefined;
  /** When each side was last listed again because a transfer landed. */
  readonly #landed = { local: 0, remote: 0 };
  readonly #pendingReload: Partial<Record<"local" | "remote", ReturnType<typeof setTimeout>>> = {};
  #state: FilesState = {
    status: "opening",
    error: undefined,
    local: EMPTY_SIDE,
    remote: EMPTY_SIDE,
    transfers: [],
    queueRead: "loading",
    overwrite: false,
    notice: undefined,
    prompt: undefined,
  };

  constructor(
    client: FilesClient,
    host: string,
    unlock: (retry: () => void) => void,
    onResolution?: (row: TransferView) => void,
  ) {
    this.#client = client;
    this.#host = host;
    this.#onResolution = onResolution;
    this.#unlock = unlock;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  getSnapshot = (): FilesState => this.#state;

  get session(): number | undefined {
    return this.#session?.id;
  }

  /** Keep this exact browse handle available while a copy is still queueing children. */
  retainSession(id: number | undefined): () => void {
    const session = this.#session;
    if (!session || session.id !== id) throw new Error("Connect to browse this host.");
    session.owners++;
    return () => this.#releaseSession(session);
  }

  #releaseSession(session: { id: number; owners: number }): void {
    if (--session.owners === 0) void this.#client.close(session.id);
  }

  async openLocal(folder?: string): Promise<void> {
    const version = ++this.#openVersion;
    this.#set({ ...this.#state, status: "open" });
    await this.#loadLocalHome(version, folder);
    if (version === this.#openVersion) {
      await this.refreshQueue().catch((error: unknown) => {
        if (version === this.#openVersion) this.setPaneError("local", messageOf(error));
      });
    }
  }

  async #loadLocalHome(version: number, folder?: string): Promise<void> {
    try {
      const path = folder || (await this.#client.localHome());
      if (version === this.#openVersion) await this.goLocal(path);
    } catch (error) {
      if (version === this.#openVersion) this.setPaneError("local", messageOf(error));
    }
  }

  /** Refresh a browsing pane from the same snapshot the expanded queue acknowledges. */
  followQueue(queue: FilesStore, side: "local" | "remote"): () => void {
    this.#followsQueue = true;
    const landed = (rows: readonly TransferView[], settled: boolean) => {
      if (
        this.#state.status === "open" &&
        this.#state[side].path &&
        rows.some((row) => transferDestination(row).host === this.#host)
      ) {
        this.#reloadSoon(side, settled);
      }
    };
    queue.#completions.add(landed);
    return () => {
      queue.#completions.delete(landed);
      this.#followsQueue = false;
    };
  }

  /** Keep watching across Host tools sessions; the status bar alone never handles history. */
  watchQueue(details: boolean): () => void {
    this.#queueObservers++;
    if (details) this.#queueDetails++;
    void this.openQueue();
    return () => {
      if (details) this.#queueDetails--;
      if (--this.#queueObservers === 0) this.close();
    };
  }

  async openQueue(): Promise<void> {
    this.#set({ ...this.#state, status: "open" });
    await this.refreshQueue();
  }

  transferRecovery() {
    return this.#client.transferRecovery();
  }

  refreshQueue(): Promise<void> {
    return this.#afterAction();
  }

  setSelection(side: "local" | "remote", selected: ReadonlySet<string>): void {
    this.#setSide(side, { selected });
  }

  setPaneError(side: "local" | "remote", error: string | undefined): void {
    this.#setSide(side, { error });
  }

  /** An action may refresh or report on the folder that initiated it while it is still visible. */
  currentFolder(side: "local" | "remote"): () => boolean {
    const version = this.#loadVersion[side];
    const path = this.#state[side].path;
    return () =>
      this.#state.status === "open" &&
      this.#loadVersion[side] === version &&
      this.#state[side].path === path;
  }

  /** The transfer's target stays valid across refreshes of the same folder. */
  transferFolder(side: "local" | "remote"): () => boolean {
    const opened = this.#openVersion;
    const path = this.#state[side].path;
    return () =>
      this.#state.status === "open" &&
      opened === this.#openVersion &&
      path === this.#state[side].path &&
      (!this.#state[side].loading || path === this.#loadTarget[side]);
  }

  readonly #loadVersion = { local: 0, remote: 0 };
  readonly #loadTarget = { local: "", remote: "" };

  /** Signs in (asking what it must) and shows both home folders. */
  #openVersion = 0;
  async open(): Promise<void> {
    const version = ++this.#openVersion;
    this.#set({ ...this.#state, status: "opening", error: undefined });
    try {
      const handle = await this.#client.open(
        this.#host,
        (prompt, withdrawn) =>
          version === this.#openVersion ? this.#ask(prompt, withdrawn) : Promise.resolve(CANCEL),
        () => {
          if (this.#openVersion === version) this.#disconnected("The SFTP connection closed");
        },
      );
      if (version !== this.#openVersion || this.#state.status === "closed") {
        await this.#client.close(handle.id);
        return;
      }
      if (this.#session) this.#releaseSession(this.#session);
      this.#session = { id: handle.id, owners: 1 };
      this.#set({ ...this.#state, status: "open" });
      await Promise.all([this.#loadLocalHome(version), this.goRemote(handle.home)]);
      if (version !== this.#openVersion) return;
      // The queue lives in the backend: show what an earlier view left in it,
      // and keep reading while any of it runs.
      this.#watch();
      await this.#readTransfers().catch((error: unknown) => {
        if (version === this.#openVersion) this.#set({ ...this.#state, error: messageOf(error) });
      });
    } catch (error) {
      if (version !== this.#openVersion) return;
      if (error instanceof SessionCommandError && error.code === "vault_locked") {
        this.#unlock(() => {
          if (version === this.#openVersion) void this.open();
        });
      }
      this.#set({ ...this.#state, status: "failed", error: messageOf(error) });
    }
  }

  #disconnected(error: string): void {
    this.close();
    this.#set({ ...this.#state, status: "failed", error });
  }

  dismissPrompts(): void {
    while (this.#prompts.length) this.#prompts[0]?.answer(CANCEL);
  }

  close(): void {
    this.#openVersion++;
    this.#loadVersion.local++;
    this.#loadVersion.remote++;
    this.dismissPrompts();
    this.#stopWatching();
    if (this.#session) this.#releaseSession(this.#session);
    this.#session = undefined;
    this.#set({ ...this.#state, status: "closed", local: EMPTY_SIDE, remote: EMPTY_SIDE });
  }

  async reveal(side: "local" | "remote", path: string, name: string): Promise<void> {
    if (side === "local") await this.#load(side, path, (p) => this.#client.localList(p), name);
    else {
      const session = this.session;
      if (session !== undefined)
        await this.#load(side, path, (p) => this.#client.list(session, p), name);
    }
  }

  async goLocal(path: string): Promise<void> {
    await this.#load("local", path, (p) => this.#client.localList(p));
  }

  async goRemote(path: string): Promise<void> {
    const session = this.session;
    if (session === undefined) return;
    await this.#load("remote", path, (p) => this.#client.list(session, p));
  }

  refresh(): Promise<void> {
    return Promise.all([
      this.goLocal(this.#state.local.path),
      this.goRemote(this.#state.remote.path),
    ]).then(() => {});
  }

  /** Click selects one entry; with `toggle`, adds or removes it. */
  select(side: "local" | "remote", name: string, toggle = false): void {
    const current = this.#state[side];
    const selected = new Set(toggle ? current.selected : []);
    if (toggle && selected.has(name)) selected.delete(name);
    else selected.add(name);
    this.#set({ ...this.#state, [side]: { ...current, selected } });
  }

  dismissNotice(): void {
    this.#set({ ...this.#state, notice: undefined });
  }

  setOverwrite(overwrite: boolean): void {
    this.#set({ ...this.#state, overwrite });
  }

  /** Copies the selected remote files into the local folder. */
  download(): Promise<void> {
    const { remote, local, overwrite } = this.#state;
    return this.#queue("remote", async (id, name) => {
      const path = joinPath(remote.path, name);
      return withFileAccess(
        this.#client,
        [
          { session: id, paths: [path], access: "read" },
          { session: null, paths: [local.path], access: "write" },
        ],
        (selected) => selected.download(id, path, local.path, overwrite),
      );
    });
  }

  /** Copies the selected local files into the remote folder. */
  upload(): Promise<void> {
    const { remote, local, overwrite } = this.#state;
    return this.#queue("local", async (id, name) => {
      const path = joinPath(local.path, name);
      return withFileAccess(
        this.#client,
        [
          { session: null, paths: [path], access: "read" },
          { session: id, paths: [remote.path], access: "write" },
        ],
        (selected) => selected.upload(id, path, remote.path, overwrite),
      );
    });
  }

  /** Copies files dropped from the OS into the remote folder. */
  async uploadPaths(paths: readonly string[]): Promise<void> {
    const session = this.session;
    if (session === undefined) return;
    const { remote, overwrite } = this.#state;
    const failures: string[] = [];
    for (const path of paths) {
      try {
        // oxlint-disable-next-line no-await-in-loop -- queued in order, each answer before the next
        await withFileAccess(
          this.#client,
          [
            { session: null, paths: [path], access: "read" },
            { session, paths: [remote.path], access: "write" },
          ],
          (selected) => selected.upload(session, path, remote.path, overwrite),
        );
      } catch (error) {
        failures.push(messageOf(error));
      }
    }
    await this.#afterQueue(failures);
  }

  /** One change on the server, then the remote folder again. */
  async change(change: ChangeSpec): Promise<boolean> {
    const session = this.session;
    if (session === undefined) return false;
    try {
      await this.#client.change(session, change);
      await this.goRemote(this.#state.remote.path);
      return true;
    } catch (error) {
      this.#setSide("remote", { error: messageOf(error) });
      return false;
    }
  }

  /** Cancels one transfer and reads the queue, so an idle row shows Cancelled at once. */
  async cancel(transfer: number): Promise<boolean> {
    const changed = await this.#client.cancel(transfer);
    await this.#afterAction();
    return changed;
  }

  /** Cancels a group, such as every transfer still active, and reads the queue again. */
  cancelGroup(transfers: readonly number[]): Promise<void> {
    // A group can be reconstructed by a queue read while its first request is in flight.
    const key = transfers.join(",");
    const pending = this.#groupCancellations.get(key);
    if (pending) return pending;
    const action = this.#act(
      () =>
        Promise.resolve()
          .then(() => this.#client.cancelGroup(transfers))
          .finally(() => {
            // Once the native reply settles, retry is available even if the queue refresh is slow.
            this.#groupCancellations.delete(key);
          }),
      "Could not confirm cancellation for this group. Try cancelling it again.",
    );
    this.#groupCancellations.set(key, action);
    return action;
  }

  async pause(transfer: number): Promise<void> {
    await this.#act(() => this.#client.pause(transfer));
  }

  async resume(transfer: number): Promise<void> {
    await this.#act(() =>
      this.#client.resume(transfer, (prompt, withdrawn) => this.#ask(prompt, withdrawn)),
    );
  }

  async retry(transfer: number): Promise<void> {
    await this.#act(() =>
      this.#client.retry(transfer, (prompt, withdrawn) => this.#ask(prompt, withdrawn)),
    );
  }

  async resolve(
    transfer: number,
    revision: number,
    choice: Parameters<FilesClient["resolve"]>[2],
  ): Promise<void> {
    await this.#act(() =>
      this.#client.resolve(transfer, revision, choice, (prompt, withdrawn) =>
        this.#ask(prompt, withdrawn),
      ),
    );
  }

  /** Removes the finished rows. Files that were transferred stay. */
  async clearHistory(): Promise<void> {
    await this.#client.clearHistory();
    await this.#readTransfers();
  }

  /** Runs a queue action, shows why it was refused, and reads the queue. */
  async #act(action: () => Promise<unknown>, context?: string): Promise<void> {
    try {
      await action();
      this.#set({ ...this.#state, notice: undefined });
    } catch (error) {
      const detail = messageOf(error);
      this.#set({ ...this.#state, notice: context ? context + " " + detail : detail });
    }
    await this.#afterAction();
  }

  async #afterAction(): Promise<void> {
    this.#watch();
    await this.#readTransfers();
  }

  async #queue(
    from: "local" | "remote",
    start: (session: number, name: string) => Promise<number>,
  ): Promise<void> {
    const session = this.session;
    if (session === undefined) return;
    const side = this.#state[from];
    const files = side.entries.filter((e) => side.selected.has(e.name) && e.kind === "file");
    const failures: string[] = [];
    for (const file of files) {
      try {
        // oxlint-disable-next-line no-await-in-loop -- queued in order, each answer before the next
        await start(session, file.name);
      } catch (error) {
        failures.push(`${file.name}: ${messageOf(error)}`);
      }
    }
    await this.#afterQueue(failures);
  }

  async #afterQueue(failures: string[]): Promise<void> {
    this.#set({ ...this.#state, notice: failures.length > 0 ? failures.join("; ") : undefined });
    this.#watch();
    await this.#readTransfers();
  }

  async #load(
    side: "local" | "remote",
    path: string,
    list: (path: string) => Promise<{
      path: string;
      parent: string | null;
      entries: EntryView[];
    }>,
    selectName?: string,
  ): Promise<void> {
    if (this.#state.status === "closed") return;
    const version = ++this.#loadVersion[side];
    this.#loadTarget[side] = path;
    this.#setSide(side, { loading: true, error: undefined });
    try {
      const listing = await list(path);
      if (version !== this.#loadVersion[side]) return;
      const keep = this.#state[side].path === listing.path;
      this.#set({
        ...this.#state,
        [side]: {
          path: listing.path,
          parent: listing.parent,
          entries: sorted(listing.entries),
          loading: false,
          error: undefined,
          selected:
            selectName !== undefined && listing.entries.some((entry) => entry.name === selectName)
              ? new Set([selectName])
              : keep
                ? this.#state[side].selected
                : new Set(),
        },
      });
    } catch (error) {
      if (version !== this.#loadVersion[side]) return;
      if (
        side === "remote" &&
        error instanceof SessionCommandError &&
        (error.code === "connect_failed" || error.code === "not_found")
      ) {
        this.#disconnected(messageOf(error));
      } else {
        this.#setSide(side, { loading: false, error: messageOf(error) });
      }
    }
  }

  /** Reads transfers once a second until none is queued or running. */
  #watch(): void {
    if (this.#followsQueue || this.#state.status === "closed") return;
    this.#watched += 1;
    this.#pollEvery(1000);
  }

  #pollEvery(interval: number): void {
    if (this.#timer?.interval === interval) return;
    this.#stopWatching();
    const id = setInterval(() => {
      void this.#readTransfers().catch((error: unknown) => {
        if (this.#state.status !== "closed") this.#set({ ...this.#state, error: messageOf(error) });
      });
    }, interval);
    this.#timer = { id, interval };
  }

  #stopWatching(): void {
    if (this.#timer) clearInterval(this.#timer.id);
    this.#timer = undefined;
  }

  async #readTransfers(): Promise<void> {
    const session = this.#session;
    if (this.#followsQueue || this.#state.status === "closed") return;
    if (this.#reading) {
      this.#readAgain = true;
      return;
    }
    this.#reading = true;
    try {
      do {
        this.#readAgain = false;
        // oxlint-disable-next-line no-await-in-loop -- a read asked for during one runs after it
        await this.#readTransfersOnce();
      } while (this.#readAgain && this.#session === session);
    } finally {
      this.#reading = false;
    }
  }

  async #readTransfersOnce(): Promise<void> {
    const watched = this.#watched;
    const generation = this.#openVersion;
    let all: TransferView[];
    try {
      all = await this.#client.transfers();
    } catch (error) {
      if (generation !== this.#openVersion) return;
      if (!this.#queueObservers) throw error;
      this.#set({ ...this.#state, queueRead: { error: messageOf(error) } });
      return;
    }
    if (generation !== this.#openVersion) return;
    // A store closed while this read was in flight handles nothing and
    // acknowledges nothing, so the outcome stays for the next view.
    if (this.#state.status === "closed") return;
    const before = new Map(this.#state.transfers.map((t) => [t.id, t]));
    const landed = new Set<"local" | "remote">();
    const completed: TransferView[] = [];
    for (const t of all) {
      const was = before.get(t.id);
      if (
        (t.status.kind === "skipped" && was?.status.kind !== "skipped") ||
        (was && t.destination !== was.destination)
      ) {
        this.#onResolution?.(t);
      }
      if (
        t.status.kind === "completed" &&
        !t.publicationPending &&
        (was?.status.kind !== "completed" || was.publicationPending)
      ) {
        completed.push(t);
      }
      // A row first seen as completed counts only for this session: older
      // rows of the queue landed before this view existed.
      const mine = was !== undefined || t.session === this.session;
      if (
        t.status.kind === "completed" &&
        was?.status.kind !== "completed" &&
        mine &&
        (this.#state.local.path || this.#state.remote.path)
      ) {
        landed.add(t.direction === "download" ? "local" : "remote");
      }
    }
    const old = this.#state.transfers;
    const priorRows = new Map(old.map((row) => [row.id, row]));
    const now = performance.now();
    const rows = all.map((row) => {
      const prior = priorRows.get(row.id);
      if (
        prior &&
        prior.revision === row.revision &&
        prior.done === row.done &&
        prior.total === row.total &&
        prior.speed === row.speed &&
        prior.secondsLeft === row.secondsLeft
      )
        return prior;
      // Progress bursts can accompany a manual refresh. Publish state changes immediately.
      if (
        this.#queueObservers &&
        prior?.status.kind === "transferring" &&
        row.status.kind === "transferring" &&
        prior.note === row.note &&
        prior.stopping === row.stopping &&
        now - (this.#lastProgress.get(prior) ?? -Infinity) < 100
      )
        return prior;
      this.#lastProgress.set(row, now);
      return row;
    });
    if (
      this.#state.queueRead !== "ready" ||
      rows.length !== old.length ||
      rows.some((row, i) => row !== old[i])
    ) {
      this.#set({ ...this.#state, transfers: rows, queueRead: "ready" });
    }
    const active = all.some((t) => t.status.kind === "queued" || t.status.kind === "transferring");
    if (completed.length) {
      for (const listener of this.#completions) listener(completed, !active);
    }
    // A cancelled row whose part files are still being removed gets its
    // warning later, so reading goes on until none is, for at most
    // `CLEANING_LIMIT_MS` so a stuck cleanup cannot poll forever.
    const cleaning = all.some((t) => t.cleaning);
    if (!cleaning) this.#cleaningSince = undefined;
    else this.#cleaningSince ??= Date.now();
    const cleaningLeft =
      cleaning && Date.now() - (this.#cleaningSince ?? Date.now()) < CLEANING_LIMIT_MS;
    if (watched === this.#watched) {
      if (active || cleaningLeft || this.#queueDetails || this.#queueObservers > 1)
        this.#pollEvery(1000);
      else if (this.#queueObservers) this.#pollEvery(IDLE_POLL_MS);
      else this.#stopWatching();
    }
    for (const side of landed) this.#reloadSoon(side);
    // Browsing panes and the collapsed summary read outcomes without consuming history.
    if (this.#queueDetails > 0) this.#acknowledge(all);
  }

  /**
   * Tells the backend this view handled the finished rows of a read: state
   * is set and the listings are being refreshed. Each outcome is sent once,
   * and never by a store that has been closed since.
   */
  #acknowledge(rows: readonly TransferView[]): void {
    if (this.#state.status === "closed") return;
    // A transfer that left the snapshot (cleared, pruned) needs no entry.
    const present = new Set(rows.map((t) => t.id));
    for (const id of this.#acked.keys()) if (!present.has(id)) this.#acked.delete(id);
    // A Cancelled row is final only once its cleanup ended: acknowledging it
    // earlier could let a stale acknowledgement meet the warning. Only the
    // newest revision of a row is acknowledged, and only once, so the final
    // one is too, and a late snapshot of an older one is not.
    const fresh = rows.filter(
      (t) =>
        ["completed", "failed", "cancelled", "skipped"].includes(t.status.kind) &&
        !t.cleaning &&
        t.revision > (this.#acked.get(t.id) ?? -1),
    );
    if (fresh.length === 0) return;
    const before = new Map(fresh.map((t) => [t.id, this.#acked.get(t.id)]));
    for (const t of fresh) this.#acked.set(t.id, t.revision);
    void this.#client
      .ackTransfers(fresh.map((t) => ({ id: t.id, revision: t.revision })))
      .catch(() => {
        // Not acknowledged: the row stays listed, which is harmless. Try again.
        for (const t of fresh) {
          const was = before.get(t.id);
          if (this.#acked.get(t.id) !== t.revision) continue;
          if (was === undefined) this.#acked.delete(t.id);
          else this.#acked.set(t.id, was);
        }
      });
  }

  /** The latest revision acknowledged for each transfer, for tests. */
  acknowledgedTransfers(): ReadonlyMap<number, number> {
    return new Map(this.#acked);
  }

  /**
   * Lists a side again after a transfer landed there: at once the first
   * time, then at most once every 5 s while work is active. When the batch
   * finishes, show its published files even if a throttled refresh is pending.
   */
  #reloadSoon(side: "local" | "remote", settled = false): void {
    const timer = this.#pendingReload[side];
    if (timer !== undefined) {
      if (!settled) return;
      clearTimeout(timer);
    }
    const wait = settled ? 0 : this.#landed[side] + 5000 - Date.now();
    const reload = () => {
      delete this.#pendingReload[side];
      this.#landed[side] = Date.now();
      void (side === "local"
        ? this.goLocal(this.#state.local.path)
        : this.goRemote(this.#state.remote.path));
    };
    if (wait <= 0) {
      reload();
      return;
    }
    this.#pendingReload[side] = setTimeout(reload, wait);
  }

  readonly #prompts: FilePrompt[] = [];

  #ask(prompt: PromptKind, withdrawn?: AbortSignal): Promise<AnswerSpec> {
    if (this.#state.status === "closed" || withdrawn?.aborted) return Promise.resolve(CANCEL);
    return new Promise((resolve) => {
      const withdraw = () => pending.answer(CANCEL);
      const pending: FilePrompt = {
        instance: ++promptInstance,
        prompt,
        answer: (reply) => {
          const index = this.#prompts.indexOf(pending);
          if (index < 0) return;
          withdrawn?.removeEventListener("abort", withdraw);
          this.#prompts.splice(index, 1);
          if (index === 0) this.#set({ ...this.#state, prompt: this.#prompts[0] });
          resolve(reply);
        },
      };
      withdrawn?.addEventListener("abort", withdraw, { once: true });
      this.#prompts.push(pending);
      if (this.#prompts.length === 1) this.#set({ ...this.#state, prompt: pending });
    });
  }

  #setSide(side: "local" | "remote", patch: Partial<Side>): void {
    this.#set({ ...this.#state, [side]: { ...this.#state[side], ...patch } });
  }

  #set(state: FilesState): void {
    this.#state = state;
    for (const listener of this.#listeners) listener();
  }
}
