// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";

import { FakeAgents } from "./fake-agents.ts";
import type {
  AgentCapabilitiesView,
  AgentListEventView,
  AgentRowView_Deserialize,
  HostFamilyView,
  commands as wireCommands,
} from "./bindings.ts";

const rows = vi.hoisted((): AgentCapabilitiesView[] => [
  {
    id: "custom",
    name: "Custom command",
    launch: { state: "available" },
    guardedLaunch: { state: "unavailable", reason: "Custom commands cannot be guarded." },
    status: "process",
    statusNote: "a custom command reports nothing but its process",
    structured: { state: "unavailable", reason: "a custom command is not a known agent" },
    resume: { state: "unavailable", reason: "a custom command is not a known agent" },
    preToolHook: { state: "unavailable", reason: "a custom command is not a known agent" },
  },
]);
const commands = vi.hoisted(() => ({
  agentCapabilities: vi.fn<(family: HostFamilyView | null) => Promise<AgentCapabilitiesView[]>>(
    () => Promise.resolve(rows),
  ),
  agentStart: vi.fn<typeof wireCommands.agentStart>(),
  agentList: vi.fn<typeof wireCommands.agentList>(),
  agentCancel: vi.fn<typeof wireCommands.agentCancel>(),
  agentResume: vi.fn<typeof wireCommands.agentResume>(),
  agentSeen: vi.fn<typeof wireCommands.agentSeen>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  Channel: class {
    onmessage: (value: unknown) => void = () => {};
  },
}));

vi.mock("./bindings.ts", () => ({ commands }));

const { agentKeyId, applyAgentEvent, tauriAgents } = await import("./agents.ts");

describe("FakeAgents", () => {
  it.each([
    ["posix", { state: "available" }],
    ["windows", { state: "unavailable", reason: expect.stringMatching(/Windows/) }],
    [undefined, { state: "limited", reason: expect.stringMatching(/POSIX/) }],
  ] as const)("reports Codex guarded support for %s hosts", async (family, support) => {
    const caps = await new FakeAgents().capabilities(family);
    expect(caps.find((entry) => entry.id === "codex")?.guardedLaunch).toEqual(support);
  });

  it("allows a test to supply its own capability rows, including an empty matrix", async () => {
    const agents = new FakeAgents();
    agents.capabilityRows = [...rows];
    await expect(agents.capabilities("posix")).resolves.toEqual(rows);
    agents.capabilityRows.length = 0;
    await expect(agents.capabilities("posix")).resolves.toEqual([]);
  });
});

const key = { hostId: "web", instance: "tmux:4242:1700000000", runtimeId: "$1" };

function row(
  runtimeId: string,
  patch: Partial<AgentRowView_Deserialize> = {},
): AgentRowView_Deserialize {
  return {
    agent: null,
    guardHeld: null,
    key: { ...key, runtimeId },
    cli: "claude-code",
    projectId: null,
    activity: "idle",
    inputKind: null,
    question: null,
    askedMs: null,
    result: null,
    source: "hook",
    explanation: null,
    stale: false,
    changedMs: 0,
    confirmedMs: 0,
    attached: false,
    unseen: false,
    resultSerial: "0",
    cancelReport: 0,
    conversation: null,
    tracked: "Hook events report status on this host",
    pane: null,
    startOrder: "00000000000000000000000000000001",
    ...patch,
  };
}

describe("tauriAgents", () => {
  it("reads the capability matrix from the backend as it is", async () => {
    await expect(tauriAgents.capabilities()).resolves.toEqual(rows);
    expect(commands.agentCapabilities).toHaveBeenCalledTimes(1);
    expect(commands.agentCapabilities).toHaveBeenCalledWith(null);
  });

  it("asks for the host family when it is known", async () => {
    await tauriAgents.capabilities("windows");
    expect(commands.agentCapabilities).toHaveBeenLastCalledWith("windows");
  });

  it("shares one backend stream, replays its rows to a late listener and stops on release", async () => {
    let channel!: Parameters<typeof wireCommands.agentList>[0];
    commands.agentList.mockImplementation((onEvent) => {
      channel = onEvent;
      return Promise.resolve({ status: "ok", data: null });
    });
    const events: AgentListEventView[] = [];
    const stop = await tauriAgents.list((event) => events.push(event));
    const first = { kind: "rows", rows: [row("$1")] } satisfies AgentListEventView;
    channel.onmessage(first);
    expect(events).toEqual([first]);

    const late: AgentListEventView[] = [];
    const stopLate = await tauriAgents.list((event) => late.push(event));
    expect(commands.agentList).toHaveBeenCalledTimes(1);
    expect(late).toEqual([first]);

    stop();
    const change = {
      kind: "row",
      row: row("$1", { activity: "working" }),
    } satisfies AgentListEventView;
    channel.onmessage(change);
    expect(events).toEqual([first]);
    expect(late).toEqual([first, change]);
    stopLate();

    // A listener that joins after every other one stopped still gets the rows.
    const again: AgentListEventView[] = [];
    const stopAgain = await tauriAgents.list((event) => again.push(event));
    expect(again).toEqual([{ kind: "rows", rows: [change.row] }]);
    expect(commands.agentList).toHaveBeenCalledTimes(1);
    stopAgain();
  });

  it("turns a refused start into an error with its code", async () => {
    commands.agentStart.mockResolvedValue({
      status: "error",
      error: { code: "unsupported", message: "agent sessions cannot be started here" },
    });
    await expect(
      tauriAgents.start({
        hostId: "web",
        cli: "codex",
        args: [],
        projectId: null,
        folder: null,
        executable: null,
      }),
    ).rejects.toMatchObject({ code: "unsupported" });
  });

  it("names the session by its whole key for cancel and resume", async () => {
    commands.agentCancel.mockResolvedValue({ status: "ok", data: null });
    commands.agentResume.mockResolvedValue({ status: "ok", data: { ...key, runtimeId: "$2" } });
    await tauriAgents.cancel(key);
    await expect(tauriAgents.resume(key)).resolves.toEqual({ ...key, runtimeId: "$2" });
    expect(commands.agentCancel).toHaveBeenCalledWith(key);
    expect(commands.agentResume).toHaveBeenCalledWith(key);
  });

  it("passes the device and observed result serial to the seen command", async () => {
    commands.agentSeen.mockResolvedValue({ status: "ok", data: null });
    await tauriAgents.seen(key);
    expect(commands.agentSeen).toHaveBeenLastCalledWith(key, null, null);

    await tauriAgents.seen(key, "phone", "9007199254740993");
    expect(commands.agentSeen).toHaveBeenLastCalledWith(key, "phone", "9007199254740993");
  });
});

describe("applyAgentEvent", () => {
  it("keeps one row per key: rows replace, a row updates its own, removed drops it", () => {
    let list = applyAgentEvent(new Map(), { kind: "rows", rows: [row("$1"), row("$2")] });
    list = applyAgentEvent(list, { kind: "row", row: row("$2", { activity: "working" }) });
    expect(list.size).toBe(2);
    expect(list.get(agentKeyId({ ...key, runtimeId: "$2" }))?.activity).toBe("working");
    list = applyAgentEvent(list, { kind: "removed", key });
    expect([...list.values()].map((each) => each.key.runtimeId)).toEqual(["$2"]);
  });

  it("tells keys apart by host, instance and id", () => {
    const ids = new Set([
      agentKeyId(key),
      agentKeyId({ ...key, hostId: null }),
      agentKeyId({ ...key, instance: "tmux:1:1" }),
      agentKeyId({ ...key, runtimeId: "$2" }),
    ]);
    expect(ids.size).toBe(4);
  });
});
