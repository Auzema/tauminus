// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ErrorCode } from "@/ipc/index.ts";

interface ConnectFailureProps {
  target: string;
  code: ErrorCode | undefined;
  message: string;
  onRetry: () => void;
  docked?: boolean;
  /** Starts a new session in place of one that is gone; an explicit choice. */
  onNewSession?: () => void;
  /** Opens the vault, then retries; for a host whose identity is in it. */
  onUnlockVault?: (retry: () => void) => void;
  /** Shows what another device changed, then retries once it is accepted. */
  onReview?: (retry: () => void) => void;
  /** Reads the host's sessions again, to see what an unconfirmed request did. */
  onRescan?: () => void;
  /**
   * The session is a Herdr one: its check ran the Herdr command, which starts
   * a stopped core, and a new session in its place is a tmux one.
   */
  herdr?: boolean;
}

/** Why an SSH connect failed, and what to do next. */
export function ConnectFailure({
  target,
  code,
  message,
  onRetry,
  docked = false,
  onNewSession,
  onUnlockVault,
  onReview,
  onRescan,
  herdr = false,
}: ConnectFailureProps) {
  const danger = code === "host_key_changed" || code === "host_key_revoked";
  // A session that is gone cannot be attached by trying again.
  const gone = code === "session_changed" || code === "session_gone";
  // A request was sent and its result is not known: it is never sent again by
  // trying, and a rescan of the host's sessions decides.
  const unconfirmed = code === "unconfirmed";
  return (
    <div
      className={
        docked
          ? "border-t border-line bg-background p-2"
          : "absolute inset-0 flex items-center justify-center bg-background p-4"
      }
    >
      <div
        role="alert"
        className={`w-[min(560px,100%)] rounded-lg border p-4 text-sm ${
          danger ? "border-red-500/60 bg-red-500/10" : "border-current/15"
        }`}
      >
        <h2 className="mb-2 font-semibold">{heading(code, target)}</h2>
        <p className="mb-2 opacity-80">{(herdr && herdrAdvice(code)) || advice(code)}</p>
        <p className="mb-4 font-mono text-xs break-words opacity-70">{message}</p>
        {code === "vault_locked" && onUnlockVault && (
          <button
            type="button"
            onClick={() => onUnlockVault(onRetry)}
            className="btn btn-primary mr-2"
          >
            Unlock the vault
          </button>
        )}
        {code === "needs_review" && onReview && (
          <button type="button" onClick={() => onReview(onRetry)} className="btn btn-primary mr-2">
            Review the change
          </button>
        )}
        {unconfirmed && onRescan && (
          <button type="button" onClick={onRescan} className="btn btn-primary">
            Rescan sessions
          </button>
        )}
        {!danger && !gone && !unconfirmed && (
          <button type="button" onClick={onRetry} className="btn">
            {code === "check_failed" ? "Retry" : "Try again"}
          </button>
        )}
        {gone && onNewSession && (
          <button type="button" onClick={onNewSession} className="btn btn-primary">
            {herdr ? "New tmux session" : "New session"}
          </button>
        )}
      </div>
    </div>
  );
}

function heading(code: ErrorCode | undefined, target: string): string {
  switch (code) {
    case "host_key_changed":
      return `Warning: the host key for ${target} has changed`;
    case "host_key_revoked":
      return `The host key for ${target} is revoked`;
    case "auth_failed":
      return `Could not sign in to ${target}`;
    case "secret_unavailable":
      return `Could not read the secret to sign in to ${target}`;
    case "cancelled":
      return `Connection to ${target} cancelled`;
    case "connect_failed":
      return `Could not reach ${target}`;
    case "vault_locked":
      return `Unlock the vault to sign in to ${target}`;
    case "needs_review":
      return `Another device changed ${target}`;
    case "session_changed":
      return `This session is gone from ${target}`;
    case "session_gone":
      return `This session has ended on ${target}`;
    case "check_failed":
      return `Cannot check the sessions on ${target}`;
    case "unconfirmed":
      return `Not confirmed on ${target}`;
    default:
      return `Could not connect to ${target}`;
  }
}

/**
 * What a failed Herdr attach says in place of `advice`: its check ran the
 * Herdr command, which may have started a stopped core (ADR 0044), and a new
 * session is a tmux one. None for the failures of the connection itself.
 */
function herdrAdvice(code: ErrorCode | undefined): string | undefined {
  const started =
    "The Herdr command starts a stopped Herdr core, so the check may have started one.";
  switch (code) {
    case "check_failed":
      return `The tab stays here with what it showed. Nothing was attached. ${started} Retry runs it again.`;
    case "session_changed":
    case "session_gone":
      return `The tab stays here. Nothing was attached. ${started} A new tmux session is yours to start.`;
    default:
      return undefined;
  }
}

function advice(code: ErrorCode | undefined): string {
  switch (code) {
    case "host_key_changed":
      return (
        "Someone may be intercepting this connection, or the host was reinstalled. Tauminus will not " +
        "connect. Confirm the new fingerprint with the host's administrator, then remove the old " +
        "entry from the known_hosts file named below."
      );
    case "host_key_revoked":
      return "The key this host presented is marked @revoked in known_hosts. Tauminus will not connect.";
    case "auth_failed":
      return "Check the user name, and that your key is loaded in ssh-agent or listed for this host.";
    case "secret_unavailable":
      return "The identity reads it from a password manager, which did not give it, so that secret was not sent. Sign in to the manager as below, then try again.";
    case "cancelled":
      return "Nothing was sent to the server.";
    case "connect_failed":
      return "Check the host name and port, your network, and any proxy or jump host.";
    case "vault_locked":
      return "This host signs in with an identity kept in the vault.";
    case "needs_review":
      return "Sync brought a change to how this host connects. Nothing was sent; check what it runs and accept it first.";
    case "session_changed":
      return "The tab stays here. Nothing was attached and nothing was created. A new session is yours to start.";
    case "session_gone":
      return "The tab stays here. Nothing was created. A new session is yours to start.";
    case "check_failed":
      return "The tab stays here with what it showed. Nothing was attached or created; try the check again.";
    case "unconfirmed":
      return "The request was sent, and the link ended before the host answered, so it may have run. Nothing is sent again. Rescan the sessions to see what the host has.";
    default:
      return "The server or a proxy ended the connection unexpectedly.";
  }
}
