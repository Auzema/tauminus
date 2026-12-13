// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";

import {
  type ChangeSpec,
  type ConflictChoiceSpec,
  type DirectoryWork,
  type DroppedFiles,
  type EntryView,
  type Listing,
  type SftpHandle,
  type SftpCopySpec,
  type TransferView,
  type TransferRecoveryView,
  type TransferReceipt,
  commands,
} from "./bindings.ts";
import { type PromptHandler, SessionCommandError, promptChannel } from "./sessions.ts";

export type { ChangeSpec, DroppedFiles, EntryView, Listing, TransferRecoveryView, TransferView };

/** A finished transfer the view handled, as the revision of it that was applied. */
export interface TransferAck {
  readonly id: number;
  readonly revision: number;
}

/** Files on saved hosts and on this machine, and the transfers between them. */
export interface FilesClient {
  /** Stop waiting for one native approval in this document, even after reopening SFTP. */
  approvalWait?:
    | {
        getSnapshot: () => (() => void) | undefined;
        subscribe: (listener: () => void) => () => void;
      }
    | undefined;
  /** Returns the command client for one approved transfer group. */
  forPlan?(id: number): FilesClient;
  claimPlan?(id: number): Promise<void>;
  authorize?(
    session: number | null,
    paths: string[],
    access: "read" | "write",
    plan: number | null,
  ): Promise<number>;
  uploadForAgent?(project: string, host: string | null): Promise<[number, string] | null>;
  open(host: string, onPrompt: PromptHandler, onClosed?: () => void): Promise<SftpHandle>;
  close(id: number): Promise<void>;
  list(id: number, path: string): Promise<Listing>;
  change(id: number, change: ChangeSpec): Promise<void | number | { id: number; workPath: string }>;
  localList(path: string): Promise<Listing>;
  localEntry(path: string): Promise<EntryView>;
  existingEntries(
    session: number | null,
    folder: string,
    names: string[],
    fingerprint?: boolean,
  ): Promise<EntryView[]>;
  localHome(): Promise<string>;
  localChange(change: ChangeSpec): Promise<void | number | { id: number; workPath: string }>;
  /** Seal using the children already recorded by the native queue. */
  sealDirectory?(id: number): Promise<void>;
  pick(folder: boolean): Promise<string[]>;
  localCopy(path: string, into: string): Promise<number>;
  download(id: number, remote: string, into: string, overwrite: boolean): Promise<number>;
  upload(id: number, local: string, into: string, overwrite: boolean): Promise<number>;
  /**
   * Queues a copy of `path` on the host of session `from` into `into` on
   * the host of session `to`. The bytes stream through this machine and
   * touch no file on it.
   */
  copy(from: number, path: string, to: number, into: string, overwrite: boolean): Promise<number>;
  copyFile(spec: SftpCopySpec): Promise<number>;
  resolve(
    transfer: number,
    revision: number,
    choice: ConflictChoiceSpec,
    onPrompt: PromptHandler,
  ): Promise<void>;
  transferRecovery(): Promise<TransferRecoveryView[]>;
  transfers(): Promise<TransferView[]>;
  /** Stops a transfer for good and removes its part files; false once it ended. */
  cancel(transfer: number): Promise<boolean>;
  /** Cancels every member. A lost reply can leave the exact changed count unknown. */
  cancelGroup(transfers: readonly number[]): Promise<number | undefined>;
  /** Abandon a partial plan within its total cleanup deadline. */
  cancelIncompleteGroup?(transfers: readonly number[]): Promise<number | undefined>;
  /** Keeps the part file and frees the slot, or holds a waiting transfer back. */
  pause(transfer: number): Promise<void>;
  /** Puts a paused transfer back in the queue at its old place. */
  resume(transfer: number, onPrompt: PromptHandler): Promise<void>;
  /** Queues a failed transfer again; it resumes or starts over as the plan says. */
  retry(transfer: number, onPrompt: PromptHandler): Promise<void>;
  /** Removes the finished rows from the list. No file is touched. */
  clearHistory(): Promise<number>;
  /**
   * Says the view handled the outcome of these finished transfers, each as
   * the revision of it that the view applied, so the history setting may drop
   * them. Until then a finished row stays listed: a view that closes before
   * it handles a read leaves the outcome for the next one. A row still being
   * cleaned, one that changed since the revision, and an unknown or
   * unfinished id are ignored.
   */
  ackTransfers(acks: readonly TransferAck[]): Promise<void>;
  /** Calls `onDrop` with each later drop of files on the window. */
  onDrop(onDrop: (files: DroppedFiles) => void): Promise<void>;
}

