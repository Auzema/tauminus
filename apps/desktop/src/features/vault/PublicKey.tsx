// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { memo, useEffect, useRef, useState } from "react";
import type { Workbench } from "@/app/workbench.ts";
import type { GroupView, HostView, IdentityView, PromptKind, AnswerSpec } from "@/ipc/index.ts";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { VaultStore } from "./vault-store.ts";
const FIELD = "tm-input";
export interface KeyTools {
  hosts: readonly HostView[];
  groups: readonly GroupView[];
  host: HostView | undefined;
  shell: Workbench;
  copy: (text: string) => void;
}

type InstallState =
  | { kind: "idle" }
  | { kind: "busy" }
  | { kind: "done"; label: string }
  | { kind: "failed"; text: string };

/**
 * A stored key's public half: copy it, or add it to a saved host. Memoized:
 * its host list can hold thousands of options, and typing in the editor
 * above it should not rebuild them.
 */
export const PublicKey = memo(function PublicKey({
  store,
  identity,
  publicKey,
  tools,
}: {
  store: VaultStore;
  identity: IdentityView;
  publicKey: string;
  tools: KeyTools;
}) {
  const [host, setHost] = useState("");
  const [state, setState] = useState<InstallState>({ kind: "idle" });
  const [prompt, setPrompt] = useState<
    { prompt: PromptKind; answer: (answer: AnswerSpec) => void } | undefined
  >();
  // A prompt left open when this closes is declined, so the connect ends
  // instead of waiting for its timeout.
  const pending = useRef<((answer: AnswerSpec) => void) | undefined>(undefined);
  useEffect(() => () => pending.current?.({ kind: "cancel" }), []);
  const install = () => {
    const target = tools.hosts.find((h) => h.id === host);
    if (!target) return;
    setState({ kind: "busy" });
    store
      .installKey(
        identity.id,
        target.id,
        (asked, withdrawn) =>
          new Promise<AnswerSpec>((resolve) => {
            pending.current = resolve;
            const answer = (reply: AnswerSpec) => {
              pending.current = undefined;
              setPrompt(undefined);
              resolve(reply);
            };
            // No longer asked, as when a security key answered.
            withdrawn?.addEventListener("abort", () => answer({ kind: "cancel" }), {
              once: true,
            });
            setPrompt({ prompt: asked, answer });
          }),
      )
      .then(() => setState({ kind: "done", label: target.label }))
      .catch((failure: unknown) => setState({ kind: "failed", text: messageOf(failure) }))
      // A prompt still shown when the install ends answers nothing now.
      .finally(() => {
        pending.current = undefined;
        setPrompt(undefined);
      });
  };
  return (
    <div className="relative mb-3 rounded border border-current/15 p-2 text-xs">
      <div className="mb-2 flex items-start gap-2">
        <code className="min-w-0 flex-1 break-all select-all">{publicKey}</code>
        <button type="button" onClick={() => tools.copy(publicKey)} className="tm-btn tm-btn-sm">
          Copy public key
        </button>
      </div>
      <div className="flex items-center gap-2">
        <select
          aria-label="Host to install the key on"
          value={host}
          onChange={(e) => setHost(e.target.value)}
          className={`${FIELD} flex-1`}
        >
          <option value="">Choose a saved host…</option>
          {tools.hosts
            // Mosh hosts sign in over SSH too.
            .filter((h) => h.protocol !== "telnet")
            .map((h) => (
              <option key={h.id} value={h.id}>
                {h.label}
              </option>
            ))}
        </select>
        <button
          type="button"
          disabled={!host || state.kind === "busy"}
          onClick={install}
          className="tm-btn tm-btn-sm"
        >
          {state.kind === "busy" ? "Installing…" : "Install on host"}
        </button>
      </div>
      {state.kind === "done" && (
        <output className="mt-2 block">The key is in authorized_keys on {state.label}.</output>
      )}
      {state.kind === "failed" && (
        <p role="alert" className="mt-2 text-error">
          {state.text}
        </p>
      )}
      {prompt && <PromptDialog prompt={prompt.prompt} onAnswer={prompt.answer} />}
    </div>
  );
});
