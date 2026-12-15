// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel, invoke } from "@tauri-apps/api/core";

import {
  type ActiveRecording,
  type BookmarkSpec,
  type GridSize,
  type RecordingDeleteResult,
  type RecordingDeleteScope,
  type RecordingView,
  commands,
} from "./bindings.ts";
import { isCommandError } from "./command-error.ts";
import { SessionCommandError } from "./sessions.ts";

export type { BookmarkSpec, RecordingView };

/**
 * Session recordings. Recording works with the vault locked once its key
 * exists; playing back, bookmarks, and checkpoints need it open
 * (`vault_locked`).
 */
export interface RecordingsClient {
  /** `initial` is the screen now, serialized, so playback starts from it. */
  start(
    session: number,
    size: GridSize,
    title: string,
    host: string | null,
    initial: string | null,
    project?: string | null,
    sessionKey?: string | null,
  ): Promise<RecordingView>;
  stop(session: number): Promise<RecordingView | null>;
  active(): Promise<ActiveRecording[]>;
  list(): Promise<RecordingView[]>;
  importCast(): Promise<RecordingView | null>;
  /** The asciicast text, piece by piece; `true` when it ended cleanly. */
  read(id: string, onChunk: (bytes: Uint8Array) => void): Promise<boolean>;
  /** The checkpoints the player saved last, or `null`. */
  checkpoints(id: string): Promise<string | null>;
  saveCheckpoints(id: string, checkpoints: string): Promise<void>;
  bookmarks(id: string): Promise<BookmarkSpec[]>;
  saveBookmarks(id: string, bookmarks: BookmarkSpec[]): Promise<void>;
  remove(id: string): Promise<void>;
  removeScope(scope: RecordingDeleteScope): Promise<RecordingDeleteResult>;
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

const decoder = new TextDecoder();

declare global {
  interface Window {
    __TAURI_INTERNALS__: { unregisterCallback(id: number): void };
  }
}

/** A command may return before the WebView fetches its queued binary messages. */
export async function receiveRecording<T>(
  request: (channel: Channel<ArrayBuffer>) => Promise<T>,
  receive: (buffer: ArrayBuffer) => boolean,
  expectsData: (reply: T) => boolean,
): Promise<T> {
  const channel = new Channel<ArrayBuffer>();
  let resetDeadline: (() => void) | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const delivered = new Promise<void>((resolve) => {
    channel.onmessage = (buffer) => {
      if (receive(buffer)) resolve();
      else resetDeadline?.();
    };
  });
  try {
    const reply = await request(channel);
    if (expectsData(reply)) {
      const deadline = new Promise<never>((_, reject) => {
        resetDeadline = () => {
          clearTimeout(timer);
          timer = setTimeout(() => reject(new Error("Recording channel timed out")), 30_000);
        };
        resetDeadline();
      });
      await Promise.race([delivered, deadline]);
    }
    return reply;
  } catch (error) {
    // Tauri normally unregisters an ordered channel on end. A lost message
    // leaves end waiting behind its index, so release the callback ourselves.
    const { __TAURI_INTERNALS__: runtime } = window;
    runtime.unregisterCallback(channel.id);
    throw error;
  } finally {
    clearTimeout(timer);
    channel.onmessage = () => {};
  }
}

export const tauriRecordings: RecordingsClient = {
  start: (session, size, title, host, initial, project, sessionKey) =>
    unwrap(
      commands.recordingStart(
        session,
        size,
        title,
        host,
        initial,
        project ?? null,
        sessionKey ?? null,
      ),
    ),
  stop: async (session) => commands.recordingStop(session),
  active: async () => commands.recordingsActive(),
  list: () => unwrap(commands.recordingsList()),
  importCast: () => unwrap(commands.recordingImport()),
  read: async (id, onChunk) => {
    const done = await receiveRecording(
      (channel) => unwrap(commands.recordingRead(id, channel)),
      (buffer) => {
        // The zero-length message follows every cast chunk on this channel.
        if (buffer.byteLength === 0) return true;
        onChunk(new Uint8Array(buffer));
        return false;
      },
      () => true,
    );
    return done.complete;
  },
  checkpoints: async (id) => {
    let text: string | null = null;
    await receiveRecording(
      (channel) => unwrap(commands.recordingCheckpoints(id, channel)),
      (buffer) => {
        text = decoder.decode(buffer);
        return true;
      },
      (sent) => sent,
    );
    return text;
  },
  saveCheckpoints: async (id, checkpoints) => {
    try {
      // The transport reserves capacity before encoding and preserves save order.
      await invoke<void>("recording_save_checkpoints", { id, checkpoints });
    } catch (error) {
      if (isCommandError(error)) throw new SessionCommandError(error);
      throw error;
    }
  },
  bookmarks: (id) => unwrap(commands.recordingBookmarks(id)),
  saveBookmarks: async (id, bookmarks) => {
    await unwrap(commands.recordingSaveBookmarks(id, bookmarks));
  },
  remove: async (id) => {
    await unwrap(commands.recordingDelete(id));
  },
  removeScope: (scope) => unwrap(commands.recordingsDeleteScope(scope)),
};
