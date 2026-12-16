// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import "./inspector.css";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { page, userEvent } from "vitest/browser";
import { InspectorStore } from "./inspector-store.ts";
import { tauriInspector } from "@/ipc/inspector.ts";
import { Root } from "@/app/Root.tsx";
import { fakeFiles } from "@/ipc/fake-files.ts";
import type { TextClipboard } from "@/ipc/clipboard.ts";
import type { AgentChatClient } from "@/ipc/agent-chat.ts";
import type { FilesClient, TransferView } from "@/ipc/files.ts";
import { TerminalView } from "@/features/terminal/TerminalView.tsx";
import { paneIds } from "@/features/workspace/layout.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeDiffNotes } from "@/ipc/fake-diff-notes.ts";
import { FakeGitClient } from "@/ipc/fake-git.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeHostLinks, setFakeLink } from "@/ipc/fake-host-links.ts";
import { FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import { fakeProjects, type FakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { GitDiffHunkView, GitDiffView } from "@/ipc/git.ts";
import {
  MAX_DIFF_NOTE_BYTES,
  type AgentKeyView,
  type DiffNotesClient,
  type SessionClient,
  type TerminalSession,
} from "@/ipc/index.ts";
import { GitDiffTab } from "./GitDiffTab.tsx";
import {
  DiffNoteDelivery,
  type DiffNoteChatDelivery,
  type DiffNoteReceiver,
} from "./diff-note-delivery.ts";
import type { UserSendOutcome } from "@/features/terminal/auto-input.ts";
import { CompareTaskWorktrees } from "@/features/hosts/CompareTaskWorktrees.tsx";
import { TaskWorktreeDetails } from "@/features/hosts/TaskWorktreesDialog.tsx";
import type { TaskCheckoutSelection } from "@/ipc/projects.ts";
import { TaskFileReview } from "@/features/hosts/TaskFileReview.tsx";

const shells: Workbench[] = [];

afterEach(() => {
  for (const shell of shells.splice(0)) {
    shell.dispose();
  }
});

interface AgentHarness {
  readonly shell: Workbench;
  readonly agents: FakeAgents;
  readonly diffNotes: DiffNotesClient;
  readonly git: FakeGitClient;
  readonly projects: FakeProjects;
  readonly hosts: ReturnType<typeof fakeHosts>;
  readonly writesBySession: Map<number, string[]>;
  readonly sessionsById: Map<number, TerminalSession>;
  readonly disconnect: Map<number, () => void>;
  openAgent(options: {
    hostId: string | null;
    hostLabel: string;
    projectId: string;
    label: string;
    folder?: string;
    taskCheckout?: TaskCheckoutSelection;
    activity?: "idle" | "working" | "needsInput" | "unknown" | "starting";
    bracketedPaste?: boolean;
  }): { tabId: string; paneId: string; getKey: () => AgentKeyView };
}

/** Runs `during` once, after a send is admitted and before its bytes are written. */
function beforeWrite(harness: AgentHarness, session: number, during: () => Promise<void>): void {
  const inner = harness.sessionsById.get(session)!;
  const write = inner.writeUserSend!.bind(inner);
  let done = false;
  inner.writeUserSend = async (...args) => {
    if (!done) {
      done = true;
      await during();
    }
    return write(...args);
  };
}

function createHarness(options?: {
  files?: FilesClient;
  clipboard?: TextClipboard;
  chat?: AgentChatClient;
  bracketedTmuxPane?: number;
  inventory?: FakeSessionInventory;
  awaitUserAdmission?: () => Promise<void>;
}): AgentHarness {
  const agents = new FakeAgents();
  const diffNotes = fakeDiffNotes();
  const git = new FakeGitClient();
  const hosts = fakeHosts();
  const projects = fakeProjects({
    hosts: () => hosts.ids(),
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: null, path: "/home/me/app" },
      { host: null, path: "/home/me/other" },
    ],
  });
  const writesBySession = new Map<number, string[]>();
  const sessionsById = new Map<number, TerminalSession>();
  const disconnect = new Map<number, () => void>();
  const pendingActivities = new Map<
    string,
    "idle" | "working" | "needsInput" | "unknown" | "starting"
  >();
  const pendingBracketed = new Map<string, boolean>();
  const keysByLabel = new Map<string, AgentKeyView>();

  const sessions: SessionClient = {
    async open(spec, size, events) {
      if (spec.kind === "plain-agent") {
        const request = spec.takeRequest?.();
        if (!request) throw new Error("Missing agent start request");
        const labelKey = `${request.projectId ?? ""}:${spec.label}`;
        const key = agents.openPlain(request);
        keysByLabel.set(labelKey, key);
        const desired = pendingActivities.get(labelKey) ?? "idle";
        if (desired === "idle" || desired === "working") {
          agents.report(key, { activity: desired, source: "hook" });
        } else if (desired === "needsInput") {
          agents.report(key, { activity: "needsInput", source: "hook" });
        } else if (desired === "unknown") {
          agents.report(key, { activity: "unknown", source: null });
        }
        const enableBracketed = pendingBracketed.get(labelKey) ?? true;
        const inner: TerminalSession = await fakeSessions.open(
          {
            kind: "local",
            project: request.projectId ?? "home",
          },
          size,
          {
            ...events,
            onExit(code, lost) {
              agents.unbindSession(inner.id);
              events.onExit(code, lost);
            },
          },
        );
        if (enableBracketed) {
          events.onOutput(new TextEncoder().encode("\u001b[?2004h"));
        }
        disconnect.set(inner.id, () => {
          agents.unbindSession(inner.id);
          events.onExit(null, true);
        });
        agents.bindSession(inner.id, key);
        sessionsById.set(inner.id, inner);
        writesBySession.set(inner.id, []);
        const baseWrite = inner.write.bind(inner);
        inner.write = async (data: string) => {
          writesBySession.get(inner.id)?.push(data);
          await baseWrite(data);
        };
        inner.writeUserSend = async (data, _guards, confirmed, offerConfirmation) => {
          const gate = agents.receiveUserSend(inner.id, confirmed, offerConfirmation);
          if (gate.kind !== "allowed") return gate;
          await inner.write(data);
          return { kind: "allowed" };
        };
        return Object.assign(inner, {
          agentKey: key,
          ...(options?.chat
            ? { conversation: { cli: "Claude Code", id: "review-thread", hostId: null } }
            : {}),
        });
      }
      const inner = await fakeSessions.open(spec, size, events);
      if (inner.tmuxPane !== undefined && inner.tmuxPane === options?.bracketedTmuxPane)
        events.onOutput(new TextEncoder().encode("\u001b[?2004h"));
      sessionsById.set(inner.id, inner);
      writesBySession.set(inner.id, []);
      const baseWrite = inner.write.bind(inner);
      inner.write = async (data: string) => {
        writesBySession.get(inner.id)?.push(data);
        await baseWrite(data);
      };
      return inner;
    },
  };

  const shell = new Workbench({
    sessions,
    ...(options?.chat ? { chat: options.chat } : {}),
    runtime: fakeRuntimeClient,
    ...(options?.inventory ? { inventory: options.inventory, hostLinks: fakeHostLinks } : {}),
    agents: () => Promise.resolve(agents),
    agentSessions: agents,
    gateInput: () => agents.gateInput(),
    gateUserSend: async (session, offerConfirmation) => {
      if (options?.awaitUserAdmission) await options.awaitUserAdmission();
      return agents.gateUserSend(session, offerConfirmation);
    },
    diffNotes,
    ...(options?.files ? { files: options.files } : {}),
    hosts,
    projects,
    vault: fakeVault(),
    userAgent: "Mozilla/5.0 (X11; Linux x86_64)",
    storage: undefined,
    root: document.documentElement,
    clipboard: options?.clipboard,
  });
  shells.push(shell);

  return {
    shell,
    agents,
    diffNotes,
    git,
    projects,
    hosts,
    writesBySession,
    sessionsById,
    disconnect,
    openAgent({
      hostId,
      hostLabel,
      projectId,
      label,
      folder,
      taskCheckout,
      activity = "idle",
      bracketedPaste = true,
    }) {
      const labelKey = `${projectId}:${label}`;
      pendingActivities.set(labelKey, activity);
      pendingBracketed.set(labelKey, bracketedPaste);
      const opened = shell.tabs.openPlainAgent(
        {
          hostId,
          cli: "claude",
          args: [],
          projectId,
          folder: folder ?? null,
          ...(taskCheckout ? { taskCheckout } : {}),
          executable: null,
        },
        label,
        hostLabel,
      );
      if (!opened.ok) throw new Error(opened.reason);
      const tab = shell.workspace.activeTab!;
      const [paneId] = paneIds(tab.root);
      return {
        tabId: tab.id,
        paneId: paneId!,
        getKey: () => {
          const found = keysByLabel.get(labelKey);
          if (!found) throw new Error(`Agent key for ${label} not initialized`);
          return found;
        },
      };
    },
  };
}

async function movedAgent(files?: FilesClient) {
  const movedPane = 71;
  const harness = createHarness({
    ...(files && { files }),
    bracketedTmuxPane: movedPane,
  });
  const { shell, hosts, projects, agents, writesBySession, git } = harness;
  const saved = await hosts.saveHost({ label: "dev", address: "reconnect.test" });
  const host = saved.hosts.find((item) => item.label === "dev")!;
  await shell.hosts.load();
  const add = async (name: string) => {
    const folder = { host: host.id, path: "/srv/" + name };
    projects.setFolder(folder);
    return (await projects.add({ ...folder, name, origin: "manual" })).added;
  };
  const source = await add("source");
  const destination = await add("destination");
  await shell.projects.load();
  const instance = fakeRuntimeControls.instance(host.id);
  const agent = { hostId: host.id, instance, runtimeId: "$5" };
  const key = { instance, runtimeId: "$6" };
  agents.restore(agent, "codex", movedPane);
  agents.report(agent, { projectId: source.id, activity: "idle", source: "hook" });
  // After a tmux pane move, its row keeps the source session key and pane id.
  fakeRuntimeControls.setSessions(host.id, [
    {
      id: agent.runtimeId,
      name: "source",
      witness: 11,
      windows: [{ index: 0, name: "shell", panes: 1, pane: 80 }],
    },
    {
      id: key.runtimeId,
      name: "destination",
      witness: 12,
      windows: [
        { index: 0, name: "agent", panes: 1, pane: movedPane },
        { index: 1, name: "shell", panes: 1, pane: 81 },
      ],
    },
  ]);
  shell.workspace.newTab(
    { host: host.id, project: destination.id, kind: "terminal" },
    {
      kind: "runtime",
      hostId: host.id,
      label: host.label,
      key,
      witness: 12,
      project: destination.id,
    },
    { folder: destination.path },
  );
  const view = await render(<Root shell={shell} />);
  const tab = shell.workspace.activeTab!;
  const terminal = shell.workspace.terminal(tab.focused)!;
  await expect.poll(() => terminal.tmuxPane).toBe(movedPane);
  await expect.poll(() => terminal.agentPasteProblem(false)).toBeUndefined();
  agents.bindSession(terminal.sessionId!, agent);
  const siblingId = paneIds(shell.workspace.activeTab!.root).find((id) => id !== tab.focused)!;
  const sibling = shell.workspace.terminal(siblingId)!;
  return {
    view,
    shell,
    tab,
    terminal,
    sibling,
    siblingId,
    source,
    destination,
    agent,
    agents,
    host,
    writesBySession,
    git,
    diffNotes: harness.diffNotes,
  };
}

function completedUpload(destination: string): TransferView {
  return {
    id: 42,
    session: 0,
    direction: "upload",
    name: "flight_plan.txt",
    source: "flight_plan.txt",
    destination,
    hosts: [],
    publicationPending: false,
    done: 7,
    total: 7,
    resumedFrom: 0,
    status: { kind: "completed" },
    note: null,
    stopping: false,
    resume: null,
    speed: null,
    secondsLeft: null,
    leftover: null,
    cleaning: false,
    revision: 1,
  };
}

function mockPatch(git: FakeGitClient, files: Record<string, GitDiffHunkView[]>) {
  vi.spyOn(git, "diff").mockImplementation(async (_project, path) => {
    const hunks = files[path];
    if (!hunks) {
      return { path, origPath: null, content: { kind: "empty" } };
    }
    let additions = 0;
    let deletions = 0;
    for (const hunk of hunks) {
      for (const line of hunk.lines) {
        if (line.kind === "addition") additions += 1;
        if (line.kind === "deletion") deletions += 1;
      }
    }
    return {
      path,
      origPath: null,
      content: {
        kind: "patch",
        hunks,
        stats: { additions, deletions, binary: false },
      },
    };
  });
}

const SAMPLE_HUNKS: Record<string, GitDiffHunkView[]> = {
  "src/auth.ts": [
    {
      header: "@@ -9,3 +9,4 @@",
      oldStart: 9,
      newStart: 9,
      oldCount: 3,
      newCount: 4,
      lines: [
        {
          kind: "context",
          oldLine: 9,
          newLine: 9,
          text: "export function verify(token: string) {",
          noNewline: false,
        },
        {
          kind: "deletion",
          oldLine: 10,
          newLine: null,
          text: "  return token.length > 0;",
          noNewline: false,
        },
        {
          kind: "addition",
          oldLine: null,
          newLine: 10,
          text: "  if (!token) return false;",
          noNewline: false,
        },
        {
          kind: "addition",
          oldLine: null,
          newLine: 11,
          text: "  return checkSignature(token);",
          noNewline: false,
        },
        { kind: "context", oldLine: 11, newLine: 12, text: "}", noNewline: false },
      ],
    },
  ],
  "src/api.ts": [
    {
      header: "@@ -3,2 +3,3 @@",
      oldStart: 3,
      newStart: 3,
      oldCount: 2,
      newCount: 3,
      lines: [
        {
          kind: "context",
          oldLine: 3,
          newLine: 3,
          text: "const timeoutMs = 5000;",
          noNewline: false,
        },
        {
          kind: "addition",
          oldLine: null,
          newLine: 4,
          text: "const retries = 3;",
          noNewline: false,
        },
        {
          kind: "context",
          oldLine: 4,
          newLine: 5,
          text: "export { timeoutMs, retries };",
          noNewline: false,
        },
      ],
    },
  ],
};

async function previewChatNotes(initialKind: DiffNoteReceiver["kind"] = "chat") {
  const harness = createHarness();
  const { shell, diffNotes, projects, git } = harness;
  const project = (
    await projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    })
  ).added.id;
  await shell.projects.load();
  mockPatch(git, SAMPLE_HUNKS);
  const agent = harness.openAgent({
    hostId: null,
    hostLabel: "This computer",
    projectId: project,
    label: "Claude Code",
  });
  const controller = shell.workspace.terminal(agent.paneId)!;
  const original = await diffNotes.save({
    id: null,
    projectId: project,
    path: "src/auth.ts",
    side: "new",
    startLine: 10,
    endLine: 10,
    quoted: "  if (!token) return false;",
    body: "Original review.",
  });
  let receiver: DiffNoteReceiver = {
    kind: initialKind,
    token: "original",
    rawNoteConversation: initialKind === "cli" ? "preview-conversation" : undefined,
  };
  const send = vi.fn<DiffNoteChatDelivery["send"]>();
  const rawNoteReceipt = vi
    .fn<NonNullable<DiffNoteChatDelivery["rawNoteReceipt"]>>()
    .mockResolvedValue(null);
  const delivery = new DiffNoteDelivery(
    shell,
    { diffNotes },
    {
      current: (pid, pane) => (pid === project && pane === agent.paneId ? receiver : undefined),
      rawNoteReceipt,
      send,
    },
  );
  const view = await render(
    <>
      <TerminalView controller={controller} className="h-full w-full" />
      <GitDiffTab
        git={git}
        project={project}
        path="src/auth.ts"
        diffNotes={diffNotes}
        agentTargets={() => delivery.noteTargets(project)}
        sendNotes={(target, text, versions) => delivery.sendNotes(project, target, text, versions)}
      />
    </>,
  );
  await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
  await view.getByRole("button", { name: "Send notes" }).click();
  const dialog = view.getByRole("dialog", { name: "Send 1 note" });
  return {
    harness,
    view,
    dialog,
    send,
    rawNoteReceipt,
    project,
    agent,
    original,
    writes: () => harness.writesBySession.get(controller.sessionId!),
    replace: (next: DiffNoteReceiver) => {
      receiver = next;
    },
  };
}

