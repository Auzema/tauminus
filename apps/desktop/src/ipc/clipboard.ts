// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ClipboardAccessSpec,
  type ClipboardHostAllowView,
  type Osc52ReadOutcomeSpec,
  type Osc52WriteOutcomeSpec,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

/** Text on the OS clipboard. */
export type TextClipboard = Pick<Clipboard, "readText" | "writeText">;

export type ClipboardAccess = ClipboardAccessSpec;
export type Osc52WriteOutcome = Osc52WriteOutcomeSpec;
export type Osc52ReadOutcome = Osc52ReadOutcomeSpec;
export type ClipboardHostAllow = ClipboardHostAllowView;

/** Backend-enforced OSC 52 clipboard policy gate (spec 8-R5). */
export interface ClipboardGateClient {
  osc52Write(sessionId: number, payload: string): Promise<Osc52WriteOutcome>;
  osc52Read(sessionId: number): Promise<Osc52ReadOutcome>;
  allowSession(sessionId: number, access: ClipboardAccess): Promise<void>;
  allowHost(sessionId: number, access: ClipboardAccess): Promise<ClipboardHostAllow>;
}

/**
 * The OS clipboard through the backend. WebKitGTK refuses
 * `navigator.clipboard` reads, so paste reached no terminal on Linux.
 */
export const tauriClipboard: TextClipboard = {
  async readText() {
    const result = await commands.clipboardReadText();
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
  async writeText(text) {
    const result = await commands.clipboardWriteText(text);
    if (result.status === "error") throw new SessionCommandError(result.error);
  },
};

/** OSC 52 clipboard policy commands routed through the Tauri backend. */
export const tauriClipboardGate: ClipboardGateClient = {
  async osc52Write(sessionId, payload) {
    const result = await commands.clipboardOsc52Write(sessionId, payload);
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
  async osc52Read(sessionId) {
    const result = await commands.clipboardOsc52Read(sessionId);
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
  async allowSession(sessionId, access) {
    const result = await commands.clipboardAllowSession(sessionId, access);
    if (result.status === "error") throw new SessionCommandError(result.error);
  },
  async allowHost(sessionId, access) {
    const result = await commands.clipboardAllowHost(sessionId, access);
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
};
