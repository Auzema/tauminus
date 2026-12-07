// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import type { GroupView, ProtocolSpec } from "@/ipc/index.ts";
import { indexAssignments } from "./assignments.ts";

const group = (id: string, parent: string | null, identity?: string): GroupView => ({
  id,
  name: id,
  parent,
  settings: { identity: identity ?? null },
});
const host = (
  id: string,
  parent: string | null,
  identity?: string,
  protocol: ProtocolSpec = "ssh",
) => ({
  id,
  label: id,
  group: parent,
  settings: { identity: identity ?? null },
  protocol,
});

it("uses the closest assignment, preserves inventory order, and excludes Telnet", () => {
  const groups = [
    group("child", "parent"),
    group("parent", "root", "closer"),
    group("root", null, "root-key"),
    group("broken", "missing"),
    group("x", "y"),
    group("y", "x"),
  ];
  const hosts = [
    host("direct", "child", "personal"),
    host("inherited", "child"),
    host("ssh-root", "root"),
    host("mosh", "child", undefined, "mosh"),
    host("broken", "broken"),
    host("cycle", "y"),
    host("telnet", "root", "personal", "telnet"),
    host("none", null),
  ];
  const fallback = vi.fn<(id: string) => string | undefined>((id) =>
    id === "none" ? undefined : "default",
  );
  const { labelsByIdentity, identityByHost } = indexAssignments(hosts, groups, fallback);
  expect([...labelsByIdentity]).toEqual([
    ["personal", ["direct"]],
    ["closer", ["inherited", "mosh"]],
    ["root-key", ["ssh-root"]],
    ["default", ["broken", "cycle"]],
  ]);
  expect([...identityByHost.keys()]).toEqual([
    "direct",
    "inherited",
    "ssh-root",
    "mosh",
    "broken",
    "cycle",
  ]);
  expect(fallback.mock.calls.flat()).toEqual(["broken", "cycle", "none"]);
});

it("reads groups and hosts linearly across 100 credentials, 500 groups and 10,000 hosts", () => {
  let groupIdReads = 0;
  let groupReads = 0;
  let hostReads = 0;
  const groups = Array.from({ length: 500 }, (_, i) => ({
    ...group(String(i), i < 400 ? String(i + 100) : null),
    get id() {
      groupIdReads++;
      return String(i);
    },
    get settings() {
      groupReads++;
      return { identity: i < 400 ? null : "key" + (i % 100) };
    },
  }));
  const hosts = Array.from({ length: 10_000 }, (_, i) => ({
    ...host("host" + i, String(i % 500)),
    get settings() {
      hostReads++;
      return {};
    },
  }));
  const fallback = vi.fn<(id: string) => string | undefined>(() => undefined);
  const { labelsByIdentity, identityByHost } = indexAssignments(hosts, groups, fallback);
  for (let i = 0; i < 100; i++) {
    const key = "key" + i;
    const labels = labelsByIdentity.get(key);
    expect(labels).toHaveLength(100);
    expect(labels?.[0]).toBe("host" + i);
    expect(identityByHost.get("host" + (9900 + i))).toBe(key);
  }
  expect(groupIdReads).toBeLessThanOrEqual(groups.length * 2);
  expect(groupReads).toBe(groups.length);
  expect(hostReads).toBe(hosts.length);
  expect(fallback).not.toHaveBeenCalled();
});
