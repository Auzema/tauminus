// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type RefObject, useLayoutEffect } from "react";

export type DialogBackRef = RefObject<(() => void) | null>;

/** The visible item supplies the Back action to its dialog's compact header. */
export function useDialogBack(ref: DialogBackRef | undefined, action: (() => void) | undefined) {
  useLayoutEffect(() => {
    if (!ref) return undefined;
    ref.current = action ?? null;
    return () => {
      ref.current = null;
    };
  }, [ref, action]);
}
