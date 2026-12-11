// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { connectedLink, reconnectingLink, unreachableLink } from "@/features/hosts/test-support.ts";
import { HostToolsDialog } from "@/features/hosts/HostToolsDialog.tsx";
import { afterEach, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { SnippetsPage } from "@/features/snippets/SnippetsPage.tsx";
import { paneIds } from "@/features/workspace/layout.ts";
import { PaneTree } from "@/features/workspace/PaneTree.tsx";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { PathSource } from "@/features/complete/path-suggestions.ts";
import type { AgentsClient } from "@/ipc/agents.ts";
import { fakeTriggers } from "@/ipc/fake-triggers.ts";
import type { HostLinkClient, LinkView, SessionClient } from "@/ipc/index.ts";
import { Workbench } from "@/app/workbench.ts";
import { choose, picker } from "@/design/select-testing.ts";
import { specFor } from "@/features/workspace/session-place.ts";
import { paletteCommands } from "./palette-commands.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});
function make(
  gateInput: AgentsClient["gateInput"],
  hosts = fakeHosts(),
  snippets = fakeSnippets(() => []),
  sessions: SessionClient = fakeSessions,
  hostLinks?: HostLinkClient,
  projects?: ReturnType<typeof fakeProjects>,
  listCompletionDirectory?: PathSource["list"],
) {
  const shell = new Workbench({
    sessions,
    ...(hostLinks ? { hostLinks } : {}),
    ...(projects ? { projects } : {}),
    ...(listCompletionDirectory ? { listCompletionDirectory } : {}),
    hosts,
    snippets,
    triggers: fakeTriggers(() => []),
    vault: fakeVault(),
    gateInput,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  return shell;
}
async function mount(shell: Workbench) {
  const tab = shell.workspace.activeTab!;
  await render(
    <div style={{ width: 1200, height: 800 }}>
      <PaneTree workspace={shell.workspace} tab={tab} broadcast={shell.terminalInput.broadcast} />
    </div>,
  );
  const controllers = paneIds(tab.root).map((id) => shell.workspace.terminal(id)!);
  await vi.waitFor(() =>
    expect(controllers.every((c) => c.getStatus().kind === "running")).toBe(true),
  );
  return controllers;
}
async function openSnippets(
  shell: Workbench,
  host?: ReturnType<Workbench["hostActions"]["focusedHost"]>,
) {
  await render(
    <SnippetsPage
      shell={shell}
      store={shell.snippets!}
      host={host}
      initial={shell.getState().hostTools?.snippet}
      onOpen={async () => {}}
      onDirty={() => {}}
      onEditing={() => {}}
      onSaving={() => {}}
      leave={(proceed) => proceed()}
    />,
  );
  return page.getByRole("tabpanel", { name: "Snippets" });
}
const allowed = { kind: "allowed" } as const;

it("history insert checks admission and does not write after the destination changes", async () => {
  let release!: (decision: typeof allowed) => void;
  const held = new Promise<typeof allowed>((resolve) => {
    release = resolve;
  });
  const gate = vi.fn<AgentsClient["gateInput"]>(() => held);
  const shell = make(gate);
  shell.workspace.newTab(HOME_TERMINAL);
  const [source] = await mount(shell);
  const pane = shell.workspace.activeTab!.focused;
  const write = vi.spyOn(source!, "type");
  shell.terminalTools.putHistoryOnInput(pane, source!.sessionId, "echo previous");
  await vi.waitFor(() => expect(gate).toHaveBeenCalled());
  shell.workspace.newTab(HOME_TERMINAL);
  release(allowed);
  await vi.waitFor(() =>
    expect(shell.terminalInput.automaticInput.getSnapshot()).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ action: "Put on input line", outcome: "skipped" }),
      ]),
    ),
  );
  expect(write).not.toHaveBeenCalled();
});

