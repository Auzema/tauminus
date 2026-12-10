// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { watchIssues } from "@/features/agents/issue-polling.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { polling } from "@/ipc/polling.ts";
import { IssuePolling } from "./IssuePolling.tsx";

const shells: Workbench[] = [];
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  for (const shell of shells.splice(0)) shell.dispose();
});

async function localProject() {
  const projects = fakeProjects({ home: "/home/me", folders: [{ host: null, path: "/work" }] });
  const sessions = fakeSessionsOver(projects);
  const shell = new Workbench({
    sessions,
    projects,
    hosts: fakeHosts(),
    vault: fakeVault(),
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  const { added } = await shell.projects.add({ path: "/work", name: "Work" });
  return { shell, id: added.id, sessions };
}

it.each([
  ["GitHub", "github", "GitHub owner/repository", "org/work"],
  ["Linear", "linear", "Linear project UUID", "12345678-1234-4234-8234-123456789abc"],
] as const)(
  "enables and stops %s polling on the user's action",
  async (name, provider, label, source) => {
    const { shell, id } = await localProject();
    vi.spyOn(polling, "target").mockResolvedValue(null);
    const configure = vi.spyOn(polling, "configure").mockResolvedValue(null);
    const screen = await render(<IssuePolling shell={shell} />);
    const group = screen.getByRole("group", { name, exact: true });
    const enable = group.getByRole("button", { name: `Enable ${name} polling` });
    await expect.element(enable).toBeDisabled();
    await expect
      .element(enable)
      .toHaveAccessibleDescription(
        /issue reference and author ID.*last checked position.*CLI stays signed in/s,
      );
    await group.getByLabelText(label).fill(source);
    await group.getByRole("combobox").selectOptions(id);
    expect(configure).not.toHaveBeenCalled();
    await enable.click();
    expect(configure).toHaveBeenCalledExactlyOnceWith(provider, { source, projectId: id });
    await group.getByRole("button", { name: `Stop ${name} polling` }).click();
    expect(configure).toHaveBeenLastCalledWith(provider, null);
  },
);

it("opens both providers' foreground sessions once when their polls complete together", async () => {
  const { shell, id, sessions } = await localProject();
  const receiver = vi.spyOn(sessions, "open");
  const read = vi.spyOn(polling, "next").mockImplementation(async (provider) => ({
    projectId: id,
    folder: "/work",
    label: provider === "github" ? "org/work#2" : "APP-2",
    ticket: { provider, id: provider },
  }));
  const open = vi.spyOn(shell.tabs, "openPlainAgent");
  vi.useFakeTimers();
  const stop = watchIssues(shell);
  try {
    await vi.advanceTimersByTimeAsync(0);
    expect(open).toHaveBeenCalledWith(
      {
        hostId: null,
        projectId: id,
        folder: "/work",
        pollTicket: { provider: "github", id: "github" },
        cli: "claude-code",
        args: [],
        executable: null,
      },
      "GitHub · org/work#2",
      "This computer",
    );
    await vi.advanceTimersByTimeAsync(60_000);
    expect(read).toHaveBeenCalledTimes(4);
    expect(open).toHaveBeenCalledTimes(2);
    expect(receiver.mock.calls.map(([spec]) => spec.kind)).toEqual(["plain-agent", "plain-agent"]);
  } finally {
    stop();
  }
  await vi.advanceTimersByTimeAsync(60_000);
  expect(read).toHaveBeenCalledTimes(4);
});
