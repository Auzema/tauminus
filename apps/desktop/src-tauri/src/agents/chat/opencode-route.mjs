// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import fs from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL(".", import.meta.url));
const sleep = new Int32Array(new SharedArrayBuffer(4));

function textHash(api, message) {
  const hash = createHash("sha256");
  // Match the native chat input bound for a complete batch of reviewed notes.
  const limit = message.role === "user" ? 2_463_598 : 64 * 1024;
  let size = 0;
  for (const part of api.state.part(message.id)) {
    if (part.type !== "text") continue;
    if (part.messageID !== message.id || part.sessionID !== message.sessionID) return;
    size += Buffer.byteLength(part.text);
    if (size > limit) return;
    hash.update(part.text);
  }
  if (size) return hash.digest("hex");
}

export default {
  id: "tauminus-conversation",
  tui(api) {
    const watcher = fs.watch(root, (_, name) => {
      const request = /^(peek|hold|restore)-([a-f0-9]{32})$/.exec(name ?? "");
      if (!request || !fs.existsSync(join(root, name))) return;
      let fd;
      try {
        const route = api.route.current;
        if (route?.name !== "session") return;
        const session = route.params.sessionID;
        const info = api.state.session.get(session);
        // Undo hides messages that both the plugin list and ACP replay still contain.
        if (!info || info.id !== session || info.revert) return;
        const messages = api.state.session.messages(session);
        const restore = request[1] === "restore";
        if (!restore && (api.ui.dialog.open || api.renderer.currentFocusedEditor?.plainText !== "")) return;
        const target = restore && fs.readFileSync(join(root, name), "utf8");
        const expected = restore && JSON.parse(target);
        const last = restore ? messages.findLast((m) => m.role === "assistant" && m.finish === "stop" && !m.error && m.id === expected) : messages.at(-1);
        const user = messages.findLast((m) => m.role === "user" && (!restore || m.id === last?.parentID));
        const status = api.state.session.status(session);
        if ((!restore && ((status && status.type !== "idle") ||
            api.state.session.permission(session)?.length || api.state.session.question(session)?.length)) ||
            last?.role !== "assistant" || last.sessionID !== session || !last.time?.completed ||
            last.error || last.finish !== "stop" || !user || user.sessionID !== session ||
            last.parentID !== user.id) return;
        const user_hash = textHash(api, user);
        const assistant_hash = textHash(api, last);
        if (!user_hash || !assistant_hash) return;
        fd = fs.openSync(join(root, "reply-" + request[2]), "wx+", 0o600);
        fs.writeFileSync(fd, JSON.stringify({
          pid: process.pid, fd, session, user: user.id, assistant: last.id, user_hash, assistant_hash, directory: info.directory,
        }));
        if (request[1] !== "peek") {
          // The route cannot change before the native verifier stops this process or releases the file.
          const until = performance.now() + 1500;
          while (performance.now() < until && fs.existsSync(join(root, name))) {
            Atomics.wait(sleep, 0, 0, 10);
          }
        }
      } catch {
        // Unsupported plugin APIs and a retired request leave the terminal usable.
      } finally {
        if (fd !== undefined) fs.closeSync(fd);
      }
    });
    api.lifecycle.onDispose(() => watcher.close());
  },
};
