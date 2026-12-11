// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field } from "@/design/Field.tsx";
import { Select, type SelectOption } from "@/design/Select.tsx";
import { InfoTip } from "@/features/settings-dialog/parts.tsx";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { AgentTokenReviewView, IdentityView } from "@/ipc/vault.ts";

/** The agent CLIs that read a copied token from a file Tauminus can create. */
export const TOKEN_AGENTS: readonly SelectOption[] = [
  { value: "codex", label: "Codex" },
  { value: "gemini-cli", label: "Gemini CLI" },
];

export interface AgentTokenClient {
  reviewAgentToken(
    host: string | null,
    agent: string,
    credentialRecord: string,
  ): Promise<AgentTokenReviewView>;
  copyAgentToken(review: string, host: string | null, agent: string): Promise<void>;
  cancelAgentToken(review: string): Promise<boolean>;
}

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** The warning the confirmation shows about the host's other accounts and sessions. */
export function othersText(review: AgentTokenReviewView): string {
  const others = review.otherUsers;
  if (others.kind === "unknown") {
    return "Tauminus could not tell whether other people use this host.";
  }
  const noun = others.count === 1 ? "account" : "accounts";
  const listed = others.names.length ? `: ${others.names.join(", ")}` : "";
  const more = others.names.length < others.count && others.names.length > 0;
  const accounts =
    others.count === 0
      ? "Tauminus found no other local accounts on this host."
      : `This host has ${others.count} other ${noun}${listed}${
          more ? ` and ${others.count - others.names.length} more` : ""
        }. An administrator of the host can read the token.`;
  if (others.sessions === 0) return accounts;
  const one = others.sessions === 1;
  return `${accounts} Your account has ${others.sessions} other login ${
    one ? "session" : "sessions"
  } on this host. Anyone using ${one ? "it" : "them"} can read the token.`;
}

/**
 * Copies an agent CLI token from the vault to one host (spec 27-R9). Review
 * names the host, the record and the file, and warns when the host has other
 * accounts; Cancel drops the review and nothing is written. The copy itself
 * waits for a second yes in a system dialog. The token never reaches the view.
 */
export function AgentTokenCopy({
  client,
  host,
  identities,
  unlocked,
  unlock,
}: {
  client: AgentTokenClient;
  /** A saved host's id, or `null` for This computer. */
  host: string | null;
  identities: readonly IdentityView[];
  unlocked: boolean;
  unlock: () => void;
}) {
  const [agent, setAgent] = useState("codex");
  const [record, setRecord] = useState<string>();
  const [review, setReview] = useState<AgentTokenReviewView>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();
  const records: SelectOption[] = identities
    .filter((identity) => identity.hasPassword)
    .map((identity) =>
      identity.sync
        ? {
            value: identity.id,
            label: identity.name,
            disabled: true,
            reason: "Shared through sync. Agent tokens never sync.",
          }
        : { value: identity.id, label: identity.name },
    );
  const chosen = records.find((option) => option.value === record && !option.disabled);

  async function start() {
    if (!chosen) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      setReview(await client.reviewAgentToken(host, agent, chosen.value));
    } catch (cause) {
      setError(messageOf(cause));
    } finally {
      setBusy(false);
    }
  }

  async function cancel() {
    const open = review;
    setReview(undefined);
    setError(undefined);
    if (open) {
      setNotice("Copy cancelled. Nothing was written.");
      await client.cancelAgentToken(open.review).catch(() => false);
    }
  }

  async function copy() {
    if (!review) return;
    setBusy(true);
    setError(undefined);
    try {
      await client.copyAgentToken(review.review, review.host, review.agent);
      setNotice(`Copied the token to ${review.destination} on ${review.hostLabel}.`);
      setReview(undefined);
    } catch (cause) {
      setReview(undefined);
      setNotice(
        cause instanceof SessionCommandError && cause.code === "cancelled"
          ? "Copy cancelled. Nothing was written."
          : undefined,
      );
      if (!(cause instanceof SessionCommandError && cause.code === "cancelled")) {
        setError(messageOf(cause));
      }
    } finally {
      setBusy(false);
    }
  }

  return (
    <section aria-label="Agent tokens">
      <h4>
        Agent tokens
        <InfoTip text="Copy an agent CLI token from the vault to this host. Agent tokens never sync." />
      </h4>
      {!unlocked ? (
        <>
          <p>Unlock the vault to copy an agent token.</p>
          <Button type="button" onClick={unlock}>
            Unlock the vault
          </Button>
        </>
      ) : (
        <>
          <Field label="Agent CLI">
            {(control) => (
              <Select {...control} value={agent} options={TOKEN_AGENTS} onChange={setAgent} />
            )}
          </Field>
          <Field
            label="Vault record"
            hint={records.length ? undefined : "No vault record holds a password."}
          >
            {(control) => (
              <Select
                {...control}
                value={record}
                options={records}
                placeholder="Choose a record"
                onChange={setRecord}
              />
            )}
          </Field>
          <Button type="button" disabled={!chosen || busy} onClick={() => void start()}>
            Review copy
          </Button>
        </>
      )}
      {notice && <output>{notice}</output>}
      {error && !review && <p role="alert">{error}</p>}
      {review && (
        <Dialog
          size="sm"
          title={`Copy the ${review.agentName} token to ${review.hostLabel}?`}
          description="Your system asks once more before anything is written."
          onClose={() => void cancel()}
          dismissBlocked={busy ? "The copy is running." : undefined}
          footer={
            <>
              <Button data-autofocus disabled={busy} onClick={() => void cancel()}>
                Cancel
              </Button>
              <Button variant="primary" disabled={busy} onClick={() => void copy()}>
                Copy token
              </Button>
            </>
          }
        >
          <dl>
            <dt>Vault record</dt>
            <dd>{review.credentialRecordName}</dd>
            <dt>Host</dt>
            <dd>{review.hostLabel}</dd>
            <dt>File created</dt>
            <dd>{review.destination}</dd>
          </dl>
          <p role={review.shared ? "alert" : undefined}>
            {review.shared ? "Warning: " : ""}
            {othersText(review)}
          </p>
          {error && <p role="alert">{error}</p>}
        </Dialog>
      )}
    </section>
  );
}
