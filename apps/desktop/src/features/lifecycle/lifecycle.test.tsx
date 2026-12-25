// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { EditorPane } from "@/features/editor/EditorPane.tsx";
import { EditorStore, type EditorFiles } from "@/features/editor/editor-store.ts";
import { viewOf } from "@/features/editor/test-support.tsx";
import { specFor } from "@/features/workspace/session-place.ts";
import { tooltipText } from "@/design/Tooltip.tsx";
import { resetTheme } from "@/design/test-support.tsx";
import { SettingsDialog } from "@/features/settings-dialog/SettingsDialog.tsx";
import { NO_TRAY_CLOSE_REASON } from "@/features/settings-dialog/catalog.ts";
import { FakeLifecycle } from "@/ipc/fake-lifecycle.ts";
import { FakeProjectFilesClient } from "@/ipc/fake-project-files.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeUpdates } from "@/ipc/fake-updates.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type {
  FilesClient,
  ForwardsClient,
  HostLinkClient,
  HostView,
  SessionClient,
  SettingsClient,
  TerminalSession,
  TransferView,
  UpdatesClient,
} from "@/ipc/index.ts";

import { QuitDialog } from "./QuitDialog.tsx";
import { computeQuitImpact, type QuitImpact } from "./quit-impact.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
  resetTheme();
});

function makeHost(id: string, label: string): HostView {
  return {
    id,
    label,
    address: `${label}.example`,
    notes: "",
    favourite: false,
    group: null,
    tags: [],
    settings: {},
    target: null,
    sshPort: 22,
    problem: null,
    forwardsAgent: false,
    forwards: [],
    startup: [],
    protocol: "ssh",
  };
}

function makeFakeSessions() {
  let nextId = 1;
  const closed: string[] = [];
  const client: SessionClient = {
    async localShells() {
      return [];
    },
    async open(): Promise<TerminalSession> {
      const id = String(nextId++);
      return {
        id,
        async write() {},
        async writeBytes() {},
        async resize() {},
        async acknowledge() {},
        async close() {
          closed.push(id);
        },
      };
    },
  };
  return { client, closed };
}

function makeShell(
  options: {
    trayAvailable?: boolean;
    linuxTrayFallback?: boolean;
    settings?: SettingsClient;
    files?: FilesClient;
    forwards?: ForwardsClient;
    hosts?: HostView[];
    hostLinks?: HostLinkClient;
    updates?: UpdatesClient;
  } = {},
) {
  const settings = options.settings ?? fakeSettings();
  const { client: sessions, closed } = makeFakeSessions();
  let closeChoice: "tray" | "quit" = "tray";
  let minChoice: "taskbar" | "tray" = "taskbar";

  const lifecycle = new FakeLifecycle({
    trayAvailable: options.trayAvailable ?? true,
    linuxTrayFallback: options.linuxTrayFallback ?? false,
    closeSetting: () => closeChoice,
    minimizeSetting: () => minChoice,
  });

  const hostsClient = fakeHosts();
  if (options.hosts) {
    const seeded = options.hosts;
    hostsClient.list = async () => ({
      hosts: seeded,
      groups: [],
      order: seeded.map((h) => h.id),
      revision: 1,
    });
  }

  const shell = new Workbench({
    sessions,
    hosts: hostsClient,
    ...(options.hostLinks ? { hostLinks: options.hostLinks } : {}),
    vault: fakeVault(),
    ...(options.files ? { files: options.files } : {}),
    ...(options.forwards ? { forwards: options.forwards } : {}),
    ...(options.updates ? { updates: options.updates } : {}),
    userAgent: "Mozilla/5.0 (X11; Linux x86_64)",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
    settings,
    lifecycle,
  });

  shell.subscribe(() => {
    closeChoice = shell.settings.closeBehavior;
    minChoice = shell.settings.minimizeBehavior;
  });
  shells.push(shell);
  return { shell, lifecycle, settings, closed };
}