it.each([false, true])(
  "runs a palette snippet on the focused serial console (local shell also open: %s)",
  async (withLocal) => {
    const gate = vi.fn<AgentsClient["gateInput"]>(() => allowed);
    const shell = make(gate);
    await shell.snippets!.save({ id: null, name: "Console status", folder: null, body: "status" });
    if (withLocal) {
      shell.workspace.newTab(HOME_TERMINAL);
      await mount(shell);
    }
    shell.workspace.newTab(HOME_TERMINAL, {
      kind: "serial",
      port: { path: "COM7", baud: 9600, dataBits: 8, parity: "none", stopBits: 1, flow: "none" },
    });
    const [serial] = await mount(shell);
    shell.workspace.renameTab(shell.workspace.activeTab!.id, "Terminal");
    const write = vi.spyOn(serial!, "type");
    const library = shell.snippets!.getSnapshot().snippets;
    const choices = paletteCommands(
      shell,
      "all",
      shell.workspace.getSnapshot().tabs,
      [],
      [],
      new Map(),
      library,
    );
    const command = choices.find((item) => item.label === "Run snippet: Console status")!;
    expect(command.available?.()).toBeUndefined();
    await command.run();
    // Focus may move while the library/picker opens. The Run command keeps its captured pane.
    if (withLocal) shell.workspace.newTab(HOME_TERMINAL);
    const panel = await openSnippets(shell);
    const form = panel.getByRole("form");
    await expect
      .element(panel.getByText(/Run and Paste use Terminal \(serial port COM7\)/u))
      .toBeVisible();
    await form.getByRole("button", { name: "Run", exact: true }).click();
    await expect.poll(() => write.mock.calls.map(([text]) => text)).toEqual(["status\r"]);
    expect(gate.mock.calls.length).toBeGreaterThan(0);
    await panel.getByRole("button", { name: "Close results" }).click();
    await panel.getByRole("button", { name: "Run on sessions" }).click();
    const port = panel.getByRole("checkbox", { name: /Terminal \(serial port COM7\)/u });
    await expect.element(port).not.toBeChecked();
    await port.click();
    await panel.getByRole("form").getByRole("button", { name: "Run on sessions" }).click();
    await expect
      .poll(() => write.mock.calls.map(([text]) => text))
      .toEqual(["status\r", "status\r"]);
    await panel.getByRole("button", { name: "Close results" }).click();
    const run = panel.getByRole("button", { name: "Run on This computer" });
    const paste = panel.getByRole("button", { name: "Paste", exact: true });
    expect(run.element().matches(":disabled")).toBe(!withLocal);
    expect(paste.element().matches(":disabled")).toBe(!withLocal);
    expect(
      panel.getByRole("button", { name: "Open terminal on This computer" }).all(),
    ).toHaveLength(withLocal ? 0 : 1);
  },
);

it("switches a palette snippet from the captured host to the explicitly selected host", async () => {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "First", address: "first.test", protocol: "ssh" });
  const saved = await hosts.saveHost({ label: "Second", address: "second.test", protocol: "ssh" });
  const first = saved.hosts.find((host) => host.label === "First")!;
  const second = saved.hosts.find((host) => host.label === "Second")!;
  const shell = make(
    () => allowed,
    hosts,
    fakeSnippets(() => []),
    {
      open: (_spec, size, events) =>
        fakeSessions.open({ kind: "local", project: "home" }, size, events),
    },
  );
  await shell.hosts.load();
  await shell.snippets!.save({ id: null, name: "Where", folder: null, body: "pwd" });
  const open = async (host: typeof first) => {
    const spec = specFor(host);
    if (typeof spec === "string") throw Error(spec);
    shell.workspace.newTab({ host: host.id, project: "home", kind: "terminal" }, spec);
    const [controller] = await mount(shell);
    return vi.spyOn(controller!, "type");
  };
  const writeSecond = await open(second);
  const writeFirst = await open(first);
  shell.terminalTools.chooseSnippet(shell.snippets!.getSnapshot().snippets[0]!.id);
  await render(
    <HostToolsDialog
      shell={shell}
      initialHost={first.id}
      initialSection="Terminal tools"
      initialSnippet={shell.getState().hostTools!.snippet}
      onClose={() => {}}
    />,
  );
  const dialog = page.getByRole("dialog", { name: "Host tools" });
  await expect
    .element(dialog.getByRole("form").getByRole("button", { name: "Run", exact: true }))
    .toBeVisible();
  await choose(picker(dialog, "Target host"), second.id);
  await dialog.getByRole("button", { name: "Run on Second" }).click();
  await expect.poll(() => writeSecond.mock.calls.map(([text]) => text)).toEqual(["pwd\r"]);
  expect(writeFirst).not.toHaveBeenCalled();
});

