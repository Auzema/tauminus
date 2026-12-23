// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What the e2e build exposes on `window` for tests; see src/ipc/fake-links.ts.
// A script file, so this merges into the global Window type.
interface Window {
  tauminusOpenedLinks?: string[];
  /** Pretends files were dropped on the window; see src/ipc/fake-files.ts. */
  /** Everything the fake host received as input; see src/ipc/fake.ts. */
  tauminusSentToHost?: string[];
  tauminusTestDrop?: (paths: string[], x?: number, y?: number) => void;
  /** Drives the observed agent runs; see src/ipc/fake-observed-agents.ts. */
  tauminusObserved?: {
    source: {
      put(row: object): void;
      remove(observationId: string): void;
    };
    paneSessions(): (number | null)[][];
  };
}
