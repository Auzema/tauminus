// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { notifyGitRefresh } from "./git-refresh.ts";
import { Channel, invoke } from "@tauri-apps/api/core";

import {
  type CommandError,
  type CreateKindSpec,
  type ErrorCode,
  type FsEntryView,
  type FsListingView,
  type FsRangeView,
  type FsReadView,
  type FsWriteView,
  type InspectorSaveView,
  type LineEndingSpec,
  type MetadataReasonSpec,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  CreateKindSpec,
  FsEntryView,
  FsListingView,
  FsWriteView,
  LineEndingSpec,
  MetadataReasonSpec,
};

export type FsReadResult =
  | (Extract<FsReadView, { kind: "text" | "image" | "pdf" }> & { readonly bytes: Uint8Array })
  | Extract<FsReadView, { kind: "readOnlyRange" }>
  | Extract<FsReadView, { kind: "metadataOnly" }>;

export interface FsRangeResult extends FsRangeView {
  readonly bytes: Uint8Array;
}

export interface FsWriteOptions {
  readonly encoding?: string;
  readonly bom?: boolean;
  readonly lineEnding?: LineEndingSpec;
  readonly replace?: boolean;
}

/** Project-scoped file operations over local FS or SFTP (issue #174). */
export interface ProjectFilesClient {
  list(projectId: string, path: string): Promise<FsListingView>;
  stat(projectId: string, path: string): Promise<FsEntryView>;
  read(projectId: string, path: string, encoding?: string): Promise<FsReadResult>;
  readRange(
    projectId: string,
    path: string,
    offset: number,
    length: number,
  ): Promise<FsRangeResult>;
  write(
    projectId: string,
    path: string,
    text: string,
    options?: FsWriteOptions,
  ): Promise<FsWriteView>;
  create(projectId: string, path: string, kind: CreateKindSpec): Promise<FsEntryView>;
  rename(projectId: string, from: string, to: string, replace: boolean): Promise<FsEntryView>;
  copy(projectId: string, from: string, to: string, replace: boolean): Promise<FsEntryView>;
}

function concatChunks(chunks: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const chunk of chunks) total += chunk.byteLength;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

const ERROR_CODES: ReadonlySet<string> = new Set<ErrorCode>([
  "invalid_argument",
  "not_found",
  "not_a_repository",
  "limit_reached",
  "launch_failed",
  "connect_failed",
  "host_key_changed",
  "host_key_revoked",
  "auth_failed",
  "secret_unavailable",
  "cancelled",
  "protocol_error",
  "store_failed",
  "vault_locked",
  "wrong_password",
  "unavailable",
  "unsupported",
  "not_allowed",
  "needs_review",
  "busy",
  "port_in_use",
  "bind_denied",
  "server_refused",
  "needs_confirmation",
  "unsupported_platform",
  "already_exists",
  "cannot_replace",
  "timed_out",
  "stale",
  "internal",
]);

function isErrorCode(value: string): value is ErrorCode {
  return ERROR_CODES.has(value);
}

function isCommandError(error: unknown): error is CommandError {
  if (typeof error !== "object" || error === null) return false;
  const code: unknown = Reflect.get(error, "code");
  const message: unknown = Reflect.get(error, "message");
  return typeof code === "string" && isErrorCode(code) && typeof message === "string";
}

export function asciiJsonHeader(value: unknown): string {
  // HTTP headers must be ASCII; escape non-ASCII characters as JSON `\uXXXX`
  // so Unicode file paths survive header transport and decode natively in serde_json.
  return JSON.stringify(value).replaceAll(/[^\x20-\x7E]/g, (ch) => {
    const code = ch.charCodeAt(0).toString(16).padStart(4, "0");
    return `\\u${code}`;
  });
}

const BYTE_COLLECTION_TIMEOUT_MS = 30_000;

export function createByteCollector(maxBytes: number): {
  channel: Channel<ArrayBuffer>;
  collect(expectedBytes: number | null): Promise<Uint8Array>;
  dispose(): void;
} {
  if (!Number.isSafeInteger(maxBytes) || maxBytes < 0) {
    throw new RangeError("Invalid project file byte limit");
  }
  const chunks: Uint8Array[] = [];
  let received = 0;
  let limit = maxBytes;
  let overrun = false;
  let onProgress: (() => void) | undefined;
  const channel = new Channel<ArrayBuffer>((buffer) => {
    if (buffer.byteLength === 0) return;
    if (buffer.byteLength > limit - received) {
      overrun = true;
      chunks.length = 0;
      channel.onmessage = () => {};
      onProgress?.();
      return;
    }
    chunks.push(new Uint8Array(buffer));
    received += buffer.byteLength;
    onProgress?.();
  });
  function dispose() {
    channel.onmessage = () => {};
    onProgress = undefined;
    chunks.length = 0;
  }

  return {
    channel,
    dispose,
    async collect(expectedBytes) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        if (
          expectedBytes === null ||
          !Number.isSafeInteger(expectedBytes) ||
          expectedBytes < 0 ||
          expectedBytes > maxBytes
        ) {
          throw new Error("Invalid project file byte count");
        }
        limit = expectedBytes;
        if (!overrun && received < expectedBytes) {
          await new Promise<void>((resolve, reject) => {
            function armTimeout() {
              clearTimeout(timer);
              timer = setTimeout(
                () => reject(new Error("Project file byte channel timed out")),
                BYTE_COLLECTION_TIMEOUT_MS,
              );
            }
            onProgress = () => {
              if (overrun) {
                reject(new Error("Project file byte channel overrun"));
              } else if (received === expectedBytes) {
                resolve();
              } else {
                armTimeout();
              }
            };
            armTimeout();
          });
        }
        if (overrun || received > expectedBytes) {
          throw new Error("Project file byte channel overrun");
        }
        return concatChunks(chunks);
      } finally {
        clearTimeout(timer);
        dispose();
      }
    },
  };
}

const textEncoder = new TextEncoder();

/** Inspector sends UTF-8 text in the body and the selected file's scope in the header. */
export async function writeInspectorFile(
  meta: { projectId: string } & Record<string, unknown>,
  text: string,
): Promise<InspectorSaveView> {
  try {
    const written = await invoke<InspectorSaveView>("inspector_write", textEncoder.encode(text), {
      headers: { "x-tauminus-fs-write": asciiJsonHeader(meta) },
    });
    notifyGitRefresh(meta.projectId, "editorSaved");
    return written;
  } catch (error) {
    if (isCommandError(error)) {
      throw new SessionCommandError(error);
    }
    throw error;
  }
}