it("cancels a pending lookup before the send gate receives any command", async () => {
  const client = fakeSnippets(() => []);
  const shell = make(() => allowed, fakeHosts(), client);
  await shell.snippets!.save({ id: null, name: "Current folder", folder: null, body: "pwd" });
  shell.workspace.newTab(HOME_TERMINAL);
  const [controller] = await mount(shell);
  const write = vi.spyOn(controller!, "type");
  const send = vi.spyOn(shell.terminalTools, "sendSnippet");
  let finish!: (command: string) => void;
  const pending = new Promise<string>((resolve) => {
    finish = resolve;
  });
  const lookup = vi.spyOn(client, "command").mockReturnValueOnce(pending);
  const panel = await openSnippets(shell);
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  const form = panel.getByRole("form");
  await form.getByRole("button", { name: "Run on sessions" }).click();
  expect(lookup).toHaveBeenCalledOnce();
  await form.getByRole("button", { name: "Cancel" }).click();
  finish("pwd\r");
  await pending;
  expect(send).not.toHaveBeenCalled();
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  expect(write).not.toHaveBeenCalled();
  expect(shell.terminalInput.automaticInput.getSnapshot()).toEqual([]);
});
it("keeps the submitted targets and values visible and fixed until lookup finishes or is cancelled", async () => {
  const client = fakeSnippets(() => []);
  const shell = make(() => allowed, fakeHosts(), client);
  await shell.snippets!.save({
    id: null,
    name: "Show value",
    folder: null,
    body: "echo {{value}}",
  });
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.split("row");
  await mount(shell);
  let finish!: (command: string) => void;
  const pending = new Promise<string>((resolve) => {
    finish = resolve;
  });
  const lookup = vi.spyOn(client, "command").mockReturnValueOnce(pending);
  const send = vi.spyOn(shell.terminalTools, "sendSnippet");
  const panel = await openSnippets(shell);
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  const form = panel.getByRole("form");
  const value = form.getByRole("textbox", { name: "value" });
  await value.fill("first");
  await form.getByRole("button", { name: "Run on sessions" }).click();
  expect(lookup).toHaveBeenCalledOnce();
  for (const box of panel.getByRole("checkbox").all()) {
    expect(box.element().matches(":disabled")).toBe(true);
  }
  await expect.element(value).toBeDisabled();
  await expect.element(value).toHaveValue("first");
  await form.getByRole("button", { name: "Cancel" }).click();
  finish("echo first\r");
  await pending;
  expect(send).not.toHaveBeenCalled();
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  await expect.element(panel.getByRole("checkbox", { name: "Include other hosts" })).toBeEnabled();
});

