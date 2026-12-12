// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The fake tmux cancels an open the way the real client does: a pane that
// gave up on its attach (closed, or its window disposed) holds no session, so
// the next attach of that session is not refused as already open.

import { beforeEach, expect, it } from "vitest";

import { fakeSessions } from "./fake.ts";
import { fakeRuntimeControls } from "./fake-runtime.ts";
import type { SessionEvents, SessionSpec } from "./sessions.ts";

const HOST = "box";
const size = { cols: 80, rows: 24 };

beforeEach(() => fakeRuntimeControls.reset());

function attachSpec(): SessionSpec {
  fakeRuntimeControls.setSessions(HOST, [
    { id: "$1", name: "work", witness: 7, windows: [{ index: 0, name: "shell", panes: 1 }] },
  ]);
  return {
    kind: "runtime",
    hostId: HOST,
    label: "work",
    key: { instance: fakeRuntimeControls.instance(HOST), runtimeId: "$1" },
    witness: 7,
  };
}

function events(signal?: AbortSignal): SessionEvents {
  return { onOutput: () => {}, onExit: () => {}, ...(signal ? { signal } : {}) };
}

const attached = () => fakeRuntimeControls.inventory(HOST).sessions[0]?.attached;

it("attaches nothing for an open cancelled before the host answers", async () => {
  const spec = attachSpec();
  const abort = new AbortController();
  const opening = fakeSessions.open(spec, size, events(abort.signal));
  abort.abort();
  await expect(opening).rejects.toMatchObject({ code: "cancelled" });
  expect(fakeRuntimeControls.commands()).toEqual([]);
  expect(attached()).toBe(0);
  const next = await fakeSessions.open(spec, size, events());
  expect(attached()).toBe(1);
  await next.close();
});

it("attaches nothing for an open whose signal was cancelled when it was sent", async () => {
  const spec = attachSpec();
  const abort = new AbortController();
  abort.abort();
  await expect(fakeSessions.open(spec, size, events(abort.signal))).rejects.toMatchObject({
    code: "cancelled",
  });
  expect(attached()).toBe(0);
});
