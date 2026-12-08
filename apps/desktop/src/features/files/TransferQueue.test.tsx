// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import type { TransferView } from "@/ipc/index.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { FilesStore } from "./files-store.ts";
import { Transfers } from "./TransferQueue.tsx";

it("renders hostile file names and transfer routes as plain text without HTML injection", async () => {
  const hostileName = 'report<img src=x onerror="window.txXssProbe=1">$(id); rm -rf / \u202e.log';
  const hostilePath = '/srv/<script>window.txXssProbe=2</script>"`whoami`/$(touch pwn)/file';
  const row: TransferView = {
    id: 1,
    session: 1,
    direction: "download",
    name: hostileName,
    source: hostilePath,
    destination: "/home/me/out",
    hosts: ["web"],
    done: 50,
    total: 100,
    resumedFrom: 0,
    status: { kind: "failed", reason: "<b>Permission denied</b> $(rm -rf /)" },
    note: null,
    stopping: false,
    resume: null,
    speed: null,
    secondsLeft: null,
    leftover: null,
    publicationPending: false,
    cleaning: false,
    revision: 0,
  };
  const store = new FilesStore(fakeFiles(), "web", () => {});

  const view = await render(
    <Transfers
      transfers={[row]}
      queueRead="ready"
      store={store}
      expanded={true}
      toggle={() => {}}
      reveal={() => {}}
      hostNames={new Map([["web", "web$(uname)"]])}
    />,
  );

  const section = page.getByRole("region", { name: "Transfer queue" }).element();
  expect(section.querySelectorAll("script, img, iframe, b")).toHaveLength(0);
  expect(section.querySelector("ul strong")?.textContent).toBe(hostileName);
  expect(section.querySelector(".transfer-route")?.textContent).toContain(hostilePath);
  expect(section.querySelector("ul .transfer-failed")?.textContent).toContain(
    "<b>Permission denied</b> $(rm -rf /)",
  );
  expect(Reflect.get(window, "txXssProbe")).toBeUndefined();
  await view.unmount();
});
