// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  createContext,
  lazy,
  type ReactNode,
  type RefObject,
  Suspense,
  useContext,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { Button } from "@/design/Button.tsx";
import { Textarea } from "@/design/Field.tsx";
import { focusFellBack, layerOpen } from "@/design/focus.ts";
import { paneAgent } from "@/features/agents/pane-agent.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import type { Workbench } from "./workbench.ts";

export const AgentPaneContext = createContext<Workbench | undefined>(undefined);

const Choice = lazy(async () => ({
  default: (await import("@/features/agents/chat/AgentChat.tsx")).AgentViewChoice,
}));
const Chat = lazy(async () => ({
  default: (await import("@/features/agents/chat/AgentChat.tsx")).AgentChat,
}));
const noSubscribe = () => () => {};

/** Return keyboard focus to Raw once the Raw choice settles. */
interface RawFocus {
  controller: TerminalController;
  trigger: HTMLButtonElement | undefined;
}

interface Props {
  paneId: PaneId;
  controller: TerminalController;
  children: ReactNode;
}

/** Ordinary terminals and standalone pane trees have no agent view controls. */
export function AgentPaneView(props: Props) {
  const shell = useContext(AgentPaneContext);
  return shell ? <WorkspacePane {...props} shell={shell} /> : props.children;
}

function WorkspacePane({ shell, paneId, controller, children }: Props & { shell: Workbench }) {
  const spec = useSyncExternalStore(controller.subscribe, () => controller.spec);
  const runtime = spec.kind === "runtime";
  const known = useSyncExternalStore(
    runtime ? (shell.agentSessions?.subscribe ?? noSubscribe) : noSubscribe,
    () => runtime && (!!spec.conversation || !!paneAgent(shell, paneId, "target")),
  );
  const agent = spec.kind === "plain-agent" || known;
  const state = useSyncExternalStore(agent ? shell.chat.subscribe : noSubscribe, () =>
    agent ? shell.chat.snapshot(paneId) : undefined,
  );
  // The terminal is a sibling of the agent controls. This parent's effect runs
  // after TerminalView attaches in its own effect.
  const rawFocusRef = useRef<RawFocus | null>(null);
  useEffect(() => {
    const intent = rawFocusRef.current;
    if (intent?.controller !== controller) return undefined;
    const cancel = (event?: Event) => {
      // Repeating the pending Raw choice, including its text, is not a new selection.
      if (event?.target instanceof Node && intent.trigger?.contains(event.target)) return;
      rawFocusRef.current = null;
    };
    if (state?.pending) {
      // A later choice wins even if the chosen control disappears with Chat.
      const stop = shell.workspace.subscribe(() => {
        if (shell.activeController() !== controller) cancel();
      });
      document.addEventListener("focusin", cancel, true);
      document.addEventListener("pointerdown", cancel, true);
      return () => {
        stop();
        document.removeEventListener("focusin", cancel, true);
        document.removeEventListener("pointerdown", cancel, true);
      };
    }
    cancel();
    // The pane selection itself need not change when the Raw button leaves
    // the keyboard on the page.
    if (
      state?.view === "cli" &&
      !state.recovery &&
      shell.activeController() === controller &&
      controller.getStatus().kind === "running" &&
      controller.terminal.textarea?.isConnected &&
      focusFellBack() &&
      !layerOpen() &&
      !document.querySelector("dialog[open]")
    )
      controller.focus();
    return undefined;
  }, [controller, shell, state?.pending, state?.recovery, state?.view]);
  return (
    <>
      {agent && (
        <AgentPane
          shell={shell}
          paneId={paneId}
          controller={controller}
          state={state}
          rawFocusRef={rawFocusRef}
        />
      )}
      {/* Keep the terminal mounted when discovery adds the agent controls to a running pane. */}
      {(state?.view !== "chat" || state.recovery) && children}
    </>
  );
}