declare global {
  interface Window {
    __TAUMINUS_TRANSFER_APPROVAL__?: FilesClient["approvalWait"];
  }
}

type Result<T> = Promise<
  | { status: "ok"; data: T }
  | { status: "error"; error: { code: SessionCommandError["code"]; message: string } }
>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export interface TransferLocationRequest {
  session: number | null;
  paths: string[];
  access: "read" | "write";
}

// The native receiver admits 64 live plans. Count releases awaiting a reply
// too, so a long outage cannot leave an unbounded list of issued IDs here.
const maxTransferPlans = 64;
let heldTransferPlans = 0;

async function releasePlan(
  authorize: NonNullable<FilesClient["authorize"]>,
  plan: number,
  delay = 1000,
): Promise<void> {
  try {
    if ((await authorize(null, [], "read", plan)) === plan) {
      heldTransferPlans--;
      return;
    }
  } catch {
    // A release is idempotent even if the native handler already retired it.
  }
  // Keep only this grant and its release port. Leaving the page retires all
  // native grants and discards the document's timers.
  setTimeout(() => void releasePlan(authorize, plan, Math.min(delay * 2, 30_000)), delay);
}

async function withPlan<T>(
  authorize: NonNullable<FilesClient["authorize"]>,
  requests: TransferLocationRequest[],
  action: (plan: number) => Promise<T>,
  claim?: (plan: number) => Promise<void>,
): Promise<T> {
  if (heldTransferPlans >= maxTransferPlans) {
    throw new SessionCommandError({
      code: "limit_reached",
      message: "Too many active transfer selections",
    });
  }
  heldTransferPlans++;
  let plan: number | null = null;
  try {
    for (const { session, paths, access } of requests) {
      const first = plan === null;
      // oxlint-disable-next-line no-await-in-loop -- extend the same native selection in order.
      plan = await authorize(session, paths, access, plan);
      // oxlint-disable-next-line no-await-in-loop -- record delivery before another prompt or file operation.
      if (first && claim) await claim(plan);
    }
    if (plan === null) throw new Error("Choose a transfer location first.");
    return await action(plan);
  } finally {
    if (plan === null) heldTransferPlans--;
    else void releasePlan(authorize, plan);
  }
}

/** The scoped client carries this plan through each probe, enqueue and stage. */
export async function withFileAccess<T>(
  client: FilesClient,
  requests: TransferLocationRequest[],
  action: (selected: FilesClient) => Promise<T>,
): Promise<T> {
  if (!client.authorize || !requests.length) return action(client);
  return withPlan(
    client.authorize.bind(client),
    requests,
    (plan) => action(client.forPlan?.(plan) ?? client),
    client.claimPlan?.bind(client),
  );
}

function parentOf(path: string, local: boolean) {
  const windows = local && /^(?:[a-z]:[\\/]|\\\\)/iu.test(path);
  const index = Math.max(path.lastIndexOf("/"), windows ? path.lastIndexOf("\\") : -1);
  const parent = path.slice(0, index);
  return index === 0 || (windows && /(?:^|\\)[a-z]:$/iu.test(parent))
    ? path.slice(0, index + 1)
    : parent;
}

function changeLocations(session: number | null, change: ChangeSpec): TransferLocationRequest[] {
  if (change.kind === "sealDirectory" || change.kind === "transferMkdir") return [];
  const paths = change.kind === "rename" ? [change.from, change.to] : [change.path];
  return [
    {
      session,
      paths: [...new Set(paths.map((path) => parentOf(path, session === null)))],
      access: "write",
    },
  ];
}

const authorize: NonNullable<FilesClient["authorize"]> = (session, paths, access, plan) =>
  unwrap(commands.transferAuthorize(session, paths, access, plan));

let nextEnqueue = 0;

type CompletedTransfer = Exclude<TransferReceipt, { kind: "failed" }>;

