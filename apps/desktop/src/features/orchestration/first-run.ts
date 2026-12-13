// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { guideKey } from "./plan.ts";

/** Only show the welcome flow automatically on a fresh Studio profile. */
export function shouldWelcome(storage: Pick<Storage, "getItem"> | undefined): boolean {
  if (!storage) return false;
  try {
    return storage.getItem(guideKey) === null;
  } catch {
    return false;
  }
}

export function finishWelcome(storage: Pick<Storage, "setItem"> | undefined) {
  try {
    storage?.setItem(guideKey, "seen");
  } catch {
    // The window stays usable if WebView storage is disabled.
  }
}
