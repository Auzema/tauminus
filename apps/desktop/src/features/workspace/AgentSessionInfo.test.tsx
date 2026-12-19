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
    await page.getByRole("menuitem", { name: "Session", exact: true }).click();
    await page.getByRole("menuitem", { name: "Session Info" }).click();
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

    const hostileConfirmed = {
      source: "screen" as const,
      text: "<b>\u0007\u200e\u202e\u0085ready</b>" + "e".repeat(600),
      observedMs: at + 3000,
      rule: "<img src=x>\u0007\u200erule" + "r".repeat(260),
      version: 9,
    };
    const hostileDisagreement = {
      source: "weak" as const,
      text: "<i>\u0007\u202ewait</i>" + "d".repeat(600),
      observedMs: at + 3100,
      rule: "<b>\u0007\u202elower</b>",
      version: 2,
    };
    const hostileCause = "<script>alert(1)</script>\u0007\u202eclean" + "c".repeat(260);
    fakeAgents.report(key, {
      source: "screen",
      activity: "working",
      changedMs: at + 3000,
      confirmedMs: at + 3000,
      explanation: {
        confirmed: hostileConfirmed,
        cause: hostileCause,
        disagreement: hostileDisagreement,
      },
    });
    await vi.waitFor(() =>
      expect(section.element().textContent).toContain("<img src=x>^G<U+200E>rule"),
    );
    expect(section.element().querySelectorAll("b, i, img, script")).toHaveLength(0);
    const pres = [...section.element().querySelectorAll("pre")].map((el) => el.textContent);
    expect(pres).toEqual([
      ("<b>ready</b>" + "e".repeat(600)).slice(0, 512),
      ("<i>wait</i>" + "d".repeat(600)).slice(0, 512),
    ]);
    const rules = [...section.element().querySelectorAll("dt")]
      .filter((dt) => dt.textContent === "Matched rule")
      .map((dt) => dt.nextElementSibling?.textContent);
    expect(rules).toEqual([
      `<img src=x>^G<U+200E>rule${"r".repeat(239)}… 21 more characters`,
      "<b>^G<U+202E>lower</b>",
    ]);
    const causeText = [...section.element().querySelectorAll("dt")].find(
      (dt) => dt.textContent === "Cause",
    )?.nextElementSibling?.textContent;
    expect(causeText).toBe(
      `<script>alert(1)</script>^G<U+202E>clean${"c".repeat(224)}… 36 more characters`,
    );
  } finally {
    shell.dispose();
  }
});
