// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { MAX_SHOWN } from "@/features/terminal/visible-text.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { ForwardState, LinkView, ProjectView } from "@/ipc/index.ts";
import { ForwardsStore } from "./forwards-store.ts";
import { TunnelsPage } from "./TunnelsPage.tsx";

const HOSTILE = '<script>window.tnXss=1</script><img src=x onerror="window.tnXss=2">';
const CONTROLS = "\u0007\u0085\u202e\u206a\u0600";
const ESCAPED = "^G<U+0085><U+202E><U+206A><U+0600>";
const TAIL = "t".repeat(MAX_SHOWN + 40);

const shells: Workbench[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});

function makeState(overrides: Partial<ForwardState>): ForwardState {
  return {
    host: "h1",
    rule: "r1",
    port: null,
    transportConnected: false,
    starting: false,
    exposed: false,
    applying: false,
    open: 0,
    total: 0,
    resets: 0,
    ended: null,
    phase: "failed",
    failure: null,
    service: { state: "notApplicable", at: null, cause: null },
    running: null,
    ...overrides,
  };
}

it("escapes and bounds host, rule, route, project, owner, conflict, hint and error strings", async () => {
  const hosts = fakeHosts();
  const saved = await hosts.saveHost({
    id: "h1",
    label: `Host-${HOSTILE}${CONTROLS}${TAIL}`,
    address: "host.test",
    forwards: [
      {
        id: "r1",
        project: "p1",
        label: `Rule-${HOSTILE}${CONTROLS}${TAIL}`,
        kind: "local",
        bind: "loopback",
        port: 4310,
        toHost: "localhost",
        toPort: 3000,
      },
      {
        id: "r2",
        project: null,
        label: `Ended-${CONTROLS}`,
        kind: "local",
        bind: "loopback",
        port: 4311,
        toHost: "localhost",
        toPort: 3001,
      },
    ],
  });
  const savedTwo = await hosts.saveHost({
    id: "h2",
    label: "z-edge",
    address: "edge.test",
    forwards: [
      {
        id: "r3",
        project: null,
        label: "route-target",
        kind: "local",
        bind: "loopback",
        port: 4315,
        toHost: `target-${HOSTILE}${CONTROLS}${TAIL}`,
        toPort: 3005,
      },
    ],
  });
  const host = saved.hosts[0]!;
  const forwardsClient = fakeForwards(() => "r1");
  vi.spyOn(forwardsClient, "status").mockResolvedValue([
    makeState({
      rule: "r1",
      failure: {
        kind: "portInUse",
        message: `Fail-${HOSTILE}${CONTROLS}${TAIL}`,
        port: 4310,
        owner: `Owner-${HOSTILE}${CONTROLS}${TAIL}`,
        suggestion: 4312,
      },
    }),
    makeState({
      rule: "r2",
      ended: `EndedMsg-${HOSTILE}${CONTROLS}${TAIL}`,
    }),
  ]);
  vi.spyOn(forwardsClient, "start").mockRejectedValue(
    new Error(`StartErr-${HOSTILE}${CONTROLS}${TAIL}`),
  );
  const store = new ForwardsStore(forwardsClient, () => {});
  await store.refresh();
  await store.start("h1", "r2");

  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    vault: fakeVault(),
    forwards: forwardsClient,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  await shell.hosts.load();

  vi.spyOn(shell.hosts, "editForward").mockRejectedValueOnce(
    new Error(`CatchMsg-${HOSTILE}${CONTROLS}${TAIL}`),
  );

  const project: ProjectView = {
    id: "p1",
    host: "h1",
    hostKnown: true,
    path: "/srv/app",
    name: `Proj-${HOSTILE}${CONTROLS}${TAIL}`,
    origin: { kind: "manual" },
    order: 0,
    home: false,
  };
  const links = new Map<string, LinkView>([
    [
      "h1",
      {
        kind: "status",
        connection: {
          kind: "needsAttention",
          reason: `ConnReason-${HOSTILE}${CONTROLS}${TAIL}`,
          retryAtMs: null,
          class: "networkOrDns",
        },
        runtime: { kind: "unchecked" },
        freshness: { kind: "live", atMs: 0 },
        runtimes: [],
        survivesLogout: "unknown",
        survivesReboot: "unknown",
      },
    ],
  ]);

  const view = await render(
    <TunnelsPage
      shell={shell}
      store={store}
      host={host}
      hosts={savedTwo.hosts}
      projects={[project]}
      allHosts={true}
      onEditing={() => {}}
      onSaving={() => {}}
      links={links}
      nowMs={0}
      onDirty={() => {}}
      leave={(done) => done()}
    />,
  );

  const heading = view.getByRole("heading", { level: 3 });
  await expect.element(heading).toBeVisible();
  expect(heading.element().textContent).toContain(`Tunnels on Host-${HOSTILE}${ESCAPED}`);
  expect(heading.element().textContent).toMatch(/… \d+ more characters/);

  const cards = view.getByRole("listitem").elements();
  expect(cards).toHaveLength(3);
  expect(document.body.querySelectorAll("script, img, iframe")).toHaveLength(0);
  expect(Reflect.get(window, "tnXss")).toBeUndefined();

  const card1 = cards[0]!;
  const card1Label = card1.getAttribute("aria-label") ?? "";
  expect(card1Label).toContain(`Rule-${HOSTILE}${ESCAPED}`);
  expect(card1Label).toMatch(/… \d+ more characters$/);
  const card1Text = card1.textContent ?? "";
  expect(card1Text).toContain(`Proj-${HOSTILE}${ESCAPED}`);
  expect(card1Text).toContain(`Needs attention: ConnReason-${HOSTILE}${ESCAPED}`);
  expect(card1Text).toContain(`Fail-${HOSTILE}${ESCAPED}`);
  expect(card1Text).toContain(`Port held by Owner-${HOSTILE}${ESCAPED}`);
  expect(card1Text).toContain(`Host-${HOSTILE}${ESCAPED}`);

  const card3Text = cards[2]!.textContent ?? "";
  expect(card3Text).toContain(`target-${HOSTILE}${ESCAPED}`);
  expect(card3Text).toMatch(/… \d+ more characters/);

  const portInput = view.getByRole("textbox").element();
  expect(portInput.getAttribute("aria-label")).toContain(`Port for Rule-${HOSTILE}${ESCAPED}`);

  const card2 = cards[1]!;
  const card2Text = card2.textContent ?? "";
  expect(card2Text).toContain(`EndedMsg-${HOSTILE}${ESCAPED}`);
  expect(card2.querySelector('[role="alert"]')?.textContent).toContain(
    `StartErr-${HOSTILE}${ESCAPED}`,
  );

  // Trigger caught message in card1 via "Use 4312" (editForward rejects).
  await view.getByRole("button", { name: "Use 4312" }).click();
  const output = card1.querySelector("output");
  expect(output?.textContent).toContain(`CatchMsg-${HOSTILE}${ESCAPED}`);
  expect(output?.textContent).toMatch(/… \d+ more characters$/);

  await view.unmount();
});
