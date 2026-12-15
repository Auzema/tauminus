// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { CommandError, ErrorCode } from "./bindings.ts";

const ERROR_CODES: ReadonlySet<string> = new Set<ErrorCode>([
  "invalid_argument",
  "not_found",
  "not_a_repository",
  "limit_reached",
  "launch_failed",
  "unsupported_codex_approval",
  "connect_failed",
  "host_key_changed",
  "host_key_revoked",
  "auth_failed",
  "secret_unavailable",
  "cancelled",
  "protocol_error",
  "store_failed",
  "vault_locked",
  "wrong_password",
  "unavailable",
  "unsupported",
  "not_allowed",
  "needs_review",
  "busy",
  "port_in_use",
  "bind_denied",
  "server_refused",
  "needs_confirmation",
  "unsupported_platform",
  "already_exists",
  "cannot_replace",
  "timed_out",
  "unconfirmed",
  "stale",
  "internal",
  "host_offline",
]);

function isErrorCode(value: string): value is ErrorCode {
  return ERROR_CODES.has(value);
}

export function isCommandError(error: unknown): error is CommandError {
  if (typeof error !== "object" || error === null) return false;
  const code: unknown = Reflect.get(error, "code");
  const message: unknown = Reflect.get(error, "message");
  return typeof code === "string" && isErrorCode(code) && typeof message === "string";
}
