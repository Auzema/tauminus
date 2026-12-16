// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { PaneTree } from "@/features/workspace/PaneTree.tsx";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { SessionClient } from "@/ipc/index.ts";

import { Workbench } from "@/app/workbench.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

function shell(hosts = fakeHosts(), sessions: SessionClient = fakeSessions): Workbench {
  const made = new Workbench({
    gateInput: () => ({ kind: "allowed" }),
    sessions,
    hosts,
    vault: fakeVault(),
    snippets: fakeSnippets(() => []),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  return made;
}

/**
 * Sessions whose shells never get a key, so only what a test writes speaks
 * for the host. The fake shell answers `sudo` and a password by itself, and
 * its output reaches the screen on its own schedule, racing the test's writes.
 */
const deaf: SessionClient = {
  ...fakeSessions,
  async open(spec, size, events) {
    const session = await fakeSessions.open(spec, size, events);
    vi.spyOn(session, "write").mockResolvedValue();
    return session;
  },
};

/** Shows the active tab, so its panes open their sessions. */
async function show(app: Workbench) {
  const tab = app.workspace.activeTab;
  if (!tab) throw new Error("no tab");
  return render(
    <div style={{ width: 1200, height: 800 }}>
      <PaneTree workspace={app.workspace} tab={tab} broadcast={app.terminalInput.broadcast} />
    </div>,
  );
}

/**
 * A split of two running panes, `one` the source, with `two`'s shared keys
 * recorded and its prompt plain. Timers are fake: call inside try/finally.
 */
async function heldSplit() {
  // Only the screen speaks for the host, as sudo would: the fake shell
  // must not run a password as a command.
  const app = shell(undefined, deaf);
  app.workspace.newTab(HOME_TERMINAL);
  app.commands.run("pane.splitRight");
  const [left, right] = paneIds(app.workspace.activeTab!.root);
  await show(app);
  const one = app.workspace.terminal(left!)!;
  const two = app.workspace.terminal(right!)!;
  await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
  const typed = vi.spyOn(two, "typeShared").mockImplementation(() => {});
  vi.spyOn(two, "atSecretPrompt", "get").mockReturnValue(false);
  app.workspace.focusPane(left!);
  // xterm drains writes on timers, which are fake: step them 1 ms at a time.
  const write = async (text: string) => {
    const pending = { done: false };
    one.terminal.write(text, () => {
      pending.done = true;
    });
    // oxlint-disable-next-line no-await-in-loop -- one fake millisecond per step
    for (let i = 0; i < 100 && !pending.done; i++) await vi.advanceTimersByTimeAsync(1);
  };
  const on = () => app.terminalInput.broadcast.set([left!, right!]);
  const sent = () => typed.mock.calls.map(([d]) => d);
  return { app, one, write, on, sent };
}

describe("Workbench broadcast", () => {
  it("types into running peers in the same tab", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    app.commands.run("pane.splitRight");
    const tab = app.workspace.activeTab!;
    const [left, right] = paneIds(tab.root);
    await show(app);
    const one = app.workspace.terminal(left!)!;
    const two = app.workspace.terminal(right!)!;
    await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(one.getStatus().kind).toBe("running"));
    const typed = vi.spyOn(two, "typeShared");
    app.commands.run("broadcast.tab");
    expect(app.terminalInput.broadcast.getSnapshot().size).toBe(2);

    one.terminal.input("ls");
    expect(typed).toHaveBeenCalledWith("ls");

    // A pane of another tab, though added, gets nothing from this one.
    app.workspace.newTab(HOME_TERMINAL);
    const other = app.workspace.activeTab!.focused;
    app.terminalInput.broadcast.toggle(other);
    const elsewhere = vi.spyOn(app.workspace.terminal(other)!, "type");
    one.terminal.input("x");
    expect(elsewhere).not.toHaveBeenCalled();

    // A closed pane leaves at once.
    app.workspace.closePane(right);
    expect(app.terminalInput.broadcast.has(right!)).toBe(false);
  });

  it("sends broadcast input only after a saved peer finishes opening", async () => {
    let finishOpen!: () => void;
    const ready = new Promise<void>((resolve) => {
      finishOpen = resolve;
    });
    const writes: string[] = [];
    const app = shell(undefined, {
      ...fakeSessions,
      open: async (spec, size, events) => {
        if (spec.kind !== "telnet") return fakeSessions.open(spec, size, events);
        await ready;
        const session = await fakeSessions.open(spec, size, events);
        const write = session.write.bind(session);
        vi.spyOn(session, "write").mockImplementation((data) => {
          writes.push(data);
          return write(data);
        });
        return session;
      },
    });
    app.workspace.newTab(HOME_TERMINAL);
    app.workspace.split("row", { kind: "telnet", hostId: "web", label: "web" });
    const [left, right] = paneIds(app.workspace.activeTab!.root);
    await show(app);
    const source = app.workspace.terminal(left!)!;
    const peer = app.workspace.terminal(right!)!;
    await vi.waitFor(() => expect(source.status.kind).toBe("running"));
    expect(peer.status.kind).toBe("starting");
    app.commands.run("broadcast.tab");
    expect(app.terminalInput.broadcast.getSnapshot().size).toBe(2);
    source.terminal.input("early", true);
    finishOpen();
    await vi.waitFor(() => expect(peer.status.kind).toBe("running"));
    source.terminal.input("ready", true);
    await expect.poll(() => writes.join("")).toBe("ready");
  });

  it("drops held and new broadcast input from a lost saved pane", async () => {
    let drop: (() => void) | undefined;
    const app = shell(undefined, {
      open(spec, size, events) {
        if (spec.kind === "host") drop = () => events.onExit(null, true);
        return fakeSessions.open(spec, size, events);
      },
    });
    app.workspace.newTab(HOME_TERMINAL, {
      kind: "host",
      hostId: "db",
      label: "Database",
      target: {
        destination: { user: "ops", host: "reconnect.test", port: 22 },
        route: { kind: "direct" },
      },
    });
    app.workspace.split("row", { kind: "local", project: "home" });
    const [left, right] = paneIds(app.workspace.activeTab!.root);
    await show(app);
    const source = app.workspace.terminal(left!)!;
    const target = app.workspace.terminal(right!)!;
    await vi.waitFor(() => expect(source.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(target.getStatus().kind).toBe("running"));
    const typed = vi.spyOn(target, "typeShared");
    const interrupted = vi.spyOn(target, "interrupt");
    app.commands.run("broadcast.tab");
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      source.terminal.input("before\r");
      source.terminal.input("pending");
      expect(typed.mock.calls).toEqual([["before\r"]]);
      drop?.();
      expect(source.getStatus().kind).toBe("cached");
      source.terminal.input("must stay local\r", true);
      source.terminal.input("\u0003", true);
      await vi.advanceTimersByTimeAsync(600);
      expect(typed.mock.calls).toEqual([["before\r"]]);
      expect(interrupted).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the keys a click or wheel makes in their pane", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    app.commands.run("pane.splitRight");
    const [left, right] = paneIds(app.workspace.activeTab!.root);
    await show(app);
    const one = app.workspace.terminal(left!)!;
    const two = app.workspace.terminal(right!)!;
    await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
    app.commands.run("broadcast.tab");
    const typed = vi.spyOn(two, "typeShared");
    // xterm.js makes these keys while it handles the event, as here.
    const inner = one.terminal.element?.querySelector(".xterm-screen");
    inner?.addEventListener("wheel", () => one.terminal.input("\u001b[A"), {
      once: true,
    });
    inner?.dispatchEvent(new WheelEvent("wheel", { deltaY: 100, bubbles: true }));
    expect(typed).not.toHaveBeenCalled();
    // Text an IME commits on its own timer, after the event, is the user's.
    one.terminal.input("tiếng");
    expect(typed).toHaveBeenCalledWith("tiếng");
  });

  it("keeps a whole secret local even when another pane asks and the source echoes *", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const app = shell(undefined, deaf);
      app.workspace.newTab(HOME_TERMINAL);
      app.commands.run("pane.splitRight");
      const [left, right] = paneIds(app.workspace.activeTab!.root);
      await show(app);
      const one = app.workspace.terminal(left!)!;
      const two = app.workspace.terminal(right!)!;
      await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
      app.commands.run("broadcast.tab");
      const typed = vi.spyOn(two, "typeShared").mockImplementation(() => {});
      const asks = vi.spyOn(two, "atSecretPrompt", "get").mockReturnValue(false);
      // Typed ahead of the prompt: held, then judged once it shows.
      one.terminal.input("sudo ls\r");
      one.terminal.input("h");
      expect(typed.mock.calls.map(([d]) => d)).toEqual(["sudo ls\r"]);
      await new Promise<void>((resolve) => {
        one.terminal.write("\r\n[sudo] password for me: ", resolve);
      });
      asks.mockReturnValue(true);
      vi.advanceTimersByTime(600);
      for (const key of ["u", "n", "\r"]) {
        one.terminal.input(key);
        // oxlint-disable-next-line no-await-in-loop -- each echo lands before the next key
        await new Promise<void>((resolve) => {
          one.terminal.write("*", resolve);
        });
      }
      expect(typed.mock.calls.map(([d]) => d)).toEqual(["sudo ls\r"]);
      // After Enter the secret is over: the shell shows its prompt, and once
      // the hold passes, keys go again.
      one.terminal.write("\r\n$ ");
      await vi.advanceTimersByTimeAsync(600);
      expect(one.atSecretPrompt).toBe(false);
      asks.mockReturnValue(false);
      one.terminal.input("x");
      expect(typed.mock.calls.map(([d]) => d)).toEqual(["sudo ls\r", "x"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a held password local when its prompt came and went within the hold", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const app = shell(undefined, deaf);
      app.workspace.newTab(HOME_TERMINAL);
      app.commands.run("pane.splitRight");
      const [left, right] = paneIds(app.workspace.activeTab!.root);
      await show(app);
      const one = app.workspace.terminal(left!)!;
      const two = app.workspace.terminal(right!)!;
      await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
      app.commands.run("broadcast.tab");
      const typed = vi.spyOn(two, "typeShared").mockImplementation(() => {});
      vi.spyOn(two, "atSecretPrompt", "get").mockReturnValue(false);
      // xterm drains its write queue on timers, which are fake here: step
      // them 1 ms at a time, well inside the 500 ms hold.
      const write = async (text: string) => {
        const pending = { done: false };
        one.terminal.write(text, () => {
          pending.done = true;
        });
        // oxlint-disable-next-line no-await-in-loop -- one fake millisecond per step
        for (let i = 0; i < 100 && !pending.done; i++) await vi.advanceTimersByTimeAsync(1);
      };

      // The prompt is drawn, the password is pasted, sudo accepts it: all
      // inside the hold, so the release sees a plain prompt again.
      one.terminal.input("sudo -v\r");
      await write("\r\n[sudo] password for me: ");
      one.terminal.input("s3cret\r");
      await write("\r\n$ ");
      await vi.advanceTimersByTimeAsync(600);
      expect(typed.mock.calls.map(([d]) => d)).toEqual(["sudo -v\r"]);
      // That line ended a secret, so the next keys are held too; let it pass.
      await vi.advanceTimersByTimeAsync(600);

      // Typed ahead of the prompt this time: the screen watcher still sees it.
      one.terminal.input("sudo -v\r");
      one.terminal.input("t0ken\r");
      await write("\r\n[sudo] password for me: ");
      await write("\r\n$ ");
      await vi.advanceTimersByTimeAsync(600);
      expect(typed.mock.calls.map(([d]) => d)).toEqual(["sudo -v\r", "sudo -v\r"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps keys typed while maximised local when a hold from before ends after restore", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const app = shell();
      app.workspace.newTab(HOME_TERMINAL);
      app.commands.run("pane.splitRight");
      const [left, right] = paneIds(app.workspace.activeTab!.root);
      await show(app);
      const one = app.workspace.terminal(left!)!;
      const two = app.workspace.terminal(right!)!;
      await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
      app.commands.run("broadcast.tab");
      const typed = vi.spyOn(two, "typeShared").mockImplementation(() => {});
      vi.spyOn(two, "atSecretPrompt", "get").mockReturnValue(false);
      app.workspace.focusPane(left!);

      // The line goes out and starts the hold; the keys after it wait.
      one.terminal.input("ls\r");
      app.tabs.toggleMaximize();
      expect(app.getState().maximized).toBe(app.workspace.activeTab!.id);
      one.terminal.input("p");
      app.tabs.toggleMaximize();
      expect(app.getState().maximized).toBeUndefined();
      one.terminal.input("q");
      await vi.advanceTimersByTimeAsync(600);
      // The key typed while broadcast was paused stays in its pane; the one
      // typed after the restore goes.
      expect(typed.mock.calls.map(([d]) => d)).toEqual(["ls\r", "q"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps keys typed while broadcast was off local when it is back on before the hold ends", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const app = shell();
      app.workspace.newTab(HOME_TERMINAL);
      app.commands.run("pane.splitRight");
      const [left, right] = paneIds(app.workspace.activeTab!.root);
      await show(app);
      const one = app.workspace.terminal(left!)!;
      const two = app.workspace.terminal(right!)!;
      await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
      app.terminalInput.broadcast.set([left!, right!]);
      const typed = vi.spyOn(two, "typeShared").mockImplementation(() => {});
      vi.spyOn(two, "atSecretPrompt", "get").mockReturnValue(false);

      one.terminal.input("ls\r");
      app.terminalInput.broadcast.clear();
      one.terminal.input("p");
      app.terminalInput.broadcast.set([left!, right!]);
      one.terminal.input("q");
      await vi.advanceTimersByTimeAsync(600);
      expect(typed.mock.calls.map(([d]) => d)).toEqual(["ls\r", "q"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("holds the keys after a line sent while maximised, so a password typed after restore stays local", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const app = shell(undefined, deaf);
      app.workspace.newTab(HOME_TERMINAL);
      app.commands.run("pane.splitRight");
      const [left, right] = paneIds(app.workspace.activeTab!.root);
      await show(app);
      const one = app.workspace.terminal(left!)!;
      const two = app.workspace.terminal(right!)!;
      await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
      app.commands.run("broadcast.tab");
      const typed = vi.spyOn(two, "typeShared").mockImplementation(() => {});
      vi.spyOn(two, "atSecretPrompt", "get").mockReturnValue(false);
      app.workspace.focusPane(left!);
      const write = async (text: string) => {
        const pending = { done: false };
        one.terminal.write(text, () => {
          pending.done = true;
        });
        // oxlint-disable-next-line no-await-in-loop -- one fake millisecond per step
        for (let i = 0; i < 100 && !pending.done; i++) await vi.advanceTimersByTimeAsync(1);
      };

      app.tabs.toggleMaximize();
      one.terminal.input("sudo -v\r");
      app.tabs.toggleMaximize();
      // Typed ahead of the prompt, after the restore: held, then judged.
      one.terminal.input("s3cret\r");
      expect(typed).not.toHaveBeenCalled();
      await write("\r\n[sudo] password for me: ");
      await vi.advanceTimersByTimeAsync(600);
      expect(typed).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("holds after a local line queued behind a broadcast one, so a password typed ahead stays local", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const { app, one, write, on, sent } = await heldSplit();
      on();
      one.terminal.input("ls\r");
      app.terminalInput.broadcast.clear();
      one.terminal.input("sudo -v\r");
      on();
      // The first hold ends with no prompt: the local line goes, and its own
      // hold starts.
      await vi.advanceTimersByTimeAsync(600);
      one.terminal.input("s3cret\r");
      await write("\r\n[sudo] password for me: ");
      await vi.advanceTimersByTimeAsync(600);
      expect(sent()).toEqual(["ls\r"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("holds after a line typed while broadcast was off, so a password typed after it turns on stays local", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const { one, write, on, sent } = await heldSplit();
      one.terminal.input("sudo -v\r");
      on();
      one.terminal.input("s3cret\r");
      await write("\r\n[sudo] password for me: ");
      await vi.advanceTimersByTimeAsync(600);
      expect(sent()).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a password typed ahead local when its prompt and the reply after it come in one chunk", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const { one, write, on, sent } = await heldSplit();
      on();
      one.terminal.input("sudo -v\r");
      one.terminal.input("s3cret\r");
      // sudo reads the password already typed and goes on at once: the
      // screen after this one parse shows only the shell's next prompt.
      await write("\r\n[sudo] password for me: \r\n$ ");
      expect(one.atSecretPrompt).toBe(false);
      await vi.advanceTimersByTimeAsync(600);
      expect(sent()).toEqual(["sudo -v\r"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a password local when other output moved its prompt off the cursor's line first", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const { one, write, on, sent } = await heldSplit();
      on();
      one.terminal.input("sudo -v\r");
      // A background job prints in the same chunk as the prompt, before any key.
      await write("\r\n[sudo] password for me: \r\n[job] rebuilt\r\n");
      one.terminal.input("s3cret\r");
      await vi.advanceTimersByTimeAsync(600);
      expect(sent()).toEqual(["sudo -v\r"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("holds again after a held local line met a prompt, so a retry typed ahead stays local", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const { app, one, write, on, sent } = await heldSplit();
      on();
      one.terminal.input("sudo -v\r");
      app.terminalInput.broadcast.clear();
      await write("\r\n[sudo] password for me: ");
      // The password, typed while broadcast was off: held, then kept local.
      one.terminal.input("wrong\r");
      await write("\r\n");
      await vi.advanceTimersByTimeAsync(600);
      on();
      // Typed ahead of the retry prompt.
      one.terminal.input("right\r");
      await write("Sorry, try again.\r\n[sudo] password for me: ");
      await vi.advanceTimersByTimeAsync(600);
      expect(sent()).toEqual(["sudo -v\r"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("reports drift on restore only for peers a key could reach when it was typed", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const { app, one, on, sent } = await heldSplit();
      const toasts: string[] = [];
      app.onToast((message) => toasts.push(message));
      on();
      one.terminal.input("ls\r");
      app.terminalInput.broadcast.clear();
      // Queued while broadcast is off: no pane could get it.
      one.terminal.input("p");
      on();
      app.tabs.toggleMaximize();
      await vi.advanceTimersByTimeAsync(600);
      app.tabs.toggleMaximize();
      expect(toasts).toEqual([]);

      // Queued while broadcast is on, released while maximised: the peer
      // misses it, and the restore says so.
      await vi.advanceTimersByTimeAsync(600);
      one.terminal.input("ls\r");
      one.terminal.input("q");
      app.tabs.toggleMaximize();
      await vi.advanceTimersByTimeAsync(600);
      app.tabs.toggleMaximize();
      expect(sent()).toEqual(["ls\r", "ls\r"]);
      expect(toasts).toEqual(["Broadcast resumed. Input lines differ in 1 pane"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("skips a pane asking for authentication and clears its latch on reconnect", async () => {
    const hosts = fakeHosts();
    await hosts.saveHost({
      label: "router",
      address: "10.0.0.1",
      protocol: "telnet",
    });
    const app = shell(hosts);
    await app.hosts.load();
    app.tabs.connectHost(app.hosts.getSnapshot().view.hosts[0]!);
    app.commands.run("pane.splitRight");
    const [left, right] = paneIds(app.workspace.activeTab!.root);
    await show(app);
    const two = app.workspace.terminal(left!)!;
    const one = app.workspace.terminal(right!)!;
    await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(one.getStatus().kind).toBe("running"));
    app.commands.run("broadcast.tab");
    const asks = vi.spyOn(two, "atSecretPrompt", "get").mockReturnValue(true);
    const typed = vi.spyOn(two, "typeShared");
    one.terminal.input("x");
    expect(typed).not.toHaveBeenCalled();
    two.terminal.input("p");

    // The router's link drops mid-secret, and it comes back at a plain prompt.
    two.type("\rdrop\r");
    await vi.waitFor(() => expect(two.getStatus().kind).toBe("failed"));
    two.retry();
    await vi.waitFor(() => expect(two.getStatus().kind).toBe("running"));
    asks.mockReturnValue(false);
    one.terminal.input("w");
    expect(typed).toHaveBeenCalledExactlyOnceWith("w");
  });

  it("a snippet sent to an open pane leaves broadcast off and the workspace intact", async () => {
    const app = shell(fakeHosts());
    app.workspace.newTab(HOME_TERMINAL);
    app.workspace.split("row");
    await show(app);
    const targets = app.terminalTools.snippetTargets();
    await vi.waitFor(() =>
      expect(
        app.terminalTools.snippetTargets().every((target) => target.session !== undefined),
      ).toBe(true),
    );
    const selected = app.terminalTools.snippetTargets()[0]!;
    await app.terminalTools.sendSnippet(
      selected,
      "uptime\r",
      false,
      () => {},
      () => true,
    );
    expect(app.terminalTools.snippetTargets().map((t) => t.pane)).toEqual(
      targets.map((t) => t.pane),
    );
    expect(app.terminalInput.broadcast.getSnapshot().size).toBe(0);
  });
});