async function transferOperation<T>(
  plan: number,
  submit: (operation: number) => Result<T>,
  recover: (receipt: CompletedTransfer) => T,
): Promise<T> {
  if (nextEnqueue === 0xffff_ffff) {
    throw new SessionCommandError({
      code: "limit_reached",
      message: "Transfer operation IDs exhausted",
    });
  }
  const operation = ++nextEnqueue;
  try {
    return await unwrap(submit(operation));
  } catch (failure) {
    if (!(failure instanceof SessionCommandError) || failure.code !== "unconfirmed") throw failure;
    // Only look up this submission. Concurrent transfers can have identical paths.
    for (const delay of [0, 250, 1000]) {
      // oxlint-disable-next-line no-await-in-loop -- give the original native command time to complete.
      if (delay) await new Promise<void>((done) => setTimeout(done, delay));
      let receipt: TransferReceipt | null;
      try {
        // oxlint-disable-next-line no-await-in-loop -- poll the receipt without resubmitting the action.
        receipt = await unwrap(commands.transferReceipt(plan, operation, false));
      } catch {
        // An error of the lookup says nothing about the original submission.
        continue;
      }
      if (receipt?.kind === "failed") throw new SessionCommandError(receipt.error);
      if (receipt) return recover(receipt);
    }
    throw new SessionCommandError({
      code: "unconfirmed",
      message: "Transfer submission could not be confirmed. Check the transfer queue.",
    });
  } finally {
    // A missing acknowledgement can leave only bounded metadata until this plan retires.
    void commands.transferReceipt(plan, operation, true).catch(() => {});
  }
}

function enqueue(plan: number, submit: (operation: number) => Result<number>): Promise<number> {
  return transferOperation(plan, submit, (receipt) => {
    if (receipt.kind !== "file") throw new Error("Invalid file transfer receipt.");
    return receipt.id;
  });
}

async function changeFiles(
  plan: number,
  change: ChangeSpec,
  submit: (operation: number | null) => Result<DirectoryWork | null>,
): Promise<DirectoryWork | undefined> {
  if (change.kind !== "transferMkdir" && change.kind !== "sealDirectory")
    return (await unwrap(submit(null))) ?? undefined;
  const result = await transferOperation(plan, submit, (receipt) => {
    if (change.kind === "transferMkdir" && receipt.kind === "directory") return receipt.work;
    if (change.kind === "sealDirectory" && receipt.kind === "sealed") return null;
    throw new Error("Invalid folder transfer receipt.");
  });
  return result ?? undefined;
}

function transferLocations(
  from: number | null,
  source: string,
  to: number | null,
  dest: string,
): TransferLocationRequest[] {
  return [
    { session: from, paths: [source], access: "read" },
    { session: to, paths: [dest], access: "write" },
  ];
}

// Files::cancel_many accepts up to twice the native live queue limit per call.
const cancelBatchSize = 2_000;

async function cancelGroup(
  transfers: readonly number[],
  cleanup = false,
): Promise<number | undefined> {
  if (!transfers.length) return 0;
  const failure = new SessionCommandError({
    code: "unconfirmed",
    message: "The transfer queue did not confirm group cancellation.",
  });
  // A partial copy must still release its plan after the original five-second cleanup window.
  const timeout = 5_000;
  const deadline = cleanup ? performance.now() + timeout : undefined;
  async function submit(batch: number[]) {
    const remaining = deadline === undefined ? timeout : deadline - performance.now();
    if (remaining <= 0) throw failure;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([
        commands.transferCancelGroup(batch).catch(() => undefined),
        new Promise<undefined>((resolve) => {
          timer = setTimeout(() => resolve(undefined), remaining);
        }),
      ]);
    } finally {
      clearTimeout(timer);
    }
  }
  let count = 0;
  const retry: number[][] = [];
  const ids = transfers.length > cancelBatchSize ? [...new Set(transfers)] : transfers;
  for (let start = 0; start < ids.length; start += cancelBatchSize) {
    const batch = ids.slice(start, start + cancelBatchSize);
    // oxlint-disable-next-line no-await-in-loop -- retain parent-before-child ordering.
    const changed = await submit(batch);
    if (changed === undefined) retry.push(batch);
    else count += changed;
  }
  // Only replay batches without a reply. Native cancellation is idempotent, but its
  // second count cannot recover how many rows changed on the first delivery.
  let unconfirmed = false;
  for (const batch of retry) {
    // oxlint-disable-next-line no-await-in-loop -- confirm each missing batch within the same deadline.
    if ((await submit(batch)) === undefined) unconfirmed = true;
  }
  if (unconfirmed) throw failure;
  return retry.length ? undefined : count;
}

// Native operation zero acknowledges the first approval. The plan ID is already
// recorded by withPlan, so even an ambiguous acknowledgement can release it.
async function claimPlan(plan: number) {
  await unwrap(commands.transferReceipt(plan, 0, true));
}