function AgentPane({
  shell,
  paneId,
  controller,
  state,
  rawFocusRef,
}: Omit<Props, "children"> & {
  shell: Workbench;
  state: ReturnType<Workbench["chat"]["snapshot"]>;
  rawFocusRef: RefObject<RawFocus | null>;
}) {
  const spec = useSyncExternalStore(controller.subscribe, () => controller.spec);
  const status = useSyncExternalStore(controller.subscribe, () => controller.getStatus().kind);
  const projectsReady = useSyncExternalStore(
    shell.projects.subscribe,
    () => shell.projects.getSnapshot().status === "ready",
  );
  const unverified = spec.kind === "plain-agent" && !projectsReady;
  const [checked, setChecked] = useState<{
    spec: typeof spec;
    status: typeof status;
    refresh: number;
    reason: string | null;
    retryable?: boolean;
  }>();
  const [refresh, setRefresh] = useState(0);
  const view = state?.view ?? "cli";
  const returnToRaw = (trigger?: HTMLButtonElement) => {
    rawFocusRef.current = shell.activeController() === controller ? { controller, trigger } : null;
    void shell.chat.raw(paneId);
    if (!shell.chat.snapshot(paneId)?.pending) rawFocusRef.current = null;
  };
  useEffect(() => {
    if (view === "chat" || state?.recovery || unverified) return undefined;
    let active = true;
    const request = { spec, status, refresh };
    void shell.chat.availability(controller).then(
      (result) => {
        if (active)
          setChecked({
            ...request,
            reason: result.available ? null : result.reason || "Structured resume is unavailable.",
            retryable: result.retryable === true,
          });
      },
      () => {
        if (active)
          setChecked({
            ...request,
            reason: "Could not verify structured resume for this session.",
          });
      },
    );
    return () => {
      active = false;
    };
  }, [controller, shell, spec, state?.recovery, status, unverified, view, refresh]);
  if (state?.recovery) {
    const { folder, conversation } = state.recovery;
    return (
      <div className="min-w-0 px-3 py-2 text-sm">
        <p role="alert" className="max-h-24 overflow-auto break-all">
          The project folder changed. Copy this draft before closing the pane. Conversation{" "}
          {visibleText(conversation)}
          {folder && " in " + visibleText(folder)}.
        </p>
        <Textarea aria-label="Unsent chat draft" rows={3} value={state.draft} readOnly />
      </div>
    );
  }
  const capability =
    checked?.spec === spec && checked.status === status && checked.refresh === refresh
      ? checked
      : undefined;
  const pending = state?.pending ?? false;
  return (
    <>
      <Suspense fallback={null}>
        {unverified ? (
          <output>Reload projects to switch views or send messages.</output>
        ) : capability || view === "chat" ? (
          <Choice
            view={view}
            pending={pending}
            cliOnlyReason={view === "cli" ? (capability?.reason ?? undefined) : undefined}
            onChange={(next, rawTrigger) => {
              if (next === "chat") void shell.chat.open(paneId);
              else returnToRaw(rawTrigger);
            }}
          />
        ) : (
          <output>Checking chat availability…</output>
        )}
      </Suspense>
      {view === "cli" && !unverified && capability?.retryable && (
        <Button size="sm" onClick={() => setRefresh((count) => count + 1)}>
          Check chat availability
        </Button>
      )}
      {state?.view === "chat" ? (
        <div className="flex min-h-0 flex-1 flex-col">
          <p className="px-3 pt-2 text-xs text-muted">
            Text-only chat. Use the raw CLI for interactive tools.
          </p>
          <Suspense fallback={<output>Loading chat…</output>}>
            <Chat
              conversationKey={state.identity}
              status={pending || unverified ? "pending" : state.status}
              error={state.error}
              events={state.events}
              draft={state.draft}
              previousDraft={
                state.draftOrigin
                  ? {
                      origin: state.draftOrigin,
                      use: () => shell.chat.resolvePreviousDraft(paneId, state.identity, true),
                      discard: () => shell.chat.resolvePreviousDraft(paneId, state.identity, false),
                    }
                  : undefined
              }
              onDraftChange={(value) => shell.chat.draft(paneId, value)}
              onRecoverRaw={() => returnToRaw()}
              onSend={(text) => shell.chat.submit(paneId, text)}
              onOpenLink={(url) => {
                if (!shell.preview.links) throw new Error("External links are unavailable.");
                return shell.preview.links.open(url);
              }}
            />
          </Suspense>
        </div>
      ) : (
        <>
          {status === "exited" && state?.draft && (
            <div className="min-w-0 px-3 py-2 text-sm">
              <p>Copy your unsent chat draft before resuming this conversation.</p>
              <Textarea aria-label="Unsent chat draft" rows={3} value={state.draft} readOnly />
            </div>
          )}
          {state?.status === "failed" && (
            <div>
              <p role="alert">{state.error || "Could not switch agent views."}</p>
              <Button
                size="sm"
                disabled={pending || unverified}
                onClick={() => void shell.chat.open(paneId)}
              >
                Retry chat
              </Button>
            </div>
          )}
        </>
      )}
    </>
  );
}
