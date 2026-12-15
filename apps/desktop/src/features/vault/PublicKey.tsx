// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { memo, useEffect, useRef, useState } from "react";
import type { Workbench } from "@/app/workbench.ts";
import type { GroupView, HostView, IdentityView, PromptKind, AnswerSpec } from "@/ipc/index.ts";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import { Button } from "@/design/Button.tsx";
import { Select } from "@/design/Select.tsx";
import { Copy, Upload } from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { VaultStore } from "./vault-store.ts";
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
  // Hosts that signed in and said they cannot take a key this way, as
  // OpenSSH for Windows, with the reason. Trying again would only sign in
  // again to hear the same.
  const [unsupported, setUnsupported] = useState<ReadonlyMap<string, string>>(() => new Map());
  const [prompt, setPrompt] = useState<
    { prompt: PromptKind; answer: (answer: AnswerSpec) => void } | undefined
  >();
  // A prompt left open when this closes is declined, so the connect ends
  // instead of waiting for its timeout.
  const pending = useRef<((answer: AnswerSpec) => void) | undefined>(undefined);
  useEffect(() => () => pending.current?.({ kind: "cancel" }), []);
  const install = () => {
    const target = tools.hosts.find((h) => h.id === host);
    if (!target || unsupported.has(target.id)) return;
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
      .catch((failure: unknown) => {
        if (failure instanceof SessionCommandError && failure.code === "unsupported") {
          setUnsupported((known) => new Map(known).set(target.id, failure.message));
        }
        setState({ kind: "failed", text: messageOf(failure) });
      })
      // A prompt still shown when the install ends answers nothing now.
      .finally(() => {
        pending.current = undefined;
        setPrompt(undefined);
      });
  };
  const installable = tools.hosts.filter((h) => h.protocol !== "telnet");
  const refused = host ? unsupported.get(host) : undefined;
  const reason = host ? refused : "Choose a saved host first";
  return (
    <div className="tm-keys-pub">
      <div className="tm-keys-head">
        <span className="tm-keys-note">Public key</span>
        <Button size="sm" icon={<Copy />} onClick={() => tools.copy(publicKey)}>
          Copy public key
        </Button>
      </div>
      <code>{publicKey}</code>
      <div className="tm-keys-row">
        <Select
          aria-label="Host to install the key on"
          value={host}
          placeholder="Choose a saved host…"
          options={[
            { value: "", label: "Choose a saved host…" },
            // Mosh hosts sign in over SSH too.
            ...installable.map((h) => ({ value: h.id, label: h.label })),
          ]}
          onChange={setHost}
        />
        <Button
          icon={<Upload />}
          disabled={!host || refused !== undefined || state.kind === "busy"}
          busy={state.kind === "busy"}
          {...(reason === undefined ? {} : { reason })}
          onClick={install}
        >
          {state.kind === "busy" ? "Installing…" : "Install on host"}
        </Button>
      </div>
      {state.kind === "done" && (
        <output className="tm-keys-done">The key is in authorized_keys on {state.label}.</output>
      )}
      {state.kind === "failed" && (
        <p role="alert" className="tm-keys-error">
          {state.text}
        </p>
      )}
      {prompt && <PromptDialog prompt={prompt.prompt} onAnswer={prompt.answer} />}
    </div>
  );
});
