// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { afterEach, expect, it, vi } from "vitest";
import { cdp, page } from "vitest/browser";
import { expectPhoneTouchTarget, tapPhoneTouchTarget } from "@/design/test-support.tsx";
import { render } from "vitest-browser-react";
import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeLayout } from "@/ipc/fake-layout.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { FakeGuard } from "@/ipc/fake-guard.ts";
import { installRequest } from "@/ipc/guard.ts";
import { HeldCallNotice } from "./HeldCallNotice.tsx";
import { AgentsRegion } from "./AgentsRegion.tsx";

let app: Workbench;
afterEach(() => app?.dispose());

async function setup(prod: boolean, frame?: "rail" | "phone") {
  const hosts = fakeHosts();
  const saved = await hosts.saveHost({ label: "demo-box", address: "demo.test", tags: [] });
  const host = saved.hosts.find((h) => h.label === "demo-box")!;
  const projects = fakeProjects({
    home: "/home/me",
    hosts: () => hosts.ids(),
    folders: [{ host: host.id, path: "/srv/demo" }],
  });
  const project = await projects.add({ host: host.id, path: "/srv/demo", name: "Storefront" });
  const agents = new FakeAgents();
  const guard = new FakeGuard();
  app = new Workbench({
    hosts,
    projects,
    sessions: fakeSessionsOver(projects),
    agentSessions: agents,
    guard: async () => guard,
    layout: fakeLayout(),
    vault: fakeVault(),
    storage: localStorage,
    root: document.documentElement,
    userAgent: "test",
    clipboard: undefined,
  });
  await app.hosts.load();
  await app.projects.load();
  const helper = (await guard.helperStatus(host.id)).helper;
  if (helper.state !== "unavailable" || !helper.offer) throw new Error("missing fixture helper");
  await guard.installHelper(installRequest(host.id, helper.offer));
  guard.startBroker(host.id);
  guard.setHost(host.id, { confirmName: prod ? host.label : null });
  agents.trackHooks(host.id);
  const key = await agents.start({
    hostId: host.id,
    cli: "codex",
    args: [],
    projectId: project.added.id,
    folder: null,
    executable: null,
  });
  agents.report(key, { agent: "demo-agent" });
  const hold = (command: string) =>
    guard.hold(host.id, { agent: "demo-agent", cwd: "/srv/demo", command });
  const alerts = vi.spyOn(app, "toast");
  if (frame === "rail") app.windowLayout.setSidebar({ form: "rail", width: 280 });
  await render(
    frame ? (
      <div style={frame === "rail" ? { width: 1000, height: 700 } : undefined}>
        <Root shell={app} />
      </div>
    ) : (
      <>
        <AgentsRegion store={app.agentSessions!} shell={app} />
        <HeldCallNotice shell={app} />
      </>
    ),
  );
  return { guard, host, hold, alerts, agents, key };
}
const dialog = () => page.getByRole("dialog", { name: "Review held tool call" });

it("opens a held permission from the status bar without showing the previous question or revealing an unrelated tab", async () => {
  const { hold, agents, key, guard } = await setup(false, "rail");
  agents.report(key, {
    activity: "needsInput",
    inputKind: "question",
    question: "Choose folder?",
    askedMs: 100,
  });
  hold("pwd");
  const trigger = page.getByRole("button", { name: "1 need input", exact: true });
  await trigger.click();
  const attention = page.getByRole("dialog", { name: "Needs input", exact: true });
  await expect.element(attention.getByText(/Choose folder/)).not.toBeInTheDocument();
  expect(app.agentSessions!.getSnapshot().rows[0]).toMatchObject({
    askedMs: null,
    changedMs: null,
  });
  await attention.getByRole("button", { name: /Codex.*permission/i }).click();
  await expect.element(dialog().getByText("pwd", { exact: true })).toBeVisible();
  expect(app.getState().sidebar.form).toBe("rail");
  expect(guard.answers).toHaveLength(0);
  await dialog().getByRole("button", { name: "Deny" }).click();
  await trigger.click();
  await expect.element(attention.getByRole("button", { name: /Choose folder/ })).toBeVisible();
});