it("broadcasts to two peers and names the third peer that now needs input", async () => {
  let denied: number | undefined;
  const shell = make((id) =>
    id === denied
      ? { kind: "skipped", reason: "Waiting for an answer", confirmation: null, busy: false }
      : allowed,
  );
  shell.workspace.newTab(HOME_TERMINAL);
  for (let i = 0; i < 3; i++) shell.commands.run("pane.splitRight");
  const [source, ...peers] = await mount(shell);
  const writes = peers.map((peer) => vi.spyOn(peer, "typeShared"));
  shell.commands.run("broadcast.tab");
  source!.terminal.input("x");
  await vi.waitFor(() => expect(writes.map((s) => s.mock.calls.length)).toEqual([1, 1, 1]));
  denied = peers[1]!.sessionId;
  await new Promise<void>((resolve) =>
    peers[1]!.terminal.write("\x1b]2;Review agent\x07", resolve),
  );
  source!.terminal.input("y");
  await vi.waitFor(() => expect(writes.map((s) => s.mock.calls.length)).toEqual([2, 1, 2]));
  expect(shell.terminalInput.automaticInput.getSnapshot()).toMatchObject([
    {
      session: denied,
      target: "Review agent",
      action: "Broadcast",
      reason: "Waiting for an answer",
      count: 1,
      confirmable: false,
    },
  ]);
});
it("reports each of three snippet targets and rechecks a single confirmation once", async () => {
  const hosts = fakeHosts();
  let denied: number | undefined;
  const token = { key: { hostId: null, instance: "agent", runtimeId: "1" }, stamp: "question-1" };
  const calls: number[] = [];
  const gate: AgentsClient["gateInput"] = (session) => {
    denied ??= session;
    return session === denied
      ? { kind: "skipped", reason: "Waiting for an answer", confirmation: token, busy: false }
      : allowed;
  };
  const sessions: SessionClient = {
    async open(spec, size, events) {
      const stream = await fakeSessions.open(spec, size, events);
      stream.writeAutomatic = async (data, confirmed) => {
        if (stream.id === denied && confirmed?.stamp !== token.stamp)
          return {
            kind: "skipped",
            reason: "Waiting for an answer",
            confirmation: token,
            busy: false,
          };
        if (confirmed) calls.push(stream.id);
        await stream.write(data);
        return allowed;
      };
      return stream;
    },
  };
  const shell = make(
    gate,
    hosts,
    fakeSnippets(() => []),
    sessions,
  );
  await shell.hosts.load();
  await shell.snippets!.save({ id: null, name: "up", folder: null, body: "uptime" });
  const first = shell.workspace.newTab(HOME_TERMINAL);
  expect(first.ok).toBe(true);
  for (let i = 0; i < 2; i++) shell.workspace.split("row");
  await mount(shell);
  const targets = shell.terminalTools.snippetTargets();
  expect(targets).toHaveLength(3);
  const before = shell.workspace.getSnapshot();
  const panel = await openSnippets(shell);
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  for (const box of panel.getByRole("checkbox", { name: /pane / }).all()) {
    const checkbox = box.element();
    // oxlint-disable-next-line no-await-in-loop -- each selection depends on the preceding render
    if (checkbox instanceof HTMLInputElement && !checkbox.checked) await box.click();
  }
  await panel.getByRole("form").getByRole("button", { name: "Run on sessions" }).click();
  const results = panel.getByRole("region", { name: "Snippet results" });
  await vi.waitFor(() => expect(shell.terminalInput.automaticInput.getSnapshot()).toHaveLength(3));
  for (const target of targets) {
    const status = target.session === denied ? "skipped Waiting for an answer" : "sent";
    expect(results.element().textContent).toContain(
      `${target.label} (pane ${target.pane}): ${status}`,
    );
  }
  expect(shell.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual(before.tabs.map((t) => t.id));
  await vi.waitFor(() => expect(shell.terminalInput.automaticInput.getSnapshot()).toHaveLength(3));
  const reports = shell.terminalInput.automaticInput.getSnapshot();
  expect(reports.filter((r) => r.outcome === "sent")).toHaveLength(2);
  const report = reports.find((r) => r.outcome === "skipped")!;
  expect(report).toMatchObject({ session: denied, action: "Snippet", count: 1, confirmable: true });
  expect(await shell.terminalInput.automaticInput.confirm(report.id)).toBe(true);
  expect(await shell.terminalInput.automaticInput.confirm(report.id)).toBe(false);
  expect(calls).toEqual([denied]);
});
it("reports the current prompt when native admission refuses a snippet or its confirmation", async () => {
  const key = { hostId: null, instance: "instance", runtimeId: "agent" };
  const first = { key, stamp: "first" };
  const next = { key, stamp: "second" };
  const chunks: string[] = [];
  const admissions: (string | undefined)[] = [];
  const sessions: SessionClient = {
    async open(spec, size, events) {
      const session = await fakeSessions.open(spec, size, events);
      session.writeAutomatic = async (data, confirmed) => {
        admissions.push(confirmed?.stamp);
        if (!confirmed)
          return {
            kind: "skipped",
            reason: "Waiting for an answer",
            confirmation: first,
            busy: false,
          };
        if (confirmed.stamp !== next.stamp)
          return { kind: "skipped", reason: "Status changed", confirmation: next, busy: false };
        chunks.push(data);
        await session.write(data);
        return allowed;
      };
      return session;
    },
  };
  const shell = make(
    () => allowed,
    fakeHosts(),
    fakeSnippets(() => []),
    sessions,
  );
  shell.workspace.newTab(HOME_TERMINAL);
  await mount(shell);
  await shell.snippets!.save({ id: null, name: "status", folder: null, body: "pwd" });
  await shell.terminalTools.sendSnippet(
    shell.terminalTools.snippetTargets()[0]!,
    await shell.snippets!.client.command("snippet-1", {}),
    false,
    () => {},
    () => true,
  );
  const [waiting] = shell.terminalInput.automaticInput.getSnapshot();
  expect(waiting).toMatchObject({ reason: "Waiting for an answer", confirmable: true });
  expect(await shell.terminalInput.automaticInput.confirm(waiting!.id)).toBe(false);
  expect(chunks).toEqual([]);
  const [changed] = shell.terminalInput.automaticInput.getSnapshot();
  expect(changed).toMatchObject({ reason: "Status changed", confirmable: true });
  expect(await shell.terminalInput.automaticInput.confirm(changed!.id)).toBe(true);
  expect(await shell.terminalInput.automaticInput.confirm(changed!.id)).toBe(false);
  expect(admissions).toEqual([undefined, "first", "second"]);
  expect(chunks).toEqual(["pwd\r"]);
});

it.each(["ssh", "telnet", "mosh"] as const)(
  "shows connection evidence for a second %s host before submitting a selection",
  async (protocol) => {
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "Primary", address: "primary.test" });
    const saved = await hosts.saveHost({ label: "Secondary", address: "secondary.test", protocol });
    const primary = saved.hosts.find((host) => host.label === "Primary")!;
    const secondary = saved.hosts.find((host) => host.label === "Secondary")!;
    const links = new Set<(id: string, state: LinkView) => void>();
    const publish = (id: string, state: LinkView) => {
      for (const notify of links) notify(id, state);
    };
    let loseSecondary!: () => void;
    const sessions: SessionClient = {
      async open(spec, size, events) {
        if ("hostId" in spec && spec.hostId === secondary.id)
          loseSecondary = () => events.onExit(null, true);
        return fakeSessions.open({ kind: "local", project: "home" }, size, events);
      },
    };
    const shell = make(
      () => allowed,
      hosts,
      fakeSnippets(() => []),
      sessions,
      {
        subscribe(id, listener) {
          const forward = (changed: string, state: LinkView) => {
            if (changed === id) listener(state);
          };
          links.add(forward);
          return () => {
            links.delete(forward);
          };
        },
        reconnect: async () => {},
        cancel: async () => {},
        disable: async () => {},
      },
    );
    await shell.hosts.load();
    await shell.snippets!.save({ id: null, name: "Current folder", folder: null, body: "pwd" });
    for (const host of [primary, secondary]) {
      const spec = specFor(host);
      if (typeof spec === "string") throw Error(spec);
      shell.workspace.newTab({ host: host.id, project: "home", kind: "terminal" }, spec);
      // oxlint-disable-next-line no-await-in-loop -- mount each tab while it is active
      await mount(shell);
    }
    publish(primary.id, connectedLink());
    const send = vi.spyOn(shell.terminalTools, "sendSnippet");
    const panel = await openSnippets(shell, primary);
    await panel.getByRole("button", { name: "Run on sessions" }).click();
    expect(panel.getByRole("group", { name: /Secondary/ }).all()).toHaveLength(0);
    await panel.getByRole("checkbox", { name: "Include other hosts" }).click();
    const before =
      protocol === "ssh"
        ? "Status unknown"
        : protocol === "telnet"
          ? "Connected with 1 session"
          : "Mosh client running with 1 session. Remote health unknown";
    await expect.element(panel.getByRole("group", { name: `Secondary · ${before}` })).toBeVisible();
    loseSecondary();
    if (protocol === "ssh") publish(secondary.id, unreachableLink(Date.now(), "Offline"));
    const after =
      protocol === "ssh"
        ? /^Secondary · Unreachable since .+: Offline$/u
        : "Secondary · Disconnected: the connection was lost";
    const cached = panel.getByRole("group", { name: after }).getByRole("checkbox");
    await cached.click();
    await expect.element(cached).toBeChecked();
    await expect
      .element(panel.getByRole("group", { name: "Primary · Connected" }).getByRole("checkbox"))
      .toBeChecked();
    expect(send).not.toHaveBeenCalled();
  },
);

