// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { MAX_SHOWN } from "@/features/terminal/visible-text.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeProjectFilesClient } from "@/ipc/fake-project-files.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { InspectorClient } from "@/ipc/inspector.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import { ProjectTree } from "./inspector-store.ts";
import { ProjectPorts, usePortScan } from "./ProjectPorts.tsx";

const HOSTILE = '<script>window.ppXss=1</script><img src=x onerror="window.ppXss=2">';
const CONTROLS = "\u0007\u0085\u202e\u206a\u0600";
const ESCAPED = "^G<U+0085><U+202E><U+206A><U+0600>";
const TAIL = "p".repeat(MAX_SHOWN + 40);

const shells: Workbench[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});

function PortsHarness({ shell, tree }: { shell: Workbench; tree: ProjectTree }) {
  const scan = usePortScan(tree.project.id, tree);
  return <ProjectPorts shell={shell} tree={tree} scan={scan} />;
}

it("escapes and bounds project, host, rule, endpoint, process and error strings while forwarding raw process names", async () => {
  const hosts = fakeHosts();
  await hosts.saveHost({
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
        port: 4100,
        toHost: `ep-${HOSTILE}${CONTROLS}${TAIL}`,
        toPort: 4100,
      },
    ],
  });

  const forwardsClient = fakeForwards(() => "r1");
  vi.spyOn(forwardsClient, "start").mockRejectedValue(
    new Error(`FwdErr-${HOSTILE}${CONTROLS}${TAIL}`),
  );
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
  await shell.forwards!.start("h1", "r1");

  const rawProcess = `proc-${HOSTILE}${CONTROLS}${TAIL}`;
  const files = new FakeProjectFilesClient();
  const scanPorts = vi
    .fn<NonNullable<InspectorClient["scanPorts"]>>()
    .mockRejectedValueOnce(new Error(`ScanErr-${HOSTILE}${CONTROLS}${TAIL}`))
    .mockResolvedValueOnce([{ address: "127.0.0.1", port: 3000, process: rawProcess }]);
  const client: InspectorClient = {
    context: async () => "test",
    list: (p, path) => files.list(p, path),
    read: (p, path) => files.read(p, path),
    mutate: (p, scope, action) => files.mutate(p, scope, action),
    readRange: (p, path, offset, length) => files.readRange(p, path, offset, length),
    write: (p, _scope, path, text, options) => files.save(p, path, text, options.expected),
    status: async () => ({ branch: "main", skipped: 0, changes: [] }),
    diff: async () => new Uint8Array(),
    branches: async () => ({ paths: [], maxCount: 512, maxPathBytes: 4096, maxPathsBytes: 16000 }),
    saveBranches: async () => {},
    linkTarget: async (_p, path) => ({ path, directory: false }),
    reveal: async () => {},
    scanPorts,
  };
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
  const tree = new ProjectTree(project, client);
  const view = await render(<PortsHarness shell={shell} tree={tree} />);

  const region = view.getByRole("region", { name: "Project services" });
  await expect.element(region).toBeVisible();
  const root = region.element();
  expect(root.querySelectorAll("script, img, iframe")).toHaveLength(0);
  expect(Reflect.get(window, "ppXss")).toBeUndefined();

  const headerText = root.querySelector("p")?.textContent ?? "";
  expect(headerText).toContain(`Proj-${HOSTILE}${ESCAPED}`);
  expect(headerText).toContain(`Host-${HOSTILE}${ESCAPED}`);

  const ruleItem = root.querySelector("ul li")!;
  expect(ruleItem.getAttribute("aria-label")).toContain(`Rule-${HOSTILE}${ESCAPED}`);
  expect(ruleItem.textContent).toContain(`ep-${HOSTILE}${ESCAPED}`);
  expect(ruleItem.querySelector('[role="alert"]')?.textContent).toContain(
    `FwdErr-${HOSTILE}${ESCAPED}`,
  );

  // Trigger scanError alert first, then retry to show listening ports.
  await view.getByRole("button", { name: "Scan ports" }).click();
  await expect.element(view.getByRole("button", { name: "Retry" })).toBeVisible();
  const alerts = root.querySelectorAll('[role="alert"]');
  expect(alerts[alerts.length - 1]?.textContent).toContain(`ScanErr-${HOSTILE}${ESCAPED}`);

  await view.getByRole("button", { name: "Retry" }).click();
  const portsList = view.getByRole("list", { name: "Listening ports" });
  await expect.element(portsList).toBeVisible();
  expect(portsList.element().querySelectorAll("script, img, iframe")).toHaveLength(0);
  expect(portsList.element().textContent).toContain(`proc-${HOSTILE}${ESCAPED}`);
  expect(portsList.element().textContent).toMatch(/… \d+ more characters/);

  // Clicking Forward must pass the raw item.process to editForward, and caught error must escape.
  const editSpy = vi.spyOn(shell.hosts, "editForward");
  editSpy.mockRejectedValueOnce(new Error(`ActionErr-${HOSTILE}${CONTROLS}${TAIL}`));
  await portsList.getByRole("button", { name: "Forward" }).click();
  expect(editSpy).toHaveBeenCalledWith(
    "h1",
    expect.objectContaining({
      kind: "add",
      rule: expect.objectContaining({ label: rawProcess }),
    }),
  );
  const allAlerts = root.querySelectorAll('[role="alert"]');
  expect(allAlerts[allAlerts.length - 1]?.textContent).toContain(`ActionErr-${HOSTILE}${ESCAPED}`);

  await view.unmount();
});
