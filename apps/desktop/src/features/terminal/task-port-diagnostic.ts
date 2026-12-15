// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { IBuffer, IMarker } from "@xterm/xterm";

export interface TaskPortChecker {
  readonly branch: string;
  readonly identity: string;
  verify(port: number): Promise<boolean>;
}

/**
 * Node's listen error and Go's net.Listen error both name the failed bind endpoint.
 * With no host, Node listens on `::` and prints `:::PORT`; Go prints `:PORT`, or
 * `[::]:PORT` when given that address.
 */
export function diagnosticPort(line: string): number | undefined {
  const node =
    /^Error: listen EADDRINUSE: address already in use (?:127\.0\.0\.1|0\.0\.0\.0|::):([1-9]\d{0,4})$/u;
  const go =
    /^listen tcp (?:127\.0\.0\.1|0\.0\.0\.0|\[::\])?:([1-9]\d{0,4}): bind: address already in use$/u;
  const digits = node.exec(line)?.[1] ?? go.exec(line)?.[1];
  const port = Number(digits);
  return port <= 65535 ? port : undefined;
}

const MAX_DIAGNOSTIC_LENGTH = 512;

// Docker may wrap its diagnostic across rows. Never include the container name or ID in the notice.
const CONTAINER_NAME_CONFLICT =
  /^(?:docker: )?Error response from daemon: Conflict\. The container name "\/[\w.-]+" is already in use by container "[0-9a-f]{64}"\. You have to remove \(or rename\) that container to be able to reuse that name\.$/u;

/** Only the command's output following its C mark, bounded independently of scrollback size. */
function failedResource(
  buffer: IBuffer,
  start: IMarker,
): number | "database" | "container" | undefined {
  if (start.isDisposed || start.line < 0 || buffer.type !== "normal") return undefined;
  const end = buffer.baseY + buffer.cursorY;
  const first = Math.max(start.line, end - 32);
  let line = "";
  for (let i = first; i <= end; i++) {
    const row = buffer.getLine(i);
    if (!row) return undefined;
    // A wrapped continuation at the window boundary cannot be the start of a diagnostic.
    if (i === first && row.isWrapped) line = " ";
    const wraps = buffer.getLine(i + 1)?.isWrapped;
    if (line.length < MAX_DIAGNOSTIC_LENGTH)
      line += row.translateToString(
        !wraps,
        0,
        Math.min(row.length, MAX_DIAGNOSTIC_LENGTH - line.length),
      );
    if (!wraps) {
      if (line.length < MAX_DIAGNOSTIC_LENGTH) {
        const port = diagnosticPort(line);
        if (port) return port;
        if (
          line === "Error in 2nd command line argument: database is locked" ||
          /^(?:Runtime error(?: near line \d+)?|Error: stepping): database is locked \(5\)$/u.test(
            line,
          )
        )
          return "database";
        if (CONTAINER_NAME_CONFLICT.test(line)) return "container";
      }
      line = "";
    }
  }
  return undefined;
}

/** Per-pane evidence. No command or output text is retained after the synchronous screen read. */
export class TaskPortDiagnostics {
  #command: { start: IMarker; checker: TaskPortChecker } | undefined;
  #revision = 0;
  #identity: string | undefined;
  #folder: string | undefined;
  #notice: string | undefined;

  readonly #changed: () => void;
  constructor(changed: () => void) {
    this.#changed = changed;
  }

  getNotice = () => this.#notice;

  start(
    folder: string | undefined,
    checker: TaskPortChecker | undefined,
    mark: () => IMarker | undefined,
  ) {
    this.#revision++;
    this.#command?.start.dispose();
    this.#command = undefined;
    this.#folder = folder;
    if (this.#identity !== checker?.identity) this.#publish(undefined);
    this.#identity = checker?.identity;
    const start = checker && mark();
    if (checker && start) this.#command = { start, checker };
  }

  end(data: string, buffer: IBuffer) {
    const command = this.#command;
    this.#command = undefined;
    if (!command) return;
    const failed = /^D;[1-9]\d{0,2}(?:;|$)/u.test(data);
    const resource = failed && failedResource(buffer, command.start);
    command.start.dispose();
    if (!resource) return;
    if (resource === "database" || resource === "container") {
      const diagnostic =
        resource === "database" ? "a SQLite database lock" : "a container name already in use";
      this.#publish(`Output in ${command.checker.branch} reported ${diagnostic}.`);
      return;
    }
    const port = resource;
    const revision = this.#revision;
    void command.checker
      .verify(port)
      .then((busy) => {
        if (this.#revision === revision)
          this.#publish(
            busy
              ? `Output in ${command.checker.branch} mentioned a bind error. A local check found 127.0.0.1:${port} in use.`
              : undefined,
          );
      })
      .catch(() => {});
  }

  prompt(folder: string | undefined) {
    if (this.#folder && this.#folder !== folder) this.reset();
  }

  reset() {
    this.#revision++;
    this.#command?.start.dispose();
    this.#command = undefined;
    this.#identity = undefined;
    this.#folder = undefined;
    this.#publish(undefined);
  }

  #publish(notice: string | undefined) {
    if (this.#notice === notice) return;
    this.#notice = notice;
    this.#changed();
  }
}
