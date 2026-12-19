// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { defineConfig, devices } from "@playwright/test";

// End-to-end tests drive the real UI in Chromium against the in-memory shell
// (`vite --mode e2e`). The Tauri backend has its own Rust tests.
// TAUMINUS_E2E_PORT lets two checkouts run their suites side by side.
const port = Number(process.env["TAUMINUS_E2E_PORT"] ?? 1421);
const listBench = process.env["TAUMINUS_LIST_BENCH"] === "1";

export default defineConfig({
  testDir: "e2e",
  ...(listBench && { testMatch: "lists.perf.ts", workers: 1 }),
  fullyParallel: true,
  forbidOnly: !!process.env["CI"],
  retries: 0,
  reporter: process.env["CI"] ? [["github"], ["list"]] : "list",
  use: {
    baseURL: `http://localhost:${port}`,
    trace: listBench ? "off" : "retain-on-failure",
  },
  projects: [
    {
      name: "chromium",
      use: {
        ...devices["Desktop Chrome"],
        ...(listBench && process.env["TAUMINUS_LIST_PARITY"] === "1"
          ? { viewport: { width: 1440, height: 900 }, colorScheme: "light" as const }
          : { viewport: { width: 1200, height: 760 } }),
      },
    },
  ],
  webServer: {
    command: listBench
      ? `pnpm exec vite preview --outDir ../../target/list-bench/dist --port ${port} --strictPort`
      : `pnpm exec vite --mode e2e --port ${port} --strictPort`,
    url: `http://localhost:${port}`,
    reuseExistingServer: !listBench && !process.env["CI"],
    timeout: 60_000,
  },
});
