// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Full command outputs in memory for end-to-end tests. The fake shell
// numbers its marked commands as the backend does and reports each one's
// output as it ends; a watched pane's are kept until the history claims
// them. Reading needs the shared fake vault open, as the real one does.

import type { CommandOutputsClient, FullOutputSpec } from "./command-outputs.ts";
import { fakeCommandEnds } from "./fake.ts";
import { sharedFakeVault } from "./fake-vault.ts";
import { SessionCommandError } from "./sessions.ts";

interface Finished {
  ordinal: number;
  exit: number | null;
  output: string;
}

const encoder = new TextEncoder();
/** Panes the view watches. */
const watched = new Set<string>();
/** Each watched pane's finished commands, not yet claimed. */
const finished = new Map<string, Finished[]>();
/** Kept outputs by id. */
const files = new Map<
  string,
  { output: string; cols: number; rows: number; exit: number | null }
>();
const sizes = new Map<string, { cols: number; rows: number }>();
let nextFile = 1;
/** What the text format leaves out: CSI and OSC sequences, and other escapes. */
// oxlint-disable-next-line no-control-regex -- the escapes start with ESC
const ESCAPES = /\u001b(?:\[[\d;?]*[ -/]*[@-~]|\][^\u0007]*\u0007|.)/gu;

/** Whether keeping is on now; the real backend watches panes again on a change. */
let keeping: () => boolean = () => false;
/**
 * Whether the vault had its recordings key: from its first unlock, after
 * which the real backend watches every pane again and keeps, locked or not.
 */
let keyed = false;
const hasKey = () => {
  keyed ||= sharedFakeVault().unlocked();
  return keyed;
};

fakeCommandEnds.ended = (session, ordinal, exit, output) => {
  if (!watched.has(session) || !keeping() || !hasKey()) return;
  const list = finished.get(session) ?? [];
  list.push({ ordinal, exit, output });
  finished.set(session, list.slice(-64));
};

/** What `history_record` does with a command's number: its output, once. */
export function fakeClaimOutput(
  session: string,
  ordinal: number,
  exit: number | null,
): FullOutputSpec | null {
  const list = finished.get(session) ?? [];
  const at = list.findIndex((item) => item.ordinal === ordinal);
  const item = list[at];
  if (!item) return null;
  list.splice(at, 1);
  if (!keeping()) return null;
  if (item.exit !== exit) {
    // The counts parted: the pane keeps no more, as the backend does.
    watched.delete(session);
    finished.delete(session);
    return null;
  }
  const id = nextFile.toString(16).padStart(32, "0");
  nextFile += 1;
  const size = sizes.get(session) ?? { cols: 80, rows: 24 };
  files.set(id, { output: item.output, ...size, exit: item.exit });
  return { id, bytes: encoder.encode(item.output).length, cut: false, kept: true };
}

/** The history kept no entry for the command: its output goes. */
export function fakeDiscardOutput(session: string, ordinal: number): void {
  const list = finished.get(session);
  const at = list?.findIndex((item) => item.ordinal === ordinal) ?? -1;
  if (list && at >= 0) list.splice(at, 1);
}

export function fakeOutputKept(id: string): boolean {
  return files.has(id);
}

/** Told when Delete all runs: the history stops naming outputs first, as the desktop's does. */
const unlinkers = new Set<() => void>();

export function onFakeOutputsUnlinked(unlink: () => void): void {
  unlinkers.add(unlink);
}

/** One record as the backend encodes it: tag, u32 LE length, payload. */
function recordOf(tag: number, payload: Uint8Array): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(5 + payload.length);
  out[0] = tag;
  new DataView(out.buffer).setUint32(1, payload.length, true);
  out.set(payload, 5);
  return out;
}

function records(file: { output: string; cols: number; rows: number; exit: number | null }) {
  const begin = new Uint8Array(13);
  const view = new DataView(begin.buffer);
  begin[0] = 1;
  view.setBigInt64(1, BigInt(Date.now()), true);
  view.setUint16(9, file.cols, true);
  view.setUint16(11, file.rows, true);
  const end = new Uint8Array(14);
  const tail = new DataView(end.buffer);
  tail.setBigInt64(0, BigInt(Date.now()), true);
  end[8] = file.exit === null ? 0 : 1;
  tail.setInt32(9, file.exit ?? 0, true);
  const parts = [recordOf(1, begin)];
  const bytes = encoder.encode(file.output);
  for (let at = 0; at < bytes.length; at += 64 * 1024)
    parts.push(recordOf(2, bytes.subarray(at, at + 64 * 1024)));
  parts.push(recordOf(5, end));
  return parts;
}

export function fakeCommandOutputs(enabled: () => boolean): CommandOutputsClient {
  keeping = enabled;
  return {
    async watch(session, size) {
      if (!enabled()) {
        watched.delete(session);
        return { on: false, why: "disabled" };
      }
      watched.add(session);
      // A later watch does not undo the size the pane had.
      if (!sizes.has(session)) sizes.set(session, size);
      if (!hasKey()) return { on: false, why: "noVault" };
      return { on: true, why: null };
    },
    async read(id, format, onChunk) {
      if (!sharedFakeVault().unlocked()) {
        throw new SessionCommandError({
          code: "vault_locked",
          message: "unlock the vault to read full output",
        });
      }
      const file = files.get(id);
      if (!file) throw new SessionCommandError({ code: "not_found", message: `no output ${id}` });
      if (format === "records") for (const part of records(file)) onChunk(part);
      else if (format === "raw") onChunk(encoder.encode(file.output));
      else onChunk(encoder.encode(file.output.replace(ESCAPES, "").replace(/\r\n?/gu, "\n")));
      return true;
    },
    async usage() {
      let bytes = 0;
      for (const file of files.values()) bytes += encoder.encode(file.output).length;
      return { files: files.size, bytes };
    },
    async clear() {
      for (const unlink of unlinkers) unlink();
      const count = files.size;
      files.clear();
      return count;
    },
  };
}
