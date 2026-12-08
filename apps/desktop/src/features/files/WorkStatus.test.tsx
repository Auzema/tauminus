// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import type { Workbench } from "@/app/workbench.ts";
import { ForwardsStore } from "@/features/forwards/forwards-store.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { WorkStatus } from "./WorkStatus.tsx";

it("opens failed work and all running tunnels from their status bar buttons", async () => {
  const files = fakeFiles({
    failAlways: ["notes.txt"],
    tickMs: 15,
    failureReason: "Permission denied",
  });
  const session = await files.open("east", async () => ({ kind: "trustHostKey", remember: false }));
  await files.upload(session.id, "/home/me/notes.txt", "/home/ops", false);
  const forwards = new ForwardsStore(
    fakeForwards(() => "api"),
    () => {},
  );
  await forwards.start("east", "api");
  await forwards.start("west", "api");
  const openHostTools = vi.fn<Workbench["hostActions"]["openHostTools"]>(),
    openTransferQueue = vi.fn<Workbench["hostActions"]["openTransferQueue"]>();
  const page = await render(
    <WorkStatus
      shell={{
        files,
        forwards,
        hostActions: { openHostTools, openTransferQueue, unlockVaultThen: () => {} },
      }}
    />,
  );
  await page.getByRole("button", { name: "1 failed transfer" }).click();
  expect(openTransferQueue).toHaveBeenCalledOnce();
  await page.getByRole("button", { name: "2 tunnels" }).click();
  expect(openHostTools).toHaveBeenCalledWith(null, false, "Tunnels");
  await page.unmount();
  await files.close(session.id);
});

it("shows unreadable tunnel status until a newer read succeeds", async () => {
  const client = fakeForwards(() => "api");
  const forwards = new ForwardsStore(client, () => {});
  await forwards.start("east", "api");
  const active = await client.status();
  const status = vi.spyOn(client, "status").mockResolvedValue(active);
  const openHostTools = vi.fn<Workbench["hostActions"]["openHostTools"]>();
  const page = await render(
    <WorkStatus
      shell={{
        files: undefined,
        forwards,
        hostActions: { openHostTools, openTransferQueue: () => {}, unlockVaultThen: () => {} },
      }}
    />,
  );
  const count = page.getByRole("button", { name: "1 tunnel" });
  const unavailable = page.getByRole("button", { name: "Tunnel status unavailable" });
  await expect.element(count).toBeVisible();

  let completeOld!: (rows: typeof active) => void;
  status.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        completeOld = resolve;
      }),
  );
  const delayedSuccess = forwards.refresh();
  status.mockRejectedValue(new Error("Forwarding service unavailable"));
  await forwards.refresh();
  completeOld(active);
  await delayedSuccess;
  await expect.element(unavailable).toBeVisible();
  await expect.element(count).not.toBeInTheDocument();
  await unavailable.click();
  expect(openHostTools).toHaveBeenCalledWith(null, false, "Tunnels");

  let rejectOld!: (error: Error) => void;
  status.mockImplementationOnce(
    () =>
      new Promise((_, reject) => {
        rejectOld = reject;
      }),
  );
  const delayedFailure = forwards.refresh();
  status.mockResolvedValue([]);
  await forwards.refresh();
  rejectOld(new Error("Late status failure"));
  await delayedFailure;
  await expect.element(unavailable).not.toBeInTheDocument();
  await expect.element(count).not.toBeInTheDocument();
  await page.unmount();
});