it("adds one permission session, opens its exact command, and denies two calls in arrival order", async () => {
  const { guard, hold, alerts } = await setup(false);
  const a = hold("printf 'one  two'");
  const b = hold("pwd");
  await expect.poll(() => app.agentSessions?.getSnapshot().needsInput).toBe(1);
  expect(
    alerts.mock.calls.filter(([message]) => message.includes("needs permission")),
  ).toHaveLength(1);
  await page
    .getByRole("button", { name: /Codex.*Needs input/i })
    .first()
    .click();
  await expect
    .element(dialog().getByText("Codex asks to run this tool call. It is held until you confirm."))
    .toBeVisible();
  await expect.element(dialog().getByText("Storefront", { exact: true })).toBeVisible();
  expect(dialog().element().querySelector("pre")?.textContent).toBe(a.command);
  await expect.element(dialog().getByRole("button", { name: "Deny" })).toHaveFocus();
  await dialog().getByRole("button", { name: "Deny" }).click();
  expect(dialog().element().querySelector("pre")?.textContent).toBe(b.command);
  await dialog().getByRole("button", { name: "Deny" }).click();
  expect(guard.answers.map((r) => [r.id, r.decision])).toEqual([
    [a.id, "deny"],
    [b.id, "deny"],
  ]);
  expect(app.agentSessions?.getSnapshot().needsInput).toBe(0);
});

it("requires the complete production host name and forgets it for the next request", async () => {
  const { guard, host, hold } = await setup(true);
  hold("pwd");
  hold("date");
  await page.getByRole("button", { name: "2 held tool calls" }).click();
  await page
    .getByRole("dialog", { name: "Needs input" })
    .getByRole("button", { name: /Codex.*Permission/ })
    .first()
    .click();
  const allow = dialog().getByRole("button", { name: "Allow on demo-box" });
  const field = dialog().getByRole("textbox");
  await field.fill("demo");
  await expect.element(allow).toHaveAttribute("aria-disabled", "true");
  await field.fill(host.label);
  await allow.click();
  expect(guard.answers[0]).toMatchObject({ decision: "allow", confirmName: host.label });
  await expect.element(field).toHaveValue("");
  await expect.element(allow).toHaveAttribute("aria-disabled", "true");
});

it.each([
  ["policy changed, ask again", "changePolicy"],
  ["guard link lost", "loseLink"],
] as const)("closes with %s when the broker withdraws the call", async (reason, method) => {
  const { guard, host, hold } = await setup(false, "rail");
  hold("pwd");
  await expect
    .element(page.getByText("An agent needs permission to run a tool call.", { exact: true }))
    .toBeVisible();
  await page.getByRole("button", { name: "1 held tool call" }).click();
  await page
    .getByRole("dialog", { name: "Needs input" })
    .getByRole("button", { name: /Codex.*Permission/ })
    .first()
    .click();
  await expect.element(dialog()).toBeVisible();
  guard[method](host.id);
  await expect.element(dialog()).not.toBeInTheDocument();
  await expect.element(page.getByText(reason, { exact: true })).toBeVisible();
  expect(guard.answers).toHaveLength(0);
  expect(app.agentSessions?.getSnapshot().needsInput).toBe(0);
});

