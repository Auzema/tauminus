// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { RESTORED_NOTE_MS, RestoredShellNote } from "./TerminalView.tsx";

describe("RestoredShellNote", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("says once that a new shell runs, then leaves no standing line", async () => {
    vi.useFakeTimers();
    const view = await render(<RestoredShellNote />);
    const note = view.getByText("The previous local shell ended. A new shell is running.");
    await expect.element(note).toBeVisible();
    await vi.advanceTimersByTimeAsync(RESTORED_NOTE_MS - 1);
    await expect.element(note).toBeVisible();
    await vi.advanceTimersByTimeAsync(1);
    await expect.element(note).not.toBeInTheDocument();
  });
});