async function mountedChatInspector() {
  const open = vi.fn<AgentChatClient["open"]>();
  const send = vi.fn<AgentChatClient["send"]>();
  const harness = createHarness({
    chat: {
      state: async () => ({ available: true, reason: null }),
      open,
      send,
      close: async () => {},
    },
  });
  const { shell, projects, agents, git, diffNotes, writesBySession } = harness;
  const project = (
    await projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    })
  ).added;
  await shell.projects.load();
  mockPatch(git, SAMPLE_HUNKS);
  const agent = harness.openAgent({
    hostId: null,
    hostLabel: "This computer",
    projectId: project.id,
    label: "Claude Code",
  });
  const controller = shell.workspace.terminal(agent.paneId)!;
  const inspector = new InspectorStore({ ...tauriInspector, context: async () => "test" }, git);
  const view = await render(<Root shell={shell} inspector={inspector} />);
  await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
  const rawSession = controller.sessionId!;
  const key = agent.getKey();
  const generation = "review-generation";
  await vi.waitFor(() =>
    expect(
      shell.agentSessions?.getSnapshot().rows.some((row) => row.key.runtimeId === key.runtimeId),
    ).toBe(true),
  );
  open.mockImplementationOnce(async () => {
    await harness.sessionsById.get(rawSession)!.close();
    agents.remove(key);
    return { generation, conversation: "review-thread", cli: "claude-code", history: null };
  });
  await view.getByRole("button", { name: "Chat", exact: true }).click();
  await vi.waitFor(() => {
    expect(shell.chat.snapshot(agent.paneId)).toMatchObject({
      view: "chat",
      pending: false,
      status: "ready",
    });
    expect(controller.getStatus().kind).toBe("exited");
    expect(shell.agentSessions?.getSnapshot().rows).toEqual([]);
  });
  expect(open.mock.calls[0]?.[0]).toEqual(key);
  return {
    send,
    shell,
    project,
    diffNotes,
    view,
    key,
    generation,
    writesBySession,
    pane: agent.paneId,
  };
}

