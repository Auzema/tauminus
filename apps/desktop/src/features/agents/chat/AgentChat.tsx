// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useId, useRef, useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Textarea } from "@/design/Field.tsx";
import { ChatText, visibleText } from "./ChatText.tsx";
import "./chat.css";

export type ChatEvent = {
  id: string | number;
  batch?: string;
  kind: "user" | "assistant" | "tool" | "status" | "error";
  text: string;
};

export interface AgentChatProps {
  conversationKey: string;
  draft: string;
  previousDraft?: { origin: string; use: () => void; discard: () => void } | undefined;
  onDraftChange: (text: string) => void;
  events: readonly ChatEvent[];
  status: "ready" | "pending" | "failed";
  error?: string | undefined;
  onRecoverRaw: () => void;
  onSend: (text: string) => Promise<void>;
  onOpenLink: (url: string) => void | Promise<void>;
}

type AgentView = "cli" | "chat";
interface AgentViewChoiceProps {
  view: AgentView;
  cliOnlyReason?: string | undefined;
  pending?: boolean;
  onChange: (view: AgentView, rawTrigger?: HTMLButtonElement) => void;
}

export function AgentViewChoice({ view, cliOnlyReason, pending, onChange }: AgentViewChoiceProps) {
  const reasonId = useId();
  return (
    <fieldset className="tm-agent-view-choice" aria-label="Agent view">
      <Button
        size="sm"
        aria-pressed={view === "cli"}
        disabled={!!pending}
        onClick={(event) => {
          if (view !== "cli") onChange("cli", event.currentTarget);
        }}
      >
        Raw CLI
      </Button>
      <Button
        size="sm"
        aria-pressed={view === "chat"}
        disabled={pending || !!cliOnlyReason}
        aria-describedby={cliOnlyReason ? reasonId : undefined}
        onClick={() => {
          if (view !== "chat") onChange("chat");
        }}
      >
        Chat
      </Button>
      {cliOnlyReason && (
        <span className="text-muted" id={reasonId}>
          CLI only. {visibleText(cliOnlyReason)}
        </span>
      )}
      {pending && <output>Switching view…</output>}
    </fieldset>
  );
}

const sender = { user: "You", assistant: "Agent", tool: "Tool", status: "Status", error: "Error" };

export function AgentChat(props: AgentChatProps) {
  return <Conversation key={props.conversationKey} {...props} />;
}

function Conversation({
  events,
  status,
  error,
  draft,
  previousDraft,
  onDraftChange,
  onRecoverRaw,
  onSend,
  onOpenLink,
}: AgentChatProps) {
  const field = useId();
  const inFlight = useRef(false);
  const opening = useRef(false);
  const [sending, setSending] = useState(false);
  const [failedDraft, setFailedDraft] = useState<string>();
  const [url, setUrl] = useState<string>();
  const [linkPending, setLinkPending] = useState(false);
  const [linkError, setLinkError] = useState(false);

  async function send() {
    if (inFlight.current || previousDraft || status !== "ready" || !draft.trim()) return;
    inFlight.current = true;
    setSending(true);
    setFailedDraft(undefined);
    try {
      await onSend(draft);
    } catch {
      setFailedDraft(draft);
    } finally {
      inFlight.current = false;
      setSending(false);
    }
  }

  const ask = useCallback((destination: string) => {
    setLinkError(false);
    setUrl(destination);
  }, []);

  async function open() {
    if (!url || opening.current) return;
    opening.current = true;
    setLinkPending(true);
    setLinkError(false);
    try {
      await onOpenLink(url);
      setUrl(undefined);
    } catch {
      setLinkError(true);
    } finally {
      opening.current = false;
      setLinkPending(false);
    }
  }

  return (
    <section aria-label="Agent chat" className="tm-agent-chat">
      <div
        role="log"
        aria-label="Conversation"
        aria-relevant="additions"
        className="tm-chat-history"
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the scrollable transcript must accept paging keys
        tabIndex={0}
      >
        {!events.length && status === "ready" && (
          <p className="text-muted">Messages sent from this Chat view will appear here.</p>
        )}
        {events.map((event) => (
          <article key={event.id} aria-label={sender[event.kind]}>
            <strong className="tm-chat-sender">{sender[event.kind]}</strong>
            {event.kind === "tool" ? (
              <pre>{visibleText(event.text)}</pre>
            ) : (
              <ChatText text={event.text} ask={ask} />
            )}
          </article>
        ))}
      </div>
      {status === "pending" && <output>Waiting for the agent…</output>}
      {status === "ready" && error && <p role="alert">{visibleText(error)}</p>}
      {status === "failed" && (
        <div>
          <p role="alert">{visibleText(error || "The chat connection failed.")}</p>
          <p>Return to the raw CLI and complete a turn before opening Chat again.</p>
          <Button size="sm" onClick={onRecoverRaw}>
            Return to raw CLI
          </Button>
        </div>
      )}
      <form
        className="tm-chat-composer"
        onSubmit={(e) => {
          e.preventDefault();
          void send();
        }}
      >
        <label htmlFor={field}>
          {previousDraft ? "Draft from the previous conversation" : "Message"}
        </label>
        <Textarea
          id={field}
          rows={3}
          value={draft}
          readOnly={!!previousDraft}
          onChange={(e) => {
            onDraftChange(e.currentTarget.value);
            setFailedDraft(undefined);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && !e.nativeEvent.isComposing) {
              e.preventDefault();
              if (!e.repeat) void send();
            }
          }}
        />
        {previousDraft && (
          <div>
            <p>This draft belongs to conversation {previousDraft.origin}.</p>
            <Button type="button" disabled={status === "pending"} onClick={previousDraft.use}>
              Use draft here
            </Button>
            <Button type="button" disabled={status === "pending"} onClick={previousDraft.discard}>
              Discard draft
            </Button>
          </div>
        )}
        {failedDraft !== undefined && (
          <p role="alert">
            {draft === failedDraft
              ? "The message could not be sent."
              : "The previous message could not be sent."}
          </p>
        )}
        <Button
          variant="primary"
          type="submit"
          busy={sending}
          disabled={!!previousDraft || status !== "ready" || !draft.trim()}
        >
          {sending ? "Sending…" : failedDraft === draft ? "Retry send" : "Send"}
        </Button>
      </form>
      {url && (
        <Dialog
          title="Open this link?"
          size="sm"
          onClose={() => setUrl(undefined)}
          dismissBlocked={linkPending ? "Opening link…" : undefined}
          footer={
            <>
              <Button data-autofocus disabled={linkPending} onClick={() => setUrl(undefined)}>
                Cancel
              </Button>
              <Button variant="primary" busy={linkPending} onClick={() => void open()}>
                Open link
              </Button>
            </>
          }
        >
          <p className="tm-chat-destination" dir="ltr">
            {url}
          </p>
          {linkError && <p role="alert">The link could not be opened.</p>}
        </Dialog>
      )}
    </section>
  );
}
