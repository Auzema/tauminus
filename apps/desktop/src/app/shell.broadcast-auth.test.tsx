// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
// Broadcast at authentication prompts, against the fake shell's real screens:
// no getter is mocked, so each test proves one rule of ADR 0012 on its own.
import "@/app/styles.css";
import { afterEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { PaneTree } from "@/features/workspace/PaneTree.tsx";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHistory } from "@/ipc/fake-history.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { AppShell } from "./shell.ts";

const shells: AppShell[] = [];
afterEach(() => {
  for (const app of shells.splice(0)) app.dispose();
  vi.useRealTimers();
});

async function twoPanes() {
  const app = new AppShell({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    snippets: fakeSnippets(() => []),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  app.workspace.newTab(HOME_TERMINAL);
  app.commands.run("pane.splitRight");
  const [left, right] = paneIds(app.workspace.activeTab!.root);
  await render(
    <div style={{ width: 1200, height: 800 }}>
      <PaneTree
        workspace={app.workspace}
        tab={app.workspace.activeTab!}
        broadcast={app.broadcast}
      />
    </div>,
  );
  const one = app.workspace.terminal(left!)!;
  const two = app.workspace.terminal(right!)!;
  for (const pane of [one, two]) {
    // oxlint-disable-next-line no-await-in-loop -- each pane starts on its own
    await vi.waitFor(() =>
      expect(pane.terminal.buffer.active.getLine(0)?.translateToString()).toContain("$"),
    );
  }
  return { app, one, two };
}
/** Starts the broadcast, and proves the command ran: a negative assertion must not pass because it was unavailable. */
function broadcastTab(app: AppShell) {
  expect(app.commands.run("broadcast.tab")).toEqual({ status: "ran" });
}
const write = (
  pane: { terminal: { write: (s: string, done: () => void) => void } },
  text: string,
) =>
  new Promise<void>((resolve) => {
    pane.terminal.write(text, resolve);
  });

const identity = (shell: string) => "\x1b]1337;ShellIntegrationVersion=25;shell=" + shell + "\x07";
const ghost = () => document.querySelector(".terminal-history-suggestion")?.textContent;

describe("broadcast at authentication prompts", () => {
  it("uses the saved SSH pane's live shell integration identity and drops history on lock", async () => {
    const recentCommands = vi.fn<(host: string) => Promise<string[]>>(async () => ["git status"]);
    const app = new AppShell({
      sessions: fakeSessions,
      hosts: fakeHosts(),
      vault: fakeVault(),
      history: { ...fakeHistory(), recentCommands },
      userAgent: "test",
      storage: localStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    shells.push(app);
    await app.vault.create("correct horse");
    app.connect({
      kind: "host",
      hostId: "db",
      label: "Database",
      target: {
        destination: { user: "ops", host: "reconnect.test", port: 22 },
        route: { kind: "direct" },
      },
    });
    const pane = app.activeController()!;
    await render(
      <div style={{ width: 1000, height: 800 }}>
        <PaneTree
          workspace={app.workspace}
          tab={app.workspace.activeTab!}
          broadcast={app.broadcast}
        />
      </div>,
    );
    await vi.waitFor(() => expect(pane.status.kind).toBe("running"));
    const prompt = "\r\n\x1b]133;A\x07$ \x1b]133;B\x07git";
    await write(pane, prompt);
    await write(pane, identity("fish") + prompt);
    expect(recentCommands).not.toHaveBeenCalled();
    await write(pane, identity("bash") + prompt);
    await vi.waitFor(() => expect(ghost()).toBe(" status"));
    expect(recentCommands).toHaveBeenCalledWith("db");
    await write(pane, identity("fish") + prompt);
    await vi.waitFor(() => expect(ghost()).toBeUndefined());
    await write(pane, identity("sh") + prompt);
    await vi.waitFor(() => expect(ghost()).toBe(" status"));
    await app.vault.lock();
    await vi.waitFor(() => expect(ghost()).toBeUndefined());
  });

  it.each(["terminal", "agent"] as const)(
    "checks eligible history at marked %s and password prompts",
    async (kind) => {
      const recentCommands = vi.fn<(host: string) => Promise<string[]>>(async () => [
        "Password: example",
      ]);
      const app = new AppShell({
        sessions: fakeSessions,
        hosts: fakeHosts(),
        vault: fakeVault(),
        history: { ...fakeHistory(), recentCommands },
        userAgent: "test",
        storage: localStorage,
        root: document.documentElement,
        clipboard: undefined,
      });
      shells.push(app);
      await app.vault.create("correct horse");
      app.workspace.newTab(
        { ...HOME_TERMINAL, kind },
        { kind: "local", project: "home", shell: "/bin/bash" },
      );
      const tab = app.workspace.activeTab!;
      const pane = app.activeController()!;
      await render(
        <div style={{ width: 1000, height: 800 }}>
          <PaneTree workspace={app.workspace} tab={tab} broadcast={app.broadcast} />
        </div>,
      );
      await vi.waitFor(() => expect(pane.status.kind).toBe("running"));
      // Running means open returned. Wait for xterm to parse the fake shell's
      // initial prompt before injecting a marked command line into its buffer.
      const buffer = pane.terminal.buffer.active;
      const currentLine = () =>
        buffer.getLine(buffer.baseY + buffer.cursorY)?.translateToString(true);
      await vi.waitFor(() => expect(currentLine()?.trimEnd()).toBe("$"), { timeout: 5000 });
      const screen = pane.terminal.element!.querySelector(".xterm-screen")!;
      await vi.waitFor(() => {
        expect(screen.getBoundingClientRect().height).toBeGreaterThan(100);
        expect(screen.getBoundingClientRect().width).toBeGreaterThan(200);
      });
      const decorated = vi.spyOn(pane.terminal, "registerDecoration");
      const live = () =>
        decorated.mock.results.flatMap(({ value }) => (value && !value.isDisposed ? [value] : []));
      await write(pane, "\r\n\x1b]133;A\x07$ \x1b]133;B\x07Pass");
      expect(currentLine()).toBe("$ Pass");
      expect(pane.atSecretPrompt).toBe(false);
      await vi.waitFor(() => expect(live()).toHaveLength(kind === "terminal" ? 1 : 0));
      expect(recentCommands.mock.calls.length > 0).toBe(kind === "terminal");
      const registrations = decorated.mock.calls.length;
      await write(pane, "word:");
      expect(pane.atSecretPrompt).toBe(true);
      await vi.waitFor(() => expect(live()).toHaveLength(0));
      expect(decorated.mock.calls).toHaveLength(registrations);
      const sent = vi.spyOn(pane, "type");
      pane.focus();
      await userEvent.keyboard("{End}");
      expect(sent.mock.calls.map(([key]) => key)).toContain("\x1b[F");
      expect(sent.mock.calls.map(([key]) => key)).not.toContain(" example");
    },
  );

  it("keeps a skipped source's list, then names a skipped authentication peer on accept", async () => {
    const { app, one, two } = await twoPanes();
    const [left, right] = paneIds(app.workspace.activeTab!.root);
    app.workspace.focusPane(left!);
    await write(one, "\r\n\x1b]133;A\x07$ \x1b]133;B\x07git sta");
    expect(await one.complete()).toBe(true);
    const entry = one.getCompletion()!.items.findIndex((item) => item.name === "status");
    expect(entry).toBeGreaterThanOrEqual(0);
    broadcastTab(app);
    const source = vi.spyOn(one, "type");
    const peer = vi.spyOn(two, "typeShared");
    const notices: string[] = [];
    app.onToast((message) => notices.push(message));
    app.workspace.focusPane(right!);
    one.acceptCompletion(entry);
    expect(source).not.toHaveBeenCalled();
    expect(peer).not.toHaveBeenCalled();
    expect(one.getCompletion()).toBeDefined();
    expect(notices.at(-1)).toContain(left);
    app.workspace.focusPane(left!);
    await write(two, "\r\n[sudo] password for me: ");
    one.acceptCompletion(entry);
    expect(source).toHaveBeenCalledWith("tus ");
    expect(peer).not.toHaveBeenCalled();
    expect(notices.at(-1)).toContain(right);
  });

  it("keeps a password typed at the source's real sudo prompt in that pane", async () => {
    const { app, one, two } = await twoPanes();
    one.terminal.input("sudo\r");
    await vi.waitFor(() => expect(one.atSecretPrompt).toBe(true));
    broadcastTab(app);
    const typed = vi.spyOn(two, "typeShared");
    for (const key of "hunter2\r") one.terminal.input(key);
    expect(typed).not.toHaveBeenCalled();
  });

  it("keeps the rest of a secret local once a * echo hides the prompt", async () => {
    const { app, one, two } = await twoPanes();
    await write(one, "\r\n[sudo] password for me: ");
    broadcastTab(app);
    vi.spyOn(one, "type").mockImplementation(() => {});
    const typed = vi.spyOn(two, "typeShared");
    one.terminal.input("h");
    await write(one, "*");
    await write(one, " no longer reads as a prompt");
    one.terminal.input("u");
    expect(typed).not.toHaveBeenCalled();
  });

  it("ends a pane's latch when its prompt goes away without Enter", async () => {
    const { app, one, two } = await twoPanes();
    await write(one, "\r\n[sudo] password for me: ");
    broadcastTab(app);
    one.terminal.input("p");
    await write(one, "\r\nsudo: timed out reading password\r\n$ ");
    expect(one.atSecretPrompt).toBe(false);
    const toOne = vi.spyOn(one, "typeShared");
    two.terminal.input("l");
    expect(toOne).toHaveBeenCalledWith("l");
    const toTwo = vi.spyOn(two, "typeShared");
    one.terminal.input("s");
    expect(toTwo).toHaveBeenCalledWith("s");
  });

  it("does not take a shell prompt in a folder named secrets for a password prompt", async () => {
    const { app, one, two } = await twoPanes();
    await write(two, "\r\n~/k8s/secrets> ");
    broadcastTab(app);
    const toTwo = vi.spyOn(two, "typeShared");
    one.terminal.input("l");
    expect(toTwo).toHaveBeenCalledWith("l");
  });

  it("keeps Ctrl+C at the source's prompt local, and skips a destination at one", async () => {
    const { app, one, two } = await twoPanes();
    one.terminal.input("sudo\r");
    await vi.waitFor(() => expect(one.atSecretPrompt).toBe(true));
    broadcastTab(app);
    const toTwo = vi.spyOn(two, "interrupt");
    one.terminal.input("\u0003");
    expect(toTwo).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(one.atSecretPrompt).toBe(false));
    const toOne = vi.spyOn(one, "interrupt");
    await write(one, "\r\n[sudo] password for me: ");
    two.terminal.input("\u0003");
    expect(toOne).not.toHaveBeenCalled();
  });

  it("holds keys after a password line, so a retry typed ahead stays local", async () => {
    const { app, one, two } = await twoPanes();
    await write(one, "\r\n[sudo] password for me: ");
    broadcastTab(app);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    // xterm drains writes on timers, which are fake now: step them 1 ms at a
    // time, well inside the 500 ms hold.
    const step = async (text: string) => {
      const pending = { done: false };
      one.terminal.write(text, () => {
        pending.done = true;
      });
      // oxlint-disable-next-line no-await-in-loop -- one fake millisecond per step
      for (let i = 0; i < 100 && !pending.done; i++) await vi.advanceTimersByTimeAsync(1);
    };
    // Only the screen speaks for the host here, as sudo would: keep the
    // fake shell from running the password as a command.
    vi.spyOn(one, "type").mockImplementation(() => {});
    const typed = vi.spyOn(two, "typeShared");
    one.terminal.input("wrong\r");
    await step("\r\nSorry, try again.\r\n");
    one.terminal.input("right");
    await step("[sudo] password for me: ");
    await vi.advanceTimersByTimeAsync(600);
    one.terminal.input("\r");
    expect(typed).not.toHaveBeenCalled();
  });

  it("reports each kind of skip at most every 2 s, each on its own clock", async () => {
    const { app, one, two } = await twoPanes();
    two.terminal.input("sudo\r");
    await vi.waitFor(() => expect(two.atSecretPrompt).toBe(true));
    broadcastTab(app);
    const notes = vi.spyOn(app.hosts, "notify");
    let now = 10_000;
    const clock = vi.spyOn(Date, "now").mockImplementation(() => now);
    one.terminal.input("a");
    one.terminal.input("b");
    now += 1999;
    one.terminal.input("c");
    now += 1;
    one.terminal.input("d");
    clock.mockRestore();
    expect(notes.mock.calls.map(([message]) => message)).toEqual([
      expect.stringContaining("waiting for authentication"),
      expect.stringContaining("waiting for authentication"),
    ]);
  });
});