describe("GitDiffTab diff line notes", () => {
  it("pins the preview conversation on every native Raw paste attempt", async () => {
    const f = await previewChatNotes("cli");
    const session = f.harness.sessionsById.get(
      f.harness.shell.workspace.terminal(f.agent.paneId)!.sessionId!,
    )!;
    const write = vi.spyOn(session, "writeUserSend").mockResolvedValueOnce({
      kind: "skipped",
      reason: "Receiver busy",
      confirmation: null,
      busy: true,
    });
    await f.dialog.getByRole("button", { name: "Send notes" }).click();
    await expect.element(f.dialog).not.toBeInTheDocument();
    expect(write).toHaveBeenCalledTimes(2);
    for (const [, guards] of write.mock.calls) {
      expect(guards).toEqual([
        expect.objectContaining({
          session: session.id,
          rawNoteConversation: "preview-conversation",
        }),
      ]);
    }
    expect(f.rawNoteReceipt).toHaveBeenCalledTimes(3);
    expect(f.writes()).toHaveLength(1);
  });

  it("clears a recorded Chat batch in Raw without a paste", async () => {
    const f = await previewChatNotes("cli");
    const versions = [{ id: f.original.id, revision: f.original.revision }];
    const consume = vi.spyOn(f.harness.diffNotes, "consume");
    f.rawNoteReceipt.mockResolvedValue(versions);
    await f.dialog.getByRole("button", { name: "Send notes" }).click();
    await expect.element(f.dialog).not.toBeInTheDocument();
    expect(consume).toHaveBeenCalledExactlyOnceWith(f.project, versions);
    expect(f.writes() ?? []).toEqual([]);
  });

  it.each(["uncertain", "receiver replaced", "changed before write"] as const)(
    "retains notes in Raw when the receipt is %s",
    async (scenario) => {
      const f = await previewChatNotes("cli");
      const consume = vi.spyOn(f.harness.diffNotes, "consume");
      let release!: () => void;
      const waiting = new Promise<void>((resolve) => {
        release = resolve;
      });
      f.rawNoteReceipt.mockImplementation(async () => {
        await waiting;
        if (scenario === "uncertain") throw new Error("The SDK may still save this batch.");
        return scenario === "changed before write"
          ? [{ id: f.original.id, revision: f.original.revision }]
          : null;
      });
      if (scenario === "changed before write") f.rawNoteReceipt.mockResolvedValueOnce(null);
      await f.dialog.getByRole("button", { name: "Send notes" }).click();
      await vi.waitFor(() =>
        expect(f.rawNoteReceipt).toHaveBeenCalledTimes(scenario === "changed before write" ? 2 : 1),
      );
      if (scenario === "receiver replaced") f.replace({ kind: "cli", token: "replacement" });
      release();
      const messages = {
        uncertain: "The SDK may still save this batch.",
        "receiver replaced":
          "The selected agent session changed. Reopen Send notes to select the current session.",
        "changed before write":
          "The earlier delivery changed. Reopen Send notes to review the saved revisions.",
      };
      await expect.element(f.dialog.getByRole("alert")).toHaveTextContent(messages[scenario]);
      expect(consume).not.toHaveBeenCalled();
      expect(await f.harness.diffNotes.list(f.project)).toEqual([f.original]);
      expect(f.writes() ?? []).toEqual([]);
    },
  );

  it("keeps one Chat user bubble per revision batch after cleanup fails, including identical text", async () => {
    // A version set is the receiver identity even when two saved notes render identically.
    const f = await mountedChatInspector();
    const note = await f.diffNotes.save({
      id: null,
      projectId: f.project.id,
      path: "src/auth.ts",
      side: "new",
      startLine: 10,
      endLine: 10,
      quoted: "example",
      body: "same",
    });
    const original = (await f.diffNotes.prepareSend(f.project.id))!;
    const consume = vi
      .spyOn(f.diffNotes, "consume")
      .mockRejectedValueOnce(new Error("storage locked"));
    const target = f.shell.diffNotes.noteTargets(f.project.id).find((t) => t.paneId === f.pane)!;
    f.send
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(original.notes)
      .mockResolvedValueOnce(undefined);
    const send = (versions: typeof original.notes) =>
      f.shell.diffNotes.sendNotes(f.project.id, target, original.payload, versions);
    expect(await send(original.notes)).toMatchObject({
      ok: true,
      cleanupError: expect.stringContaining("storage locked"),
    });
    expect(await send(original.notes)).toEqual({ ok: true });
    const same = await f.diffNotes.save({ ...note, id: null });
    expect(same.id).not.toBe(note.id);
    const next = (await f.diffNotes.prepareSend(f.project.id))!;
    expect(next.payload).toBe(original.payload);
    expect(await send(next.notes)).toEqual({ ok: true });
    expect(consume.mock.calls.map((c) => c[1])).toEqual([
      original.notes,
      original.notes,
      next.notes,
    ]);
    const events = f.shell.chat.snapshot(f.pane)!.events.filter((row) => row.kind === "user");
    expect(events.map((row) => row.text)).toEqual([original.payload, original.payload]);
    expect([...f.writesBySession.values()].flat()).toEqual([]);
  });
  it("sends the complete 17-note preview above 64 KiB to the selected chat after the raw session exits", async () => {
    const { send, shell, project, diffNotes, view, key, generation, writesBySession } =
      await mountedChatInspector();
    const bodies = Array.from({ length: 17 }, (_, i) =>
      `Review item ${String(i + 1)}. `.padEnd(3900, "x"),
    );
    const quoted = "  if (!token) return false;";
    await Promise.all(
      bodies.map((body, i) =>
        diffNotes.save({
          id: null,
          projectId: project.id,
          path: "src/auth.ts",
          side: "new",
          startLine: i + 10,
          endLine: i + 10,
          quoted,
          body,
        }),
      ),
    );
    shell.workspace.openDiff(project, "src/auth.ts");
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("17 notes");
    const notes = await diffNotes.list(project.id);
    const reviewed = bodies
      .map((body, i) => `src/auth.ts:L${String(i + 10)}\n> ${quoted}\n${body}`)
      .join("\n\n");
    expect(new TextEncoder().encode(reviewed).length).toBeGreaterThan(64 * 1024);
    const consume = vi.spyOn(diffNotes, "consume");
    const versions = notes.map(({ id, revision }) => ({ id, revision }));
    const recorded = new Map<string, string>();
    let acknowledge!: () => void;
    send.mockImplementation(async (_receiver, text, noteVersions) => {
      if (!noteVersions) throw new Error("Missing note revisions");
      const batch = JSON.stringify(noteVersions);
      if (!recorded.has(batch)) {
        recorded.set(batch, text);
        throw new Error("The receiver stopped before acknowledging the recorded message.");
      }
      expect(recorded.get(batch)).toBe(text);
      await new Promise<void>((resolve) => {
        acknowledge = resolve;
      });
    });
    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 17 notes" });
    await expect.element(dialog.getByText("Message preview (17 notes)")).toBeVisible();
    expect(dialog.getByTestId("send-notes-preview").element().textContent).toBe(reviewed);
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent("The receiver stopped before acknowledging the recorded message.");
    expect(send).toHaveBeenCalledExactlyOnceWith({ key, generation }, reviewed, versions);
    expect(consume).not.toHaveBeenCalled();
    expect(recorded.size).toBe(1);
    expect(await diffNotes.list(project.id)).toEqual(notes);
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(2));
    expect(send).toHaveBeenLastCalledWith({ key, generation }, reviewed, versions);
    expect(recorded.size).toBe(1);
    expect(consume).not.toHaveBeenCalled();
    expect(await diffNotes.list(project.id)).toEqual(notes);
    const edited = await diffNotes.save({
      ...notes[0]!,
      body: "Revised while the batch was in flight.",
    });
    acknowledge();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(consume).toHaveBeenCalledExactlyOnceWith(
      project.id,
      notes.map(({ id, revision }) => ({ id, revision })),
    );
    expect(await diffNotes.list(project.id)).toEqual([edited]);
    expect([...writesBySession.values()].flat()).toEqual([]);
  });

  it.each(["add C1", "edit B2"] as const)(
    "asks for a new preview after reconciling A1+B1 when the user chooses to %s",
    async (change) => {
      const { send, shell, project, diffNotes, view, pane, writesBySession } =
        await mountedChatInspector();
      const save = (body: string, startLine: number) =>
        diffNotes.save({
          id: null,
          projectId: project.id,
          path: "src/auth.ts",
          side: "new",
          startLine,
          endLine: startLine,
          quoted: "example",
          body,
        });
      await save("A1", 10);
      const b1 = await save("B1", 11);
      const prior = (await diffNotes.prepareSend(project.id))!;
      const consume = vi.spyOn(diffNotes, "consume");
      const received: string[] = [];
      // Simulate a peer that records the first payload, then exits before its replay arrives.
      send.mockImplementationOnce(async (_receiver, text, versions) => {
        expect(versions).toEqual(prior.notes);
        received.push(text);
        throw new Error("Replay was lost.");
      });
      shell.workspace.openDiff(project, "src/auth.ts");
      await view.getByRole("button", { name: "Send notes" }).click();
      const dialog = view.getByRole("dialog");
      const confirm = dialog.getByRole("button", { name: "Send notes" });
      await confirm.click();
      await expect.element(dialog.getByRole("alert")).toHaveTextContent("Replay was lost.");
      expect(consume).not.toHaveBeenCalled();
      await dialog.getByRole("button", { name: "Cancel" }).click();

      const keep =
        change === "add C1" ? await save("C1", 12) : await diffNotes.save({ ...b1, body: "B2" });
      const mixed = (await diffNotes.prepareSend(project.id))!;
      send.mockImplementationOnce(async (_receiver, text, versions) => {
        expect(text).toBe(mixed.payload);
        expect(versions).toEqual(mixed.notes);
        return prior.notes;
      });
      await view.getByRole("button", { name: "Send notes" }).click();
      expect(dialog.getByTestId("send-notes-preview").element().textContent).toBe(mixed.payload);
      await confirm.click();
      await expect
        .element(dialog.getByRole("alert"))
        .toHaveTextContent(
          "The earlier notes reached Chat. Review the remaining notes before sending.",
        );
      const remaining = (await diffNotes.prepareSend(project.id))!;
      expect(await diffNotes.list(project.id)).toEqual([keep]);
      expect(dialog.getByTestId("send-notes-preview").element().textContent).toBe(
        remaining.payload,
      );
      expect(consume).toHaveBeenCalledExactlyOnceWith(project.id, prior.notes);
      expect(received).toEqual([prior.payload]);
      expect(send).toHaveBeenCalledTimes(2);
      expect(shell.chat.snapshot(pane)?.events.filter((event) => event.kind === "user")).toEqual(
        [],
      );

      let acknowledge!: () => void;
      send.mockImplementationOnce(async (_receiver, text, versions) => {
        expect(versions).toEqual(remaining.notes);
        received.push(text);
        await new Promise<void>((resolve) => {
          acknowledge = resolve;
        });
      });
      await confirm.click();
      await vi.waitFor(() => expect(received).toEqual([prior.payload, remaining.payload]));
      const independent = await save("Independent note", 13);
      acknowledge();
      await expect.element(dialog).not.toBeInTheDocument();
      expect(consume).toHaveBeenLastCalledWith(project.id, remaining.notes);
      expect(await diffNotes.list(project.id)).toEqual([independent]);
      expect([...writesBySession.values()].flat()).toEqual([]);
    },
  );

  it("sends the reviewed text as one chat message after an edit and consumes only its acknowledged revision", async () => {
    const { harness, dialog, send, original, project, agent, writes } = await previewChatNotes();
    const button = dialog.getByRole("button", { name: "Send notes" });
    await expect.element(dialog.getByText("Message preview (1 note)")).toBeVisible();
    const edited = await harness.diffNotes.save({
      ...original,
      body: "Edited before confirmation.",
    });
    await button.click();
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent("The notes changed. Review the updated preview before sending.");
    expect(dialog.getByTestId("send-notes-preview").element().textContent).toContain(edited.body);
    expect(send).not.toHaveBeenCalled();
    const consume = vi.spyOn(harness.diffNotes, "consume");
    let acknowledge!: (outcome: UserSendOutcome) => void;
    send.mockReturnValueOnce(
      new Promise((resolve) => {
        acknowledge = resolve;
      }),
    );
    await button.click();
    await vi.waitFor(() =>
      expect(send).toHaveBeenCalledExactlyOnceWith(
        project,
        agent.paneId,
        "original",
        "src/auth.ts:L10\n>   if (!token) return false;\nEdited before confirmation.",
        [{ id: edited.id, revision: edited.revision }],
      ),
    );
    expect(await harness.diffNotes.list(project)).toEqual([edited]);
    expect(consume).not.toHaveBeenCalled();
    const later = await harness.diffNotes.save({
      ...edited,
      body: "Edited while chat was accepting the message.",
    });
    acknowledge({ ok: true });
    await expect.element(dialog).not.toBeInTheDocument();
    expect(consume).toHaveBeenCalledExactlyOnceWith(project, [
      { id: edited.id, revision: edited.revision },
    ]);
    expect(await harness.diffNotes.list(project)).toEqual([later]);
    expect(writes()).toEqual([]);
  });

  it.each([
    ["chat", "chat"],
    ["chat", "cli"],
    ["cli", "chat"],
    ["cli", "cli"],
  ] as const)(
    "keeps the preview pinned when a %s receiver is replaced by a %s receiver",
    async (initialKind, nextKind) => {
      const { harness, dialog, send, original, project, replace, writes } =
        await previewChatNotes(initialKind);
      replace({ kind: nextKind, token: "replacement" });
      await dialog.getByRole("button", { name: "Send notes" }).click();
      await expect
        .element(dialog.getByRole("alert"))
        .toHaveTextContent(
          "The selected agent session changed. Reopen Send notes to select the current session.",
        );
      expect(send).not.toHaveBeenCalled();
      expect(writes()).toEqual([]);
      expect(await harness.diffNotes.list(project)).toEqual([original]);
    },
  );

  it("cancels the confirmed send if the diff closes while notes are being prepared", async () => {
    const { harness, dialog, view, send, original, project } = await previewChatNotes();
    const prepared = await harness.diffNotes.prepareSend(project);
    let finish!: () => void;
    const prepare = vi.spyOn(harness.diffNotes, "prepareSend").mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = () => resolve(prepared);
        }),
    );
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await vi.waitFor(() => expect(prepare).toHaveBeenCalledOnce());
    await view.unmount();
    finish();
    await prepare.mock.results[0]?.value;
    expect(send).not.toHaveBeenCalled();
    expect(await harness.diffNotes.list(project)).toEqual([original]);
  });

  it("keeps an accepted OpenCode note revision after a lost acknowledgement without resending it", async () => {
    const { harness, view, dialog, send, original, project, replace, writes, agent } =
      await previewChatNotes();
    // Only an OpenCode receiver relies on the pending reservation instead of a journal.
    harness.shell.workspace
      .terminal(agent.paneId)!
      .rememberConversation({ cli: "opencode", id: "ses_review", hostId: null });
    const accepted: string[] = [];
    send.mockImplementation(async (_project, _pane, _token, text) => {
      accepted.push(text);
      return { ok: false, uncertain: true, reason: "Acknowledgement lost." };
    });
    const consume = vi.spyOn(harness.diffNotes, "consume");
    const button = dialog.getByRole("button", { name: "Send notes" });
    await button.click();
    const alert = () => dialog.getByRole("alert").query()?.textContent;
    await expect.poll(alert).toContain("Acknowledgement lost.");
    await button.click();
    expect(accepted).toHaveLength(1);
    await expect.poll(alert).toContain("may already have reached");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    replace({ kind: "cli", token: "resumed" });
    await view.getByRole("button", { name: "Send notes" }).click();
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect.poll(alert).toContain("may already have reached");
    expect(accepted).toHaveLength(1);
    expect(consume).not.toHaveBeenCalled();
    expect(writes()).toEqual([]);
    expect(await harness.diffNotes.list(project)).toEqual([original]);
  });

  it.each(["Chat is busy", "Delivery could not be verified"])(
    "retains notes and the preview when chat replies %s",
    async (reason) => {
      const { harness, dialog, send, original, project, writes } = await previewChatNotes();
      send.mockResolvedValueOnce({ ok: false, reason });
      const consume = vi.spyOn(harness.diffNotes, "consume");
      await dialog.getByRole("button", { name: "Send notes" }).click();
      await expect.element(dialog.getByRole("alert")).toHaveTextContent(reason);
      expect(send).toHaveBeenCalledTimes(1);
      expect(consume).not.toHaveBeenCalled();
      expect(writes()).toEqual([]);
      expect(await harness.diffNotes.list(project)).toEqual([original]);
    },
  );

  it("reviews merge and push separately and sends only the approved destination and preview", async () => {
    const { shell, projects } = createHarness();
    const { added } = await projects.add({
      host: null,
      path: "/home/me/app",
      name: "Notes",
      origin: "manual",
    });
    await shell.projects.load();
    const task = { branch: "task/review", path: "/home/me/app-task-review", identity: "fixture" };
    vi.spyOn(shell.projects, "taskStatus").mockResolvedValue({
      reviewId: "fixture",
      repoRoot: task.path,
      branch: {
        name: task.branch,
        oid: "a".repeat(40),
        detached: false,
        upstream: null,
        ahead: 0,
        behind: 0,
      },
      stale: false,
      truncated: false,
      entries: [],
    });
    const previews = {
      merge: "Advance integration to aaaaaaa",
      push: "Push task/review to https://example.test/project",
    };
    const action = vi
      .spyOn(shell.projects, "taskBranchAction")
      .mockImplementation(async (_selection, dest) =>
        dest === null ? previews.push : previews.merge,
      );
    await render(
      <TaskWorktreeDetails shell={shell} project={added} task={task} onClose={() => {}} />,
    );
    const details = page.getByRole("dialog", { name: task.branch });
    const button = (name: string) => details.getByRole("button", { name, exact: true });
    await button("Merge task branch").click();
    await details.getByRole("textbox", { name: "Local integration branch" }).fill("integration");
    await button("Review merge").click();
    await expect.element(details.getByText(previews.merge)).toBeVisible();
    await button("Cancel merge").click();
    await button("Push task branch").click();
    await button("Review push").click();
    await expect.element(details.getByText(previews.push)).toBeVisible();
    await button("Cancel push").click();
    await button("Merge task branch").click();
    await details.getByRole("textbox", { name: "Local integration branch" }).fill("integration");
    await button("Review merge").click();
    await button("Confirm merge").click();
    await expect.element(details.getByText("Integration branch advanced.")).toBeVisible();
    await button("Push task branch").click();
    await button("Review push").click();
    await button("Confirm push").click();
    await expect.element(details.getByText("Remote branch updated.")).toBeVisible();
    expect(action.mock.calls.map(([, dest, approval]) => [dest, approval])).toEqual([
      ["integration", null],
      [null, null],
      ["integration", null],
      ["integration", previews.merge],
      [null, null],
      [null, previews.push],
    ]);
    expect(
      action.mock.calls.every(([s]) => s.path === task.path && s.identity === task.identity),
    ).toBe(true);
  });

  it("reviews a saved conflict separately from the editable task commit draft", async () => {
    const { shell, projects } = createHarness();
    const { added } = await projects.add({
      host: null,
      path: "/home/me/app",
      name: "Notes",
      origin: "manual",
    });
    await shell.projects.load();
    const task = { branch: "task/review", path: "/home/me/app-task-review", identity: "fixture" };
    let resolved = false;
    const read = vi.spyOn(shell.projects, "taskStatus").mockImplementation(async (selection) => ({
      reviewId: "fixture",
      repoRoot: selection.path,
      branch: {
        name: task.branch,
        oid: "a".repeat(40),
        detached: false,
        upstream: null,
        ahead: 0,
        behind: 0,
      },
      stale: false,
      truncated: false,
      entries: [
        {
          path: "one.txt",
          origPath: null,
          exactPath: true,
          staged: resolved,
          state: resolved ? "modified" : "conflicted",
          stats: { additions: 1, deletions: 1, binary: false },
        },
      ],
    }));
    const approved = "Mark one.txt resolved\n\nsaved contents";
    const apply = vi
      .spyOn(shell.projects, "taskConflictResolution")
      .mockImplementation(async (_selection, _file, preview) => {
        if (preview === approved) resolved = true;
        return approved;
      });
    vi.spyOn(shell.projects, "taskDiff").mockResolvedValue({
      path: "one.txt",
      origPath: null,
      content: { kind: "empty" },
    });
    await render(
      <TaskWorktreeDetails shell={shell} project={added} task={task} onClose={() => {}} />,
    );
    const details = page.getByRole("dialog", { name: task.branch });
    await details.getByRole("button", { name: /one.txt/ }).click();
    const review = details.getByRole("button", { name: "Review saved resolution" });
    await review.click();
    await details.getByRole("button", { name: "Cancel resolution" }).click();
    expect(resolved).toBe(false);
    await review.click();
    await details.getByRole("button", { name: "Mark resolved" }).click();
    await details.getByRole("button", { name: "Draft commit message" }).click();
    const draft = details.getByRole("textbox", { name: "Task commit message" });
    await expect.element(draft).toHaveValue("Update one.txt\n\n- Update one.txt (+1, -1)");
    await draft.fill("Handle the conflict");
    expect(apply.mock.calls.map((call) => call[2])).toEqual([null, null, approved]);
    expect(
      read.mock.calls.every(([s]) => s.identity === task.identity && s.path === task.path),
    ).toBe(true);
  });
  it("reviews merge and push for an SSH checkout and sends no approval after a cancel", async () => {
    const h = createHarness();
    const { shell } = h;
    const remote = (await h.hosts.saveHost({ label: "Build SSH", address: "build.test" }))
      .hosts[0]!;
    await shell.hosts.load();
    h.projects.setFolder({ host: remote.id, path: "/srv/app" });
    const { added } = await h.projects.add({
      host: remote.id,
      path: "/srv/app",
      name: "Remote",
      origin: "manual",
    });
    await shell.projects.load();
    const task = { branch: "task/review", path: "/srv/app-task-review", identity: "7:fixture" };
    vi.spyOn(shell.projects, "taskStatus").mockResolvedValue({
      reviewId: "fixture",
      repoRoot: task.path,
      branch: {
        name: task.branch,
        oid: "b".repeat(40),
        detached: false,
        upstream: null,
        ahead: 0,
        behind: 0,
      },
      stale: false,
      truncated: false,
      entries: [],
    });
    const preview = "Fast-forward integration from aaaa to bbbb";
    let busy = true;
    const action = vi
      .spyOn(shell.projects, "taskBranchAction")
      .mockImplementation(async (_selection, _dest, approved) => {
        if (approved !== null && busy) {
          busy = false;
          throw new Error("The host is running too many commands. Nothing was changed. Try again.");
        }
        return preview;
      });
    await render(
      <TaskWorktreeDetails shell={shell} project={added} task={task} onClose={() => {}} />,
    );
    const details = page.getByRole("dialog", { name: task.branch });
    const button = (name: string) => details.getByRole("button", { name, exact: true });
    const destination = details.getByRole("textbox", { name: "Integration branch on Build SSH" });
    await button("Merge task branch").click();
    await destination.fill("integration");
    await button("Review merge").click();
    await expect.element(details.getByText(preview)).toBeVisible();
    await expect.element(destination).toBeDisabled();
    await button("Cancel merge").click();
    await expect.element(details.getByText(preview)).not.toBeInTheDocument();
    // A changed destination needs its own review: the cancelled preview is never sent.
    await button("Merge task branch").click();
    await destination.fill("release");
    await button("Review merge").click();
    await button("Confirm merge").click();
    await expect
      .element(details.getByRole("status"))
      .toHaveTextContent("The host is running too many commands. Nothing was changed. Try again.");
    await expect.element(button("Review merge")).toBeVisible();
    await button("Review merge").click();
    await button("Confirm merge").click();
    await expect.element(details.getByText("Integration branch advanced.")).toBeVisible();
    await button("Push task branch").click();
    await button("Review push").click();
    await button("Cancel push").click();
    expect(action.mock.calls.map(([, dest, approval]) => [dest, approval])).toEqual([
      ["integration", null],
      ["release", null],
      ["release", preview],
      ["release", null],
      ["release", preview],
      [null, null],
    ]);
    expect(
      action.mock.calls.every(
        ([s]) => s.projectId === added.id && s.path === task.path && s.identity === task.identity,
      ),
    ).toBe(true);
  });

  it("drops a reviewed SSH merge when another checkout is selected before the confirmation", async () => {
    const h = createHarness();
    const { shell } = h;
    const remote = (await h.hosts.saveHost({ label: "Build SSH", address: "build.test" }))
      .hosts[0]!;
    await shell.hosts.load();
    h.projects.setFolder({ host: remote.id, path: "/srv/app" });
    const { added } = await h.projects.add({
      host: remote.id,
      path: "/srv/app",
      name: "Remote",
      origin: "manual",
    });
    await shell.projects.load();
    const tasks = ["first", "second"].map((name) => ({
      branch: "task/" + name,
      path: "/srv/app-task-" + name,
      identity: "7:" + name,
    }));
    const first = tasks[0]!,
      second = tasks[1]!;
    vi.spyOn(shell.projects, "taskStatus").mockImplementation(async (selection) => ({
      reviewId: "fixture",
      repoRoot: selection.path,
      branch: {
        name: selection.branch,
        oid: "c".repeat(40),
        detached: false,
        upstream: null,
        ahead: 0,
        behind: 0,
      },
      stale: false,
      truncated: false,
      entries: [],
    }));
    const action = vi
      .spyOn(shell.projects, "taskBranchAction")
      .mockImplementation(async (selection) => "Fast-forward integration for " + selection.branch);
    const view = await render(
      <TaskWorktreeDetails shell={shell} project={added} task={first} onClose={() => {}} />,
    );
    const details = page.getByRole("dialog");
    const button = (name: string) => details.getByRole("button", { name, exact: true });
    await button("Merge task branch").click();
    await details
      .getByRole("textbox", { name: "Integration branch on Build SSH" })
      .fill("integration");
    await button("Review merge").click();
    await expect.element(button("Confirm merge")).toBeVisible();
    await view.rerender(
      <TaskWorktreeDetails shell={shell} project={added} task={second} onClose={() => {}} />,
    );
    await expect.element(page.getByRole("dialog", { name: second.branch })).toBeVisible();
    await expect.element(button("Confirm merge")).not.toBeInTheDocument();
    await expect
      .element(page.getByText("Fast-forward integration for task/first"))
      .not.toBeInTheDocument();
    expect(action.mock.calls.map(([s, dest, approval]) => [s.identity, dest, approval])).toEqual([
      [first.identity, "integration", null],
    ]);
  });

  it("reviews a saved conflict on an SSH checkout and stages nothing after a cancel", async () => {
    const h = createHarness();
    const { shell } = h;
    const remote = (await h.hosts.saveHost({ label: "Build SSH", address: "build.test" }))
      .hosts[0]!;
    await shell.hosts.load();
    h.projects.setFolder({ host: remote.id, path: "/srv/app" });
    const { added } = await h.projects.add({
      host: remote.id,
      path: "/srv/app",
      name: "Remote",
      origin: "manual",
    });
    await shell.projects.load();
    const task = { branch: "task/review", path: "/srv/app-task-review", identity: "7:fixture" };
    let resolved = false;
    vi.spyOn(shell.projects, "taskStatus").mockImplementation(async (selection) => ({
      reviewId: "fixture",
      repoRoot: selection.path,
      branch: {
        name: task.branch,
        oid: "b".repeat(40),
        detached: false,
        upstream: null,
        ahead: 0,
        behind: 0,
      },
      stale: false,
      truncated: false,
      entries: [
        {
          path: "one.txt",
          origPath: null,
          exactPath: true,
          staged: resolved,
          state: resolved ? "modified" : "conflicted",
          stats: { additions: 1, deletions: 1, binary: false },
        },
      ],
    }));
    vi.spyOn(shell.projects, "taskDiff").mockResolvedValue({
      path: "one.txt",
      origPath: null,
      content: { kind: "empty" },
    });
    const approved = "Mark one.txt resolved\n\nsaved contents on the host";
    const apply = vi
      .spyOn(shell.projects, "taskConflictResolution")
      .mockImplementation(async (_selection, _file, preview) => {
        if (preview === approved) resolved = true;
        return approved;
      });
    await render(
      <TaskWorktreeDetails shell={shell} project={added} task={task} onClose={() => {}} />,
    );
    const details = page.getByRole("dialog", { name: task.branch });
    await details.getByRole("button", { name: /one.txt/ }).click();
    const review = details.getByRole("button", { name: "Review saved resolution" });
    await review.click();
    await details.getByRole("button", { name: "Cancel resolution" }).click();
    expect(resolved).toBe(false);
    await review.click();
    await details.getByRole("button", { name: "Mark resolved" }).click();
    await expect.poll(() => resolved).toBe(true);
    expect(apply.mock.calls.map((call) => call[2])).toEqual([null, null, approved]);
    expect(
      apply.mock.calls.every(([s]) => s.projectId === added.id && s.identity === task.identity),
    ).toBe(true);
  });

  it.each([
    "deliver",
    "cancel",
    "replace checkout",
    "reconnect",
    "refuse",
    "replace range",
    "change second line",
    "reopen SSH checkout",
    "reopen SSH checkout with changed line",
  ])(
    "keeps committed line notes in the selected checkout through admission: %s",
    async (scenario) => {
      let release!: () => void;
      const admission = vi.fn<() => Promise<void>>(
        () =>
          new Promise<void>((resolve) => {
            release = resolve;
          }),
      );
      const h = createHarness({ awaitUserAdmission: admission });
      const { shell } = h;
      const reopen = scenario.startsWith("reopen SSH checkout");
      const remote =
        scenario === "reconnect" || reopen
          ? (await h.hosts.saveHost({ label: "Review SSH", address: "review.test" })).hosts[0]
          : undefined;
      await shell.hosts.load();
      const host = remote?.id ?? null;
      h.projects.setFolder({ host, path: "/home/me/app" });
      const { added } = await h.projects.add({
        host,
        path: "/home/me/app",
        name: "Review",
        origin: "manual",
      });
      await shell.projects.load();
      const tasks = ["first", "second"].map((name) => ({
        branch: "task/" + name,
        path: added.path + "-task-" + name,
        identity: reopen ? "41:" + name : name,
      }));
      const first = tasks[0]!,
        second = tasks[1]!;
      const select = (task: typeof first) => ({
        ...task,
        projectId: added.id,
        projectPath: added.path,
      });
      const place = {
        hostId: host,
        hostLabel: remote?.label ?? "This computer",
        projectId: added.id,
      };
      const parent = h.openAgent({ ...place, label: "Parent", folder: added.path });
      const root = await render(<Root shell={shell} />);
      const sibling = h.openAgent({
        ...place,
        label: "Sibling",
        folder: second.path,
        taskCheckout: select(second),
      });
      await vi.waitFor(() =>
        expect(shell.workspace.terminal(sibling.paneId)?.terminal.modes.bracketedPasteMode).toBe(
          true,
        ),
      );
      const chosen = h.openAgent({
        ...place,
        label: "Selected",
        folder: first.path,
        taskCheckout: select(first),
      });
      const ctl = shell.workspace.terminal(chosen.paneId)!;
      await vi.waitFor(() => expect(ctl.terminal.modes.bracketedPasteMode).toBe(true));
      await vi.waitFor(() =>
        expect(
          shell.diffNotes.targets(added.id, undefined, select(first)).map((t) => t.paneId),
        ).toEqual([chosen.paneId]),
      );
      const writers = [chosen, sibling, parent].map((p) =>
        h.writesBySession.get(shell.workspace.terminal(p.paneId)!.sessionId!)!,
      );
      vi.spyOn(shell.projects, "taskStatus").mockImplementation(async (s) => ({
        reviewId: "fixture",
        repoRoot: s.path,
        branch: {
          name: s.branch,
          oid: s.identity,
          detached: false,
          upstream: null,
          ahead: 0,
          behind: 0,
        },
        entries: [
          {
            path: "same.txt",
            origPath: null,
            state: "modified",
            staged: true,
            exactPath: true,
            stats: { additions: s.identity === "first" ? 1 : 2, deletions: 1, binary: false },
          },
        ],
        stale: false,
        truncated: false,
      }));
      let ancestor = "common";
      let secondLineChanged = false;
      const committedStats = { additions: 1, deletions: 0, binary: false };
      vi.spyOn(shell.projects, "taskCommittedDiff").mockImplementation(async (s) => ({
        mergeBase: ancestor,
        head: s.branch.slice("task/".length),
        totalFiles: 3,
        totalKnown: true,
        truncated: false,
        files: ["same.txt", "next.txt", "unnoted.txt"].map((path) => ({
          path,
          stats: committedStats,
          unavailable: null,
        })),
      }));
      const compare = vi
        .spyOn(shell.projects, "taskCommittedFile")
        .mockImplementation(async (s, _base, path) => ({
          mergeBase: ancestor,
          head: s.branch.slice("task/".length),
          preview: {
            kind: "diff",
            file: {
              path,
              origPath: null,
              content: {
                kind: "patch",
                stats: committedStats,
                hunks: [
                  {
                    header: "@@ -0,0 +1 @@",
                    oldStart: 0,
                    newStart: 1,
                    oldCount: 0,
                    newCount: 1,
                    lines: [
                      {
                        kind: "addition",
                        oldLine: null,
                        newLine: 1,
                        text:
                          secondLineChanged && path === "next.txt"
                            ? "updated"
                            : s.branch.slice("task/".length) + " committed " + path,
                        noNewline: false,
                      },
                    ],
                  },
                ],
              },
            },
          },
        }));
      const props = { shell, project: added, onClose: () => {} };
      let view = await render(<CompareTaskWorktrees {...props} entries={tasks} />);
      await view.getByRole("textbox", { name: "Base branch for committed changes" }).fill("main");
      await view.getByRole("button", { name: "Refresh comparison" }).click();
      let pane = view.getByRole("region", { name: first.branch });
      await pane.getByRole("button", { name: "Add note on line 1", exact: true }).click();
      await pane.getByRole("textbox", { name: "Line note" }).fill("Check this line");
      await pane.getByRole("button", { name: "next.txt", exact: true }).click();
      await pane.getByRole("button", { name: "Add note on line 1", exact: true }).click();
      await pane.getByRole("textbox", { name: "Line note" }).fill("Check the second file");
      await pane.getByRole("button", { name: "same.txt", exact: true }).click();
      await pane.getByRole("button", { name: "Add note on line 1", exact: true }).click();
      await expect
        .element(pane.getByRole("textbox", { name: "Line note" }))
        .toHaveValue("Check this line");
      await pane.getByRole("button", { name: "Review 2 line notes" }).click();
      const dialog = page.getByRole("dialog", { name: "Send task line notes" });
      const payload =
        "task/first (common...first)\nsame.txt:L1\n> first committed same.txt\nCheck this line\n\ntask/first (common...first)\nnext.txt:L1\n> first committed next.txt\nCheck the second file";
      expect(dialog.getByLabelText("Context preview").element().textContent).toBe(payload);
      // Reopening the SSH checkout keeps its notes for the same checkout only.
      async function reviewAfterReopen() {
        await dialog.getByRole("button", { name: "Cancel" }).click();
        await view.unmount();
        h.disconnect.get(ctl.sessionId!)!();
        const reopened = tasks.map((task) => ({
          branch: task.branch,
          path: task.path,
          identity: task.identity.replace("41:", "42:"),
        }));
        const current = reopened[0]!;
        const openReview = async (project: typeof added, entries: typeof tasks) => {
          const mounted = await render(
            <CompareTaskWorktrees {...props} project={project} entries={entries} />,
          );
          await mounted
            .getByRole("textbox", { name: "Base branch for committed changes" })
            .fill("main");
          await mounted.getByRole("button", { name: "Refresh comparison" }).click();
          const region = mounted.getByRole("region", { name: first.branch });
          await expect
            .element(region.getByRole("button", { name: "same.txt", exact: true }))
            .toBeVisible();
          return { mounted, region };
        };
        // Another host, then a replaced checkout, show none of the notes. One at a time.
        const expectNoPendingNotes = async (project: typeof added, entries: typeof tasks) => {
          const { mounted, region } = await openReview(project, entries);
          expect(
            region.getByRole("region", { name: "Pending task notes" }).elements(),
          ).toHaveLength(0);
          await mounted.unmount();
        };
        await expectNoPendingNotes({ ...added, host: "another-saved-host" }, reopened);
        await expectNoPendingNotes(added, [
          { ...current, identity: "42:replacement" },
          reopened[1]!,
        ]);
        const fresh = h.openAgent({
          ...place,
          label: "Reconnected",
          folder: current.path,
          taskCheckout: select(current),
        });
        const controller = shell.workspace.terminal(fresh.paneId)!;
        await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
        writers.push(h.writesBySession.get(controller.sessionId!)!);
        const result = await openReview(added, reopened);
        view = result.mounted;
        pane = result.region;
        const pending = pane.getByRole("region", { name: "Pending task notes" });
        await pending.getByRole("button", { name: /next\.txt/ }).click();
        await expect
          .element(pane.getByRole("textbox", { name: "Line note" }))
          .toHaveValue("Check the second file");
        await pane.getByRole("button", { name: "Review 2 line notes" }).click();
        expect(dialog.getByLabelText("Context preview").element().textContent).toBe(payload);
        compare.mockClear();
      }
      if (reopen) await reviewAfterReopen();
      const send = vi.spyOn(shell.agentContext, "sendAgentContext");
      const beforeSend = compare.mock.calls.length;
      await dialog.getByRole("button", { name: "Send to agent" }).click();
      await vi.waitFor(() => expect(admission).toHaveBeenCalled());
      if (scenario === "cancel") await dialog.getByRole("button", { name: "Cancel" }).click();
      if (scenario === "replace checkout")
        await view.rerender(
          <CompareTaskWorktrees
            {...props}
            entries={[{ ...first, identity: "replacement" }, second]}
          />,
        );
      if (scenario === "reconnect") {
        const previous = ctl.sessionId!;
        h.disconnect.get(previous)!();
        ctl.startNewAgent();
        await vi.waitFor(() => {
          if (ctl.sessionId === undefined || ctl.sessionId === previous)
            throw new Error("Waiting for the replacement session");
        });
        writers.push(h.writesBySession.get(ctl.sessionId!)!);
      }
      if (scenario === "refuse")
        compare.mockRejectedValueOnce(new Error("Selected connection changed"));
      if (scenario === "replace range") ancestor = "replacement ancestor";
      if (scenario === "change second line" || scenario === "reopen SSH checkout with changed line")
        secondLineChanged = true;
      release();
      await Promise.allSettled([send.mock.results[0]!.value]);
      expect(writers).toEqual([
        scenario === "deliver" ? ["\u001b[200~" + payload + "\u001b[201~"] : [],
        [],
        [],
        ...(scenario === "reconnect" ? [[]] : []),
        ...(reopen
          ? [scenario === "reopen SSH checkout" ? ["\u001b[200~" + payload + "\u001b[201~"] : []]
          : []),
      ]);
      // Sending re-reads only the noted files, never the whole comparison.
      const verified = compare.mock.calls.slice(beforeSend).map(([, , path]) => path);
      expect(verified.filter((path) => path === "unnoted.txt")).toEqual([]);
      async function checkReopenedReads() {
        expect(compare.mock.calls.map(([selection]) => selection.identity)).toEqual([
          "42:first",
          "42:first",
        ]);
        expect(verified.toSorted()).toEqual(["next.txt", "same.txt"]);
      }
      async function discardChangedNote() {
        await dialog.getByRole("button", { name: "Cancel" }).click();
        await pane.getByRole("button", { name: "Discard note" }).click();
        await expect.element(pane.getByRole("button", { name: "Review line note" })).toBeVisible();
      }
      async function reviewAgain() {
        if (scenario === "refuse") await dialog.getByRole("button", { name: "Cancel" }).click();
        await pane.getByRole("button", { name: "Review 2 line notes" }).click();
        expect(dialog.getByLabelText("Context preview").element().textContent).toBe(payload);
      }
      async function checkDeliveredReads() {
        expect(verified.toSorted()).toEqual(["next.txt", "same.txt"]);
      }
      if (scenario === "deliver") await checkDeliveredReads();
      if (reopen) await checkReopenedReads();
      if (scenario === "reopen SSH checkout with changed line") await discardChangedNote();
      if (scenario === "cancel" || scenario === "refuse") await reviewAgain();
      await root.unmount();
    },
  );

  it.each([
    ["first", 1],
    ["second", 2],
  ] as const)("edits the commit message generated from task %s", async (name, count) => {
    const { shell, projects } = createHarness();
    const { added } = await projects.add({
      host: null,
      path: "/home/me/app",
      name: "Drafts",
      origin: "manual",
    });
    await shell.projects.load();
    const task = { branch: "task/" + name, path: added.path + "-task-" + name, identity: name };
    const read = vi.spyOn(shell.projects, "taskStatus").mockImplementation(async (s) => ({
      reviewId: "fixture",
      repoRoot: s.path,
      branch: {
        name: s.branch,
        oid: s.identity,
        detached: false,
        upstream: null,
        ahead: 0,
        behind: 0,
      },
      stale: false,
      truncated: false,
      entries: [
        {
          path: "same.txt",
          origPath: null,
          state: "modified",
          staged: true,
          exactPath: true,
          stats: { additions: s.identity === "first" ? 1 : 2, deletions: 1, binary: false },
        },
      ],
    }));
    const details = await render(
      <TaskWorktreeDetails shell={shell} project={added} task={task} onClose={() => {}} />,
    );
    await details.getByRole("button", { name: "Draft commit message" }).click();
    const draft = details.getByRole("textbox", { name: "Task commit message" });
    await expect
      .element(draft)
      .toHaveValue("Update same.txt\n\n- Update same.txt (+" + String(count) + ", -1)");
    await draft.fill("Edited " + task.branch);
    await expect.element(draft).toHaveValue("Edited " + task.branch);
    expect(read.mock.calls).toEqual(
      Array.from({ length: 2 }, () => [{ ...task, projectId: added.id, projectPath: added.path }]),
    );
  });

  it.each(["admission", "handoff"])(
    "offers the refusing prompt's confirmation at %s and sends only the freshly confirmed path",
    async (boundary) => {
      const harness = createHarness();
      const { shell, projects, agents, writesBySession } = harness;
      const { added } = await projects.add({
        host: null,
        path: "/home/me/app",
        name: "app",
        origin: "manual",
      });
      await shell.projects.load();
      const agent = harness.openAgent({
        hostId: null,
        hostLabel: "This computer",
        projectId: added.id,
        label: "Claude Code",
        activity: "needsInput",
      });
      const controller = shell.workspace.terminal(agent.paneId)!;
      const view = await render(<Root shell={shell} />);
      await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
      const gate = agents.gateUserSend;
      const checked = vi.spyOn(agents, "gateUserSend").mockImplementation((session, offer) => {
        const result = gate(session, offer);
        return result.kind === "skipped" && result.confirmation
          ? { ...result, reason: "There is an open question." }
          : result;
      });
      if (boundary === "handoff") checked.mockReturnValueOnce({ kind: "allowed" });
      shell.agentContext.showAgentPath(added.id, "docs/build.md");
      const dialog = view.getByRole("dialog", { name: "Send path to agent" });
      const send = dialog.getByRole("button", { name: "Send to agent" });
      const confirm = dialog.getByRole("button", { name: /Confirm paste into Claude Code/ });
      const writes = () => writesBySession.get(controller.sessionId!);
      await send.click();
      await expect
        .element(dialog.getByRole("alert"))
        .toHaveTextContent("There is an open question.");
      expect(writes()).toEqual([]);
      agents.report(agent.getKey(), {
        activity: "needsInput",
        source: "hook",
        question: "A new question",
      });
      await confirm.click();
      await expect
        .element(dialog.getByRole("alert"))
        .toHaveTextContent("status changed since confirmation");
      expect(writes()).toEqual([]);
      await send.click();
      await confirm.click();
      await vi.waitFor(() => expect(writes()).toEqual(["\u001b[200~docs/build.md\u001b[201~"]));

      const originalSession = controller.sessionId!;
      shell.agentContext.showAgentPath(added.id, "docs/other.md");
      await send.click();
      await expect.element(confirm).toBeVisible();
      shell.workspace.closeTab(agent.tabId);
      const replacement = harness.openAgent({
        hostId: null,
        hostLabel: "This computer",
        projectId: added.id,
        label: "Claude Code",
        activity: "needsInput",
      });
      const replacementController = shell.workspace.terminal(replacement.paneId)!;
      await vi.waitFor(() => expect(replacementController.sessionId).toBeDefined());
      await confirm.click();
      await expect
        .element(dialog.getByRole("alert"))
        .toHaveTextContent("The selected agent session changed.");
      expect(writesBySession.get(originalSession)).toEqual(["\u001b[200~docs/build.md\u001b[201~"]);
      expect(writesBySession.get(replacementController.sessionId!)).toEqual([]);
    },
  );

  it("pastes the relative path and the reported upload destination into only the selected agent", async () => {
    const files = fakeFiles();
    const remote = "/tmp/tauminus-agent-fixture/flight_plan.txt";
    const row = completedUpload(remote);
    row.status = { kind: "failed", reason: "Disk full" };
    const expired = {
      ...row,
      destination: "/tmp/old-agent/flight_plan.txt",
      resume: { kind: "chooseFile" } as const,
    };
    const pick = vi
      .fn<NonNullable<FilesClient["uploadForAgent"]>>()
      .mockResolvedValueOnce([expired.id, expired.destination])
      .mockResolvedValueOnce([43, remote]);
    files.uploadForAgent = pick;
    files.transfers = vi.fn<FilesClient["transfers"]>(async () => [expired, { ...row, id: 43 }]);
    const harness = createHarness({ files });
    const { shell, projects, writesBySession } = harness;
    const { added } = await projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await shell.projects.load();
    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId: added.id,
      label: "Claude Code",
    });
    const controller = shell.workspace.terminal(agent.paneId)!;
    const view = await render(<Root shell={shell} />);
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    const writes = () => writesBySession.get(controller.sessionId!);
    shell.agentContext.showAgentPath(added.id, "src/main.rs");
    const send = view.getByRole("dialog", { name: "Send path to agent" });
    await expect.element(send.getByText("src/main.rs")).toBeVisible();
    await send.getByRole("button", { name: "Send to agent" }).click();
    await vi.waitFor(() => expect(writes()).toEqual(["\u001b[200~src/main.rs\u001b[201~"]));
    const [target] = shell.diffNotes.targets(added.id);
    await view.getByRole("button", { name: "More actions for Claude Code" }).click();
    await view.getByRole("menuitem", { name: "Upload File for Agent" }).click();
    const dialog = view.getByRole("dialog", { name: "Upload file for agent" });
    await dialog.getByRole("button", { name: "Choose file" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent("Disk full. The upload connection closed. Choose the file again.");
    await expect.element(dialog.getByText(expired.destination)).toBeVisible();
    expect(writes()).toHaveLength(1);
    row.status = { kind: "completed" };
    await dialog.getByRole("button", { name: "Choose file" }).click();
    await expect.element(dialog.getByText(remote)).toBeVisible();
    expect(writes()).toHaveLength(1);
    await dialog.getByRole("button", { name: "Paste path" }).click();
    await vi.waitFor(() =>
      expect(writes()).toEqual([
        "\u001b[200~src/main.rs\u001b[201~",
        "\u001b[200~" + remote + "\u001b[201~",
      ]),
    );
    expect(pick).toHaveBeenCalledWith(added.id, null);
    const replacement = { ...target!, sessionId: target!.sessionId! + 1 };
    expect(
      (await shell.agentContext.sendAgentContext(added.id, replacement, "src/main.rs")).ok,
    ).toBe(false);
    expect(writes()).toHaveLength(2);
  });

  it("picks an image from the phone composer and pastes only into the captured agent", async () => {
    const original = { width: window.innerWidth, height: window.innerHeight };
    await page.viewport(390, 844);
    try {
      const remote = "/tmp/agent-upload/screen capture.png";
      const row = completedUpload(remote);
      const files = fakeFiles();
      const pick = vi
        .fn<NonNullable<FilesClient["uploadForAgent"]>>()
        .mockResolvedValueOnce(null)
        .mockResolvedValueOnce([row.id, remote]);
      files.uploadForAgent = pick;
      files.transfers = async () => [row];
      const harness = createHarness({ files });
      const { shell, projects, writesBySession } = harness;
      const { added } = await projects.add({
        host: null,
        path: "/home/me/app",
        name: "app",
        origin: "manual",
      });
      await shell.projects.load();
      const place = { hostId: null, hostLabel: "This computer", projectId: added.id };
      const other = harness.openAgent({ ...place, label: "Other agent" });
      const view = await render(<Root shell={shell} />);
      const otherTerminal = shell.workspace.terminal(other.paneId)!;
      await vi.waitFor(() => expect(otherTerminal.terminal.modes.bracketedPasteMode).toBe(true));
      const selected = harness.openAgent({ ...place, label: "Selected agent" });
      const terminal = shell.workspace.terminal(selected.paneId)!;
      await vi.waitFor(() => expect(terminal.terminal.modes.bracketedPasteMode).toBe(true));
      const selectedWrites = writesBySession.get(terminal.sessionId!)!;
      const otherWrites = writesBySession.get(otherTerminal.sessionId!)!;
      await view.getByRole("button", { name: "Expand input" }).click();
      await view.getByRole("button", { name: "Upload file or image" }).click();
      const dialog = view.getByRole("dialog", { name: "Upload file for agent" });
      await expect.element(dialog.getByText("Selected agent")).toBeVisible();
      const choose = dialog.getByRole("button", { name: "Choose file" });
      await choose.click();
      await expect.element(choose).toBeEnabled();
      expect(pick).toHaveBeenCalledTimes(1);
      expect(dialog.getByRole("button", { name: "Paste path" }).elements()).toHaveLength(0);
      expect(selectedWrites).toEqual([]);
      expect(otherWrites).toEqual([]);
      shell.workspace.activateTab(other.tabId);
      await choose.click();
      await expect.element(dialog.getByText(remote)).toBeVisible();
      const paste = dialog.getByRole("button", { name: "Paste path" });
      await expect.element(paste).toBeEnabled();
      expect(pick.mock.calls).toEqual([
        [added.id, null],
        [added.id, null],
      ]);
      expect(selectedWrites).toEqual([]);
      expect(otherWrites).toEqual([]);
      await paste.click();
      await vi.waitFor(() =>
        expect(selectedWrites).toEqual(["\u001b[200~" + remote + "\u001b[201~"]),
      );
      expect(otherWrites).toEqual([]);

      shell.workspace.newTab(
        { host: null, project: added.id, kind: "terminal" },
        { kind: "local", project: added.id },
      );
      await view.getByRole("button", { name: "Expand input" }).click();
      await expect
        .element(view.getByRole("textbox", { name: "app on This computer" }))
        .toBeVisible();
      expect(view.getByRole("button", { name: "Upload file or image" }).elements()).toHaveLength(0);
    } finally {
      await page.viewport(original.width, original.height);
    }
  });

  it("uploads from the phone to the agent's project after its tmux pane moves into another project's tab", async () => {
    const original = { width: window.innerWidth, height: window.innerHeight };
    await page.viewport(390, 844);
    try {
      const remote = "/tmp/agent-upload/moved pane.png";
      const row = completedUpload(remote);
      const files = fakeFiles();
      const pick = vi.fn<NonNullable<FilesClient["uploadForAgent"]>>(async () => [row.id, remote]);
      files.uploadForAgent = pick;
      files.transfers = async () => [row];
      const { view, shell, tab, terminal, source, host, writesBySession } = await movedAgent(files);
      const choosePane = async (number: number) => {
        await view.getByRole("button", { name: "Show 1 tab" }).click();
        await view
          .getByRole("dialog", { name: "Tabs in destination" })
          .getByRole("button", { name: new RegExp("^Pane " + number + ",") })
          .click();
      };
      await choosePane(2);
      const sibling = shell.workspace.terminal(shell.workspace.activeTab!.focused)!;
      await expect.poll(() => sibling.tmuxPane).toBe(81);
      await choosePane(1);
      expect(shell.workspace.activeTab?.focused).toBe(tab.focused);
      await view.getByRole("button", { name: "Expand input" }).click();
      await expect.element(view.getByRole("textbox", { name: "source on dev" })).toBeVisible();
      await view.getByRole("button", { name: "Upload file or image" }).click();
      const dialog = view.getByRole("dialog", { name: "Upload file for agent" });
      await expect.element(dialog.getByText(source.name, { exact: true })).toBeVisible();
      await dialog.getByRole("button", { name: "Choose file" }).click();
      await expect.element(dialog.getByText(remote)).toBeVisible();
      expect(pick.mock.calls).toEqual([[source.id, host.id]]);
      const receiver = terminal.sessionId!;
      expect(writesBySession.get(receiver)).toEqual([]);
      await dialog.getByRole("button", { name: "Paste path" }).click();
      await expect
        .poll(() => writesBySession.get(receiver))
        .toEqual(["\u001b[200~" + remote + "\u001b[201~"]);
      expect(writesBySession.get(sibling.sessionId!)).toEqual([]);
    } finally {
      await page.viewport(original.width, original.height);
    }
  });

  it.each([
    "reattach in tab",
    "reopen from Agents",
    "reopen a replacement",
    "reconnect SSH",
    "reconnect with busy SSH slots",
    "reconnect to a changed checkout",
  ] as const)("checks the task-note receiver after tmux detach and %s", async (action) => {
    let release!: () => void;
    const admission = vi
      .fn<() => Promise<void>>()
      .mockImplementationOnce(
        () =>
          new Promise<void>((resolve) => {
            release = resolve;
          }),
      )
      .mockResolvedValue(undefined);
    const pane = 71;
    const harness = createHarness({
      bracketedTmuxPane: pane,
      inventory: new FakeSessionInventory(),
      awaitUserAdmission: admission,
    });
    const { shell, hosts, projects, agents, writesBySession } = harness;
    const host = (await hosts.saveHost({ label: "Task host", address: "task.test" })).hosts[0]!;
    setFakeLink(host.id, { kind: "connected" });
    await shell.hosts.load();
    const folder = { host: host.id, path: "/srv/task-project" };
    projects.setFolder(folder);
    const { added } = await projects.add({ ...folder, name: "Task project", origin: "manual" });
    await shell.projects.load();
    const selection = {
      projectId: added.id,
      projectPath: added.path,
      branch: "task/review",
      path: added.path + "-task-review",
      identity: "3:checkout",
    };
    let listed = selection;
    const lookup = vi.spyOn(projects, "taskWorktrees").mockImplementation(async () => [listed]);
    const sibling = harness.openAgent({
      hostId: host.id,
      hostLabel: host.label,
      projectId: added.id,
      label: "Sibling",
      folder: selection.path + "-sibling",
      taskCheckout: {
        ...selection,
        branch: "task/sibling",
        path: selection.path + "-sibling",
        identity: "3:sibling",
      },
    });
    const agent = {
      hostId: host.id,
      instance: fakeRuntimeControls.instance(host.id),
      runtimeId: "$5",
    };
    agents.restore(agent, "codex", pane);
    agents.report(agent, { projectId: added.id, activity: "idle", source: "hook" });
    const witness = 11;
    const runningSession = {
      id: agent.runtimeId,
      name: "review",
      witness,
      windows: [
        { index: 0, name: "agent", panes: 1, pane },
        { index: 1, name: "shell", panes: 1, pane: 81 },
      ],
    };
    fakeRuntimeControls.setSessions(host.id, [runningSession]);
    const view = await render(<Root shell={shell} />);
    expect(
      shell.tabs.attachRuntimeSession(host.id, agent, witness, {
        host: host.id,
        project: added.id,
        kind: "agent",
      }).ok,
    ).toBe(true);
    shell.runtimeTabs.rememberTaskCheckout(host.id, agent, witness, selection);
    const targets = () => shell.diffNotes.targets(added.id, undefined, listed);
    await expect.poll(() => targets().length).toBe(1);
    const initial = targets()[0]!;
    const initialController = shell.workspace.terminal(initial.paneId)!;
    await expect.poll(() => initialController.agentPasteProblem(false)).toBeUndefined();
    agents.bindSession(initial.sessionId!, agent);
    const source = {
      checkout: selection,
      sourceProblem: () => undefined,
      verifySource: vi.fn<() => Promise<undefined>>(async () => undefined),
    };
    const pending = shell.agentContext.sendAgentContext(
      added.id,
      initial,
      "Old note",
      undefined,
      source,
    );
    await vi.waitFor(() => expect(admission).toHaveBeenCalledTimes(1));
    async function reviewNoteAfterBusyLookup() {
      expect(targets()).toEqual([]);
      release();
      expect((await pending).ok).toBe(false);
      const file: GitDiffView = {
        path: "src/api.ts",
        origPath: null,
        content: {
          kind: "patch",
          stats: { additions: 1, deletions: 0, binary: false },
          hunks: SAMPLE_HUNKS["src/api.ts"]!,
        },
      };
      vi.spyOn(shell.projects, "taskCommittedFile").mockResolvedValue({
        mergeBase: "base",
        head: "head",
        preview: { kind: "diff", file },
      });
      const review = await render(
        <TaskFileReview
          shell={shell}
          hostId={host.id}
          selection={listed}
          path={file.path}
          scope="head"
          head="head"
          comparison={{ base: "main", mergeBase: "base", file }}
        />,
      );
      await review.getByRole("button", { name: "Add note on line 4", exact: true }).click();
      await review.getByRole("textbox", { name: "Line note" }).fill("Check this retry");
      let finish!: () => void;
      lookup.mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finish = () => resolve([listed]);
          }),
      );
      await review.getByRole("button", { name: "Review line note" }).click();
      await vi.waitFor(() => expect(finish).toBeTypeOf("function"));
      expect(targets()).toEqual([]);
      for (const writes of writesBySession.values()) expect(writes).toEqual([]);
      finish();
      const dialog = page.getByRole("dialog", { name: "Send task line note" });
      await expect.element(dialog.getByRole("button", { name: "Send to agent" })).toBeEnabled();
      const [target] = targets();
      expect(targets()).toHaveLength(1);
      expect(target!.sessionId).not.toBe(initial.sessionId);
      expect(shell.workspace.terminal(target!.paneId)?.tmuxPane).toBe(pane);
      agents.bindSession(target!.sessionId!, agent);
      await dialog.getByRole("button", { name: "Send to agent" }).click();
      await expect
        .poll(() => writesBySession.get(target!.sessionId!))
        .toEqual([
          "\u001b[200~task/review (base...head)\nsrc/api.ts:L4\n> const retries = 3;\nCheck this retry\u001b[201~",
        ]);
      const otherWrites = [...writesBySession].filter(([id]) => id !== target!.sessionId);
      expect(otherWrites.flatMap(([, writes]) => writes)).toEqual([]);
      await review.unmount();
    }
    async function detachAndReattachInTab() {
      shell.commands.run("tmux.detach");
      await expect.poll(() => shell.tabs.focusedDetached()).toBe(true);
      await expect.poll(() => shell.runtimeTabs.focused()?.kind).not.toBe("control");
      expect(targets()).toEqual([]);
      shell.commands.run("tmux.attachAgain");
    }
    async function closeTheControlTab() {
      const tab = shell.workspace.activeTab!;
      shell.tabs.requestCloseTab(tab.id);
      await page.getByRole("dialog").getByRole("button", { name: "Detach", exact: true }).click();
      expect(shell.workspace.getSnapshot().tabs.some((open) => open.id === tab.id)).toBe(false);
      expect(targets()).toEqual([]);
    }
    async function reopenFromAgentsPanel() {
      await page
        .getByRole("region", { name: "Agents" })
        .getByRole("button", { name: /^review/ })
        .click();
      await expect.poll(() => shell.runtimeTabs.focused()?.kind).toBe("control");
    }
    async function refuseTheReplacement() {
      expect(targets()).toEqual([]);
      release();
      expect((await pending).ok).toBe(false);
      expect([...writesBySession.values()].flat()).toEqual([]);
      await view.unmount();
    }
    if (action === "reattach in tab") {
      await detachAndReattachInTab();
    } else {
      await closeTheControlTab();
      if (action.startsWith("reconnect")) {
        setFakeLink(host.id, { kind: "connecting", syncing: false });
        fakeRuntimeControls.loseLink(host.id);
        listed = {
          ...selection,
          identity: action === "reconnect to a changed checkout" ? "4:replacement" : "4:checkout",
        };
        setFakeLink(host.id, { kind: "connected" });
      }
      if (action === "reopen a replacement")
        fakeRuntimeControls.setSessions(host.id, [{ ...runningSession, witness: witness + 1 }]);
      await shell.inventory!.scan(host.id);
      if (action === "reconnect with busy SSH slots")
        lookup.mockRejectedValueOnce(new Error("All SSH execution slots are in use"));
      await reopenFromAgentsPanel();
      if (action === "reconnect with busy SSH slots") {
        await reviewNoteAfterBusyLookup();
        await view.unmount();
        return;
      }
      if (action === "reopen a replacement" || action === "reconnect to a changed checkout") {
        await refuseTheReplacement();
        return;
      }
    }
    await expect.poll(() => targets().length).toBe(1);
    const current = targets()[0]!;
    expect(current.sessionId).not.toBe(initial.sessionId);
    expect(current.paneId).not.toBe(initial.paneId);
    const receiver = shell.workspace.terminal(current.paneId)!;
    await expect.poll(() => receiver.agentPasteProblem(false)).toBeUndefined();
    expect(receiver.tmuxPane).toBe(pane);
    agents.bindSession(current.sessionId!, agent);
    release();
    expect((await pending).ok).toBe(false);
    expect(
      (
        await shell.agentContext.sendAgentContext(added.id, current, "New note", undefined, {
          ...source,
          checkout: listed,
        })
      ).ok,
    ).toBe(true);
    expect(writesBySession.get(current.sessionId!)).toEqual(["\u001b[200~New note\u001b[201~"]);
    expect(writesBySession.get(shell.workspace.terminal(sibling.paneId)!.sessionId!)).toEqual([]);
    expect(
      [...writesBySession]
        .filter(([id]) => id !== current.sessionId)
        .flatMap(([, writes]) => writes),
    ).toEqual([]);
    await view.unmount();
  });

  it.each([
    { change: "its pane moves to another session", sessionId: "$6" },
    { change: "its session is reassigned without changing ID", sessionId: "$5" },
  ])(
    "uploads from the phone to the original agent project after $change",
    async ({ sessionId }) => {
      const original = { width: window.innerWidth, height: window.innerHeight };
      await page.viewport(390, 844);
      try {
        const remote = "/tmp/agent-upload/moved pane.png";
        const row = completedUpload(remote);
        const files = fakeFiles();
        const pick = vi.fn<NonNullable<FilesClient["uploadForAgent"]>>();
        files.uploadForAgent = pick;
        files.transfers = async () => [row];
        const movedPane = 71;
        const { shell, hosts, projects, agents, writesBySession } = createHarness({
          files,
          bracketedTmuxPane: movedPane,
        });
        const saved = await hosts.saveHost({ label: "dev", address: "reconnect.test" });
        const host = saved.hosts.find((item) => item.label === "dev")!;
        await shell.hosts.load();
        const add = async (name: string) => {
          const folder = { host: host.id, path: "/srv/" + name };
          projects.setFolder(folder);
          return (await projects.add({ ...folder, name, origin: "manual" })).added;
        };
        const source = await add("source");
        const destination = await add("destination");
        pick.mockImplementation(async (projectId, hostId) =>
          projectId === source.id && hostId === host.id ? [row.id, remote] : null,
        );
        await shell.projects.load();
        const instance = fakeRuntimeControls.instance(host.id);
        const agent = { hostId: host.id, instance, runtimeId: "$5" };
        const key = { instance, runtimeId: sessionId };
        agents.restore(agent, "codex", movedPane);
        agents.report(agent, { projectId: source.id, activity: "idle", source: "hook" });
        const windows = [
          { index: 0, name: "agent", panes: 1, pane: movedPane },
          { index: 1, name: "shell", panes: 1, pane: 81 },
        ];
        const originalSession = { id: agent.runtimeId, name: "original", witness: 11, windows };
        fakeRuntimeControls.setSessions(host.id, [originalSession]);
        const view = await render(<Root shell={shell} />);
        shell.tabs.attachRuntimeSession(host.id, agent, originalSession.witness, {
          host: host.id,
          project: source.id,
          kind: "terminal",
        });
        const originalTab = shell.workspace.activeTab!;
        const originalPane = shell.workspace.terminal(originalTab.focused)!;
        await expect.poll(() => originalPane.tmuxPane).toBe(movedPane);
        const originalReceiver = originalPane.sessionId!;
        shell.workspace.closeTab(originalTab.id);
        await originalPane.closed;

        const moved = key.runtimeId !== agent.runtimeId;
        if (moved) {
          fakeRuntimeControls.setSessions(host.id, [
            { ...originalSession, windows: [{ index: 0, name: "shell", panes: 1, pane: 80 }] },
            { id: key.runtimeId, name: "destination", witness: 12, windows },
          ]);
          shell.workspace.newTab(
            { host: host.id, project: destination.id, kind: "terminal" },
            {
              kind: "runtime",
              hostId: host.id,
              label: host.label,
              key,
              witness: 12,
              project: destination.id,
            },
            { folder: destination.path },
          );
        } else {
          shell.tabs.attachRuntimeSession(host.id, key, originalSession.witness, {
            host: host.id,
            project: destination.id,
            kind: "terminal",
          });
        }
        const tab = shell.workspace.activeTab!;
        const terminal = shell.workspace.terminal(tab.focused)!;
        await expect.poll(() => terminal.tmuxPane).toBe(movedPane);
        await expect.poll(() => terminal.agentPasteProblem(false)).toBeUndefined();
        const choosePane = async (number: number) => {
          await view.getByRole("button", { name: "Show 1 tab" }).click();
          await view
            .getByRole("dialog", { name: "Tabs in destination" })
            .getByRole("button", { name: new RegExp("^Pane " + number + ",") })
            .click();
        };
        await choosePane(2);
        const sibling = shell.workspace.terminal(shell.workspace.activeTab!.focused)!;
        await expect.poll(() => sibling.tmuxPane).toBe(81);
        await choosePane(1);
        expect(shell.workspace.activeTab?.focused).toBe(tab.focused);
        agents.bindSession(terminal.sessionId!, agent);
        await view.getByRole("button", { name: "Expand input" }).click();
        await expect.element(view.getByRole("textbox", { name: "source on dev" })).toBeVisible();
        await view.getByRole("button", { name: "Upload file or image" }).click();
        const dialog = view.getByRole("dialog", { name: "Upload file for agent" });
        await expect.element(dialog.getByText(source.name, { exact: true })).toBeVisible();
        await dialog.getByRole("button", { name: "Choose file" }).click();
        await expect.element(dialog.getByText(remote)).toBeVisible();
        expect(pick.mock.calls).toEqual([[source.id, host.id]]);
        const receiver = terminal.sessionId!;
        expect(receiver).not.toBe(originalReceiver);
        expect(writesBySession.get(receiver)).toEqual([]);
        await dialog.getByRole("button", { name: "Paste path" }).click();
        await expect
          .poll(() => writesBySession.get(receiver))
          .toEqual(["\u001b[200~" + remote + "\u001b[201~"]);
        expect(writesBySession.get(sibling.sessionId!)).toEqual([]);
        expect(writesBySession.get(originalReceiver)).toEqual([]);
      } finally {
        await page.viewport(original.width, original.height);
      }
    },
  );

  it("uploads from the desktop tab menu to the moved agent's project and focused pane", async () => {
    const remote = "/tmp/agent-upload/desktop image.png";
    const row = completedUpload(remote);
    const files = fakeFiles();
    const pick = vi.fn<NonNullable<FilesClient["uploadForAgent"]>>(async () => [row.id, remote]);
    files.uploadForAgent = pick;
    files.transfers = async () => [row];
    const { view, shell, tab, terminal, sibling, siblingId, source, host, writesBySession } =
      await movedAgent(files);
    await expect.poll(() => sibling.tmuxPane).toBe(81);
    const menu = view.getByRole("tablist").getByRole("button", {
      name: "More actions for " + shell.tabNames.nameOf(tab.id),
    });
    const upload = view.getByRole("menuitem", { name: "Upload File for Agent" });
    shell.workspace.focusPane(siblingId);
    await menu.click();
    expect(upload.elements()).toHaveLength(0);
    await userEvent.keyboard("{Escape}");
    shell.workspace.focusPane(tab.focused);
    await menu.click();
    await upload.click();
    const dialog = view.getByRole("dialog", { name: "Upload file for agent" });
    await expect.element(dialog.getByText(source.name, { exact: true })).toBeVisible();
    shell.workspace.focusPane(siblingId);
    await dialog.getByRole("button", { name: "Choose file" }).click();
    await expect.element(dialog.getByText(remote)).toBeVisible();
    expect(pick.mock.calls).toEqual([[source.id, host.id]]);
    expect(writesBySession.get(terminal.sessionId!)).toEqual([]);
    await dialog.getByRole("button", { name: "Paste path" }).click();
    await expect
      .poll(() => writesBySession.get(terminal.sessionId!))
      .toEqual(["\u001b[200~" + remote + "\u001b[201~"]);
    expect(writesBySession.get(sibling.sessionId!)).toEqual([]);
  });

  it("keeps the picker closed if the selected agent changes project with the same live session", async () => {
    const files = fakeFiles();
    const pick = vi.fn<NonNullable<FilesClient["uploadForAgent"]>>(async () => null);
    files.uploadForAgent = pick;
    const { view, shell, tab, terminal, agent, agents, destination, writesBySession } =
      await movedAgent(files);
    const receiver = terminal.sessionId!;
    await view
      .getByRole("tablist")
      .getByRole("button", {
        name: "More actions for " + shell.tabNames.nameOf(tab.id),
      })
      .click();
    await view.getByRole("menuitem", { name: "Upload File for Agent" }).click();
    const dialog = view.getByRole("dialog", { name: "Upload file for agent" });
    await expect.element(dialog).toBeVisible();
    agents.report(agent, { projectId: destination.id });
    await expect
      .poll(() =>
        shell.diffNotes
          .targets(destination.id)
          .some(
            (candidate) => candidate.paneId === tab.focused && candidate.sessionId === receiver,
          ),
      )
      .toBe(true);
    await dialog.getByRole("button", { name: "Choose file" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent("The selected host, project or agent changed.");
    expect(pick).not.toHaveBeenCalled();
    expect(writesBySession.get(receiver)).toEqual([]);
  });

  it("sends the source project's desktop diff note to its moved agent pane", async () => {
    const { view, shell, terminal, sibling, source, host, writesBySession, git, diffNotes } =
      await movedAgent();
    await expect.poll(() => sibling.tmuxPane).toBe(81);
    mockPatch(git, SAMPLE_HUNKS);
    const inspector = new InspectorStore({ ...tauriInspector, context: async () => "test" }, git);
    await view.rerender(<Root shell={shell} inspector={inspector} />);
    shell.workspace.openDiff(source, "src/auth.ts");
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Check the token.");
    await view.getByRole("button", { name: "Save note" }).click();
    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    const target = dialog.getByTestId("send-notes-target");
    await expect.element(target.getByText(source.name, { exact: true })).toBeVisible();
    await expect.element(target.getByText(host.label, { exact: true })).toBeVisible();
    expect(writesBySession.get(terminal.sessionId!)).toEqual([]);
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect
      .poll(() => writesBySession.get(terminal.sessionId!))
      .toEqual([
        "\u001b[200~src/auth.ts:L10\n>   if (!token) return false;\nCheck the token.\u001b[201~",
      ]);
    expect(writesBySession.get(sibling.sessionId!)).toEqual([]);
    expect(await diffNotes.list(source.id)).toHaveLength(0);
  });

  it("copies the completed upload location when the selected agent refuses Paste path", async () => {
    const remote = "/tmp/tauminus-agent-copy/flight_plan.txt";
    const row = completedUpload(remote);
    const files = fakeFiles();
    files.uploadForAgent = async () => [row.id, remote];
    files.transfers = async () => [row];
    let copied = "";
    const clipboard: TextClipboard = {
      writeText: vi
        .fn<TextClipboard["writeText"]>(async (value) => {
          copied = value;
        })
        .mockRejectedValueOnce(new Error("Clipboard unavailable")),
      readText: async () => copied,
    };
    const harness = createHarness({ files, clipboard });
    const { shell, projects, writesBySession } = harness;
    const { added } = await projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await shell.projects.load();
    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId: added.id,
      label: "Claude Code",
      bracketedPaste: false,
    });
    const controller = shell.workspace.terminal(agent.paneId)!;
    const view = await render(<Root shell={shell} />);
    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await view.getByRole("button", { name: "More actions for Claude Code" }).click();
    await view.getByRole("menuitem", { name: "Upload File for Agent" }).click();
    const dialog = view.getByRole("dialog", { name: "Upload file for agent" });
    await dialog.getByRole("button", { name: "Choose file" }).click();
    await dialog.getByRole("button", { name: "Paste path" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent(
        "Could not verify bracketed paste. Enable bracketed paste in this agent while the tab is open, or choose another agent.",
      );
    await expect.element(dialog.getByText(remote)).toBeVisible();
    expect(writesBySession.get(controller.sessionId!)).toEqual([]);
    const copy = dialog.getByRole("button", { name: "Copy path" });
    await copy.click();
    await expect
      .element(dialog.getByRole("status"))
      .toHaveTextContent("Clipboard unavailable. Select the upload location to copy it manually.");
    expect(await clipboard.readText()).toBe("");
    await copy.click();
    await expect.element(dialog.getByRole("status")).toHaveTextContent("Upload path copied");
    expect(await clipboard.readText()).toBe(remote);
    expect(writesBySession.get(controller.sessionId!)).toEqual([]);
  });

  it("focuses the note editor from the gutter and returns focus after Save, Cancel and Delete", async () => {
    const git = new FakeGitClient();
    mockPatch(git, SAMPLE_HUNKS);
    const view = await render(
      <GitDiffTab git={git} project="app" path="src/api.ts" diffNotes={fakeDiffNotes()} />,
    );
    const gutter = view.getByRole("button", { name: "Add note on line 4" });
    const note = view.getByRole("textbox", { name: "Note" });
    await expect.element(gutter).toBeVisible();
    gutter.element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(note).toHaveFocus();
    await userEvent.keyboard("Check the retry count{Tab}{Tab}{Enter}");
    await expect.element(gutter).toHaveFocus();

    const edit = view.getByRole("button", { name: "Edit note on src/api.ts:L4" });
    await expect.element(edit).toBeVisible();
    edit.element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(note).toHaveFocus();
    await expect.element(note).toHaveValue("Check the retry count");
    await userEvent.keyboard("{Tab}{Enter}");
    await expect.element(edit).toHaveFocus();
    await userEvent.keyboard("{Tab}");
    await expect
      .element(view.getByRole("button", { name: "Delete note on src/api.ts:L4" }))
      .toHaveFocus();
    await userEvent.keyboard("{Enter}");
    const count = view.getByTestId("diff-note-count");
    await expect.element(count).toHaveTextContent("0 notes");
    await expect.element(count).toHaveFocus();
  });

  it("sends a note to the project agent in one paste with path and line and no trailing newline (AC #1, AC #6)", async () => {
    const harness = createHarness();
    const added = await harness.projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await harness.shell.projects.load();
    const projectId = added.added.id;
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId,
      label: "Claude Code",
      activity: "idle",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={projectId}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNoteIds) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNoteIds)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await expect.element(view.getByText("src/auth.ts:L10")).toBeVisible();
    await view.getByRole("textbox", { name: "Note" }).fill("Reject expired tokens too.");
    await view.getByRole("button", { name: "Save note" }).click();

    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    // AC #6: clicking Send notes opens the confirmation dialog showing target host, project, and session BEFORE writing.
    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    await expect.element(dialog).toBeVisible();
    const targetInfo = view.getByTestId("send-notes-target");
    await expect.element(targetInfo.getByText("This computer", { exact: true })).toBeVisible();
    await expect.element(targetInfo.getByText("app", { exact: true })).toBeVisible();
    await expect
      .element(dialog.getByRole("button", { name: "Target session" }))
      .toHaveTextContent("Claude Code (No result)");
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([]);

    // Confirming delivers in ONE bracketed paste with NO trailing \r or \n, and clears project notes.
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await vi.waitFor(() =>
      expect(harness.writesBySession.get(controller.sessionId!)?.length).toBe(1),
    );
    const [sent] = harness.writesBySession.get(controller.sessionId!)!;
    expect(sent).toBe(
      "\u001b[200~src/auth.ts:L10\n>   if (!token) return false;\nReject expired tokens too.\u001b[201~",
    );
    expect(sent!.endsWith("\n")).toBe(false);
    expect(sent!.endsWith("\r")).toBe(false);
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("0 notes");
  });

  it("delivers three notes on two files in one send ordered by file then line, and excludes deleted notes (AC #2, AC #8)", async () => {
    const harness = createHarness();
    const added = await harness.projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await harness.shell.projects.load();
    const projectId = added.added.id;
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId,
      label: "Claude Code",
      activity: "working",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const renderFile = (filePath: string) => (
      <div style={{ width: 840, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          key={filePath}
          git={harness.git}
          project={projectId}
          path={filePath}
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNoteIds) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNoteIds)
          }
        />
      </div>
    );

    const view = await render(renderFile("src/auth.ts"));
    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    await vi.waitFor(() =>
      expect(document.querySelector('[aria-label="Add note on line 11"]')).not.toBeNull(),
    );

    // Add note out of line order on src/auth.ts: line 11 first, then line 10, plus a note we will delete.
    await view.getByRole("button", { name: "Add note on line 11" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Second line in auth.");
    await view.getByRole("button", { name: "Save note" }).click();

    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("First line in auth.");
    await view.getByRole("button", { name: "Save note" }).click();

    await view.getByRole("button", { name: "Add note on line 12" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Temporary note to delete.");
    await view.getByRole("button", { name: "Save note" }).click();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("3 notes");

    // AC #8: delete the temporary note on line 12 before switching files.
    await view.getByRole("button", { name: "Delete note on src/auth.ts:L12" }).click();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("2 notes");

    // Switch to src/api.ts (alphabetically before src/auth.ts!) and add a third note on line 4.
    await view.rerender(renderFile("src/api.ts"));
    await vi.waitFor(() =>
      expect(document.querySelector('[aria-label="Add note on line 4"]')).not.toBeNull(),
    );
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("2 notes");

    await view.getByRole("button", { name: "Add note on line 4" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Cap retries with backoff.");
    await view.getByRole("button", { name: "Save note" }).click();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("3 notes");

    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 3 notes" });
    await expect.element(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Send notes" }).click();

    await vi.waitFor(() =>
      expect(harness.writesBySession.get(controller.sessionId!)?.length).toBe(1),
    );
    const [payload] = harness.writesBySession.get(controller.sessionId!)!;
    expect(payload).toBe(
      `\u001b[200~${[
        "src/api.ts:L4\n> const retries = 3;\nCap retries with backoff.",
        "src/auth.ts:L10\n>   if (!token) return false;\nFirst line in auth.",
        "src/auth.ts:L11\n>   return checkSignature(token);\nSecond line in auth.",
      ].join("\n\n")}\u001b[201~`,
    );
    expect(payload).not.toContain("Temporary note to delete.");
  });

  it("keeps notes across closing/unmounting the diff tab and remounting, and validates the 4 KiB cap (AC #3)", async () => {
    const harness = createHarness();
    mockPatch(harness.git, SAMPLE_HUNKS);

    const mountTab = () => (
      <div style={{ width: 640, height: 500 }}>
        <GitDiffTab
          git={harness.git}
          project="proj-persist"
          path="src/auth.ts"
          diffNotes={harness.diffNotes}
        />
      </div>
    );

    const firstMount = await render(mountTab());
    await vi.waitFor(() =>
      expect(document.querySelector('[aria-label="Add note on line 10"]')).not.toBeNull(),
    );

    // Check 4 KiB UTF-8 byte validation before saving a valid note.
    await firstMount.getByRole("button", { name: "Add note on line 10" }).click();
    const oversized = "é".repeat(MAX_DIFF_NOTE_BYTES);
    await firstMount.getByRole("textbox", { name: "Note" }).fill(oversized);
    await expect
      .element(firstMount.getByRole("alert"))
      .toHaveTextContent("Note exceeds the 4096 byte (4 KiB) limit.");
    await expect
      .element(firstMount.getByRole("button", { name: "Save note" }))
      .toHaveAttribute("aria-disabled", "true");

    await firstMount.getByRole("textbox", { name: "Note" }).fill("Persisted across tab close.");
    await firstMount.getByRole("button", { name: "Save note" }).click();
    await expect.element(firstMount.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    // Unmount completely (simulating closing the diff tab or restarting), then mount fresh.
    await firstMount.unmount();

    const secondMount = await render(mountTab());
    await expect.element(secondMount.getByTestId("diff-note-count")).toHaveTextContent("1 note");
    await expect.element(secondMount.getByText("Persisted across tab close.")).toBeVisible();
    await secondMount.unmount();
  });

  it("refuses targets in Needs input or Unknown with the gate's exact reason, writes nothing, and keeps notes (AC #4)", async () => {
    const harness = createHarness();
    const added = await harness.projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await harness.shell.projects.load();
    const projectId = added.added.id;
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId,
      label: "Claude Code",
      activity: "needsInput",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={projectId}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNoteIds) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNoteIds)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Do not overwrite a permission prompt.");
    await view.getByRole("button", { name: "Save note" }).click();

    // 1. Refusal when target is in Needs input.
    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect
      .element(view.getByTestId("send-notes-error"))
      .toHaveTextContent("the agent is waiting for your input");
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([]);
    expect(await harness.diffNotes.list(projectId)).toHaveLength(1);

    // 2. Refusal when target transitions to Unknown.
    harness.agents.report(agent.getKey(), { activity: "unknown", source: null });
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect
      .element(view.getByTestId("send-notes-error"))
      .toHaveTextContent("the agent's status is unknown");
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([]);
    expect(await harness.diffNotes.list(projectId)).toHaveLength(1);

    await new Promise<void>((done) => controller.terminal.write("\r\nPassword: ", done));
    expect(controller.atSecretPrompt).toBe(true);
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect
      .element(view.getByTestId("send-notes-error"))
      .toHaveTextContent("Authentication prompt");
    expect(harness.shell.terminalInput.automaticInput.getSnapshot().at(-1)).toMatchObject({
      session: controller.sessionId,
      action: "Paste",
      reason: "Authentication prompt",
      confirmable: false,
    });
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([]);
    expect(await harness.diffNotes.list(projectId)).toHaveLength(1);
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");
  });

  it("offers only agent sessions of the same project, excluding plain terminals and other projects (AC #5)", async () => {
    const harness = createHarness();
    const projectA = (
      await harness.projects.add({
        host: null,
        path: "/home/me/app",
        name: "app",
        origin: "manual",
      })
    ).added;
    const projectB = (
      await harness.projects.add({
        host: null,
        path: "/home/me/other",
        name: "other",
        origin: "manual",
      })
    ).added;
    await harness.shell.projects.load();
    mockPatch(harness.git, SAMPLE_HUNKS);

    // Plain terminal in project A (must be excluded).
    harness.shell.workspace.newTab(
      { host: null, project: projectA.id, kind: "terminal" },
      { kind: "local", project: projectA.id },
    );
    // Agent in project B (must be excluded).
    const otherAgent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId: projectB.id,
      label: "Other Project Codex",
      activity: "idle",
    });
    // Agent in project A (the only valid target).
    const sameProjectAgent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId: projectA.id,
      label: "App Claude",
      activity: "idle",
    });

    const targets = harness.shell.diffNotes.targets(projectA.id);
    expect(targets.map((t) => t.title)).toEqual(["App Claude"]);
    expect(targets.map((t) => t.paneId)).toEqual([sameProjectAgent.paneId]);

    // Direct call attempting to target the other project's agent pane is also refused.
    const crossProjectAttempt = await harness.shell.diffNotes.send(
      projectA.id,
      otherAgent.paneId,
      "src/auth.ts:L10\nNote",
      [],
    );
    expect(crossProjectAttempt).toEqual({
      ok: false,
      reason: "Target session is not an agent in this project",
    });

    const controller = harness.shell.workspace.terminal(sameProjectAgent.paneId)!;
    const view = await render(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={projectA.id}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectA.id)}
          sendNotes={(target, payload, sentNoteIds) =>
            harness.shell.diffNotes.sendNotes(projectA.id, target, payload, sentNoteIds)
          }
        />
      </div>,
    );

    await view.getByRole("button", { name: "Add note on line 10" }).click();
    harness.agents.report(sameProjectAgent.getKey(), { activity: "idle", result: "failed" });
    await view.getByRole("textbox", { name: "Note" }).fill("Scoped to project A.");
    await view.getByRole("button", { name: "Save note" }).click();

    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    await dialog.getByRole("button", { name: "Target session" }).click();
    const options = [...document.querySelectorAll('[role="option"]')].map(
      (option) => option.textContent ?? "",
    );
    expect(options).toEqual(["App Claude (Failed)"]);
  });

  it("sends notes from the active diff to a background pane on a production host once (AC #7)", async () => {
    const harness = createHarness();
    const savedView = await harness.hosts.saveHost({
      label: "staging-box",
      address: "reconnect.test",
      tags: ["prod"],
    });
    const savedHost = savedView.hosts.find((host) => host.label === "staging-box")!;
    await harness.shell.hosts.load();
    harness.projects.setFolder({ host: savedHost.id, path: "/srv/app" });
    const remoteProject = (
      await harness.projects.add({
        host: savedHost.id,
        path: "/srv/app",
        name: "remote-app",
        origin: "manual",
      })
    ).added;
    await harness.shell.projects.load();
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: savedHost.id,
      hostLabel: "staging-box",
      projectId: remoteProject.id,
      label: "Remote Claude",
      activity: "idle",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const inspector = new InspectorStore(
      { ...tauriInspector, context: async () => "test" },
      harness.git,
    );
    const view = await render(<Root shell={harness.shell} inspector={inspector} />);
    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    harness.shell.workspace.openDiff(remoteProject, "src/auth.ts");
    expect(controller.prod).toBe(true);
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Check production paste behavior.");
    await view.getByRole("button", { name: "Save note" }).click();

    await view.getByRole("button", { name: "Send notes" }).click();
    const sendDialog = view.getByRole("dialog", { name: "Send 1 note" });
    await sendDialog.getByRole("button", { name: "Send notes" }).click();

    await vi.waitFor(() =>
      expect(harness.writesBySession.get(controller.sessionId!)?.length).toBe(1),
    );
    const [delivered] = harness.writesBySession.get(controller.sessionId!)!;
    expect(delivered).toBe(
      "\u001b[200~src/auth.ts:L10\n>   if (!token) return false;\nCheck production paste behavior.\u001b[201~",
    );
    expect(harness.shell.workspace.activeTab?.diff?.path).toBe("src/auth.ts");
    expect(await harness.diffNotes.list(remoteProject.id)).toHaveLength(0);
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("0 notes");
  });

  it("supports adding a multi-line range note from a diff selection", async () => {
    const harness = createHarness();
    mockPatch(harness.git, SAMPLE_HUNKS);
    const sendSelection = vi.fn<(payload: string) => void>();

    const view = await render(
      <div style={{ width: 680, height: 500 }}>
        <GitDiffTab
          git={harness.git}
          project="proj-range"
          path="src/auth.ts"
          diffNotes={harness.diffNotes}
          sendSelection={sendSelection}
        />
      </div>,
    );

    const lines = await vi.waitFor(() => {
      const all = [...document.querySelectorAll<HTMLElement>(".cm-line")];
      const line10 = all.find((el) => el.textContent?.includes("if (!token) return false;"));
      const line11 = all.find((el) => el.textContent?.includes("return checkSignature(token);"));
      expect(line10).toBeDefined();
      expect(line11).toBeDefined();
      return { line10: line10!, line11: line11! };
    });

    const firstText = document.createTreeWalker(lines.line10, NodeFilter.SHOW_TEXT).nextNode()!;
    const lastText = document.createTreeWalker(lines.line11, NodeFilter.SHOW_TEXT).nextNode()!;
    const selection = document.getSelection()!;
    selection.setBaseAndExtent(
      firstText,
      0,
      lastText,
      Math.min(2, lastText.textContent?.length ?? 1),
    );
    document.dispatchEvent(new Event("selectionchange"));

    await expect.element(view.getByRole("button", { name: "Add note" })).toBeVisible();
    await view.getByRole("button", { name: "Send to agent" }).click();
    expect(sendSelection).toHaveBeenCalledWith(
      "src/auth.ts\n> L10:   if (!token) return false;\n> L11:   return checkSignature(token);",
    );
    await view.getByRole("button", { name: "Add note" }).click();
    await expect.element(view.getByText("src/auth.ts:L10-L11")).toBeVisible();

    await view.getByRole("textbox", { name: "Note" }).fill("Extract helper for token validation.");
    await view.getByRole("button", { name: "Save note" }).click();

    expect((await harness.diffNotes.prepareSend("proj-range"))?.payload).toBe(
      "src/auth.ts:L10-L11\n>   if (!token) return false;\n>   return checkSignature(token);\nExtract helper for token validation.",
    );
  });

  it("enforces the 200-note project cap while allowing updates at capacity and strips ESC/CSI controls", async () => {
    const store = fakeDiffNotes();
    for (let i = 1; i <= 200; i += 1) {
      // oxlint-disable-next-line no-await-in-loop -- sequential inserts test capacity order
      await store.save({
        id: `n-${String(i)}`,
        projectId: "cap-proj",
        path: "src/file.ts",
        side: "new",
        startLine: i,
        endLine: i,
        quoted: "const x = 1;",
        body: `Note ${String(i)}`,
      });
    }
    expect(() =>
      store.save({
        id: "n-201",
        projectId: "cap-proj",
        path: "src/file.ts",
        side: "new",
        startLine: 201,
        endLine: 201,
        quoted: "const y = 2;",
        body: "Over cap",
      }),
    ).toThrow(/at most 200 diff notes/);

    // Updating an existing note at capacity succeeds and preserves createdMs.
    const before = (await store.list("cap-proj"))[0]!;
    const updated = await store.save({
      id: before.id,
      projectId: "cap-proj",
      path: before.path,
      side: "old",
      startLine: 1,
      endLine: 1,
      quoted: "evil \u001b[201~quote\u009b31m",
      body: "safe \u001b[2Jbody\n",
    });
    expect(updated.createdMs).toBe(before.createdMs);

    const escapeStore = fakeDiffNotes();
    await escapeStore.save({
      id: "esc-1",
      projectId: "esc-proj",
      path: "src/esc.ts",
      side: "old",
      startLine: 7,
      endLine: 7,
      quoted: "evil \u001b[201~quote\u009b31m",
      body: "safe \u001b[2Jbody\n",
    });
    const formatted = (await escapeStore.prepareSend("esc-proj"))?.payload;
    expect(formatted).toBe("src/esc.ts:L7 (old)\n> evil [201~quote31m\nsafe [2Jbody");
    expect(formatted).not.toContain("\u001b");
    expect(formatted).not.toContain("\u009b");
    expect(formatted!.endsWith("\n")).toBe(false);

    // Rejects control-only body and blank/control/newline paths (matching backend validation).
    for (const badPath of [
      "",
      "  ",
      "src/\nlib.ts",
      "src/\rlib.ts",
      "src/\u001blib.ts",
      "src/\u0085lib.ts",
    ]) {
      expect(() =>
        escapeStore.save({
          id: null,
          projectId: "esc-proj",
          path: badPath,
          side: "new",
          startLine: 1,
          endLine: 1,
          quoted: "",
          body: "valid body",
        }),
      ).toThrow(/the path is blank or contains control characters/);
    }
    for (const badBody of ["\u001b", " \u0007 ", "\u009b"]) {
      expect(() =>
        escapeStore.save({
          id: null,
          projectId: "esc-proj",
          path: "src/esc.ts",
          side: "new",
          startLine: 1,
          endLine: 1,
          quoted: "",
          body: badBody,
        }),
      ).toThrow(/the note body is blank/);
    }
  });

  it("sends nothing when notes are deleted or cleared after opening SendNotesDialog, without falling back to stale state (Blocker 1)", async () => {
    const harness = createHarness();
    const added = await harness.projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await harness.shell.projects.load();
    const projectId = added.added.id;
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId,
      label: "Claude Code",
      activity: "idle",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={projectId}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNoteIds) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNoteIds)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Stale note removed before confirm.");
    await view.getByRole("button", { name: "Save note" }).click();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    // Open SendNotesDialog, then clear persisted notes before clicking confirm.
    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    await expect.element(dialog).toBeVisible();

    await harness.diffNotes.delete(projectId, (await harness.diffNotes.list(projectId))[0]!.id);

    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect
      .element(view.getByTestId("send-notes-error"))
      .toHaveTextContent("No notes to send");
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([]);
    await view
      .getByRole("dialog", { name: "Send 0 notes" })
      .getByRole("button", { name: "Cancel" })
      .click();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("0 notes");

    // Also verify clicking "Send notes" in the header never falls back to stale React notes when storage is empty.
    await view.getByRole("button", { name: "Add note on line 11" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Cleared before preview.");
    await view.getByRole("button", { name: "Save note" }).click();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");
    await harness.diffNotes.delete(projectId, (await harness.diffNotes.list(projectId))[0]!.id);

    await view.getByRole("button", { name: "Send notes" }).click();
    expect(document.querySelector('[data-testid="send-notes-dialog"]')).toBeNull();
    await expect.element(view.getByRole("alert")).toHaveTextContent("No notes to send");
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("0 notes");
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([]);
  });

  it("preserves intervening notes added before send finishes and treats post-delivery cleanup failure as non-retryable (Blocker 2)", async () => {
    const harness = createHarness();
    const savedView = await harness.hosts.saveHost({
      label: "staging-box",
      address: "reconnect.test",
      tags: ["prod"],
    });
    const savedHost = savedView.hosts.find((host) => host.label === "staging-box")!;
    await harness.shell.hosts.load();
    harness.projects.setFolder({ host: savedHost.id, path: "/srv/app" });
    const project = (
      await harness.projects.add({
        host: savedHost.id,
        path: "/srv/app",
        name: "remote-app",
        origin: "manual",
      })
    ).added;
    await harness.shell.projects.load();
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: savedHost.id,
      hostLabel: "staging-box",
      projectId: project.id,
      label: "Remote Claude",
      activity: "idle",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 620 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={project.id}
          path="src/auth.ts"
          location="staging-box / remote-app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(project.id)}
          sendNotes={(target, payload, sentNoteIds) =>
            harness.shell.diffNotes.sendNotes(project.id, target, payload, sentNoteIds)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("First snapshot note.");
    await view.getByRole("button", { name: "Save note" }).click();

    // Save an intervening second note after the send is admitted, before its bytes go out.
    let intervening: Awaited<ReturnType<typeof harness.diffNotes.save>> | undefined;
    beforeWrite(harness, controller.sessionId!, async () => {
      intervening = await harness.diffNotes.save({
        id: null,
        projectId: project.id,
        path: "src/api.ts",
        side: "new",
        startLine: 4,
        endLine: 4,
        quoted: "const retries = 3;",
        body: "Intervening note added during send.",
      });
    });
    await view.getByRole("button", { name: "Send notes" }).click();
    const sendDialog = view.getByRole("dialog", { name: "Send 1 note" });
    await sendDialog.getByRole("button", { name: "Send notes" }).click();

    await vi.waitFor(() =>
      expect(harness.writesBySession.get(controller.sessionId!)?.length).toBe(1),
    );
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([
      "\u001b[200~src/auth.ts:L10\n>   if (!token) return false;\nFirst snapshot note.\u001b[201~",
    ]);

    // Only the sent note (id, revision) was consumed; the intervening note is preserved!
    const remaining = await harness.diffNotes.list(project.id);
    expect(remaining.map((note) => note.id)).toEqual([intervening!.id]);
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    // Now simulate a post-delivery cleanup failure: delivery succeeds once, dialog closes (non-retryable), and alert warns.
    const consumeSpy = vi
      .spyOn(harness.diffNotes, "consume")
      .mockRejectedValueOnce(new Error("storage locked"));

    await view.getByRole("button", { name: "Send notes" }).click();
    const secondDialog = view.getByRole("dialog", { name: "Send 1 note" });
    await secondDialog.getByRole("button", { name: "Send notes" }).click();

    await vi.waitFor(() =>
      expect(harness.writesBySession.get(controller.sessionId!)?.length).toBe(2),
    );
    // Dialog closed so the user cannot accidentally re-send the already-delivered paste.
    await vi.waitFor(() =>
      expect(document.querySelector('[data-testid="send-notes-dialog"]')).toBeNull(),
    );
    await expect
      .element(view.getByTestId("diff-notes-error"))
      .toHaveTextContent("Notes were sent, but sent notes could not be cleared: storage locked");
    consumeSpy.mockRestore();
  });

  it("offers and accepts only the agent pane in a mixed split tab, and rejects vanished non-Home projects (Blocker 3)", async () => {
    const harness = createHarness();
    const project = (
      await harness.projects.add({
        host: null,
        path: "/home/me/app",
        name: "app",
        origin: "manual",
      })
    ).added;
    await harness.shell.projects.load();

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId: project.id,
      label: "Split Claude",
      activity: "idle",
    });
    // Split the agent tab with a non-agent plain terminal pane in the same project.
    const split = harness.shell.workspace.split("row", { kind: "local", project: project.id });
    expect(split.ok).toBe(true);
    const tab = harness.shell.workspace.tab(agent.tabId)!;
    const allPanes = paneIds(tab.root);
    expect(allPanes).toHaveLength(2);
    const plainSiblingPaneId = allPanes.find((id) => id !== agent.paneId)!;

    const agentController = harness.shell.workspace.terminal(agent.paneId)!;
    const plainController = harness.shell.workspace.terminal(plainSiblingPaneId)!;
    await render(
      <div style={{ width: 680, height: 300 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={agentController} className="h-full w-full" />
        </div>
        <div style={{ height: 120 }}>
          <TerminalView controller={plainController} className="h-full w-full" />
        </div>
      </div>,
    );
    await vi.waitFor(() => {
      expect(agentController.getStatus().kind).toBe("running");
      expect(plainController.getStatus().kind).toBe("running");
    });

    // Only the agent pane is offered as a target, not the non-agent sibling pane.
    const targets = harness.shell.diffNotes.targets(project.id);
    expect(targets.map((t) => t.paneId)).toEqual([agent.paneId]);

    // Sending directly to the non-agent sibling pane is rejected without writing anything.
    const siblingAttempt = await harness.shell.diffNotes.send(
      project.id,
      plainSiblingPaneId,
      "src/auth.ts:L10\nMust not reach plain shell",
      [],
    );
    expect(siblingAttempt).toEqual({
      ok: false,
      reason: "Target session is not an agent in this project",
    });
    expect(harness.writesBySession.get(plainController.sessionId!)).toEqual([]);

    // Removing the non-Home project rejects offering targets and rejects sending even to the agent pane.
    await harness.projects.remove(project.id);
    await harness.shell.projects.load();
    expect(harness.shell.diffNotes.targets(project.id)).toEqual([]);
    const vanishedAttempt = await harness.shell.diffNotes.send(
      project.id,
      agent.paneId,
      "src/auth.ts:L10\nVanished project",
      [],
    );
    expect(vanishedAttempt).toEqual({
      ok: false,
      reason: "Target session is not an agent in this project",
    });
    expect(harness.writesBySession.get(agentController.sessionId!)).toEqual([]);
  });

  it("resets notes on project prop change without late-response overwrite and renders delete/preview errors in role='alert' (R3)", async () => {
    const harness = createHarness();
    mockPatch(harness.git, SAMPLE_HUNKS);

    await harness.diffNotes.save({
      id: "p1-note",
      projectId: "proj-1",
      path: "src/auth.ts",
      side: "new",
      startLine: 10,
      endLine: 10,
      quoted: "  if (!token) return false;",
      body: "Project 1 note.",
    });

    const view = await render(
      <div style={{ width: 680, height: 500 }}>
        <GitDiffTab
          git={harness.git}
          project="proj-1"
          path="src/auth.ts"
          diffNotes={harness.diffNotes}
        />
      </div>,
    );

    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    // With no composer open, delete and preview errors render in a visible role="alert".
    const deleteSpy = vi
      .spyOn(harness.diffNotes, "delete")
      .mockRejectedValueOnce(new Error("Delete failed on disk"));
    await view.getByRole("button", { name: "Delete note on src/auth.ts:L10" }).click();
    await expect.element(view.getByRole("alert")).toHaveTextContent("Delete failed on disk");
    deleteSpy.mockRestore();

    const prepareSpy = vi
      .spyOn(harness.diffNotes, "prepareSend")
      .mockRejectedValueOnce(new Error("Preview format unavailable"));
    await view.getByRole("button", { name: "Send notes" }).click();
    await expect.element(view.getByRole("alert")).toHaveTextContent("Preview format unavailable");
    prepareSpy.mockRestore();

    // Hold a slow list("proj-1") in flight, then switch project prop to "proj-2".
    let resolveSlowOldList!: (notes: Awaited<ReturnType<DiffNotesClient["list"]>>) => void;
    const realList = harness.diffNotes.list.bind(harness.diffNotes);
    const listSpy = vi.spyOn(harness.diffNotes, "list").mockImplementation((projectId) => {
      if (projectId === "proj-1") {
        return new Promise((resolve) => {
          resolveSlowOldList = resolve;
        });
      }
      return realList(projectId);
    });

    const staleSavePromise = harness.diffNotes.save({
      id: "p1-note-2",
      projectId: "proj-1",
      path: "src/auth.ts",
      side: "new",
      startLine: 11,
      endLine: 11,
      quoted: "  return checkSignature(token);",
      body: "Late note.",
    });
    await staleSavePromise;
    // Trigger an in-flight delete->reload on proj-1 that stalls on list("proj-1").
    await view.getByRole("button", { name: "Delete note on src/auth.ts:L10" }).click();
    await vi.waitFor(() => expect(resolveSlowOldList).toBeDefined());

    // Switch project prop to proj-2: notes reset immediately to 0 and late proj-1 list cannot overwrite proj-2.
    await view.rerender(
      <div style={{ width: 680, height: 500 }}>
        <GitDiffTab
          git={harness.git}
          project="proj-2"
          path="src/auth.ts"
          diffNotes={harness.diffNotes}
        />
      </div>,
    );
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("0 notes");

    resolveSlowOldList([
      {
        id: "late-p1",
        projectId: "proj-1",
        path: "src/auth.ts",
        side: "new",
        startLine: 10,
        endLine: 10,
        quoted: "",
        body: "Must not leak into proj-2",
        createdMs: 1,
        revision: 1,
      },
    ]);
    await new Promise((r) => setTimeout(r, 25));
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("0 notes");
    expect(view.getByText("Must not leak into proj-2").query()).toBeNull();
    listSpy.mockRestore();
  });

  it("refuses sending notes when bracketed paste mode is initially disabled, writing zero bytes and retaining notes (PR #384 Blocker 1a)", async () => {
    const harness = createHarness();
    const added = await harness.projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await harness.shell.projects.load();
    const projectId = added.added.id;
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId,
      label: "Unbracketed Claude",
      activity: "idle",
      bracketedPaste: false,
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={projectId}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNotes) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNotes)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    expect(controller.terminal.modes.bracketedPasteMode).toBe(false);
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Must never paste unbracketed.");
    await view.getByRole("button", { name: "Save note" }).click();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    await dialog.getByRole("button", { name: "Send notes" }).click();

    await expect
      .element(view.getByTestId("send-notes-error"))
      .toHaveTextContent(
        "Could not verify bracketed paste. Your notes are saved. Enable bracketed paste in this agent while the tab is open, or choose another agent.",
      );
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([]);
    expect(await harness.diffNotes.list(projectId)).toHaveLength(1);
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");
  });

  it("preserves a note edited during a send by checking revision on consume (PR #384 Blocker 2a)", async () => {
    const harness = createHarness();
    const savedView = await harness.hosts.saveHost({
      label: "staging-box",
      address: "reconnect.test",
      tags: ["prod"],
    });
    const savedHost = savedView.hosts.find((host) => host.label === "staging-box")!;
    await harness.shell.hosts.load();
    harness.projects.setFolder({ host: savedHost.id, path: "/srv/app" });
    const project = (
      await harness.projects.add({
        host: savedHost.id,
        path: "/srv/app",
        name: "remote-app",
        origin: "manual",
      })
    ).added;
    await harness.shell.projects.load();
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: savedHost.id,
      hostLabel: "staging-box",
      projectId: project.id,
      label: "Remote Claude",
      activity: "idle",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 620 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={project.id}
          path="src/auth.ts"
          location="staging-box / remote-app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(project.id)}
          sendNotes={(target, payload, sentNotes) =>
            harness.shell.diffNotes.sendNotes(project.id, target, payload, sentNotes)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Original revision 1 body.");
    await view.getByRole("button", { name: "Save note" }).click();

    const [created] = await harness.diffNotes.list(project.id);
    expect(created?.revision).toBe(1);

    // Edit the same note after the send is admitted, incrementing its revision from 1 to 2.
    let edited: Awaited<ReturnType<typeof harness.diffNotes.save>> | undefined;
    beforeWrite(harness, controller.sessionId!, async () => {
      edited = await harness.diffNotes.save({
        id: created!.id,
        projectId: project.id,
        path: created!.path,
        side: created!.side,
        startLine: created!.startLine,
        endLine: created!.endLine,
        quoted: created!.quoted,
        body: "Updated revision 2 body edited during the send.",
      });
    });
    await view.getByRole("button", { name: "Send notes" }).click();
    const sendDialog = view.getByRole("dialog", { name: "Send 1 note" });
    await sendDialog.getByRole("button", { name: "Send notes" }).click();

    await vi.waitFor(() =>
      expect(harness.writesBySession.get(controller.sessionId!)?.length).toBe(1),
    );
    expect(edited?.revision).toBe(2);
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([
      "\u001b[200~src/auth.ts:L10\n>   if (!token) return false;\nOriginal revision 1 body.\u001b[201~",
    ]);

    // Because consume checks (id, revision: 1), the newer revision 2 note is preserved!
    const remaining = await harness.diffNotes.list(project.id);
    expect(remaining).toHaveLength(1);
    expect(remaining[0]).toMatchObject({
      id: created!.id,
      revision: 2,
      body: "Updated revision 2 body edited during the send.",
    });
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");
    await expect
      .element(view.getByText("Updated revision 2 body edited during the send."))
      .toBeVisible();
  });

  it("uses one atomic prepareSend snapshot so a concurrent save after prepareSend is never deleted by consume (PR #384 Blocker 2b)", async () => {
    const harness = createHarness();
    const added = await harness.projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await harness.shell.projects.load();
    const projectId = added.added.id;
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId,
      label: "Claude Code",
      activity: "idle",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={projectId}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNotes) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNotes)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));

    const first = await harness.diffNotes.save({
      id: null,
      projectId,
      path: "src/auth.ts",
      side: "new",
      startLine: 10,
      endLine: 10,
      quoted: "  if (!token) return false;",
      body: "Included in atomic snapshot.",
    });
    await view.rerender(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          key="reloaded"
          git={harness.git}
          project={projectId}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNotes) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNotes)
          }
        />
      </div>,
    );
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    const listSpy = vi.spyOn(harness.diffNotes, "list");
    const realPrepare = harness.diffNotes.prepareSend.bind(harness.diffNotes);
    let concurrentAddedId: string | undefined;
    let injectConcurrentOnConfirm = false;
    const prepareSpy = vi
      .spyOn(harness.diffNotes, "prepareSend")
      .mockImplementation(async (pid) => {
        const snapshot = await realPrepare(pid);
        if (injectConcurrentOnConfirm) {
          injectConcurrentOnConfirm = false;
          const addedAfterSnapshot = await harness.diffNotes.save({
            id: null,
            projectId,
            path: "src/api.ts",
            side: "new",
            startLine: 4,
            endLine: 4,
            quoted: "const retries = 3;",
            body: "Saved immediately after prepareSend snapshot.",
          });
          concurrentAddedId = addedAfterSnapshot.id;
        }
        return snapshot;
      });

    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    await expect.element(dialog).toBeVisible();
    // Opening preview used prepareSend once, without listing the notes again.
    expect(prepareSpy).toHaveBeenCalledTimes(1);
    expect(listSpy).not.toHaveBeenCalled();

    injectConcurrentOnConfirm = true;
    await dialog.getByRole("button", { name: "Send notes" }).click();

    await vi.waitFor(() =>
      expect(harness.writesBySession.get(controller.sessionId!)?.length).toBe(1),
    );
    expect(prepareSpy).toHaveBeenCalledTimes(2);
    expect(harness.writesBySession.get(controller.sessionId!)).toEqual([
      "\u001b[200~src/auth.ts:L10\n>   if (!token) return false;\nIncluded in atomic snapshot.\u001b[201~",
    ]);

    const remaining = await harness.diffNotes.list(projectId);
    expect(remaining.map((n) => n.id)).toEqual([concurrentAddedId]);
    expect(remaining.some((n) => n.id === first.id)).toBe(false);
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");

    prepareSpy.mockRestore();
    listSpy.mockRestore();
  });

  it("reports partial/uncertain write when prefix write succeeds and tail write fails, without retrying or consuming notes (PR #384 Blocker 3)", async () => {
    const harness = createHarness();
    const added = await harness.projects.add({
      host: null,
      path: "/home/me/app",
      name: "app",
      origin: "manual",
    });
    await harness.shell.projects.load();
    const projectId = added.added.id;
    mockPatch(harness.git, SAMPLE_HUNKS);

    const agent = harness.openAgent({
      hostId: null,
      hostLabel: "This computer",
      projectId,
      label: "Claude Code",
      activity: "idle",
    });
    const controller = harness.shell.workspace.terminal(agent.paneId)!;

    const view = await render(
      <div style={{ width: 680, height: 600 }}>
        <div style={{ height: 120 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>
        <GitDiffTab
          git={harness.git}
          project={projectId}
          path="src/auth.ts"
          location="This computer / app"
          diffNotes={harness.diffNotes}
          agentTargets={() => harness.shell.diffNotes.noteTargets(projectId)}
          sendNotes={(target, payload, sentNotes) =>
            harness.shell.diffNotes.sendNotes(projectId, target, payload, sentNotes)
          }
        />
      </div>,
    );

    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    await view.getByRole("button", { name: "Add note on line 10" }).click();
    await view.getByRole("textbox", { name: "Note" }).fill("Retain on partial transport write.");
    await view.getByRole("button", { name: "Save note" }).click();

    const session = harness.sessionsById.get(controller.sessionId!)!;
    const writeUserSendSpy = vi
      .fn<NonNullable<TerminalSession["writeUserSend"]>>()
      .mockResolvedValue({
        kind: "skipped",
        reason: "only part of the input reached the terminal; notes were kept and not retried",
        confirmation: null,
        busy: false,
        uncertain: true,
      });
    session.writeUserSend = writeUserSendSpy;
    const consumeSpy = vi.spyOn(harness.diffNotes, "consume");

    await view.getByRole("button", { name: "Send notes" }).click();
    const dialog = view.getByRole("dialog", { name: "Send 1 note" });
    await dialog.getByRole("button", { name: "Send notes" }).click();

    await expect
      .poll(() => view.getByTestId("send-notes-error").query()?.textContent)
      .toContain("only part of the input reached the terminal");
    expect(view.getByTestId("send-notes-error")).toHaveAttribute("role", "alert");
    // Must NOT auto-retry when busy is false, and must NOT consume notes!
    expect(writeUserSendSpy).toHaveBeenCalledTimes(1);
    expect(consumeSpy).not.toHaveBeenCalled();
    expect(await harness.diffNotes.list(projectId)).toHaveLength(1);
    await dialog.getByRole("button", { name: "Send notes" }).click();
    await expect
      .poll(() => view.getByTestId("send-notes-error").query()?.textContent)
      .toContain("may already have reached");
    expect(writeUserSendSpy).toHaveBeenCalledOnce();
    await expect.element(view.getByTestId("diff-note-count")).toHaveTextContent("1 note");
  });
});
