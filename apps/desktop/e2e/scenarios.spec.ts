// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Each fixture scenario boots the app into its state, and nothing leaves the
// page for the network: every request goes to the dev server that serves the
// app, as an asset of it.

import { expect, test } from "@playwright/test";

import { SCENARIO_NAMES, SCENARIOS, bootScenario } from "./fixtures/index.ts";
import { frame } from "./pages/index.ts";

for (const name of SCENARIO_NAMES) {
  test(`scenario ${name} boots into its state with no network call`, async ({ page, baseURL }) => {
    const origin = new URL(baseURL ?? "http://localhost").origin;
    const foreign: string[] = [];
    page.on("request", (request) => {
      const url = request.url();
      // data: and blob: URLs never leave the page.
      if (/^(data|blob):/u.test(url)) return;
      if (new URL(url).origin !== origin) foreign.push(`${request.method()} ${url}`);
    });
    // The dev server's own hot-reload socket is the one socket allowed.
    page.on("websocket", (socket) => {
      if (new URL(socket.url()).host !== new URL(origin).host) foreign.push(`ws ${socket.url()}`);
    });
    await bootScenario(page, name);
    await frame(page).ready();
    expect(foreign, SCENARIOS[name].label).toEqual([]);
  });
}
