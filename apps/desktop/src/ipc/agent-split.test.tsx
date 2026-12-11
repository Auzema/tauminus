// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { expect, it, onTestFinished, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeHosts } from "./fake-hosts.ts";
import { fakeVault } from "./fake-vault.ts";
import { tauriSessions } from "./sessions.ts";

it.each([
  { launch: "the saved host", projectId: null, folder: null },
  { launch: "a named project", projectId: "api", folder: "/srv/api/src" },
])(
  "splits an agent started from $launch into a shell on the same SSH host",
  async ({ projectId, folder }) => {
    const hosts = fakeHosts();
    const { id, label } = (await hosts.saveHost({ label: "web", address: "web.test" })).hosts[0]!;
    const connect = vi.fn<(args: unknown) => number>().mockReturnValue(22);
    mockIPC((command, args) => {
      if (command === "agent_open_plain") {
        return {
          session: 11,
          key: { hostId: id, instance: "plain:11", runtimeId: "pty" },
          conversation: null,
        };
      }
      if (command === "host_open_begin") return 1;
      if (command === "host_connect") return connect(args);
      return null;
    });
    const app = new Workbench({
      sessions: tauriSessions,
      hosts,
      vault: fakeVault(),
      userAgent: "test",
      root: document.documentElement,
      storage: localStorage,
      clipboard: undefined,
    });
    onTestFinished(() => {
      app.dispose();
      clearMocks();
    });
    await app.hosts.load();
    const request = { cli: "opencode", hostId: id, projectId, folder, args: [], executable: null };
    expect(app.tabs.openPlainAgent(request, "OpenCode", label).ok).toBe(true);
    await render(<Root shell={app} />);
    const status = () => app.workspace.terminal(app.workspace.activeTab!.focused)?.getStatus().kind;
    await expect.poll(status).toBe("running");
    await userEvent.keyboard("{Control>}{Shift>}d{/Shift}{/Control}");
    await expect.poll(status).toBe("running");
    expect(connect).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        id,
        plain: true,
        project: projectId,
        folder: folder ? { kind: "path", path: folder } : null,
      }),
    );
  },
);
