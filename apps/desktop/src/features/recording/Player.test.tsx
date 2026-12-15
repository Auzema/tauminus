// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { fakeRecordings } from "@/ipc/fake-recordings.ts";
import { Player } from "./Player.tsx";
import { PlayerController } from "./player-controller.ts";
import { PlayerEngine } from "./engine.ts";

it("keeps failed note drafts and edits made during a successful retry", async () => {
  const client = fakeRecordings(() => false);
  client.seed("fixture", '{"version":2,"width":80,"height":24}\n[0,"o","ready"]\n');
  const [recording] = await client.list();
  const save = vi.spyOn(client, "saveBookmarks");
  save.mockRejectedValueOnce(new Error("a bookmark is too long"));
  const view = await render(
    <Player client={client} recording={recording!} onUnlock={() => {}} onBack={() => {}} />,
  );
  const note = view.getByRole("textbox", { name: "Note", exact: true });
  const add = view.getByRole("button", { name: "Add", exact: true });
  const tooLong = "x".repeat(4097);
  await note.fill(tooLong);
  await add.click();
  await expect.element(view.getByText("a bookmark is too long")).toBeVisible();
  await expect.element(note).toHaveValue(tooLong);
  let complete!: () => void;
  const release = new Promise<void>((resolve) => {
    complete = resolve;
  });
  save.mockImplementationOnce(async (id, marks) => {
    await release;
    expect(id).toBe(recording!.id);
    expect(marks[0]?.comment).toBe("short note");
  });
  await note.fill("short note");
  await add.click();
  await expect.element(add).toBeDisabled();
  await note.fill("next note");
  complete();
  await expect
    .element(view.getByRole("list", { name: "Bookmarks" }).getByText("short note", { exact: true }))
    .toBeVisible();
  await expect.element(note).toHaveValue("next note");
  await add.click();
  await expect.element(note).toHaveValue("");
  expect((await client.bookmarks(recording!.id)).map((mark) => mark.comment)).toEqual([
    "short note",
    "next note",
  ]);
});

it("seeks from recorded tool decisions without writing their labels to the terminal", async () => {
  const client = fakeRecordings(() => false);
  client.seed(
    "agent run",
    [
      '{"version":2,"width":40,"height":4}',
      '[0,"o","before"]',
      '[1,"m","tauminus:tool:Read"]',
      '[2,"m","tauminus:guard-approved"]',
      '[3,"o"," after"]',
      '[4,"m","tauminus:guard-denied"]',
      '[5,"o"," later"]',
    ].join("\n"),
  );
  const [recording] = await client.list();
  const view = await render(
    <Player client={client} recording={recording!} onUnlock={() => {}} onBack={() => {}} />,
  );
  const timeline = view.getByRole("list", { name: "Agent timeline" });
  await expect
    .element(timeline.getByRole("button", { name: "0:01 Tool call: Read" }))
    .toBeVisible();
  await expect.element(timeline.getByRole("button", { name: "0:02 Guard approved" })).toBeVisible();
  await timeline.getByRole("button", { name: "0:04 Guard denied" }).click();
  await expect.element(view.getByTestId("player-time")).toHaveTextContent("0:04 / 0:05");
  const rows = () =>
    view.getByTestId("player-screen").element().querySelector(".xterm-rows")?.textContent ?? "";
  await expect.poll(rows).toContain("after");
  expect(rows()).toContain("before");
  expect(rows()).not.toContain("later");
  expect(rows()).not.toContain("Guard denied");
});
it("closes a pending read without posting to its worker and loads a reopened recording", async () => {
  const client = fakeRecordings(() => false);
  const content = '{"version":2,"width":80,"height":24}\n[0,"o","reopened"]\n';
  client.seed("session", content);
  const [recording] = await client.list();
  let deliver!: () => void;
  vi.spyOn(client, "read").mockImplementationOnce(
    (_id, receive) =>
      new Promise((resolve) => {
        deliver = () => {
          receive(new TextEncoder().encode(content));
          resolve(true);
        };
      }),
  );
  const load = vi.spyOn(PlayerEngine.prototype, "load");
  const closed = new PlayerController(client, recording!);
  const reopened = new PlayerController(client, recording!);
  try {
    const pending = closed.load();
    closed.dispose();
    deliver();
    await reopened.load();
    expect(reopened.getState().status.kind).toBe("ready");
    expect(load).toHaveBeenCalledTimes(1);
    await pending;
  } finally {
    reopened.dispose();
    load.mockRestore();
  }
});

it("counts one line of output as one line, not one lines", async () => {
  const client = fakeRecordings(() => false);
  client.seed("one line", '{"version":2,"width":80,"height":24}\n[0,"o","ready"]\n');
  const [recording] = await client.list();
  const view = await render(
    <Player client={client} recording={recording!} onUnlock={() => {}} onBack={() => {}} />,
  );
  const status = () => view.getByRole("status").query()?.textContent;
  await expect.poll(status).toBe("1 line");
  await view.getByLabelText("Search log").fill("ready");
  await expect.poll(status).toBe("1 of 1 line");
});
