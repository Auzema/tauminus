// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { mockIPC } from "@tauri-apps/api/mocks";
import { expect, it, vi } from "vitest";
import { ForwardsStore, ruleKey } from "@/features/forwards/forwards-store.ts";
import { fakeForwards } from "./fake-forwards.ts";
import { tauriForwards } from "./forwards.ts";

it("delivers a pending tunnel status read only to listeners still subscribed", async () => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  try {
    const backend = fakeForwards((_host, rule) => rule);
    const port = await backend.start("db", "pg", async () => ({ kind: "cancel" }));
    const status = vi.fn<typeof backend.status>(() => backend.status());
    mockIPC((command) => {
      expect(command).toBe("forwards_status");
      return status();
    });

    const store = new ForwardsStore(tauriForwards, () => {});
    const released = vi.fn<() => void>();
    const unsubscribe = store.subscribe(released);
    const ports: (number | null | undefined)[] = [];
    const stop = store.subscribe(() => {
      ports.push(store.getSnapshot().running.get(ruleKey("db", "pg"))?.port);
    });

    await store.refresh();
    expect(released).toHaveBeenCalledOnce();
    expect(ports).toEqual([port]);

    await backend.stop("db", "pg");
    const rows = await backend.status();
    let deliver!: (value: typeof rows) => void;
    status.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          deliver = resolve;
        }),
    );
    const read = store.refresh();
    expect(status).toHaveBeenCalledTimes(2);
    unsubscribe();
    deliver(rows);
    await read;
    expect(released).toHaveBeenCalledOnce();
    expect(ports).toEqual([port, undefined]);
    stop();
  } finally {
    vi.unstubAllGlobals();
  }
});
