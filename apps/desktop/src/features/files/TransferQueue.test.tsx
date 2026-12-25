// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import type { TransferView } from "@/ipc/index.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { FilesStore } from "./files-store.ts";
import { Transfers } from "./TransferQueue.tsx";
import { SftpPage } from "./SftpPage.tsx";
import { sharedQueue } from "./shared-queue.ts";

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

function renderQueue(rows: TransferView[], reveal: (row: TransferView) => void = () => {}) {
  const store = new FilesStore(fakeFiles(), "web", () => {});

  return render(
    <Transfers
      transfers={rows}
      queueRead="ready"
      store={store}
      expanded={true}
      toggle={() => {}}
      reveal={reveal}
      hostNames={new Map([["web", "web$(uname)"]])}
    />,
  );
}

it("reveals the selected transfer when routes differ past 4,000 characters", async () => {
  const prefix = ("/" + "a".repeat(199)).repeat(20);
  const source = prefix + "/a\u0007b/report";
  const destination = prefix + "/a^Gb/report";
  const route = `web$(uname): ${prefix}/a^Gb/report → This computer: ${prefix}/a<U+005E>Gb/report`;
  const selected = downloadRow({ id: 2, source, destination });
  const revealed: TransferView[] = [];
  const view = await renderQueue(
    [downloadRow({ source: destination, destination: source }), selected],
    (row) => revealed.push(row),
  );
  const label = page.getByText(route, { exact: true });
  await expect.element(label).toBeVisible();
  await expect.element(label).toHaveAttribute("title", route);
  await expect
    .element(page.getByRole("progressbar", { name: "report progress, " + route, exact: true }))
    .toBeVisible();
  await page
    .getByRole("button", { name: "Reveal report in destination, " + route, exact: true })
    .click();
  expect(revealed).toEqual([selected]);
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
  expect(published?.querySelector('[aria-label^="Retry"]')).toBeNull();
  expect(failed?.textContent).toContain("Failed: Original could not be restored");
  expect(failed?.querySelector('[aria-label^="Retry"]')).not.toBeNull();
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

it("escapes control and bidi marks in transfer status and bounds oversized routes and reasons", async () => {
  const prefix = ("/" + "a".repeat(199)).repeat(40);
  const longSource = prefix + "/\u0007\u202e" + "b".repeat(300);
  const shownSource = `${prefix}/^G<U+202E>${"b".repeat(189)}… 111 more characters`;
  const longReason = "<b>\u0007\u202ereason</b>" + "r".repeat(4050);
  const view = await renderQueue([
    downloadRow({
      id: 1,
      source: longSource,
      status: { kind: "failed", reason: longReason },
    }),
    downloadRow({
      id: 2,
      name: "other",
      note: "<img src=x>\u0007\u202eok",
      leftover: "left\u200eover",
    }),
  ]);

  const section = page.getByRole("region", { name: "Transfer queue" }).element();
  expect(section.querySelectorAll("b, img, script")).toHaveLength(0);
  const rows = section.querySelectorAll("ul li");
  const routeEl = rows[0]?.querySelector(".transfer-route");
  const expectedRoute = `web$(uname): ${shownSource} → This computer: /home/me/out`;
  expect(routeEl?.textContent).toBe(expectedRoute);
  expect(routeEl?.getAttribute("title")).toBe(expectedRoute);
  expect(rows[0]?.querySelector(".transfer-failed")?.textContent).toBe(
    `Failed: <b>^G<U+202E>reason</b>${"r".repeat(3977)}… 73 more characters`,
  );
  expect(rows[1]?.textContent).toContain("Completed. <img src=x>^G<U+202E>ok. left<U+200E>over");
  await view.unmount();
});

it("renders only the row whose progress changed", async () => {
  const client = fakeFiles();
  // Count Reveal checks on the retained row. The store gets a fresh pending snapshot.
  const renders = vi.fn<() => boolean>(() => true);
  const unchanged = {
    ...downloadRow({}),
    get publicationPending() {
      return renders();
    },
  };
  const active = downloadRow({ id: 2, name: "log", status: { kind: "queued" } });
  const rows = [unchanged, active];
  vi.spyOn(client, "transfers").mockResolvedValue(rows);
  const view = await render(
    <SftpPage
      client={client}
      shell={{ hostActions: { unlockVaultThen: () => {} } }}
      target="web"
      hosts={[]}
      links={new Map()}
      compact={false}
      initialQueueOpen
    />,
  );
  await expect.element(view.getByText("report", { exact: true })).toBeVisible();
  expect(renders).toHaveBeenCalled();
  renders.mockClear();
  rows[0] = downloadRow({ publicationPending: true });
  rows[1] = { ...active, status: { kind: "transferring" }, done: 75 };
  await sharedQueue(client, () => {}).refreshQueue();
  await expect
    .element(view.getByRole("progressbar", { name: "log progress" }))
    .toHaveAttribute("value", "75");
  expect(renders).not.toHaveBeenCalled();
});