async function chooseTwoProjectSessions(production: boolean) {
  const hosts = fakeHosts();
  const {
    hosts: [host],
  } = await hosts.saveHost({
    label: "shared",
    address: "reconnect.test",
    tags: production ? ["prod"] : [],
  });
  const targetHost = host!;
  const paths = ["/work/api", "/work/web"];
  const projects = fakeProjects({
    hosts: () => [targetHost.id],
    folders: paths.map((path) => ({ host: targetHost.id, path })),
  });
  const shell = make(
    () => allowed,
    hosts,
    fakeSnippets(() => []),
    fakeSessions,
    undefined,
    projects,
  );
  await shell.hosts.load();
  await shell.projects.load();
  await shell.snippets!.save({ id: null, name: "Working directory", folder: null, body: "pwd" });
  const spec = specFor(targetHost);
  if (typeof spec === "string") throw Error(spec);
  for (const path of paths) {
    // oxlint-disable-next-line no-await-in-loop -- mount the tab for each new project
    const { added } = await shell.projects.add({
      host: targetHost.id,
      path,
      name: path.slice(6),
    });
    shell.workspace.newTab({ host: targetHost.id, project: added.id, kind: "terminal" }, spec);
    // oxlint-disable-next-line no-await-in-loop
    await mount(shell);
  }
  const panel = await openSnippets(shell, targetHost);
  expect(panel.getByText(/Run and Paste use/).element().textContent).toContain("/work/web");
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  for (const path of paths) {
    expect(panel.getByRole("checkbox", { name: new RegExp(path, "u") }).all()).toHaveLength(1);
  }
  for (const box of panel.getByRole("checkbox", { name: /pane / }).all()) {
    const input = box.element();
    // oxlint-disable-next-line no-await-in-loop -- wait for the current selection before the next
    if (input instanceof HTMLInputElement && !input.checked) await box.click();
  }
  await panel.getByRole("form").getByRole("button", { name: "Run on sessions" }).click();
  return { panel, paths };
}

