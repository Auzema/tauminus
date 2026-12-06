// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { render } from "vitest-browser-react";

// The layout that bounds the list comes from the app's styles.
import "@/app/styles.css";
import { fakeFiles } from "@/ipc/fake-files.ts";
import type { FilesClient } from "@/ipc/index.ts";

import { FilesStore } from "./files-store.ts";
import { FilesView, sizeText } from "./FilesView.tsx";

const MANY = 5000;

/** A server folder of `MANY` files. */
function bigFolder(): FilesClient {
  const inner = fakeFiles();
  return {
    ...inner,
    list: (_id, path) =>
      Promise.resolve({
        path,
        parent: "/",
        entries: Array.from({ length: MANY }, (_, i) => ({
          name: `file-${String(i).padStart(5, "0")}`,
          kind: "file" as const,
          size: i,
          modified: 0,
          mode: 0o644,
        })),
      }),
  };
}

describe("FilesView", () => {
  it("draws a screenful of a big folder and the rest as it scrolls", async () => {
    const client = bigFolder();
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    const screen = await render(
      <div style={{ height: 600 }}>
        <FilesView store={store} client={client} hostLabel="db" onClose={() => {}} />
      </div>,
    );
    const list = screen.getByRole("list", { name: "db entries" });
    await expect.element(list).toBeInTheDocument();
    const drawn = list.element().querySelectorAll("li").length;
    expect(drawn).toBeGreaterThan(10);
    expect(drawn).toBeLessThan(100);
    const scroller = list.element().parentElement;
    if (!scroller) throw new Error("no scroller");
    scroller.scrollTop = scroller.scrollHeight;
    scroller.dispatchEvent(new Event("scroll"));
    const lastName = `file-${String(MANY - 1).padStart(5, "0")}`;
    await expect
      .poll(() =>
        [...list.element().querySelectorAll("li")].some((li) => li.textContent?.includes(lastName)),
      )
      .toBe(true);
    expect(list.element().querySelectorAll("li").length).toBeLessThan(100);
  });
});

describe("FilesView rows", () => {
  it("Enter on a row downloads that row, not the earlier selection", async () => {
    const inner = bigFolder();
    const asked: string[] = [];
    const client: FilesClient = {
      ...inner,
      download: (id, remote, into, overwrite) => {
        asked.push(remote);
        return inner.download(id, remote, into, overwrite);
      },
    };
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    store.select("remote", "file-00000");
    const screen = await render(
      <div style={{ height: 600 }}>
        <FilesView store={store} client={client} hostLabel="db" onClose={() => {}} />
      </div>,
    );
    const row = screen.getByRole("button", { name: /file-00003/ });
    await expect.element(row).toBeInTheDocument();
    row.element().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await expect.poll(() => asked).toEqual(["/home/ops/file-00003"]);
  });

  it("a new folder opens at its top", async () => {
    const client = bigFolder();
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    const screen = await render(
      <div style={{ height: 600 }}>
        <FilesView store={store} client={client} hostLabel="db" onClose={() => {}} />
      </div>,
    );
    const list = screen.getByRole("list", { name: "db entries" });
    await expect.element(list).toBeInTheDocument();
    const scroller = list.element().parentElement;
    if (!scroller) throw new Error("no scroller");
    scroller.scrollTop = 40_000;
    scroller.dispatchEvent(new Event("scroll"));
    await store.goRemote("/other");
    await expect.poll(() => list.element().parentElement?.scrollTop).toBe(0);
    await expect
      .poll(() => list.element().querySelector("li")?.textContent?.includes("file-00000"))
      .toBe(true);
  });
});

describe("FilesView transfer queue", () => {
  it("shows state, pause, resume and clear history", async () => {
    const client = fakeFiles({ steps: 50, tickMs: 50 });
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    store.select("remote", "app.log");
    await store.download();
    const screen = await render(
      <div style={{ height: 600 }}>
        <FilesView store={store} client={client} hostLabel="db" onClose={() => {}} />
      </div>,
    );
    const rows = screen.getByRole("list", { name: "Transfers" });
    await expect.element(rows).toBeInTheDocument();
    await screen.getByRole("button", { name: "Pause app.log" }).click();
    await expect.poll(() => rows.element().textContent).toContain("Paused, resumes from");
    await screen.getByRole("button", { name: "Resume app.log" }).click();
    await expect.poll(() => rows.element().textContent).toContain("%");
    await screen.getByRole("button", { name: "Cancel app.log" }).click();
    await expect.poll(() => rows.element().textContent).toContain("Cancelled");
    await screen.getByRole("button", { name: "Clear history" }).click();
    await expect.element(screen.getByRole("list", { name: "Transfers" })).not.toBeInTheDocument();
  });
});

describe("FilesView idle rows", () => {
  it("cancelling a paused row, with nothing else running, shows Cancelled", async () => {
    const client = fakeFiles({ steps: 50, tickMs: 50 });
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    store.select("remote", "app.log");
    await store.download();
    const screen = await render(
      <div style={{ height: 600 }}>
        <FilesView store={store} client={client} hostLabel="db" onClose={() => {}} />
      </div>,
    );
    const rows = screen.getByRole("list", { name: "Transfers" });
    await screen.getByRole("button", { name: "Pause app.log" }).click();
    await expect.poll(() => rows.element().textContent).toContain("Paused");
    await screen.getByRole("button", { name: "Cancel app.log" }).click();
    await expect.poll(() => rows.element().textContent).toContain("Cancelled");
    await expect.poll(() => rows.element().textContent).not.toContain("Resume");
  });
});

describe("FilesView cleanup warning", () => {
  it("shows the warning on a cancelled row once its cleanup ends, with nothing else running", async () => {
    const left = "The part file was left on this computer";
    const client = fakeFiles({ steps: 50, tickMs: 50, leftoverOnCancel: left });
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    store.select("remote", "app.log");
    await store.download();
    const screen = await render(
      <div style={{ height: 600 }}>
        <FilesView store={store} client={client} hostLabel="db" onClose={() => {}} />
      </div>,
    );
    const rows = screen.getByRole("list", { name: "Transfers" });
    // Cancelling before the first byte leaves no part file to clean up.
    await expect.poll(async () => (await client.transfers())[0]?.done ?? 0).toBeGreaterThan(0);
    await screen.getByRole("button", { name: "Pause app.log" }).click();
    await expect.poll(() => rows.element().textContent).toContain("Paused");
    await screen.getByRole("button", { name: "Cancel app.log" }).click();
    await expect.poll(() => rows.element().textContent).toContain("Cancelled");
    // The warning arrives after the cancel answered, by a later read.
    await expect.poll(() => rows.element().textContent, { timeout: 6000 }).toContain(left);
  });
});

describe("sizeText", () => {
  it("writes sizes as file managers do", () => {
    expect(sizeText(999)).toBe("999 B");
    expect(sizeText(1500)).toBe("1.5 kB");
    expect(sizeText(25_000_000)).toBe("25 MB");
  });
});
