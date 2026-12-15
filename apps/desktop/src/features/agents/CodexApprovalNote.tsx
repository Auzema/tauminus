// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ConversationSpec } from "@/ipc/workspaces.ts";

/** The inventory identifies the CLI. Launch policy stays with the native planner. */
export function CodexApprovalNote({
  conversation,
  refused = false,
}: {
  conversation?: ConversationSpec | undefined;
  refused?: boolean;
}) {
  // Older references may contain arbitrary text. Only display a recognizable thread ID.
  const thread =
    conversation?.cli === "codex" &&
    conversation.hostId === null &&
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu.test(conversation.id)
      ? conversation.id
      : undefined;
  return (
    <span className="block [overflow-wrap:anywhere]">
      {refused
        ? "Tauminus could not verify supervised approvals for this Codex build on Windows."
        : "Some Codex builds cannot start in supervised mode on Windows."}{" "}
      After installing a supported build, refresh the CLI list with{" "}
      {"Settings > Agents & sessions > Agent CLIs > Rescan"}.
      {thread && (
        <span className="block">
          Thread <code className="select-text">{thread}</code>
        </span>
      )}
    </span>
  );
}
