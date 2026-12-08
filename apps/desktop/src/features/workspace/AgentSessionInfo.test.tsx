// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

it("explains the agent in the open tab as reports arrive and the connection goes stale", async () => {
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
    const req = {
      cli: "codex",
      hostId: null,
      projectId: null,
      folder: null,
      executable: null,
      args: [],
    };
    shell.tabs.openPlainAgent(req, "Codex", "This computer");
    await render(
      <div style={{ width: 1400, height: 700 }}>
        <Root shell={shell} />
      </div>,
    );
    const pane = shell.workspace.terminal(shell.workspace.activeTab!.focused)!;
    await vi.waitFor(() => expect(pane.getStatus().kind).toBe("running"));
    if (pane.spec.kind !== "plain-agent" || !pane.spec.key) throw new Error("missing agent");
    const key = pane.spec.key;
    await page
      .getByRole("tablist")
      .getByRole("button", { name: /^More actions/ })
      .click();
    await page.getByRole("menuitem", { name: "Session info" }).click();
    const section = page.getByRole("region", { name: "Agent status" });
    await vi.waitFor(() =>
      expect(section.element().textContent).toContain("Status shows Unknown until one reports."),
    );
    const at = 1700000000000;
    const report = async (source: "process" | "osc7501" | "screen" | "hook", label: string) => {
      const screen = source === "screen";
      const confirmed = {
        source,
        text: screen
          ? "<b>\u0007ready</b>" + "x".repeat(600)
          : source === "process"
            ? "Process is running"
            : "Working",
        observedMs: at,
        rule: screen ? "ready" : null,
        version: screen ? 7 : null,
      };
      fakeAgents.report(key, {
        source,
        activity: "working",
        changedMs: at,
        confirmedMs: at,
        explanation: { confirmed, cause: null, disagreement: null },
      });
      await vi.waitFor(() => expect(section.element().textContent).toContain(label));
      const field = (name: string) =>
        [...section.element().querySelectorAll("dt")].find((dt) => dt.textContent === name)
          ?.nextElementSibling?.textContent;
      expect(field("Source")).toBe(label);
      expect(field("Matched rule")).toBe(screen ? "ready" : "None");
      expect(field("Rule set version")).toBe(screen ? "7" : "None");
      expect(section.element().querySelector("pre")?.textContent).toBe(
        screen ? ("<b>ready</b>" + "x".repeat(600)).slice(0, 512) : confirmed.text,
      );
    };
    await report("process", "Process only");
    await report("osc7501", "OSC 7501");
    await report("screen", "Screen rules");
    expect(section.element().querySelector("pre")?.textContent).toBe(
      ("<b>ready</b>" + "x".repeat(600)).slice(0, 512),
    );
    expect(section.element().querySelector("pre b")).toBeNull();
    expect(section.element().textContent).toContain("Rule set version7");
    const prompt = {
      source: "screen" as const,
      text: "Allow edit?",
      observedMs: at + 200,
      rule: "permission",
      version: 7,
    };
    fakeAgents.report(key, {
      source: "osc7501",
      activity: "needsInput",
      inputKind: "permission",
      changedMs: at + 200,
      confirmedMs: at + 250,
      explanation: { confirmed: prompt, cause: null, disagreement: null },
    });
    await vi.waitFor(() =>
      expect(section.element().textContent).toContain("ActivityNeeds input (permission)"),
    );
    expect(section.element().textContent).toContain("Matched rulepermission");
    expect(section.element().textContent).toContain("Changed" + new Date(at + 200).toISOString());
    expect(section.element().textContent).toContain(
      "Last confirmed" + new Date(at + 250).toISOString(),
    );
    expect(section.element().textContent).toContain("Observed" + new Date(at + 200).toISOString());
    expect(section.element().querySelector("pre")?.textContent).toBe("Allow edit?");
    fakeAgents.report(key, {
      source: "osc7501",
      activity: "idle",
      inputKind: null,
      changedMs: at + 300,
      confirmedMs: at + 300,
      explanation: {
        confirmed: {
          source: "osc7501",
          text: "Idle",
          observedMs: at + 250,
          rule: null,
          version: null,
        },
        disagreement: null,
        cause: null,
      },
    });
    await vi.waitFor(() => expect(section.element().textContent).toContain("ActivityIdle"));
    expect(section.element().textContent).toContain("Changed" + new Date(at + 300).toISOString());
    expect(section.element().textContent).toContain(
      "Last confirmed" + new Date(at + 300).toISOString(),
    );
    expect(section.element().textContent).toContain("Observed" + new Date(at + 250).toISOString());
    expect(section.element().textContent).not.toContain("Allow edit?");
    await report("hook", "Agent hook");
    const confirmed = {
      source: "hook" as const,
      observedMs: at + 2000,
      text: "Working",
      rule: null,
      version: null,
    };
    const disagreement = {
      source: "screen" as const,
      observedMs: at + 1300,
      text: "Waiting for input",
      rule: "input",
      version: 3,
    };
    fakeAgents.report(key, {
      source: "hook",
      activity: "working",
      result: "failed",
      changedMs: at,
      confirmedMs: at + 2000,
      explanation: { confirmed, disagreement, cause: "Process exited with status 1" },
    });
    await vi.waitFor(() =>
      expect(section.element().textContent).toContain("Newer report from a lower source"),
    );
    expect(section.element().textContent).toContain("ActivityWorking");
    expect(section.element().textContent).toContain("Waiting for input");
    expect(section.element().textContent).toContain("Last resultFailed");
    expect(section.element().textContent).toContain("Process exited with status 1");
    expect(section.element().querySelectorAll("time")[0]?.dateTime).toBe(
      new Date(at).toISOString(),
    );
    expect(section.element().querySelectorAll("time")[1]?.dateTime).toBe(
      new Date(at + 2000).toISOString(),
    );
    fakeAgents.report(key, {
      changedMs: at,
      confirmedMs: at + 2500,
      explanation: { confirmed, disagreement: null, cause: null },
    });
    await vi.waitFor(() =>
      expect(section.element().textContent).not.toContain("Waiting for input"),
    );
    fakeAgents.loseLink(null);
    await vi.waitFor(() => expect(section.element().textContent).toContain("Cached"));
    expect(section.element().textContent).toContain(
      "Last confirmed" + new Date(at + 2500).toISOString(),
    );
    expect(section.element().textContent).toContain("Observed" + new Date(at + 2000).toISOString());
  } finally {
    shell.dispose();
  }
});