function filesClient(plan?: number): FilesClient {
  function selected<T>(requests: TransferLocationRequest[], action: (id: number) => Promise<T>) {
    return plan === undefined ? withPlan(authorize, requests, action, claimPlan) : action(plan);
  }
  function localChange(change: ChangeSpec) {
    return selected(changeLocations(null, change), (p) =>
      changeFiles(p, change, (operation) => commands.localChange(change, p, operation)),
    );
  }
  async function sealDirectory(id: number) {
    await localChange({ kind: "sealDirectory", id, children: [] });
  }
  const { __TAUMINUS_TRANSFER_APPROVAL__: approvalWait } =
    typeof window === "undefined" ? {} : window;
  return {
    approvalWait,
    authorize,
    forPlan: filesClient,
    claimPlan,
    uploadForAgent: (project, host) => unwrap(commands.agentUploadFile(project, host)),
    open: (host, onPrompt, onClosed) => {
      const prompts = promptChannel(onPrompt);
      const closed = new Channel<null>(() => onClosed?.());
      return unwrap(commands.sftpOpen(host, prompts, closed));
    },
    close: (id) => commands.sftpClose(id).then(() => {}),
    list: (id, path) => unwrap(commands.sftpList(id, path)),
    change: (id, change) =>
      selected(changeLocations(id, change), (p) =>
        changeFiles(p, change, (operation) => commands.sftpChange(id, change, p, operation)),
      ),
    localList: (path) => unwrap(commands.localList(path)),
    localEntry: (path) => unwrap(commands.localEntry(path)),
    existingEntries: (session, folder, names, fingerprint = false) =>
      selected([{ session, paths: [folder], access: "write" }], (p) =>
        unwrap(commands.transferExistingEntries(session, folder, names, fingerprint, p)),
      ),
    localHome: () => unwrap(commands.localHome()),
    localChange: (change) =>
      change.kind === "sealDirectory" ? sealDirectory(change.id) : localChange(change),
    sealDirectory,
    pick: (folder) => unwrap(commands.transferPick(folder)),
    localCopy: (path, into) =>
      selected(transferLocations(null, path, null, into), (p) =>
        enqueue(p, (operation) => commands.transferLocal(path, into, p, operation)),
      ),
    download: (id, remote, into, overwrite) =>
      selected(transferLocations(id, remote, null, into), (p) =>
        enqueue(p, (operation) =>
          commands.transferDownload(id, remote, into, overwrite, p, operation),
        ),
      ),
    upload: (id, local, into, overwrite) =>
      selected(transferLocations(null, local, id, into), (p) =>
        enqueue(p, (operation) =>
          commands.transferUpload(id, local, into, overwrite, p, operation),
        ),
      ),
    copy: (from, path, to, into, overwrite) =>
      selected(transferLocations(from, path, to, into), (p) =>
        enqueue(p, (operation) =>
          commands.transferCopy(from, path, to, into, overwrite, p, operation),
        ),
      ),
    copyFile: (spec) =>
      selected(transferLocations(spec.from, spec.path, spec.to, spec.into), (p) =>
        enqueue(p, (operation) => commands.transferSftpFile(spec, p, operation)),
      ),
    resolve: (id, revision, choice, onPrompt) =>
      unwrap(commands.transferResolve(id, revision, choice, promptChannel(onPrompt))).then(
        () => {},
      ),
    transferRecovery: () => unwrap(commands.transferRecovery()),
    transfers: () => commands.transfersStatus(),
    cancel: (transfer) => commands.transferCancel(transfer),
    cancelGroup,
    cancelIncompleteGroup: (ids) => cancelGroup(ids, true),
    pause: (transfer) => unwrap(commands.transferPause(transfer)).then(() => {}),
    resume: (transfer, onPrompt) =>
      unwrap(commands.transferResume(transfer, promptChannel(onPrompt))).then(() => {}),
    retry: (transfer, onPrompt) =>
      unwrap(commands.transferRetry(transfer, promptChannel(onPrompt))).then(() => {}),
    clearHistory: () => commands.transfersClearHistory(),
    ackTransfers: (acks) => commands.transfersAck(acks.map((a) => ({ ...a }))),
    onDrop: (onDrop) => {
      const drops = new Channel<DroppedFiles>();
      drops.onmessage = onDrop;
      return commands.fileDrops(drops).then(() => {});
    },
  };
}

export const tauriFiles = filesClient();
