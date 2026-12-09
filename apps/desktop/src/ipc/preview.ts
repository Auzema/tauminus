// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";

import {
  type PreviewAvailability,
  type PreviewBounds,
  type PreviewEventSpec,
  type PreviewFailureClass,
  type PreviewOpenedSpec,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { PreviewBounds, PreviewEventSpec, PreviewFailureClass, PreviewOpenedSpec };

/** What the tab passes to open a preview. */
export interface PreviewOpenInput {
  /** The project the tab belongs to. */
  project: string;
  /** The saved rule of that project to preview. It must be Active and local. */
  rule: string;
  /** Where to draw the view, in logical pixels of the main window. */
  bounds: PreviewBounds;
  /** The user confirmed the dialog of a prod host. */
  confirmProd: boolean;
  /** Allow writes was set for this view, which a prod host needs typed. */
  allowWrites: boolean;
}

/**
 * The isolated preview: a child view the backend creates and positions. The
 * tab never passes a URL or a host, only a project, a rule and where to
 * draw. The backend resolves the rest, and the view loads the rule's own
 * forward on `127.0.0.1` and nothing else.
 */
export interface PreviewClient {
  /**
   * Whether the preview works on this platform. It is off until the
   * platform's engine checks were run (ADR 0046), and `reason` says so for
   * the tab to show. `open` then fails with `unsupported_platform`.
   */
  availability(): Promise<PreviewAvailability>;
  /**
   * Opens the view and returns its id and origin. The id names this open only, is opaque, and is never the id of a later open: every other call presents it, and a stale one fails with `not_found`. Fails with `not_allowed`
   * and the text "Tunnel not running" when the rule is not Active,
   * `needs_confirmation` for a prod host before `confirmProd`,
   * `limit_reached` past 8 views or a second view of the project, and
   * `unsupported` for a rule that is not local. `onEvent` hears blocked
   * navigations and failed loads, by class.
   */
  open(
    input: PreviewOpenInput,
    onEvent: (event: PreviewEventSpec) => void,
  ): Promise<PreviewOpenedSpec>;
  /**
   * Loads a path of the preview, or an address whose origin is the
   * preview's or the rule's destination. Another address fails with
   * `invalid_argument` and "outside this preview", and is reported as
   * blocked.
   */
  navigate(id: string, address: string): Promise<void>;
  reload(id: string): Promise<void>;
  /** Bounded JSON from a trusted click in the preview, or null on cancellation. */
  pickElement(id: string): Promise<string | null>;
  /** Moves the view with its tab. The backend clamps it to the window. */
  place(id: string, bounds: PreviewBounds): Promise<void>;
  /**
   * Closes the view and its listener. The tunnel keeps running. False when
   * no such view was open.
   */
  close(id: string): Promise<boolean>;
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

export const tauriPreview: PreviewClient = {
  availability: () => commands.previewAvailable(),
  open: (input, onEvent) => {
    const channel = new Channel<PreviewEventSpec>();
    channel.onmessage = onEvent;
    return unwrap(
      commands.previewOpen(
        input.project,
        input.rule,
        input.bounds,
        input.confirmProd,
        input.allowWrites,
        channel,
      ),
    );
  },
  navigate: async (id, address) => {
    await unwrap(commands.previewNavigate(id, address));
  },
  reload: async (id) => {
    await unwrap(commands.previewReload(id));
  },
  place: async (id, bounds) => {
    await unwrap(commands.previewPlace(id, bounds));
  },
  pickElement: (id) => unwrap(commands.previewPickElement(id)),
  close: (id) => unwrap(commands.previewClose(id)),
};