it("shows each project's path before sending to same-titled sessions", async () => {
  const { panel } = await chooseTwoProjectSessions(false);
  const results = panel.getByRole("region", { name: "Snippet results" });
  await expect
    .poll(
      () =>
        results
          .getByRole("listitem")
          .all()
          .filter((row) => row.element().textContent?.includes("sent")).length,
    )
    .toBe(2);
});

it("sends to each selected production session without asking", async () => {
  const { panel } = await chooseTwoProjectSessions(true);
  const results = panel.getByRole("region", { name: "Snippet results" });
  await expect
    .poll(
      () =>
        results
          .getByRole("listitem")
          .all()
          .filter((row) => row.element().textContent?.includes("sent")).length,
    )
    .toBe(2);
  expect(page.getByRole("dialog").all()).toHaveLength(0);
});

it("runs a snippet on a production host as on any other host", async () => {
  const hosts = fakeHosts();
  const {
    hosts: [host],
  } = await hosts.saveHost({ label: "db-prod", address: "reconnect.test", tags: ["prod"] });
  const chunks: string[] = [];
  const shell = make(
    () => allowed,
    hosts,
    fakeSnippets(() => []),
    {
      async open(spec, size, events) {
        const stream = await fakeSessions.open(spec, size, events);
        stream.writeAutomatic = async (data) => {
          chunks.push(data);
          return allowed;
        };
        return stream;
      },
    },
  );
  await shell.hosts.load();
  const spec = specFor(host!);
  if (typeof spec === "string") throw Error(spec);
  shell.workspace.newTab(HOME_TERMINAL, spec);
  await mount(shell);
  const target = shell.terminalTools.snippetTargets()[0]!;
  const report = vi.fn<Parameters<Workbench["terminalTools"]["sendSnippet"]>[3]>();
  await shell.terminalTools.sendSnippet(target, "pwd\r", false, report, () => true);
  expect(report).toHaveBeenLastCalledWith(expect.objectContaining({ outcome: "sent" }));
  expect(chunks).toEqual(["pwd\r"]);
});

it("pastes printable text with no Enter and rejects multiline or control bytes at the send boundary", async () => {
  const chunks: string[] = [];
  const shell = make(
    () => allowed,
    fakeHosts(),
    fakeSnippets(() => []),
    {
      async open(spec, size, events) {
        const stream = await fakeSessions.open(spec, size, events);
        stream.writeAutomatic = async (data) => {
          chunks.push(data);
          return allowed;
        };
        return stream;
      },
    },
  );
  shell.workspace.newTab(HOME_TERMINAL);
  await mount(shell);
  const target = shell.terminalTools.snippetTargets()[0]!;
  for (const text of ["echo one\recho two", "one\ntwo", "echo\tinput", "\u001b", "pwd"]) {
    // oxlint-disable-next-line no-await-in-loop -- inspect the same session after successive paste attempts
    await shell.terminalTools.sendSnippet(
      target,
      text,
      true,
      () => {},
      () => true,
    );
  }
  expect(chunks).toEqual(["pwd"]);
});

it("counts trigger refusals without typing into an agent that needs input", async () => {
  const shell = make(() => ({
    kind: "skipped",
    reason: "Waiting for an answer",
    confirmation: null,
    busy: false,
  }));
  await shell.triggers!.save({
    name: "questions",
    rules: [
      {
        name: "Continue",
        pattern: "Continue now",
        enabled: true,
        action: { kind: "send", text: "yes", enter: false },
      },
    ],
  });
  await shell.triggers!.setDefault(shell.triggers!.getSnapshot().sets[0]!.id, true);
  shell.workspace.newTab({ ...HOME_TERMINAL, kind: "agent" });
  const [pane] = await mount(shell);
  const delivery = vi.spyOn(pane!, "sendFromTrigger");
  for (const count of [1, 2]) {
    pane!.terminal.write("\r\nContinue now?");
    // oxlint-disable-next-line no-await-in-loop -- each prompt must settle before another line arrives
    await vi.waitFor(
      () =>
        expect(shell.terminalInput.automaticInput.getSnapshot()).toMatchObject([
          { action: "Trigger", reason: "Waiting for an answer", count, confirmable: false },
        ]),
      { timeout: 3500 },
    );
  }
  expect(delivery).not.toHaveBeenCalled();
});