function pendingTransfers() {
  let resolve!: (rows: TransferView[]) => void;
  const promise = new Promise<TransferView[]>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

/** An editor with src/app.ts open and still saved, mounted beside the app. */
/** Opens the file; a write waits for `written`, when given. */
async function openFile(shell: Workbench, written?: Promise<void>) {
  const files = new FakeProjectFilesClient();
  await files.create("p", "src", "dir");
  await files.write("p", "src/app.ts", "const a = 1;\n");
  const client: EditorFiles = {
    read: (project, path) => files.read(project, path),
    readRange: (project, path, offset, length) => files.readRange(project, path, offset, length),
    write: async (project, _scope, path, text, options) => {
      await written;
      return files.save(project, path, text, options.expected);
    },
  };
  const editor = new EditorStore();
  editor.open({
    projectId: "p",
    projectName: "Work",
    host: "This computer",
    hostId: null,
    scope: { host: null, root: "/p", context: "test" },
    files: client,
    path: "src/app.ts",
  });
  await render(
    <>
      <Root shell={shell} editor={editor} />
      <div style={{ position: "relative", width: 640, height: 360 }}>
        <EditorPane store={editor} projectId="p" shell={shell} />
      </div>
    </>,
  );
  await viewOf("src/app.ts");
  return editor;
}

/** Types into the file; by the view, as a dialog over the app holds the focus. */
async function makeDirty(editor: EditorStore) {
  const view = await viewOf("src/app.ts");
  view.dispatch({ changes: { from: view.state.doc.length, insert: "x" } });
  await expect.poll(() => editor.getSnapshot().docs.get("p")?.dirty).toBe(true);
}

/** Starts a save, then undoes the edit: the text is the saved one, the write still runs. */
async function undoWhileSaving(editor: EditorStore) {
  await makeDirty(editor);
  void editor.save("p");
  const view = await viewOf("src/app.ts");
  const end = view.state.doc.length;
  view.dispatch({ changes: { from: end - 1, to: end } });
  await expect
    .poll(() => editor.getSnapshot().docs.get("p"))
    .toMatchObject({ dirty: false, saving: true });
}

function asHtml(el: Element): HTMLElement {
  if (!(el instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return el;
}

const localTab = (id: string) => ({
  id,
  host: null,
  project: "home",
  kind: "terminal" as const,
  root: { kind: "pane" as const, id: `${id}-pane` },
  focused: `${id}-pane`,
});

describe("window lifecycle, tray, Close and Quit (#145)", () => {
  it("Close with the default setting hides the window, keeps sessions and shows the tray icon", async () => {
    const { shell, lifecycle, closed } = makeShell();
    await shell.settings.load();
    await shell.tabs.newLocalTerminal();

    await render(<Root shell={shell} />);
    await userEvent.click(page.getByRole("button", { name: "Close to tray" }));

    await expect.poll(() => lifecycle.windowState).toBe("tray");
    expect(lifecycle.trayIconVisible).toBe(true);
    expect(closed).toHaveLength(0);
    expect(shell.workspace.getSnapshot().tabs).toHaveLength(1);
  });

  it("restoring from the tray shows the same tabs and panes", async () => {
    const { shell, lifecycle } = makeShell();
    await shell.settings.load();
    await shell.tabs.newLocalTerminal();
    await shell.tabs.newLocalTerminal();
    const beforeTabs = shell.workspace.getSnapshot().tabs.map((t) => ({
      id: t.id,
      focused: t.focused,
    }));

    await render(<Root shell={shell} />);
    await userEvent.click(page.getByRole("button", { name: "Close to tray" }));
    await expect.poll(() => lifecycle.windowState).toBe("tray");

    lifecycle.triggerTrayShow();
    await expect.poll(() => lifecycle.windowState).toBe("open");

    const afterTabs = shell.workspace.getSnapshot().tabs.map((t) => ({
      id: t.id,
      focused: t.focused,
    }));
    expect(afterTabs).toEqual(beforeTabs);
  });

  it("Quit dialog lists counts for local tabs, forwards, transfers and plain SSH sessions per host", async () => {
    const staging = makeHost("h-staging", "staging");
    const edge = makeHost("h-edge", "edge");
    const transfer: TransferView = {
      id: 1,
      session: 1,
      direction: "upload",
      name: "bundle.tar.gz",
      source: "/tmp/bundle.tar.gz",
      destination: "/srv/bundle.tar.gz",
      hosts: [],
      done: 50,
      total: 100,
      resumedFrom: null,
      status: { kind: "transferring" },
      note: null,
      stopping: false,
      resume: null,
      speed: 10,
      secondsLeft: 5,
      leftover: null,
      publicationPending: false,
      cleaning: false,
      revision: 1,
    };

    const impact = computeQuitImpact({
      tabs: [
        {
          id: "t1",
          host: null,
          project: "home",
          kind: "terminal",
          root: { kind: "pane", id: "p1" },
          focused: "p1",
        },
        {
          id: "t2",
          host: null,
          project: "home",
          kind: "agent",
          root: { kind: "pane", id: "p2" },
          focused: "p2",
        },
        {
          id: "t3",
          host: "h-staging",
          project: "api",
          kind: "terminal",
          root: {
            kind: "split",
            id: "s1",
            direction: "row",
            sizes: [0.5, 0.5],
            children: [
              { kind: "pane", id: "p3" },
              { kind: "pane", id: "p4" },
            ],
          },
          focused: "p3",
        },
        {
          id: "t4",
          host: "h-edge",
          project: "web",
          kind: "terminal",
          root: { kind: "pane", id: "p5" },
          focused: "p5",
        },
      ],
      specOf: (paneId) => {
        if (paneId === "p1" || paneId === "p2") return { kind: "local", project: "home" };
        if (paneId === "p3" || paneId === "p4") {
          return {
            kind: "host",
            hostId: "h-staging",
            label: "staging",
            target: {
              destination: { host: "staging.example", port: 22, user: "dev" },
              route: { kind: "direct" },
            },
          };
        }
        return {
          kind: "host",
          hostId: "h-edge",
          label: "edge",
          target: {
            destination: { host: "edge.example", port: 22, user: "dev" },
            route: { kind: "direct" },
          },
        };
      },
      hosts: [staging, edge],
      activeForwards: 2,
      transfers: [transfer],
    });

    await render(<QuitDialog impact={impact} onKeepRunning={() => {}} onConfirmQuit={() => {}} />);
    await expect.element(page.getByText("2 local terminal and agent tabs")).toBeVisible();
    await expect.element(page.getByText("2 active port forwards")).toBeVisible();
    await expect.element(page.getByText("1 running SFTP transfer")).toBeVisible();
    await expect.element(page.getByText("2 plain SSH sessions on staging")).toBeVisible();
    await expect.element(page.getByText("1 plain SSH session on edge")).toBeVisible();
  });

  it("Keep running has focus and Quit is the danger button", async () => {
    const impact = computeQuitImpact({
      tabs: [],
      specOf: () => undefined,
      hosts: [],
      activeForwards: 0,
      transfers: [],
    });

    await render(<QuitDialog impact={impact} onKeepRunning={() => {}} onConfirmQuit={() => {}} />);

    const keepRunning = page.getByRole("button", { name: "Keep running" });
    const quitBtn = page.getByRole("button", { name: "Quit tauminus" });

    await expect.element(keepRunning).toHaveFocus();
    expect(quitBtn.element().className).toContain("tm-btn-danger");
  });

  it("window control tooltips match the setting in effect", async () => {
    const { shell, settings } = makeShell();
    await shell.settings.load();

    await render(<Root shell={shell} />);
    const closeDefault = asHtml(page.getByRole("button", { name: "Close to tray" }).element());
    const minDefault = asHtml(page.getByRole("button", { name: "Minimize" }).element());
    expect(tooltipText(closeDefault)).toBe("Close to tray");
    expect(tooltipText(minDefault)).toBe("Minimize");

    await settings.set("workspace.closeButton", "quit");
    const updated = await settings.set("workspace.minimizeButton", "tray");
    shell.settings.take(updated);

    await expect.element(page.getByRole("button", { name: "Quit Tauminus" })).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Minimize to tray" })).toBeVisible();
    expect(tooltipText(asHtml(page.getByRole("button", { name: "Quit Tauminus" }).element()))).toBe(
      "Quit Tauminus",
    );
    expect(
      tooltipText(asHtml(page.getByRole("button", { name: "Minimize to tray" }).element())),
    ).toBe("Minimize to tray");
  });

  it("tray menu has Show and Quit which opens the same Quit dialog", async () => {
    const { shell, lifecycle } = makeShell();
    await shell.settings.load();

    expect(lifecycle.trayMenu).toEqual(["Show", "Quit"]);

    await render(<Root shell={shell} />);
    await userEvent.click(page.getByRole("button", { name: "Close to tray" }));
    await expect.poll(() => lifecycle.windowState).toBe("tray");

    lifecycle.triggerTrayQuit();

    await expect.poll(() => lifecycle.windowState).toBe("open");
    await expect.element(page.getByRole("dialog", { name: "Quit tauminus?" })).toBeVisible();
  });

  it("keeps refreshing Restart impact when the user cancels a tray Quit", async () => {
    let queueOffline = false;
    const { shell, lifecycle } = makeShell({
      files: {
        ...fakeFiles(),
        async transfers() {
          if (queueOffline) throw new Error("SFTP queue offline");
          return [];
        },
      },
      updates: {
        ...fakeUpdates(undefined),
        version: async () => ({
          current: "0.1.0",
          startupError: null,
          startupUnresolved: false,
          ready: { current: "0.1.0", version: "0.2.0", postponed: true, error: null },
        }),
      },
    });
    await render(<Root shell={shell} />);
    shell.settings.open({ group: "updates" });
    await page.getByRole("button", { name: "Restart…" }).click();
    const impact = page.getByRole("group", { name: "Restart impact" });
    await expect.element(impact.getByRole("button", { name: "Restart now" })).toBeEnabled();

    lifecycle.triggerTrayQuit();
    const quit = page.getByRole("dialog", { name: "Quit tauminus?" });
    await quit.getByRole("button", { name: "Keep running" }).click();
    await expect.element(quit).not.toBeInTheDocument();
    await expect.element(impact).toBeVisible();
    queueOffline = true;
    await expect.element(impact.getByText(/SFTP queue offline/u)).toBeVisible();
  });

  it("on Linux without a tray Close falls back to minimize and Settings says so", async () => {
    const { shell, lifecycle, settings } = makeShell({
      trayAvailable: false,
      linuxTrayFallback: true,
    });
    await shell.settings.load();

    const mounted = await render(<Root shell={shell} />);
    await expect.poll(() => shell.getState().lifecycleStatus.trayAvailable).toBe(false);

    const group = page.getByRole("group", { name: "Window" }).element();
    const closeBtn = group.querySelectorAll("button")[2]!;
    expect(tooltipText(closeBtn)).toBe("Minimize");

    closeBtn.click();
    await expect.poll(() => lifecycle.windowState).toBe("minimized");

    await mounted.unmount();
    await render(
      <SettingsDialog
        client={settings}
        hosts={[]}
        group="workspace"
        trayAvailable={false}
        onClose={() => {}}
      />,
    );
    await expect.element(page.getByText(new RegExp(NO_TRAY_CLOSE_REASON))).toBeVisible();
  });

  describe("SFTP transfers at Quit", () => {
    const activeTransfer: TransferView = {
      id: 1,
      session: 1,
      direction: "upload",
      name: "release.tar.gz",
      source: "/tmp/release.tar.gz",
      destination: "/srv/release.tar.gz",
      hosts: [],
      done: 50,
      total: 100,
      resumedFrom: null,
      status: { kind: "transferring" },
      note: null,
      stopping: false,
      resume: null,
      speed: 10,
      secondsLeft: 5,
      leftover: null,
      publicationPending: false,
      cleaning: false,
      revision: 1,
    };
    const completedTransfer: TransferView = {
      ...activeTransfer,
      done: 100,
      status: { kind: "completed" },
      revision: 2,
    };

    it("shows loading, live completion and lookup errors with the status bar mounted", async () => {
      const files = fakeFiles();
      const reads = vi.spyOn(files, "transfers").mockResolvedValue([activeTransfer]);
      const { shell, lifecycle } = makeShell({ files });
      await shell.settings.load();
      await render(<Root shell={shell} />);
      const bar = page.getByRole("contentinfo", { name: "Status bar" });
      await expect
        .element(bar.getByRole("button", { name: "1 transfer", exact: true }))
        .toBeVisible();

      const pending = pendingTransfers();
      reads.mockReturnValue(pending.promise);
      lifecycle.triggerTrayQuit();
      const dialog = page.getByRole("dialog", { name: "Quit tauminus?" });
      const quit = dialog.getByRole("button", { name: "Quit tauminus" });
      const checking = dialog.getByText("Checking active SFTP transfers…");
      const running = dialog.getByText("1 running SFTP transfer");
      await expect.element(checking).toBeVisible();
      await expect.element(quit).toHaveAttribute("aria-disabled", "true");

      pending.resolve([activeTransfer]);
      await expect.element(running).toBeVisible();
      await expect.element(checking).not.toBeInTheDocument();
      await expect.element(quit).not.toHaveAttribute("aria-disabled", "true");

      reads.mockResolvedValue([completedTransfer]);
      await expect.element(running).not.toBeInTheDocument();
      await expect
        .element(dialog.getByText(/Could not check active SFTP transfers/u))
        .not.toBeInTheDocument();
      await dialog.getByRole("button", { name: "Keep running" }).click();
      await expect.element(dialog).not.toBeInTheDocument();

      reads.mockRejectedValue(new Error("SFTP queue offline"));
      lifecycle.triggerTrayQuit();
      await expect
        .element(
          dialog.getByText(
            "Could not check active SFTP transfers: SFTP queue offline. Quitting may stop active transfers.",
          ),
        )
        .toBeVisible();
      await expect.element(quit).not.toHaveAttribute("aria-disabled", "true");
      await quit.click();
      expect(lifecycle.quitConfirmedCount).toBe(1);
    });

    it("keeps one Quit lookup in flight across poll ticks and applies its slow response", async () => {
      const files = fakeFiles();
      const pending = pendingTransfers();
      const reads = vi.spyOn(files, "transfers").mockReturnValue(pending.promise);
      const { shell } = makeShell({ files });
      const controller = shell.windowLifecycle;
      vi.useFakeTimers();
      try {
        controller.openQuitDialog();
        expect(reads).toHaveBeenCalledTimes(1);
        await vi.advanceTimersByTimeAsync(3000);
        expect(reads).toHaveBeenCalledTimes(1);
        expect(controller.quitImpact().transfersStatus.kind).toBe("loading");

        reads.mockResolvedValue([completedTransfer]);
        pending.resolve([activeTransfer]);
        await vi.advanceTimersByTimeAsync(0);
        expect(controller.quitImpact()).toMatchObject({
          transfersStatus: { kind: "ready" },
          activeTransfers: 1,
        });

        await vi.advanceTimersByTimeAsync(1000);
        expect(reads).toHaveBeenCalledTimes(2);
        expect(controller.quitImpact()).toMatchObject({
          transfersStatus: { kind: "ready" },
          activeTransfers: 0,
        });
      } finally {
        controller.closeQuitDialog();
        vi.useRealTimers();
      }
    });
  });

  it("counts only listening port forwards and ignores failed forward rows", async () => {
    const forwards: ForwardsClient = {
      ...fakeForwards(() => "ok"),
      status: async () => [
        {
          host: "h1",
          rule: "ok",
          port: 5432,
          starting: false,
          open: 1,
          total: 1,
          resets: 0,
          ended: null,
          transportConnected: true,
          phase: "active",
          spaces: [],
          failure: null,
          service: { state: "answering", at: null, cause: null },
          running: null,
          exposed: false,
          applying: false,
        },
        {
          host: "h1",
          rule: "failed-bind",
          port: null,
          starting: false,
          open: 0,
          total: 0,
          resets: 0,
          ended: "address already in use",
          transportConnected: false,
          phase: "failed",
          spaces: [],
          failure: {
            kind: "portInUse",
            message: "address already in use",
            port: 8080,
            owner: null,
            suggestion: null,
          },
          service: { state: "notChecked", at: null, cause: null },
          running: null,
          exposed: false,
          applying: false,
        },
      ],
    };

    const { shell } = makeShell({ forwards });
    await shell.forwards?.refresh();
    expect(shell.windowLifecycle.quitImpact().activeForwards).toBe(1);
  });

  it("updates Close tooltip and Settings live when a Linux tray host disappears", async () => {
    const { shell, lifecycle } = makeShell({ trayAvailable: true, linuxTrayFallback: false });
    await shell.settings.load();

    await render(<Root shell={shell} />);
    expect(tooltipText(asHtml(page.getByRole("button", { name: "Close to tray" }).element()))).toBe(
      "Close to tray",
    );

    // Tray host disappears while the window is visible.
    lifecycle.setTrayAvailable(false, true);

    await expect.poll(() => shell.getState().lifecycleStatus.trayAvailable).toBe(false);
    const group = page.getByRole("group", { name: "Window" }).element();
    const closeBtn = group.querySelectorAll("button")[2]!;
    expect(tooltipText(closeBtn)).toBe("Minimize");

    // Opening Settings now explains the Linux minimize fallback.
    shell.settings.open({ group: "workspace" });
    await expect.element(page.getByText(new RegExp(NO_TRAY_CLOSE_REASON))).toBeVisible();
  });

  it("counts specFor(host) as plain SSH and never says a host keeps a session", async () => {
    const edited: HostView = {
      ...makeHost("h-edited", "edited-box"),
      target: {
        destination: { host: "edited-box.example", port: 22, user: "dev" },
        route: { kind: "direct" },
      },
    };
    const openedSpec = specFor(edited);
    if (typeof openedSpec === "string") throw new Error("expected SessionSpec");
    const impact = computeQuitImpact({
      tabs: [
        {
          id: "t-edited",
          host: "h-edited",
          project: "api",
          kind: "terminal",
          root: { kind: "pane", id: "p-edited" },
          focused: "p-edited",
        },
      ],
      specOf: () => openedSpec,
      hosts: [edited, makeHost("h-idle", "idle-box")],
      activeForwards: 0,
      transfers: [],
    });

    await render(<QuitDialog impact={impact} onKeepRunning={() => {}} onConfirmQuit={() => {}} />);
    await expect.element(page.getByText("1 plain SSH session on edited-box")).toBeVisible();
    const listed = page.getByRole("dialog", { name: "Quit tauminus?" }).getByRole("listitem");
    expect(listed.elements().map((item) => item.textContent)).toEqual([
      "0 local terminal and agent tabs",
      "1 plain SSH session on edited-box",
    ]);
  });

  it("names the terminals that go on, and ends them only when asked", async () => {
    const impact = computeQuitImpact({
      tabs: ["build", "agent", "plain"].map(localTab),
      specOf: () => ({ kind: "local", project: "home" }),
      keptOf: (paneId, { id }) =>
        id === "plain" ? undefined : { paneId, title: id, fullAccess: id === "agent" },
      hosts: [],
      activeForwards: 0,
      transfers: [],
    });
    expect(impact.localTabs).toBe(1);
    const quit = vi.fn<(end: QuitImpact["kept"]) => void>();
    const view = await render(
      <QuitDialog impact={impact} onKeepRunning={() => {}} onConfirmQuit={quit} />,
    );
    const kept = page.getByRole("region", { name: "Goes on without the app" });
    const names = kept.getByRole("listitem").elements();
    expect(names.map((item) => item.textContent)).toEqual(["build", "agentfull access"]);
    await expect.element(page.getByText("1 local terminal and agent tab")).toBeVisible();
    const leave = page.getByRole("button", { name: "Quit tauminus" });
    const end = page.getByRole("button", { name: "Quit and end terminals" });
    await expect.element(page.getByRole("button", { name: "Cancel" })).toHaveFocus();
    await expect.element(leave).toHaveClass("tm-btn-danger");
    await leave.click();
    await end.click();
    expect(quit.mock.calls).toEqual([[[]], [impact.kept]]);

    // Nothing stops: the dialog names no loss.
    await view.rerender(
      <QuitDialog
        impact={{ ...impact, localTabs: 0 }}
        onKeepRunning={() => {}}
        onConfirmQuit={quit}
      />,
    );
    await expect
      .element(page.getByRole("region", { name: "Stops on This computer" }))
      .not.toBeInTheDocument();
    // Only the button that ends something warns.
    await expect.element(leave).not.toHaveClass("tm-btn-danger");
    await expect.element(end).toHaveClass("tm-btn-danger");
  });

  it("keeps focus in Add host after Keep running dismisses Quit", async () => {
    const { shell, settings } = makeShell();
    await shell.settings.load();
    shell.settings.take(await settings.set("workspace.closeButton", "quit"));
    await shell.tabs.newLocalTerminal();
    await render(<Root shell={shell} />);
    await page.getByRole("button", { name: "Add host", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Add host" });
    const address = dialog.getByRole("textbox", { name: "Host name or IP" });
    await address.fill("draft.test");
    await page.getByRole("button", { name: "Quit Tauminus", exact: true }).click();
    const quit = page.getByRole("dialog", { name: "Quit tauminus?" });
    await quit.getByRole("button", { name: "Keep running" }).click();
    await expect.element(quit).not.toBeInTheDocument();
    await new Promise<number>((resolve) => requestAnimationFrame(resolve));
    await expect.element(address).toHaveFocus();
    await expect.element(address).toHaveValue("draft.test");
  });

  it("preserves live window maximize state across tray availability changes and Quit cancellation", async () => {
    const { shell, lifecycle, settings } = makeShell({
      trayAvailable: true,
      linuxTrayFallback: false,
    });
    await shell.settings.load();
    const updated = await settings.set("workspace.closeButton", "quit");
    shell.settings.take(updated);

    await render(<Root shell={shell} />);
    // Start unmaximized -> maximize the window.
    await userEvent.click(page.getByRole("button", { name: "Maximize" }));
    await expect.element(page.getByRole("button", { name: "Restore down" })).toBeVisible();

    // Lose the tray while maximized.
    lifecycle.setTrayAvailable(false, true);
    await expect.poll(() => shell.getState().lifecycleStatus.trayAvailable).toBe(false);

    // Close with Quit configured -> Keep running: maximize state must remain "Restore down".
    await userEvent.click(page.getByRole("button", { name: "Quit Tauminus" }));
    await expect.element(page.getByRole("dialog", { name: "Quit tauminus?" })).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Keep running" }));

    await expect.element(page.getByRole("button", { name: "Restore down" })).toBeVisible();
  });

  it("routes menu and palette Quit through native cancellation so a pending Close probe cannot hide the Quit dialog", async () => {
    const { shell, lifecycle } = makeShell({ trayAvailable: true });
    await shell.tabs.newLocalTerminal();
    await render(<Root shell={shell} />);

    // Native Close starts an async tray probe.
    const probeToken = lifecycle.beginDeferredClose();
    // Before the probe completes, the user invokes Quit from the app menu or command palette.
    shell.commands.run("app.quit");
    await expect.element(page.getByRole("dialog", { name: "Quit tauminus?" })).toBeVisible();
    expect(lifecycle.quitRequestedCount).toBe(1);

    // The earlier Close probe resolves (both success and fallback): it must be ignored.
    expect(lifecycle.resolveDeferredClose(probeToken, true)).toBe(false);
    expect(lifecycle.resolveDeferredClose(probeToken, false)).toBe(false);
    expect(lifecycle.windowState).toBe("open");
    await expect.element(page.getByRole("dialog", { name: "Quit tauminus?" })).toBeVisible();
  });

  describe("unsaved editor text at Quit and restart (ADR 0041)", () => {
    const UNSAVED = "Unsaved changes to src/app.ts (Work on This computer) are lost";

    it("the Quit dialog names a file with unsaved text before the app is told to quit", async () => {
      const { shell, lifecycle } = makeShell();
      await shell.settings.load();
      const editor = await openFile(shell);
      const quit = page.getByRole("dialog", { name: "Quit tauminus?" });

      // Saved text: the dialog reads as it always did.
      lifecycle.triggerTrayQuit();
      await expect.element(quit).toBeVisible();
      await expect.element(quit.getByText(/local terminal and agent tab/u)).toBeVisible();
      expect(quit.getByText(/Unsaved changes/u).query()).toBeNull();
      await quit.getByRole("button", { name: "Keep running" }).click();
      await expect.element(quit).not.toBeInTheDocument();

      await makeDirty(editor);
      lifecycle.triggerTrayQuit();
      await expect.element(quit.getByText(UNSAVED)).toBeVisible();
      expect(lifecycle.quitConfirmedCount).toBe(0);
      await quit.getByRole("button", { name: "Quit tauminus" }).click();
      await expect.poll(() => lifecycle.quitConfirmedCount).toBe(1);
    });

    it("the update restart confirmation names a file with unsaved text before restarting", async () => {
      const restart = vi.fn<UpdatesClient["restart"]>(async () => {});
      const { shell } = makeShell({
        updates: {
          ...fakeUpdates(undefined),
          version: async () => ({
            current: "0.1.0",
            startupError: null,
            startupUnresolved: false,
            ready: { current: "0.1.0", version: "0.2.0", postponed: true, error: null },
          }),
          restart,
        },
      });
      await shell.settings.load();
      const editor = await openFile(shell);
      shell.settings.open({ group: "updates" });
      await page.getByRole("button", { name: "Restart…" }).click();
      const impact = page.getByRole("group", { name: "Restart impact" });

      // Saved text: the list reads as it always did.
      await expect.element(impact.getByText("Nothing is running on this computer.")).toBeVisible();
      expect(impact.getByText(/Unsaved changes/u).query()).toBeNull();

      await makeDirty(editor);
      await expect.element(impact.getByText(UNSAVED)).toBeVisible();
      expect(impact.getByText("Nothing is running on this computer.").query()).toBeNull();
      expect(restart).not.toHaveBeenCalled();
      await impact.getByRole("button", { name: "Restart now" }).click();
      await expect.poll(() => restart.mock.calls.length).toBe(1);
    });

    it("both confirmations name a file undone to its saved text while its save still writes", async () => {
      const { shell, lifecycle } = makeShell({
        updates: {
          ...fakeUpdates(undefined),
          version: async () => ({
            current: "0.1.0",
            startupError: null,
            startupUnresolved: false,
            ready: { current: "0.1.0", version: "0.2.0", postponed: true, error: null },
          }),
        },
      });
      await shell.settings.load();
      let finishWrite!: () => void;
      const written = new Promise<void>((resolve) => {
        finishWrite = resolve;
      });
      const editor = await openFile(shell, written);
      await undoWhileSaving(editor);

      lifecycle.triggerTrayQuit();
      const quit = page.getByRole("dialog", { name: "Quit tauminus?" });
      await expect.element(quit.getByText(UNSAVED)).toBeVisible();
      await quit.getByRole("button", { name: "Keep running" }).click();
      await expect.element(quit).not.toBeInTheDocument();

      shell.settings.open({ group: "updates" });
      await page.getByRole("button", { name: "Restart…" }).click();
      const impact = page.getByRole("group", { name: "Restart impact" });
      await expect.element(impact.getByText(UNSAVED)).toBeVisible();
      expect(impact.getByText("Nothing is running on this computer.").query()).toBeNull();

      finishWrite();
      await expect.poll(() => editor.getSnapshot().docs.get("p")?.saving).toBe(false);
    });
  });
});
