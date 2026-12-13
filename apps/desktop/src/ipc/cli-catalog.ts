// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands } from "./bindings.ts";
import { hasNativeWindow } from "./lifecycle.ts";
import { SessionCommandError } from "./sessions.ts";

/** Only display-safe facts returned by the installed CLI. No raw tool output. */
export interface CliInfo {
  signedIn: "signedIn" | "signedOut" | "unknown";
  account: string | null;
  plan: string | null;
  usage: string | null;
  balance: string | null;
  models: string[];
  note: string;
  canCheck: boolean;
}

export interface ModelCheck {
  status: "available" | "unavailable" | "limited" | "unknown";
  note: string;
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isInfo(v: unknown): v is CliInfo {
  return (
    record(v) &&
    (v["signedIn"] === "signedIn" ||
      v["signedIn"] === "signedOut" ||
      v["signedIn"] === "unknown") &&
    [v["account"], v["plan"], v["usage"], v["balance"]].every(
      (value) => value === null || typeof value === "string",
    ) &&
    Array.isArray(v["models"]) &&
    v["models"].every((m: unknown) => typeof m === "string") &&
    typeof v["note"] === "string" &&
    typeof v["canCheck"] === "boolean"
  );
}

function isCheck(v: unknown): v is ModelCheck {
  return (
    record(v) &&
    typeof v["note"] === "string" &&
    (v["status"] === "available" ||
      v["status"] === "unavailable" ||
      v["status"] === "limited" ||
      v["status"] === "unknown")
  );
}

async function call<T>(
  command: (request: string) => ReturnType<typeof commands.cliInspect>,
  request: object,
  valid: (v: unknown) => v is T,
): Promise<T> {
  const response = await command(JSON.stringify(request));
  if (response.status === "error") throw new SessionCommandError(response.error);
  const result: unknown = JSON.parse(response.data);
  if (valid(result)) return result;
  throw new Error("The CLI did not return a complete result. Scan this host again.");
}

/** Explicit action only. May ask the installed CLI for its catalog and local usage. */
export async function inspectCli(hostId: string | null, command: string): Promise<CliInfo> {
  if (!hasNativeWindow()) {
    const { previewCli } = await import("./fake-cli-catalog.ts");
    return previewCli(command);
  }
  return call(commands.cliInspect, { hostId, command }, isInfo);
}

/** A catalog check never submits a prompt. Only a separate, explicit action opts into inference. */
export async function checkCliModel(
  hostId: string | null,
  command: string,
  model: string,
  inference = false,
): Promise<ModelCheck> {
  if (!hasNativeWindow()) {
    const { previewCheck } = await import("./fake-cli-catalog.ts");
    return previewCheck(command, model, inference);
  }
  return call(commands.cliCheckModel, { hostId, command, model, inference }, isCheck);
}
