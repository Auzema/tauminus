// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { fakeRecordings } from "@/ipc/fake-recordings.ts";
import { Player } from "./Player.tsx";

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
