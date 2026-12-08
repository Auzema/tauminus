// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { beforeEach, expect, it } from "vitest";

import { type AgentRowView, type AgentStartView, agentKeyId, applyAgentEvent } from "./agents.ts";
import { FakeAgents, HOOKS_TRACKED, MAX_ATTACHED, NOTHING_TRACKED } from "./fake-agents.ts";

const request: AgentStartView = {
  hostId: "web",
  cli: "claude-code",
  args: [],
  projectId: "shop",
  folder: "/srv/shop",
  executable: null,
};

let agents: FakeAgents;
let rows: Map<string, AgentRowView>;

beforeEach(async () => {
  agents = new FakeAgents();
  rows = new Map();
  await agents.list((event) => {
    rows = applyAgentEvent(rows, event);
  });
});

it("keeps two sessions of one agent in one project as two rows", async () => {
  agents.trackHooks("web");
  const first = await agents.start(request);
  const second = await agents.start(request);
  expect(first).not.toEqual(second);
  expect(rows.size).toBe(2);
  expect([...rows.values()].map((row) => row.activity)).toEqual(["starting", "starting"]);
});

it("marks a host's rows stale on a lost link and removes none", async () => {
  const web = await agents.start(request);
  const db = await agents.start({ ...request, hostId: "db" });
  agents.loseLink("web");
  expect(rows.size).toBe(2);
  const stale = Object.fromEntries([...rows.values()].map((row) => [row.key.hostId, row.stale]));
  expect(stale).toEqual({ web: true, db: false });
  agents.report(web, { activity: "idle" });
  agents.detach(db);
  expect(rows.size).toBe(2);
  expect([...rows.values()].map((row) => row.stale)).toEqual([false, true]);
});

it("lists a session as Unknown where nothing reports status, and says so", async () => {
  await agents.start(request);
  const [row] = rows.values();
  expect(row?.activity).toBe("unknown");
  expect(row?.tracked).toBe(NOTHING_TRACKED);
  agents.trackHooks("web");
  expect([...rows.values()][0]?.tracked).toBe(HOOKS_TRACKED);
});

it("refuses the 65th attached stream with the cap while detached rows are unlimited", async () => {
  const keys = await Promise.all(
    Array.from({ length: MAX_ATTACHED + 10 }, () => agents.start(request)),
  );
  for (const key of keys.slice(0, MAX_ATTACHED)) agents.attach(key);
  const next = keys[MAX_ATTACHED];
  if (!next) throw new Error("a key past the cap");
  expect(() => {
    agents.attach(next);
  }).toThrow(expect.objectContaining({ code: "limit_reached" }));
  expect(rows.size).toBe(MAX_ATTACHED + 10);
});

it("sends nothing more to a listener that stopped", async () => {
  let events = 0;
  const stop = await agents.list(() => {
    events += 1;
  });
  await agents.start(request);
  stop();
  await agents.start(request);
  expect(events).toBe(2);
  expect(rows.size).toBe(2);
});

it("resumes only a session with a conversation, in a new row", async () => {
  const key = await agents.start(request);
  await expect(agents.resume(key)).rejects.toMatchObject({ code: "not_allowed" });
  agents.report(key, { conversation: "c0ffee" });
  const resumed = await agents.resume(key);
  expect(rows.size).toBe(2);
  expect([...rows.values()].find((row) => row.key.runtimeId === resumed.runtimeId)).toMatchObject({
    conversation: "c0ffee",
    projectId: "shop",
  });
});

// The same row decisions as agent_gate/tests.rs and the broker case in agents/tests.rs.
const waiting = "the agent is waiting for your input";
const stale = "the agent's status may be out of date";
const unknown = "the agent's status is unknown";
const inferred = "the agent's status is read from its screen only";
const sendCases: [string, Partial<AgentRowView>, string | null][] = [
  ["idle from a hook", { activity: "idle", source: "hook" }, null],
  ["working from OSC 7501", { activity: "working", source: "osc7501" }, null],
  ["stale Needs input", { activity: "needsInput", stale: true, source: "weak" }, waiting],
  ["stale Working", { activity: "working", stale: true, source: "hook" }, stale],
  ["stale Starting", { activity: "starting", stale: true, source: null }, stale],
  ["stale Unknown", { activity: "unknown", stale: true, source: null }, stale],
  ["Starting", { activity: "starting", source: null }, "the agent has not confirmed it is ready"],
  ["Unknown from a process", { activity: "unknown", source: "process" }, unknown],
  ["idle from screen rules", { activity: "idle", source: "screen" }, inferred],
  ["idle with weak evidence", { activity: "idle", source: "weak" }, inferred],
  ["working from a process", { activity: "working", source: "process" }, inferred],
  ["idle without a source", { activity: "idle", source: null }, inferred],
  ["working without a source", { activity: "working", source: null }, inferred],
  [
    "a broker-held permission with stale evidence",
    { activity: "idle", source: null, stale: true, guardHeld: true },
    waiting,
  ],
];