const projectPrompt = (authority: string) =>
  "\r\n\x1b]133;A\x07\x1b]7;file://" + authority + "/srv/work/src\x07$ \x1b]133;B\x07";

it("completes a literal file through the send gate of the selected SSH project tmux pane", async () => {
  const hosts = fakeHosts();
  const {
    hosts: [host],
  } = await hosts.saveHost({ label: "Project server", address: "2001:db8::7" });
  const projects = fakeProjects({
    hosts: () => [host!.id],
    folders: [{ host: host!.id, path: "/srv/work" }],
  });
  const key = { instance: "tmux:123:456", runtimeId: "$1" };
  const launches: string[] = [];
  const writes: string[] = [];
  let output!: (data: Uint8Array) => void;
  const sessions: SessionClient = {
    async open(spec, size, events) {
      launches.push(spec.kind);
      const session = await fakeSessions.open({ kind: "local", project: "home" }, size, events);
      events.runtime?.attached({
        path: "control",
        key,
        witness: 18,
        control: 17,
        windows: [],
        total: 0,
      });
      output = (part) => events.onOutput(part);
      session.writeAutomatic = async (typed) => {
        writes.push(typed);
        return allowed;
      };
      return session;
    },
  };
  const listing = vi.fn<PathSource["list"]>(async (_project, folder) => ({
    entries:
      folder === "src"
        ? [{ kind: "dir", rawName: "year=2026" }]
        : folder === "src/year=2026"
          ? [{ kind: "file", rawName: "part=2.md" }]
          : [{ kind: "file", rawName: "libstdc++.so" }],
  }));
  const gate = vi.fn<AgentsClient["gateInput"]>(async () => allowed);
  const shell = make(gate, hosts, undefined, sessions, undefined, projects, listing);
  await shell.hosts.load();
  await shell.projects.load();
  const { added } = await shell.projects.add({
    host: host!.id,
    path: "/srv/work",
    name: "Project",
  });
  expect(shell.tabs.newTerminalIn(added, undefined, "tmux").ok).toBe(true);
  const [pane] = await mount(shell);
  expect(launches).toContain("runtime-new");
  expect(pane!.spec).toMatchObject({ kind: "runtime", hostId: host!.id, project: added.id });
  const show = async (text: string) => {
    output(new TextEncoder().encode(text));
    await new Promise<void>((done) => pane!.terminal.write("", done));
  };
  await show(projectPrompt("[2001:db8::8]") + "cat year");
  expect(await pane!.complete()).toBe(false);
  pane!.acceptCompletion();
  expect(listing).not.toHaveBeenCalled();
  expect(writes).toEqual([]);
  await show(projectPrompt("[2001:db8::7]") + "cat lib++/lib");
  expect(await pane!.complete()).toBe(true);
  pane!.acceptCompletion();
  await expect.poll(() => writes).toEqual(["stdc++.so "]);
  await show(projectPrompt("[2001:db8::7]") + "cat year");
  expect(await pane!.complete()).toBe(true);
  pane!.acceptCompletion();
  await expect.poll(() => writes).toEqual(["stdc++.so ", "=2026/"]);
  await show("=2026/pa");
  expect(await pane!.complete()).toBe(true);
  pane!.acceptCompletion();
  await expect.poll(() => writes).toEqual(["stdc++.so ", "=2026/", "rt=2.md "]);
  expect(listing.mock.calls).toEqual([
    [added.id, "src/lib++"],
    [added.id, "src"],
    [added.id, "src/year=2026"],
  ]);
  expect(gate).toHaveBeenCalled();
});

