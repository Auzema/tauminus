// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import type { TransferView } from "@/ipc/index.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { FilesStore } from "./files-store.ts";
import { Transfers } from "./TransferQueue.tsx";

function downloadRow(overrides: Partial<TransferView>): TransferView {
  return {
    id: 1,
    session: 1,
    direction: "download",
    name: "report",
    source: "/srv/report",
    destination: "/home/me/out",
    hosts: ["web"],
    done: 50,
    total: 100,
    resumedFrom: 0,
    status: { kind: "completed" },
    note: null,
    stopping: false,
    resume: null,
    speed: null,
    secondsLeft: null,
    leftover: null,
    publicationPending: false,
    cleaning: false,
    revision: 0,
    ...overrides,
  };
}

function renderQueue(rows: TransferView[]) {
  const store = new FilesStore(fakeFiles(), "web", () => {});

  return render(
    <Transfers
      transfers={rows}
      queueRead="ready"
      store={store}
      expanded={true}
      toggle={() => {}}
      reveal={() => {}}
      hostNames={new Map([["web", "web$(uname)"]])}
    />,
  );
}

it("shows a mark past 4,000 characters in the route and its tooltip", async () => {
  const prefix = ("/" + "a".repeat(199)).repeat(20);
  const source = prefix + "/a\u0007b/report";
  const destination = prefix + "/a^Gb/report";
  const route = `web$(uname): ${prefix}/a^Gb/report → This computer: ${prefix}/a<U+005E>Gb/report`;
  const view = await renderQueue([downloadRow({ source, destination })]);
  const label = page.getByText(route, { exact: true });
  await expect.element(label).toBeVisible();
  await expect.element(label).toHaveAttribute("title", route);
  await view.unmount();
});

it("shows the recovery path after publication and offers retry only for the failed replacement", async () => {
  const backup = "/out/.tauminus-replace-123/original/report";
  const note = `Replacement reached /out/report. Saved original: ${backup}`;
  const view = await renderQueue([
    downloadRow({ note }),
    downloadRow({
      id: 2,
      name: "other",
      status: { kind: "failed", reason: "Original could not be restored" },
    }),
  ]);
  const [published, failed] = page
    .getByRole("region", { name: "Transfer queue" })
    .element()
    .querySelectorAll("li");
  expect(published?.textContent).toContain(`Completed. ${note}`);
  expect(published?.textContent).not.toContain("Retry");
  expect(failed?.textContent).toContain("Failed: Original could not be restored");
  expect(failed?.textContent).toContain("Retry");
  await view.unmount();
});

it("renders hostile file names and transfer routes as plain text without HTML injection", async () => {
  const hostileName = 'report<img src=x onerror="window.txXssProbe=1">$(id); rm -rf / \u202e.log';
  const hostilePath = '/srv/<script>window.txXssProbe=2</script>"`whoami`/$(touch pwn)/file';
  const view = await renderQueue([
    downloadRow({
      name: hostileName,
      source: hostilePath,
      status: { kind: "failed", reason: "<b>Permission denied</b> $(rm -rf /)" },
    }),
  ]);

  const section = page.getByRole("region", { name: "Transfer queue" }).element();
  expect(section.querySelectorAll("script, img, iframe, b")).toHaveLength(0);
  expect(section.querySelector("ul strong")?.textContent).toBe(
    hostileName.replace("\u202e", "<U+202E>"),
  );
  expect(section.querySelector(".transfer-route")?.textContent).toContain(hostilePath);
  expect(section.querySelector("ul .transfer-failed")?.textContent).toContain(
    "<b>Permission denied</b> $(rm -rf /)",
  );
  expect(Reflect.get(window, "txXssProbe")).toBeUndefined();
  await view.unmount();
});