it.each([
  {
    opener: "Agents",
    open: async () => {
      const agents = page
        .getByRole("navigation", { name: "Workspace views" })
        .getByRole("button", { name: "Agents, 1 need input" });
      await expect.element(agents).toBeVisible();
      await tapPhoneTouchTarget(agents.element());
      const agent = page
        .getByRole("main", { name: "Agents" })
        .getByRole("button", { name: /Codex/i })
        .first();
      await expect.element(agent).toBeVisible();
      await tapPhoneTouchTarget(agent.element());
    },
  },
  {
    opener: "1 held tool call",
    open: async () => {
      const status = page.getByRole("contentinfo", { name: "Status bar" });
      const held = status.getByRole("button", { name: "1 held tool call" });
      await expect.element(held).toBeVisible();
      await vi.waitFor(() => expectPhoneTouchTarget(held.element()));
      await tapPhoneTouchTarget(held.element());
      const flyout = page.getByRole("dialog", { name: "Needs input" });
      const permission = flyout.getByRole("button", { name: /Codex.*Permission/i });
      await expect.element(permission).toBeVisible();
      await expect
        .element(page.getByText("An agent needs permission to run a tool call.", { exact: true }))
        .toBeVisible();
      await Promise.all(
        flyout
          .element()
          .getAnimations()
          .map((animation) => animation.finished),
      );
      await tapPhoneTouchTarget(permission.element());
    },
  },
])("opens the exact held call by touch from $opener on the phone", async ({ open }) => {
  const browser = cdp();
  await page.viewport(390, 844);
  try {
    await browser.send("Emulation.setTouchEmulationEnabled", {
      enabled: true,
      maxTouchPoints: 1,
    });
    expect(window.matchMedia("(hover: none)").matches).toBe(true);
    const { guard, hold } = await setup(true, "phone");
    const call = hold("printf 'phone'");
    await open();
    await expect.element(dialog()).toBeVisible();
    await expect.element(dialog().getByText(call.command, { exact: true })).toBeVisible();
    await expect
      .poll(() => dialog().element().getBoundingClientRect().width)
      .toBe(window.innerWidth);
    // The sheet fills the screen below the window bar, which keeps the
    // window's own controls reachable over a dialog.
    await expect
      .poll(() => {
        const scrim = dialog().element().closest(".tm-scrim, .tm-sheet-scrim")!;
        return (
          dialog().element().getBoundingClientRect().height === scrim.clientHeight &&
          scrim.getBoundingClientRect().bottom === window.innerHeight
        );
      })
      .toBe(true);
    await dialog().getByRole("button", { name: "Deny" }).click();
    await expect.element(dialog()).not.toBeInTheDocument();
    expect(guard.answers.map(({ id, decision }) => [id, decision])).toEqual([[call.id, "deny"]]);
  } finally {
    await browser.send("Emulation.setTouchEmulationEnabled", { enabled: false });
    await page.viewport(1280, 720);
  }
});

it.each(["row first", "call first"])(
  "preserves an unconfirmed cancellation when the permission arrives %s",
  async (order) => {
    const { hold, agents, key, alerts } = await setup(false);
    const store = app.agentSessions!;
    await store.cancel(key, vi.fn<(reason: string) => void>());
    if (order === "row first") agents.publishHeldPermission(key);
    hold("pwd");
    if (order === "call first") agents.publishHeldPermission(key);
    await expect.element(page.getByRole("img", { name: "Cancelling…" })).toBeVisible();
    expect(store.getSnapshot().rows[0]).toMatchObject({ cancelling: true });
    expect(store.getSnapshot().needsInput).toBe(0);
    expect(
      alerts.mock.calls.filter(([message]) => message.includes("needs permission")),
    ).toHaveLength(0);
    agents.report(key, {});
    expect(store.getSnapshot().rows[0]?.cancelling).toBeFalsy();
  },
);

it("renders hostile evidence command text as plain text without HTML injection", async () => {
  const { hold } = await setup(false, "rail");
  const hostile =
    '$(touch /tmp/pwn); <img src=x onerror="window.xssProbe=1"> <script>window.xssProbe=2</script> \u202eecho hi';
  hold(hostile);
  await page.getByRole("button", { name: "1 held tool call" }).click();
  await page
    .getByRole("dialog", { name: "Needs input" })
    .getByRole("button", { name: /Codex.*Permission/ })
    .first()
    .click();
  await expect.element(dialog()).toBeVisible();
  const dlg = dialog().element();
  expect(dlg.querySelectorAll("script, img, iframe")).toHaveLength(0);
  const pre = dlg.querySelector("pre");
  expect(pre?.textContent).toBe(hostile);
  expect(Reflect.get(window, "xssProbe")).toBeUndefined();
});
