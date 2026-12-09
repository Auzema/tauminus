// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";
import {
  commands,
  type AgentKeyView,
  type ChatEvent as AgentChatEvent,
  type ChatOpened,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { AgentChatEvent };

export interface ChatReceiver {
  key: AgentKeyView;
  generation: string;
}

export interface AgentChatClient {
  state(
    key: AgentKeyView,
  ): Promise<{ available: boolean; reason: string | null; retryable?: boolean }>;
  open(key: AgentKeyView, receive: (event: AgentChatEvent) => void): Promise<ChatOpened>;
  send(receiver: ChatReceiver, text: string): Promise<void>;
  close(receiver: ChatReceiver): Promise<void>;
}

async function unwrap<T>(
  call: Promise<
    | { status: "ok"; data: T }
    | { status: "error"; error: ConstructorParameters<typeof SessionCommandError>[0] }
  >,
): Promise<T> {
  const reply = await call;
  if (reply.status === "error") throw new SessionCommandError(reply.error);
  return reply.data;
}

export const tauriAgentChat: AgentChatClient = {
  state: (key) => unwrap(commands.agentChatState(key)),
  open(key, receive) {
    const channel = new Channel<AgentChatEvent>();
    channel.onmessage = receive;
    return unwrap(commands.agentChatOpen(key, channel));
  },
  async send({ key, generation }, text) {
    await unwrap(commands.agentChatSend(key, generation, text));
  },
  async close({ key, generation }) {
    await unwrap(commands.agentChatClose(key, generation));
  },
};
