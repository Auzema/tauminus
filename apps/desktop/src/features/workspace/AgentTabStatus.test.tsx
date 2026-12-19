// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { SessionClient } from "@/ipc/sessions.ts";

it("keeps tab and list on the same evidence while typing an answer and requesting a cancel", async () => {
  fakeAgents.reset();
  const writes: string[] = [];
  const open: SessionClient["open"] = async (...args) => {
    const session = await fakeSessions.open(...args);
    const write = session.write.bind(session);
    vi.spyOn(session, "write").mockImplementation((text) => {
      writes.push(text);
      return write(text);
    });
    return session;
  };
  const shell = new Workbench({
    sessions: { ...fakeSessions, open },
    hosts: fakeHosts(),
    vault: fakeVault(),
    agentSessions: fakeAgents,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    const request = {
      cli: "codex",
      hostId: null,
      projectId: null,
      folder: null,
      executable: null,
      args: [],
    };
    expect(shell.tabs.openPlainAgent(request, "Codex", "This computer").ok).toBe(true);
    shell.windowLayout.setSidebar({ form: "tree", width: 300 });
    await render(
      <div style={{ width: 1400, height: 700 }}>
        <Root shell={shell} />
      </div>,
    );
    const tab = shell.workspace.activeTab!;
    const terminal = shell.workspace.terminal(tab.focused)!;
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("running"));
    const spec = terminal.spec;
    if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
    const key = spec.key;
    const tabStatus = page.getByRole("tablist").getByRole("tab");
    const row = page.getByRole("region", { name: "Agents" }).getByRole("listitem");
    const checkMarks = async (label: string) => {
      const tabIcon = tabStatus.getByRole("img", { name: label, exact: true });
      const rowIcon = row.getByRole("img", { name: label, exact: true });
      await expect.element(tabIcon).toBeVisible();
      await expect.element(rowIcon).toBeVisible();
      expect(tabIcon.element().getAttribute("data-tip")).toBe(label);
      expect(tabIcon.element().querySelector("svg")?.innerHTML).toBe(
        rowIcon.element().querySelector("svg")?.innerHTML,
      );
    };
    await checkMarks("Starting");
    fakeAgents.report(key, { activity: "needsInput", inputKind: "permission" });
    await checkMarks("Needs input: permission");
    const count = () => shell.agentSessions!.getSnapshot().needsInput;
    terminal.type("yes\r");
    await vi.waitFor(() => expect(writes.join("")).toContain("yes\r"));
    expect(count()).toBe(1);
    await checkMarks("Needs input: permission");

    const more = page.getByRole("tablist").getByRole("button", { name: /^More actions/ });
    const cancel = page.getByRole("menuitem", { name: "Cancel Agent Task" });
    await more.click();
    await page.getByRole("menuitem", { name: "Agent", exact: true }).click();
    await expect.element(cancel).not.toHaveAttribute("aria-disabled", "true");
    fakeAgents.report(key, { activity: "idle", inputKind: null, result: "failed" });
    await checkMarks("Failed");
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("Nothing to cancel: Failed");
    fakeAgents.report(key, { activity: "needsInput", inputKind: "permission", result: null });
    await checkMarks("Needs input: permission");
    await expect.element(cancel).not.toHaveAttribute("aria-disabled", "true");
    await cancel.click();
    expect(fakeAgents.cancels).toEqual([key]);
    expect(count()).toBe(1);
    await checkMarks("Cancelling…");
    await more.click();
    await page.getByRole("menuitem", { name: "Agent", exact: true }).click();
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("Waiting for confirmation");
    await userEvent.keyboard("{Escape}{Escape}");
    expect(fakeAgents.rows()[0]).toMatchObject({ activity: "needsInput", result: null });

    await page.getByRole("button", { name: "1 needs input", exact: true }).click();
    const attention = page.getByRole("dialog", { name: "Needs input", exact: true });
    await expect.element(attention.getByRole("button", { name: /Cancelling/ })).toHaveFocus();
    fakeAgents.report(key, { activity: "idle", inputKind: null, result: "cancelled" });
    await expect.element(attention).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    await expect.element(page.getByRole("button", { name: "Nothing needs input" })).toHaveFocus();
    await checkMarks("Cancelled");
    expect(count()).toBe(0);
    const checkDisabled = async (reason: string) => {
      await more.click();
      await page.getByRole("menuitem", { name: "Agent", exact: true }).click();
      await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
      expect(cancel.element().textContent).toContain(reason);
      await userEvent.keyboard("{Escape}{Escape}");
    };
    fakeAgents.report(key, { activity: "idle", result: "completed" });
    await checkDisabled("Nothing to cancel: Completed");
    fakeAgents.report(key, { activity: "idle", result: "failed" });
    await checkDisabled("Nothing to cancel: Failed");
    fakeAgents.report(key, { activity: "unknown", result: null });
    await checkDisabled("Agent status is unknown");
    expect(fakeAgents.cancels).toEqual([key]);
  } finally {
    shell.dispose();
  }
});

const markIn = (el: Element | undefined) =>
  el?.querySelector("[data-mark]")?.getAttribute("data-mark");
const strip = () => page.getByRole("tablist").getByRole("tab").element();
const agentRow = () => page.getByRole("region", { name: "Agents" }).getByRole("listitem").element();

it("shows the agent CLI's mark on its tab, its tree row and its Agents row", async () => {
  fakeAgents.reset();
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    agentSessions: fakeAgents,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    const request = {
      cli: "codex",
      hostId: null,
      projectId: null,
      folder: null,
      executable: null,
      args: [],
    };
    expect(shell.tabs.openPlainAgent(request, "Codex", "This computer").ok).toBe(true);
    shell.windowLayout.setSidebar({ form: "tree", width: 300 });
    await render(
      <div style={{ width: 1400, height: 700 }}>
        <Root shell={shell} />
      </div>,
    );
    const tab = shell.workspace.activeTab!;
    const terminal = shell.workspace.terminal(tab.focused)!;
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(markIn(strip())).toBe("Codex"));
    await vi.waitFor(() => expect(markIn(agentRow())).toBe("Codex"));
    // The Agents row keeps its name: the CLI, said once.
    expect(agentRow().querySelector('[role="img"]')?.getAttribute("aria-label")).toBe("Codex");
    const tree = page.getByRole("tree", { name: "Hosts and projects" });
    // A project's tab list starts closed.
    await tree.getByRole("button", { name: "Show tabs in Home" }).click();
    const treeTab = () =>
      tree
        .getByRole("treeitem")
        .elements()
        .find((el) => el.getAttribute("aria-current") === "page");
    await vi.waitFor(() => expect(markIn(treeTab())).toBe("Codex"));
    const img = strip().querySelector<HTMLImageElement>("img[data-mark]");
    expect(img?.getAttribute("src")).toBe("/logos/codex.svg");
    expect(img?.getAttribute("alt")).toBe("");
  } finally {
    shell.dispose();
  }
});
