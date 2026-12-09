// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { randomBytes } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it, vi } from "vitest";

it("declines an undone OpenCode turn after the draft is cleared and accepts it after Redo", async ({
  onTestFinished,
}) => {
  const directory = mkdtempSync(join(tmpdir(), "tauminus-opencode-"));
  let dispose: (() => void) | undefined;
  onTestFinished(() => {
    dispose?.();
    rmSync(directory, { recursive: true, force: true });
  });
  const pluginFile = join(directory, "route.mjs");
  copyFileSync(
    new URL("../../../src-tauri/src/agents/chat/opencode-route.mjs", import.meta.url),
    pluginFile,
  );
  const sessionID = "ses_fixture";
  const session = {
    id: sessionID,
    directory,
    revert: undefined as { messageID: string } | undefined,
  };
  const editor = { plainText: "" };
  const messages = [1, 2].flatMap((n) => [
    { role: "user", sessionID, id: `msg_user${n}` },
    {
      role: "assistant",
      sessionID,
      id: `msg_reply${n}`,
      parentID: `msg_user${n}`,
      finish: "stop",
      time: { completed: n },
    },
  ]);
  let inspected: () => void;
  const api = {
    lifecycle: {
      onDispose: (close: () => void) => {
        dispose = close;
      },
    },
    route: { current: { name: "session", params: { sessionID } } },
    renderer: { currentFocusedEditor: editor },
    ui: { dialog: { open: false } },
    state: {
      part: (messageID: string) => [{ type: "text", sessionID, messageID, text: messageID }],
      session: {
        get: () => {
          inspected();
          return session;
        },
        messages: () => messages,
        status: () => ({ type: "idle" }),
        permission: () => [],
        question: () => [],
      },
    },
  };
  const { default: plugin } = await vi.importActual<{
    default: { tui(input: typeof api): void };
  }>(pluginFile);
  plugin.tui(api);
  async function request(kind: "peek" | "hold" | "restore"): Promise<unknown> {
    const id = randomBytes(16).toString("hex");
    const ask = join(directory, `${kind}-${id}`);
    const reply = join(directory, `reply-${id}`);
    const observed = new Promise<void>((resolve) => {
      inspected = resolve;
    });
    writeFileSync(
      join(directory, "pending"),
      kind === "restore" ? JSON.stringify("msg_reply2") : "",
    );
    renameSync(join(directory, "pending"), ask);
    // The watcher handles a request synchronously, including writing any receipt.
    await observed;
    rmSync(ask);
    return existsSync(reply) ? JSON.parse(readFileSync(reply, "utf8")) : undefined;
  }

  const original = await request("peek");
  expect(original).toMatchObject({
    session: sessionID,
    user: "msg_user2",
    assistant: "msg_reply2",
  });
  // Undo restores the user's text and leaves all four messages in the public message list.
  session.revert = { messageID: "msg_user2" };
  editor.plainText = "msg_user2";
  expect(await request("peek")).toBeUndefined();
  editor.plainText = "";
  expect(await request("peek")).toBeUndefined();
  expect(await request("hold")).toBeUndefined();
  expect(await request("restore")).toBeUndefined();
  session.revert = undefined;
  expect(await request("peek")).toMatchObject({ user: "msg_user2", assistant: "msg_reply2" });
});