it.each(sendCases)("matches the user-send gate for %s", async (_name, patch, reason) => {
  const key = await agents.start(request);
  agents.bindSession(1, key);
  agents.report(key, patch);
  expect(agents.gateUserSend(1)).toEqual(
    reason === null
      ? { kind: "allowed" }
      : { kind: "skipped", reason, confirmation: null, busy: false },
  );
});

it("keeps the broker refusal when a new activity report arrives while the permission is held", async () => {
  const key = await agents.start(request);
  agents.bindSession(1, key);
  agents.publishHeldPermission(key);
  agents.report(key, { activity: "working", source: "hook" });
  expect(agents.gateUserSend(1)).toEqual({
    kind: "skipped",
    reason: waiting,
    confirmation: null,
    busy: false,
  });
  agents.report(key, { guardHeld: false });
  expect(agents.gateUserSend(1)).toEqual({ kind: "allowed" });
});

it("refuses an explicit send without a known agent row", async () => {
  expect(agents.gateUserSend(1)).toEqual({
    kind: "skipped",
    reason: unknown,
    confirmation: null,
    busy: false,
  });
  const key = await agents.start(request);
  agents.bindSession(1, key);
  agents.remove(key);
  expect(agents.gateUserSend(1)).toEqual({
    kind: "skipped",
    reason: "the terminal session is no longer open",
    confirmation: null,
    busy: false,
  });
});

// These transitions mirror a_result_stays_unseen_until_the_device_saw_its_serial
// and a_finished_turn_is_unseen_until_this_device_shows_it.
it("marks a new result unseen on both devices and clears each for its observed serial", async () => {
  const key = await agents.start(request);
  const result = () => rows.get(agentKeyId(key));
  agents.report(key, { activity: "working", source: "hook" });
  agents.report(key, { activity: "idle", result: "completed" });
  expect(result()).toMatchObject({ resultSerial: "1", unseen: true, phoneUnseen: true });
  await agents.seen(key, "phone", "0");
  expect(result()).toMatchObject({ unseen: true, phoneUnseen: true });
  await agents.seen(key, "phone", "1");
  expect(result()).toMatchObject({ unseen: true, phoneUnseen: false });
  agents.report(key, { activity: "idle", result: "completed" });
  expect(result()).toMatchObject({ resultSerial: "1", unseen: true, phoneUnseen: false });

  agents.loseLink("web");
  agents.report(key, { activity: "idle", result: "completed" });
  expect(result()).toMatchObject({ resultSerial: "2", unseen: true, phoneUnseen: true });
  await agents.seen(key, "desktop", "1");
  expect(result()).toMatchObject({ unseen: true, phoneUnseen: true });
  await agents.seen(key, "desktop", "2");
  expect(result()).toMatchObject({ unseen: false, phoneUnseen: true });
  agents.report(key, { activity: "working" });
  expect(result()).toMatchObject({ resultSerial: "2", unseen: false, phoneUnseen: true });
  agents.report(key, { activity: "idle", result: "failed" });
  expect(result()).toMatchObject({ resultSerial: "3", unseen: true, phoneUnseen: true });
});

it.each(["cancelled", "interrupted", "unconfirmed", null] as const)(
  "clears both unseen markers when the current result is %s",
  async (result) => {
    const key = await agents.start(request);
    agents.report(key, { activity: "idle", result: "completed" });
    agents.report(key, { result });
    expect([...rows.values()][0]).toMatchObject({
      result,
      resultSerial: result === null ? "1" : "2",
      unseen: false,
      phoneUnseen: false,
    });
  },
);