it("runs startup on a newly created runtime and reattaches after link recovery without rerunning it", async () => {
  const hosts = fakeHosts();
  const snippets = fakeSnippets(() => ["snippet-1"]);
  await snippets.save({ name: "Startup", body: "startup-probe" });
  const {
    hosts: [host],
  } = await hosts.saveHost({ label: "Build", address: "reconnect.test", startup: ["snippet-1"] });
  const key = { instance: "tmux:123:456", runtimeId: "$1" };
  let status: ((value: LinkView) => void) | undefined;
  let drop: (() => void) | undefined;
  const kinds: string[] = [];
  const attachedKeys: (typeof key)[] = [];
  const writes: number[] = [];
  const sessions: SessionClient = {
    async open(spec, size, events) {
      kinds.push(spec.kind);
      if (spec.kind === "runtime-new") events.runtime?.created({ key, witness: 500 });
      if (spec.kind === "runtime") attachedKeys.push(spec.key);
      const session = await fakeSessions.open({ kind: "local", project: "home" }, size, events);
      drop = () => events.onExit(null, true);
      session.writeAutomatic = async (data) => {
        if (data.includes("startup-probe")) writes.push(session.id);
        return allowed;
      };
      // A reattach's client marks its first screen, which opens a cached pane.
      if (spec.kind === "runtime") setTimeout(() => events.onOutput(new Uint8Array(0)), 0);
      return session;
    },
  };
  const startup = vi.spyOn(snippets, "startup");
  const shell = make(() => allowed, hosts, snippets, sessions, {
    subscribe: (_id, listener) => {
      status = listener;
      return () => {};
    },
    reconnect: async () => {},
    cancel: async () => {},
    disable: async () => {},
  });
  await shell.hosts.load();
  shell.workspace.newTab(HOME_TERMINAL, { kind: "runtime-new", hostId: host!.id, label: "Build" });
  const [pane] = await mount(shell);
  const first = pane!.sessionId;
  await vi.waitFor(() => expect(writes).toEqual([first]));
  drop!();
  expect(pane!.getStatus().kind).toBe("cached");
  status!(reconnectingLink(1, Date.now()));
  status!(connectedLink());
  await vi.waitFor(() => expect(pane!.getStatus().kind).toBe("running"));
  expect(pane!.sessionId).not.toBe(first);
  expect(kinds).toEqual(["runtime-new", "runtime"]);
  expect(attachedKeys).toEqual([key]);
  expect(startup).toHaveBeenCalledOnce();
  expect(writes).toEqual([first]);
});

it.each([false, true])(
  "runs startup once and discards a pending send on reconnect (pending=%s)",
  async (pending) => {
    const hosts = fakeHosts();
    const snippets = fakeSnippets(() => ["snippet-1"]);
    await snippets.save({ name: "Startup", body: "startup-probe" });
    const {
      hosts: [host],
    } = await hosts.saveHost({ label: "Build", address: "reconnect.test", startup: ["snippet-1"] });
    const spec = specFor(host!);
    if (typeof spec === "string") throw new Error(spec);
    const startup = vi.spyOn(snippets, "startup");
    let release!: (verdict: typeof allowed) => void;
    const held = new Promise<typeof allowed>((resolve) => {
      release = resolve;
    });
    const gate = vi.fn<AgentsClient["gateInput"]>(() => (pending ? held : allowed));
    let drop!: () => void;
    const writes: { session: number; text: string }[] = [];
    const sessions: SessionClient = {
      async open(target, size, events) {
        drop = () => events.onExit(null, true);
        const opened = await fakeSessions.open(target, size, events);
        const write = opened.write.bind(opened);
        opened.write = (text) => {
          writes.push({ session: opened.id, text });
          return write(text);
        };
        return opened;
      },
    };
    const reconnect = vi.fn<() => Promise<void>>(async () => {});
    const shell = make(gate, hosts, snippets, sessions, {
      subscribe: () => () => {},
      reconnect,
      cancel: async () => {},
      disable: async () => {},
    });
    await shell.hosts.load();
    shell.tabs.connect(spec);
    const [pane] = await mount(shell);
    const first = pane!.sessionId;
    await vi.waitFor(() => expect(gate).toHaveBeenCalledOnce());
    await vi.waitFor(() =>
      expect(
        writes.filter((w) => w.session === first && w.text.includes("startup-probe")),
      ).toHaveLength(pending ? 0 : 1),
    );
    drop();
    expect(pane!.getStatus().kind).toBe("cached");
    pane!.reconnectNow();
    expect(reconnect).toHaveBeenCalledOnce();
    release(allowed);
    await vi.waitFor(() =>
      expect(shell.terminalInput.automaticInput.getSnapshot()).toMatchObject(
        pending ? [{ session: first, action: "Startup snippet", outcome: "skipped" }] : [],
      ),
    );
    expect(writes.filter((w) => w.text.includes("startup-probe"))).toHaveLength(pending ? 0 : 1);
    expect(startup).toHaveBeenCalledOnce();
    expect(gate).toHaveBeenCalledOnce();
  },
);
