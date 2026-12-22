// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { MigrationNoticeClient } from "./migration-notice.ts";

/** The migration notice a test sets: shown once, then dismissed. */
let notice: { text: string; identity: string; generation: string } | null = null;
export const fakeMigrationNoticeControls = {
  /** Stores a notice, as a report the backend wrote: `identity` names what it describes. */
  set(text: string | null, identity = text ?? "") {
    const generation = String(Number(notice?.generation ?? 0) + 1);
    notice = text === null ? null : { text, identity, generation };
    fakeMigrationNoticeControls.calls.length = 0;
  },
  calls: [] as string[],
};

export const fakeMigrationNotice: MigrationNoticeClient = {
  async get() {
    fakeMigrationNoticeControls.calls.push("get");
    return notice ? { ...notice } : null;
  },
  // Only the notice that was shown: a compare on its identity and generation.
  async dismiss(shown) {
    fakeMigrationNoticeControls.calls.push("dismiss");
    if (notice?.identity === shown.identity && notice.generation === shown.generation) {
      notice = null;
    }
  },
};
