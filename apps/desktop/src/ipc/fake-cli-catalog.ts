// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Browser-only preview. No local command or outbound request.
import type { CliInfo, ModelCheck, ProviderCheck } from "./cli-catalog.ts";

const samples = new Map([
  ["agy", ["gemini-3-pro"]],
  ["codex", ["gpt-5-codex"]],
  ["opencode", ["openai/gpt-5", "anthropic/claude-sonnet-4", "openrouter/vendor/coder"]],
]);

export function previewCli(command: string): CliInfo {
  const models = samples.get(command);
  return {
    signedIn: command === "codex" ? "signedIn" : "unknown",
    account: command === "codex" ? "demo@example.com" : null,
    plan: null,
    balance: null,
    usage: null,
    models: models?.slice() ?? [],
    canCheck: !!models,
    note: models
      ? "Preview with sample models. No provider is connected."
      : "Preview only. No account details are available for this command.",
  };
}

export function previewCheck(command: string, model: string, inference: boolean): ModelCheck {
  const models = samples.get(command);
  if (inference || !models)
    return { status: "unknown", note: "Preview only. No request was sent." };
  return {
    status: models.includes(model) ? "available" : "unavailable",
    note: "Sample catalog only. No request was sent.",
  };
}

export function previewProvider(model?: string): ProviderCheck {
  return {
    status: "unknown",
    models: model === undefined ? ["demo-chat", "vendor/coder"] : [],
    note: "Preview only. No request was sent.",
  };
}
